//! The nw-gishd socket protocol: 4-byte big-endian length + JSON, with
//! file descriptors (SCM_RIGHTS) riding on a frame's first byte.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;

pub use gish_core::ident::Person;

pub const MAX_FDS: usize = 8;
pub const MAX_FRAME: usize = 1 << 20;

/// Environment as raw bytes: sshd hands us whatever the client sent.
pub type Env = Vec<(Vec<u8>, Vec<u8>)>;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum Request {
    /// An ssh session; carries the client's stdin/stdout/stderr.
    Session {
        env: Env,
        tty: bool,
    },
    Status,
    Resolve {
        addr: String,
    },
    FlushDns,
    /// Hold a repository's lock until this connection is shut down for
    /// writing; whatever changed meanwhile is audited.
    Lock {
        repo: String,
        what: String,
        author: Person,
    },
    /// Reconcile meta histories (`None` = every repository).
    Sync {
        repo: Option<String>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum Reply {
    Exit {
        code: i32,
        signal: Option<i32>,
    },
    /// Progress or results for nw-gishctl.
    Text {
        text: String,
    },
    Locked,
    Done {
        ok: bool,
    },
    Error {
        message: String,
    },
}

pub fn send<T: Serialize>(sock: &UnixStream, msg: &T, fds: &[RawFd]) -> io::Result<()> {
    let body = serde_json::to_vec(msg)?;
    if body.len() > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "frame too large"));
    }
    let mut buf = Vec::with_capacity(4 + body.len());
    buf.extend_from_slice(&(body.len() as u32).to_be_bytes());
    buf.extend_from_slice(&body);
    let mut off = 0;
    if !fds.is_empty() {
        off = sendmsg_fds(sock.as_raw_fd(), &buf, fds)?;
    }
    (&*sock).write_all(&buf[off..])
}

/// `Ok(None)` on a clean EOF before any byte of a frame.
pub fn recv<T: DeserializeOwned>(sock: &UnixStream) -> io::Result<Option<(T, Vec<OwnedFd>)>> {
    let mut hdr = [0u8; 4];
    let (n, fds) = recvmsg_fds(sock.as_raw_fd(), &mut hdr)?;
    if n == 0 {
        return Ok(None);
    }
    if n < 4 {
        (&*sock).read_exact(&mut hdr[n..])?;
    }
    let len = u32::from_be_bytes(hdr) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    let mut body = vec![0u8; len];
    (&*sock).read_exact(&mut body)?;
    let v = serde_json::from_slice(&body)?;
    Ok(Some((v, fds)))
}

fn cmsg_buf(nfds: usize) -> (Vec<u64>, usize) {
    let space = unsafe { libc::CMSG_SPACE((nfds * size_of::<RawFd>()) as u32) } as usize;
    (vec![0u64; space.div_ceil(8)], space)
}

fn sendmsg_fds(fd: RawFd, buf: &[u8], fds: &[RawFd]) -> io::Result<usize> {
    if fds.len() > MAX_FDS {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "too many fds"));
    }
    let (mut cbuf, space) = cmsg_buf(fds.len());
    unsafe {
        let mut iov = libc::iovec { iov_base: buf.as_ptr() as *mut _, iov_len: buf.len() };
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cbuf.as_mut_ptr() as *mut _;
        msg.msg_controllen = space as _;
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(std::mem::size_of_val(fds) as u32) as _;
        std::ptr::copy_nonoverlapping(fds.as_ptr(), libc::CMSG_DATA(c) as *mut RawFd, fds.len());
        loop {
            let n = libc::sendmsg(fd, &msg, 0);
            if n >= 0 {
                return Ok(n as usize);
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
    }
}

fn recvmsg_fds(fd: RawFd, buf: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> {
    let (mut cbuf, space) = cmsg_buf(MAX_FDS);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let flags = libc::MSG_CMSG_CLOEXEC;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let flags = 0;
    let mut fds = Vec::new();
    unsafe {
        let mut iov = libc::iovec { iov_base: buf.as_mut_ptr() as *mut _, iov_len: buf.len() };
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cbuf.as_mut_ptr() as *mut _;
        msg.msg_controllen = space as _;
        let n = loop {
            let n = libc::recvmsg(fd, &mut msg, flags);
            if n >= 0 {
                break n as usize;
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        };
        if msg.msg_controllen as usize > 0 {
            let mut c = libc::CMSG_FIRSTHDR(&msg);
            while !c.is_null() {
                if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                    let data = libc::CMSG_DATA(c) as *const RawFd;
                    let bytes = (*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                    for i in 0..bytes / size_of::<RawFd>() {
                        let raw = std::ptr::read_unaligned(data.add(i));
                        #[cfg(not(any(target_os = "linux", target_os = "android")))]
                        libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC);
                        fds.push(OwnedFd::from_raw_fd(raw));
                    }
                }
                c = libc::CMSG_NXTHDR(&msg, c);
            }
        }
        if msg.msg_flags & libc::MSG_CTRUNC != 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "file descriptors truncated"));
        }
        Ok((n, fds))
    }
}

/// uid of the process on the other end.
pub fn peer_uid(sock: &UnixStream) -> io::Result<u32> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    unsafe {
        let mut cred: libc::ucred = std::mem::zeroed();
        let mut len = size_of::<libc::ucred>() as libc::socklen_t;
        let rc = libc::getsockopt(
            sock.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        );
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(cred.uid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    unsafe {
        let (mut uid, mut gid) = (0, 0);
        if libc::getpeereid(sock.as_raw_fd(), &mut uid, &mut gid) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(uid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, Write};

    #[test]
    fn frames_and_fds() {
        let (a, b) = UnixStream::pair().unwrap();
        let mut f = tempfile();
        f.write_all(b"hello through a passed fd").unwrap();
        f.rewind().unwrap();
        let env = vec![(b"K".to_vec(), vec![0xff, 0x00])];
        send(&a, &Request::Session { env: env.clone(), tty: false }, &[f.as_raw_fd()]).unwrap();
        send(&a, &Request::Status, &[]).unwrap();
        let (req, fds): (Request, _) = recv(&b).unwrap().unwrap();
        match req {
            Request::Session { env: e, tty } => {
                assert_eq!(e, env);
                assert!(!tty);
            }
            r => panic!("{r:?}"),
        }
        assert_eq!(fds.len(), 1);
        let mut s = String::new();
        std::fs::File::from(fds.into_iter().next().unwrap()).read_to_string(&mut s).unwrap();
        assert_eq!(s, "hello through a passed fd");
        let (req, fds): (Request, _) = recv(&b).unwrap().unwrap();
        assert!(matches!(req, Request::Status) && fds.is_empty());
        drop(a);
        assert!(recv::<Request>(&b).unwrap().is_none());
        assert_eq!(peer_uid(&b).unwrap(), unsafe { libc::geteuid() });
    }

    fn tempfile() -> std::fs::File {
        let p = std::env::temp_dir().join(format!("gish-proto-{}", std::process::id()));
        let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&p).unwrap();
        std::fs::remove_file(&p).unwrap();
        f
    }
}
