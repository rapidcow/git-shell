//! Requests from nw-gishctl (local, uid git).

use crate::daemon::Daemon;
use crate::journal::{self, Entry};
use crate::lock::LockError;
use gish_core::git::Git;
use gish_core::ident::Person;
use gish_core::{log, paths, refs, time};
use gish_meta::Store;
use gish_proto::Reply;
use std::fmt::Write as _;
use std::net::IpAddr;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

fn text(sock: &UnixStream, s: impl Into<String>) {
    let _ = gish_proto::send(sock, &Reply::Text { text: s.into() }, &[]);
}

fn done(sock: &UnixStream, ok: bool) {
    let _ = gish_proto::send(sock, &Reply::Done { ok }, &[]);
}

pub fn status(d: &Daemon, sock: &UnixStream) {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "nw-gishd {} on {}, pid {}, up {}",
        env!("CARGO_PKG_VERSION"),
        d.cfg.server.hostname,
        std::process::id(),
        time::age(d.started.elapsed().as_secs())
    );
    let sessions = d.sessions.lock().unwrap();
    let _ = writeln!(s, "\nsessions: {}", sessions.len());
    for (sid, i) in sessions.iter() {
        let _ = writeln!(s, "  {sid} {:>4}  {}  {:?}", time::age(i.since.elapsed().as_secs()), i.peer, i.command);
    }
    drop(sessions);
    let locks = d.locks.snapshot();
    let _ = writeln!(s, "\nlocks: {}", locks.len());
    for (repo, h, q) in locks {
        match h {
            Some(h) => {
                let _ = writeln!(
                    s,
                    "  {repo}: {} by {} ({}), {q} waiting",
                    h.what,
                    h.who,
                    time::age(h.since.elapsed().as_secs())
                );
            }
            None => {
                let _ = writeln!(s, "  {repo}: free, {q} waiting");
            }
        }
    }
    let pending = journal::list(&d.journal_dir()).len();
    let _ = writeln!(s, "\njournal: {pending} pending");
    let rows = d.dns.entries();
    let _ = writeln!(s, "\ndns cache: {}", rows.len());
    for r in rows {
        let name = match &r.name {
            Some(n) if n.confirmed => n.name.clone(),
            Some(n) => format!("{} (unconfirmed)", n.name),
            None => "-".into(),
        };
        let _ = writeln!(s, "  {:<40} {:<45} ttl {}s", r.addr, name, r.remaining.as_secs());
    }
    text(sock, s);
    done(sock, true);
}

pub fn resolve(d: &Daemon, sock: &UnixStream, addr: &str) {
    match addr.parse::<IpAddr>() {
        Ok(ip) => {
            let out = match d.dns.lookup(ip) {
                Some(h) if h.confirmed => format!("{ip} {}\n", h.name),
                Some(h) => format!("{ip} {} (unconfirmed)\n", h.name),
                None => format!("{ip} -\n"),
            };
            text(sock, out);
            done(sock, true);
        }
        Err(e) => {
            text(sock, format!("{addr}: {e}\n"));
            done(sock, false);
        }
    }
}

/// A local path: absolute stays absolute, anything else is checked
/// like a client path.
fn local_repo(d: &Daemon, repo: &str) -> Result<(PathBuf, PathBuf, String), String> {
    let dir = if Path::new(repo).is_absolute() {
        PathBuf::from(repo)
    } else {
        PathBuf::from(paths::check_directory(repo, false).map_err(|e| format!("error: {e}"))?)
    };
    let abs = d.cfg.at_home(&dir);
    if !paths::is_git_repo(&abs) {
        return Err(format!("error: not a git repository: {repo:?}"));
    }
    let (real, key) = paths::repo_key(&d.cfg.server.home, &dir).map_err(|e| format!("error: {repo}: {e}"))?;
    Ok((dir, real, key))
}

pub fn lock(d: &Daemon, sock: &UnixStream, repo: &str, what: &str, author: Person) {
    let sid = Daemon::new_sid();
    let (dir, real, key) = match local_repo(d, repo) {
        Ok(x) => x,
        Err(e) => {
            text(sock, format!("{e}\n"));
            done(sock, false);
            return;
        }
    };
    let who = format!("{} (nw-gishctl)", author.ident());
    let g = d.lock(&real, "nw-gishctl lock", &who, Some(d.lock_timeout()), &mut |m| text(sock, format!("{m}\n")));
    let _g = match g {
        Ok(g) => g,
        Err(LockError::Busy) => {
            text(sock, "error: repository is busy; try again later\n");
            done(sock, false);
            return;
        }
        Err(LockError::Io(e)) => {
            text(sock, format!("error: {e}\n"));
            done(sock, false);
            return;
        }
    };
    let before = match refs::snapshot(&Git::new(&real)) {
        Ok(b) => b,
        Err(e) => {
            text(sock, format!("error: {e}\n"));
            done(sock, false);
            return;
        }
    };
    log!(&sid, "local lock {key} for {what:?} by {}", author.ident());
    let entry = Entry {
        session: sid.clone(),
        repo: dir,
        real,
        key: key.clone(),
        started: time::now(),
        before,
        author: author.clone(),
        status: "Local change via nw-gishctl lock".into(),
        trailers: vec![
            format!("Command: {what}"),
            format!("Submitted-by: {}", author.ident()),
            format!("Session: {sid}"),
        ],
    };
    let jpath = match journal::write(&d.journal_dir(), &entry) {
        Ok(p) => p,
        Err(e) => {
            text(sock, format!("error: journal: {e}\n"));
            done(sock, false);
            return;
        }
    };
    let _ = gish_proto::send(sock, &Reply::Locked, &[]);
    // Held until nw-gishctl shuts its side down (or dies).
    while let Ok(Some(_)) = gish_proto::recv::<gish_proto::Request>(sock) {}
    d.settle(&jpath, &entry, &[]);
    match Store::new(&d.cfg).tip(&key) {
        Some(t) => text(sock, format!("meta {key} {t}\n")),
        None => text(sock, format!("meta {key}: none\n")),
    }
    done(sock, true);
}

pub fn sync(d: &Daemon, sock: &UnixStream, repo: Option<&str>) {
    let store = Store::new(&d.cfg);
    let targets: Vec<String> = match repo {
        Some(r) => vec![r.to_string()],
        None => paths::find_repos(&d.cfg.server.home, &[store.dir(), d.cfg.at_home(&d.cfg.admin.repo)]),
    };
    let mut ok = true;
    for r in targets {
        let (_, real, key) = match local_repo(d, &r) {
            Ok(x) => x,
            Err(e) => {
                text(sock, format!("{e}\n"));
                ok = false;
                continue;
            }
        };
        let g = d.lock(&real, "sync", "nw-gishctl", Some(d.lock_timeout()), &mut |_| {});
        let line = match g {
            Ok(_g) => match store.sync(&real, &key) {
                Ok(s) => format!("{key}: {s:?}\n"),
                Err(e) => {
                    ok = false;
                    format!("{key}: error: {e}\n")
                }
            },
            Err(e) => {
                ok = false;
                format!("{key}: lock: {e:?}\n")
            }
        };
        text(sock, line);
    }
    done(sock, ok);
}
