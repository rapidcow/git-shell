//! Forward-confirmed reverse DNS with a TTL-respecting cache.
//!
//! A name is *confirmed* only if one of the A/AAAA records of the PTR
//! name is the peer's address.  (The Perl compared packed addresses with
//! `==`, which is numeric and so true for nearly any pair: confirmation
//! never rejected anything.)

pub mod wire;

use std::collections::HashMap;
use std::ffi::CStr;
use std::hash::{BuildHasher, Hasher};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use wire::{Data, Msg, T_A, T_AAAA, T_PTR};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostName {
    pub name: String,
    /// Forward-confirmed through the pinned servers.  Unconfirmed names
    /// (system resolver fallback) are for display only.
    pub confirmed: bool,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub nameservers: Vec<String>,
    pub timeout: Duration,
    pub attempts: u32,
    pub recurse: bool,
    pub system_fallback: bool,
    pub min_ttl: u32,
    pub max_ttl: u32,
    pub neg_min_ttl: u32,
    pub neg_max_ttl: u32,
    /// Display names: lowercase → preferred case.
    pub canon: HashMap<String, String>,
}

struct Entry {
    name: Option<HostName>,
    expires: Instant,
}

pub struct Dns {
    opts: Options,
    servers: Vec<SocketAddr>,
    cache: Mutex<HashMap<IpAddr, Entry>>,
}

/// One row of `Dns::entries`.
pub struct CacheRow {
    pub addr: IpAddr,
    pub name: Option<HostName>,
    pub remaining: Duration,
}

impl Dns {
    pub fn new(opts: Options) -> (Dns, Vec<String>) {
        let mut bad = Vec::new();
        let servers = opts
            .nameservers
            .iter()
            .filter_map(|s| match parse_server(s) {
                Some(a) => Some(a),
                None => {
                    bad.push(s.clone());
                    None
                }
            })
            .collect();
        (Dns { opts, servers, cache: Mutex::new(HashMap::new()) }, bad)
    }

    pub fn lookup(&self, ip: IpAddr) -> Option<HostName> {
        let ip = ip.to_canonical();
        let now = Instant::now();
        if let Some(e) = self.cache.lock().unwrap().get(&ip)
            && e.expires > now
        {
            return e.name.clone();
        }
        let (name, ttl) = self.resolve(ip);
        let expires = Instant::now() + Duration::from_secs(ttl as u64);
        self.cache.lock().unwrap().insert(ip, Entry { name: name.clone(), expires });
        name
    }

    pub fn flush(&self) {
        self.cache.lock().unwrap().clear();
    }

    pub fn entries(&self) -> Vec<CacheRow> {
        let now = Instant::now();
        let mut v: Vec<CacheRow> = self
            .cache
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, e)| e.expires > now)
            .map(|(a, e)| CacheRow { addr: *a, name: e.name.clone(), remaining: e.expires - now })
            .collect();
        v.sort_by_key(|r| r.addr);
        v
    }

    fn clamp(&self, ttl: u32) -> u32 {
        ttl.clamp(self.opts.min_ttl, self.opts.max_ttl.max(self.opts.min_ttl))
    }

    fn clamp_neg(&self, ttl: u32) -> u32 {
        ttl.clamp(self.opts.neg_min_ttl, self.opts.neg_max_ttl.max(self.opts.neg_min_ttl))
    }

    fn canon(&self, name: &str) -> String {
        let name = name.trim_end_matches('.');
        self.opts.canon.get(&name.to_ascii_lowercase()).cloned().unwrap_or_else(|| name.to_string())
    }

    fn resolve(&self, ip: IpAddr) -> (Option<HostName>, u32) {
        let mut neg = self.opts.neg_min_ttl;
        if !self.servers.is_empty() {
            match self.query(&arpa(ip), T_PTR) {
                Some(m) if m.rcode == wire::RCODE_NOERROR => {
                    let ptrs: Vec<(String, u32)> = m
                        .answers
                        .iter()
                        .filter_map(|r| match &r.data {
                            Data::Ptr(p) => Some((p.clone(), r.ttl)),
                            _ => None,
                        })
                        .take(4)
                        .collect();
                    for (ptr, ptr_ttl) in &ptrs {
                        if let Some(fwd_ttl) = self.confirms(ptr, ip) {
                            let name = HostName { name: self.canon(ptr), confirmed: true };
                            return (Some(name), self.clamp((*ptr_ttl).min(fwd_ttl)));
                        }
                    }
                    if ptrs.is_empty() {
                        neg = self.clamp_neg(m.negative_ttl().unwrap_or(0));
                    }
                }
                Some(m) => neg = self.clamp_neg(m.negative_ttl().unwrap_or(0)),
                None => {}
            }
        }
        if self.opts.system_fallback
            && let Some(n) = system_rdns(ip)
        {
            return (Some(HostName { name: self.canon(&n), confirmed: false }), self.opts.min_ttl.max(60));
        }
        (None, neg)
    }

    /// The TTL of a forward record of `name` that is `ip`, if any.
    fn confirms(&self, name: &str, ip: IpAddr) -> Option<u32> {
        let qtype = if ip.is_ipv4() { T_A } else { T_AAAA };
        let m = self.query(name, qtype)?;
        if m.rcode != wire::RCODE_NOERROR {
            return None;
        }
        m.answers.iter().find_map(|r| match r.data {
            Data::A(a) if IpAddr::V4(a) == ip => Some(r.ttl),
            Data::Aaaa(a) if IpAddr::V6(a) == ip => Some(r.ttl),
            _ => None,
        })
    }

    /// NOERROR or NXDOMAIN from the first server that answers.
    fn query(&self, name: &str, qtype: u16) -> Option<Msg> {
        for _ in 0..self.opts.attempts.max(1) {
            for srv in &self.servers {
                if let Some(m) = self.query_one(*srv, name, qtype)
                    && (m.rcode == wire::RCODE_NOERROR || m.rcode == wire::RCODE_NXDOMAIN)
                {
                    return Some(m);
                }
            }
        }
        None
    }

    fn query_one(&self, srv: SocketAddr, name: &str, qtype: u16) -> Option<Msg> {
        let bind: SocketAddr = if srv.is_ipv4() { "0.0.0.0:0".parse().unwrap() } else { "[::]:0".parse().unwrap() };
        let sock = UdpSocket::bind(bind).ok()?;
        sock.connect(srv).ok()?;
        let id = random_u16();
        sock.send(&wire::query(id, name, qtype, self.opts.recurse)).ok()?;
        let deadline = Instant::now() + self.opts.timeout;
        let mut buf = [0u8; 4096];
        loop {
            let left = deadline.checked_duration_since(Instant::now())?;
            if left.is_zero() {
                return None;
            }
            sock.set_read_timeout(Some(left)).ok()?;
            let n = sock.recv(&mut buf).ok()?;
            if let Some(m) = wire::parse(&buf[..n])
                && m.id == id
                && m.response
            {
                // PTR/A/AAAA answers fit in UDP; a truncated one is a failure
                return if m.truncated { None } else { Some(m) };
            }
        }
    }
}

fn parse_server(s: &str) -> Option<SocketAddr> {
    s.parse::<IpAddr>().map(|ip| SocketAddr::new(ip, 53)).ok().or_else(|| s.parse().ok())
}

fn random_u16() -> u16 {
    std::collections::hash_map::RandomState::new().build_hasher().finish() as u16
}

/// The reverse-lookup name (Anubis's `arpaReverseIP`).
pub fn arpa(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            format!("{}.{}.{}.{}.in-addr.arpa", o[3], o[2], o[1], o[0])
        }
        IpAddr::V6(a) => {
            let mut s = String::with_capacity(72);
            for b in a.octets().iter().rev() {
                s.push_str(&format!("{:x}.{:x}.", b & 0xF, b >> 4));
            }
            s.push_str("ip6.arpa");
            s
        }
    }
}

/// getnameinfo(3) with NI_NAMEREQD: whatever the system resolver says.
fn system_rdns(ip: IpAddr) -> Option<String> {
    let mut host = [0 as libc::c_char; 1025];
    let rc = unsafe {
        match ip {
            IpAddr::V4(a) => {
                let mut sa: libc::sockaddr_in = std::mem::zeroed();
                sa.sin_family = libc::AF_INET as _;
                sa.sin_addr.s_addr = u32::from_ne_bytes(a.octets());
                #[cfg(target_vendor = "apple")]
                {
                    sa.sin_len = size_of::<libc::sockaddr_in>() as u8;
                }
                libc::getnameinfo(
                    &sa as *const _ as *const libc::sockaddr,
                    size_of::<libc::sockaddr_in>() as libc::socklen_t,
                    host.as_mut_ptr(),
                    host.len() as _,
                    std::ptr::null_mut(),
                    0,
                    libc::NI_NAMEREQD,
                )
            }
            IpAddr::V6(a) => {
                let mut sa: libc::sockaddr_in6 = std::mem::zeroed();
                sa.sin6_family = libc::AF_INET6 as _;
                sa.sin6_addr.s6_addr = a.octets();
                #[cfg(target_vendor = "apple")]
                {
                    sa.sin6_len = size_of::<libc::sockaddr_in6>() as u8;
                }
                libc::getnameinfo(
                    &sa as *const _ as *const libc::sockaddr,
                    size_of::<libc::sockaddr_in6>() as libc::socklen_t,
                    host.as_mut_ptr(),
                    host.len() as _,
                    std::ptr::null_mut(),
                    0,
                    libc::NI_NAMEREQD,
                )
            }
        }
    };
    if rc != 0 {
        return None;
    }
    host[1024] = 0;
    let s = unsafe { CStr::from_ptr(host.as_ptr()) }.to_string_lossy().into_owned();
    (!s.is_empty()).then_some(s)
}

/// lowercase(name.zone) → name.zone, for every name × zone.
pub fn canon_table(names: &[String], zones: &[String]) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for n in names {
        m.insert(n.to_ascii_lowercase(), n.clone());
        for z in zones {
            let z = z.trim_start_matches('.');
            let full = format!("{n}.{z}");
            m.insert(full.to_ascii_lowercase(), full);
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn arpa_names() {
        assert_eq!(arpa(IpAddr::V4(Ipv4Addr::new(100, 83, 157, 49))), "49.157.83.100.in-addr.arpa");
        let v6: Ipv6Addr = "2001:db8::1".parse().unwrap();
        assert_eq!(arpa(IpAddr::V6(v6)), "1.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.8.b.d.0.1.0.0.2.ip6.arpa");
    }

    #[test]
    fn canon() {
        let t = canon_table(&["RCs-T480s".into()], &[".tails.endfind.me".into(), "local".into()]);
        assert_eq!(t["rcs-t480s.tails.endfind.me"], "RCs-T480s.tails.endfind.me");
        assert_eq!(t["rcs-t480s.local"], "RCs-T480s.local");
    }

    /// A tiny authoritative server on localhost: PTR for 127.0.0.1 points
    /// at `good.test` (whose A is 127.0.0.1), PTR for 127.0.0.2 points at
    /// `liar.test` (whose A is elsewhere).
    #[test]
    fn forward_confirmation_against_fake_server() {
        let srv = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = srv.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            loop {
                let Ok((n, from)) = srv.recv_from(&mut buf) else { return };
                let q = &buf[..n];
                let qname = super::wire::parse(q).map(|_| ()).and_then(|_| qname(q)).unwrap_or_default();
                let qtype = u16::from_be_bytes([q[n - 4], q[n - 3]]);
                let mut r = q.to_vec();
                r[2] = 0x84;
                let mut ans = Vec::new();
                let rdata: Option<Vec<u8>> = match (qname.as_str(), qtype) {
                    ("1.0.0.127.in-addr.arpa", T_PTR) => Some(encode("good.test")),
                    ("2.0.0.127.in-addr.arpa", T_PTR) => Some(encode("liar.test")),
                    ("good.test", T_A) => Some(vec![127, 0, 0, 1]),
                    ("liar.test", T_A) => Some(vec![192, 0, 2, 7]),
                    _ => None,
                };
                if let Some(rd) = rdata {
                    r[7] = 1;
                    ans.extend_from_slice(&[0xC0, 12]);
                    ans.extend_from_slice(&qtype.to_be_bytes());
                    ans.extend_from_slice(&[0, 1]);
                    ans.extend_from_slice(&(if qtype == T_PTR { 600u32 } else { 120 }).to_be_bytes());
                    ans.extend_from_slice(&(rd.len() as u16).to_be_bytes());
                    ans.extend_from_slice(&rd);
                } else {
                    r[3] = 3; // NXDOMAIN
                }
                r.extend_from_slice(&ans);
                let _ = srv.send_to(&r, from);
            }
        });
        let (dns, bad) = Dns::new(Options {
            nameservers: vec![addr.to_string()],
            timeout: Duration::from_millis(500),
            attempts: 1,
            recurse: false,
            system_fallback: false,
            min_ttl: 30,
            max_ttl: 86400,
            neg_min_ttl: 10,
            neg_max_ttl: 300,
            canon: canon_table(&["GOOD".into()], &["test".into()]),
        });
        assert!(bad.is_empty());
        let good = dns.lookup("127.0.0.1".parse().unwrap()).unwrap();
        assert_eq!(good, HostName { name: "GOOD.test".into(), confirmed: true });
        assert_eq!(dns.lookup("127.0.0.2".parse().unwrap()), None, "PTR without matching A must not confirm");
        assert_eq!(dns.lookup("127.0.0.3".parse().unwrap()), None);
        let rows = dns.entries();
        assert_eq!(rows.len(), 3);
        let r1 = rows.iter().find(|r| r.addr == "127.0.0.1".parse::<IpAddr>().unwrap()).unwrap();
        assert!(r1.remaining <= Duration::from_secs(120) && r1.remaining > Duration::from_secs(100), "min(PTR, A) TTL");
        dns.flush();
        assert!(dns.entries().is_empty());
    }

    fn encode(name: &str) -> Vec<u8> {
        let mut v = Vec::new();
        for l in name.split('.') {
            v.push(l.len() as u8);
            v.extend_from_slice(l.as_bytes());
        }
        v.push(0);
        v
    }

    fn qname(q: &[u8]) -> Option<String> {
        let mut i = 12;
        let mut parts = Vec::new();
        loop {
            let l = *q.get(i)? as usize;
            if l == 0 {
                break;
            }
            parts.push(String::from_utf8_lossy(q.get(i + 1..i + 1 + l)?).into_owned());
            i += 1 + l;
        }
        Some(parts.join("."))
    }
}
