//! The little bit of RFC 1035 we need: one question out, answers and
//! authority (for SOA negative TTLs) back.

use std::net::{Ipv4Addr, Ipv6Addr};

pub const T_A: u16 = 1;
pub const T_CNAME: u16 = 5;
pub const T_SOA: u16 = 6;
pub const T_PTR: u16 = 12;
pub const T_AAAA: u16 = 28;

pub const RCODE_NOERROR: u8 = 0;
pub const RCODE_NXDOMAIN: u8 = 3;

#[derive(Debug, Clone, PartialEq)]
pub enum Data {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    Ptr(String),
    Cname(String),
    Soa { minimum: u32 },
    Other,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rr {
    pub name: String,
    pub ttl: u32,
    pub data: Data,
}

#[derive(Debug, Clone)]
pub struct Msg {
    pub id: u16,
    pub response: bool,
    pub truncated: bool,
    pub rcode: u8,
    pub answers: Vec<Rr>,
    pub authority: Vec<Rr>,
}

impl Msg {
    /// RFC 2308: negative answers are cached for min(SOA TTL, SOA MINIMUM).
    pub fn negative_ttl(&self) -> Option<u32> {
        self.authority.iter().find_map(|r| match r.data {
            Data::Soa { minimum } => Some(r.ttl.min(minimum)),
            _ => None,
        })
    }
}

pub fn query(id: u16, name: &str, qtype: u16, recurse: bool) -> Vec<u8> {
    let mut b = Vec::with_capacity(64);
    b.extend_from_slice(&id.to_be_bytes());
    b.extend_from_slice(&(if recurse { 0x0100u16 } else { 0 }).to_be_bytes());
    b.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]); // QD=1, AN=NS=AR=0
    for label in name.trim_end_matches('.').split('.').filter(|l| !l.is_empty()) {
        let l = &label.as_bytes()[..label.len().min(63)];
        b.push(l.len() as u8);
        b.extend_from_slice(l);
    }
    b.push(0);
    b.extend_from_slice(&qtype.to_be_bytes());
    b.extend_from_slice(&1u16.to_be_bytes()); // IN
    b
}

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(i..i + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

/// A possibly-compressed name at `i`; returns it (no trailing dot) and
/// the offset just past it in the original stream.
fn name(b: &[u8], mut i: usize) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut end = None;
    let mut jumps = 0;
    loop {
        let len = *b.get(i)? as usize;
        match len & 0xC0 {
            0x00 if len == 0 => {
                i += 1;
                break;
            }
            0x00 => {
                let label = b.get(i + 1..i + 1 + len)?;
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(&String::from_utf8_lossy(label));
                if out.len() > 255 {
                    return None;
                }
                i += 1 + len;
            }
            0xC0 => {
                end.get_or_insert(i + 2);
                jumps += 1;
                if jumps > 32 {
                    return None;
                }
                i = ((len & 0x3F) << 8) | *b.get(i + 1)? as usize;
            }
            _ => return None,
        }
    }
    Some((out, end.unwrap_or(i)))
}

fn rr(b: &[u8], i: usize) -> Option<(Rr, usize)> {
    let (owner, j) = name(b, i)?;
    let rtype = u16_at(b, j)?;
    let ttl = u32_at(b, j + 4)?;
    let ttl = if ttl > i32::MAX as u32 { 0 } else { ttl };
    let rdlen = u16_at(b, j + 8)? as usize;
    let rd = j + 10;
    let rdata = b.get(rd..rd + rdlen)?;
    let data = match rtype {
        T_A if rdlen == 4 => Data::A(Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3])),
        T_AAAA if rdlen == 16 => Data::Aaaa(Ipv6Addr::from(<[u8; 16]>::try_from(rdata).ok()?)),
        T_PTR => Data::Ptr(name(b, rd)?.0),
        T_CNAME => Data::Cname(name(b, rd)?.0),
        T_SOA => {
            let (_, k) = name(b, rd)?;
            let (_, k) = name(b, k)?;
            Data::Soa { minimum: u32_at(b, k + 16)? }
        }
        _ => Data::Other,
    };
    Some((Rr { name: owner, ttl, data }, rd + rdlen))
}

pub fn parse(b: &[u8]) -> Option<Msg> {
    let id = u16_at(b, 0)?;
    let flags = u16_at(b, 2)?;
    let qd = u16_at(b, 4)?;
    let an = u16_at(b, 6)?;
    let ns = u16_at(b, 8)?;
    let mut i = 12;
    for _ in 0..qd {
        let (_, j) = name(b, i)?;
        i = j + 4;
    }
    let mut answers = Vec::new();
    for _ in 0..an {
        let (r, j) = rr(b, i)?;
        answers.push(r);
        i = j;
    }
    let mut authority = Vec::new();
    for _ in 0..ns {
        // authority is best effort (only for negative TTLs)
        let Some((r, j)) = rr(b, i) else { break };
        authority.push(r);
        i = j;
    }
    Some(Msg {
        id,
        response: flags & 0x8000 != 0,
        truncated: flags & 0x0200 != 0,
        rcode: (flags & 0x000F) as u8,
        answers,
        authority,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hand-built response with a compressed PTR answer and an SOA.
    fn ptr_response() -> Vec<u8> {
        let mut b = query(0xBEEF, "49.157.83.100.in-addr.arpa", T_PTR, false);
        b[2] = 0x84; // QR, AA
        b[7] = 1; // ANCOUNT
        b[9] = 1; // NSCOUNT
        // answer: name = pointer to question (offset 12)
        b.extend_from_slice(&[0xC0, 12]);
        b.extend_from_slice(&T_PTR.to_be_bytes());
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(&300u32.to_be_bytes());
        let rdata: Vec<u8> = [&[9u8][..], b"rcs-t480s", &[5], b"tails", &[7], b"endfind", &[2], b"me", &[0]].concat();
        b.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        b.extend_from_slice(&rdata);
        // authority: SOA with minimum 60, ttl 120
        b.extend_from_slice(&[0xC0, 12]);
        b.extend_from_slice(&T_SOA.to_be_bytes());
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(&120u32.to_be_bytes());
        let mut soa = vec![0u8, 0u8]; // mname ".", rname "."
        soa.extend_from_slice(&[0; 16]);
        soa.extend_from_slice(&60u32.to_be_bytes());
        b.extend_from_slice(&(soa.len() as u16).to_be_bytes());
        b.extend_from_slice(&soa);
        b
    }

    #[test]
    fn parses_ptr_and_soa() {
        let m = parse(&ptr_response()).unwrap();
        assert_eq!(m.id, 0xBEEF);
        assert!(m.response);
        assert_eq!(m.rcode, RCODE_NOERROR);
        assert_eq!(m.answers.len(), 1);
        assert_eq!(m.answers[0].name, "49.157.83.100.in-addr.arpa");
        assert_eq!(m.answers[0].data, Data::Ptr("rcs-t480s.tails.endfind.me".into()));
        assert_eq!(m.answers[0].ttl, 300);
        assert_eq!(m.negative_ttl(), Some(60));
    }

    #[test]
    fn rejects_garbage_and_loops() {
        assert!(parse(&[0, 1]).is_none());
        let mut b = query(1, "x", T_A, false);
        b[7] = 1;
        b.extend_from_slice(&[0xC0, (b.len()) as u8]); // pointer to itself
        assert!(parse(&b).is_none());
    }
}
