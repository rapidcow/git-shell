//! Who commits.  The daemon's own committer identity follows
//! post-receive's `user()`: name from `git config --global user.name`, else
//! the GECOS full name, else the login; email `login@hostname`.

use serde::{Deserialize, Serialize};
use std::ffi::CStr;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub name: String,
    pub email: String,
}

impl Person {
    pub fn ident(&self) -> String {
        format!("{} <{}>", self.name, self.email)
    }
}

pub struct Passwd {
    pub name: String,
    pub gecos: String,
    pub dir: String,
}

pub fn getpw(uid: u32) -> Option<Passwd> {
    let mut buf = vec![0 as libc::c_char; 16384];
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut res: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut res) };
    if rc != 0 || res.is_null() {
        return None;
    }
    let s = |p: *const libc::c_char| {
        if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() }
    };
    Some(Passwd { name: s(pw.pw_name), gecos: s(pw.pw_gecos), dir: s(pw.pw_dir) })
}

pub fn hostname() -> String {
    if let Ok(h) = std::env::var("HOSTNAME")
        && !h.is_empty()
    {
        return h;
    }
    let mut buf = [0 as libc::c_char; 256];
    if unsafe { libc::gethostname(buf.as_mut_ptr(), buf.len()) } != 0 {
        return "localhost".into();
    }
    buf[255] = 0;
    unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned()
}

pub fn local_committer() -> Person {
    let pw = getpw(unsafe { libc::getuid() });
    let login = std::env::var("USER")
        .ok()
        .filter(|u| !u.is_empty())
        .or_else(|| pw.as_ref().map(|p| p.name.clone()))
        .unwrap_or_else(|| "git".into());
    let configured = std::process::Command::new("git")
        .args(["config", "--global", "user.name"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let gecos = pw.map(|p| p.gecos.split(',').next().unwrap_or("").trim().to_string()).filter(|s| !s.is_empty());
    let name = configured.or(gecos).unwrap_or_else(|| login.clone());
    Person { name, email: format!("{login}@{}", hostname()) }
}
