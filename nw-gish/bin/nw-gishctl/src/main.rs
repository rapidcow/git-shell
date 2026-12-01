//! nw-gishctl: talk to nw-gishd from a shell running as git.

use gish_core::config::Config;
use gish_core::ident::{Person, local_committer};
use gish_proto::{Reply, Request};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, exit};

const USAGE: &str = "\
usage: nw-gishctl [--config PATH] COMMAND

  status                     sessions, locks, journal, DNS cache
  resolve ADDR               reverse-resolve ADDR through the daemon's cache
  dns flush                  empty the DNS cache
  lock REPO -- CMD [ARG...]  run CMD holding REPO's lock; changes are audited
  sync [REPO | --all]        reconcile info.git with in-repository meta refs
";

fn usage() -> ! {
    eprint!("{USAGE}");
    exit(64);
}

fn connect(cfg: &Config) -> UnixStream {
    UnixStream::connect(&cfg.daemon.socket).unwrap_or_else(|e| {
        eprintln!("nw-gishctl: {}: {e}", cfg.daemon.socket.display());
        exit(69);
    })
}

/// Print Text replies until Done; return its status.
fn drain(sock: &UnixStream) -> bool {
    loop {
        match gish_proto::recv::<Reply>(sock) {
            Ok(Some((Reply::Text { text }, _))) => print!("{text}"),
            Ok(Some((Reply::Done { ok }, _))) => return ok,
            Ok(Some((Reply::Error { message }, _))) => {
                eprintln!("nw-gishctl: {message}");
                return false;
            }
            Ok(Some((r, _))) => {
                eprintln!("nw-gishctl: unexpected {r:?}");
                return false;
            }
            Ok(None) => {
                eprintln!("nw-gishctl: daemon hung up");
                return false;
            }
            Err(e) => {
                eprintln!("nw-gishctl: {e}");
                return false;
            }
        }
    }
}

fn simple(cfg: &Config, req: Request) -> ! {
    let s = connect(cfg);
    if let Err(e) = gish_proto::send(&s, &req, &[]) {
        eprintln!("nw-gishctl: {e}");
        exit(69);
    }
    exit(if drain(&s) { 0 } else { 1 })
}

/// Who is doing this: gish exports the caller's GECOS name.
fn author() -> Person {
    let base = local_committer();
    Person {
        name: std::env::var("GIT_AUTHOR_NAME").ok().filter(|s| !s.is_empty()).unwrap_or(base.name),
        email: std::env::var("GIT_AUTHOR_EMAIL").ok().filter(|s| !s.is_empty()).unwrap_or(base.email),
    }
}

fn lock(cfg: &Config, repo: String, cmd: Vec<String>) -> ! {
    if cmd.is_empty() {
        usage();
    }
    let s = connect(cfg);
    let what = cmd.join(" ");
    if let Err(e) = gish_proto::send(&s, &Request::Lock { repo, what, author: author() }, &[]) {
        eprintln!("nw-gishctl: {e}");
        exit(69);
    }
    loop {
        match gish_proto::recv::<Reply>(&s) {
            Ok(Some((Reply::Locked, _))) => break,
            Ok(Some((Reply::Text { text }, _))) => eprint!("nw-gishctl: {text}"),
            Ok(Some((Reply::Done { .. }, _))) => exit(75),
            other => {
                eprintln!("nw-gishctl: unexpected {other:?}");
                exit(70);
            }
        }
    }
    let code = match Command::new(&cmd[0]).args(&cmd[1..]).status() {
        Ok(st) => st.code().unwrap_or(128),
        Err(e) => {
            eprintln!("nw-gishctl: {}: {e}", cmd[0]);
            127
        }
    };
    let _ = s.shutdown(Shutdown::Write);
    // the audit result
    while let Ok(Some((Reply::Text { text }, _))) = gish_proto::recv::<Reply>(&s) {
        eprint!("nw-gishctl: {text}");
    }
    exit(code)
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut config = None;
    if args.first().map(String::as_str) == Some("--config") {
        if args.len() < 2 {
            usage();
        }
        config = Some(PathBuf::from(args.remove(1)));
        args.remove(0);
    }
    let cfg = Config::load(config.as_deref()).unwrap_or_else(|e| {
        eprintln!("nw-gishctl: {e}");
        exit(78);
    });
    let mut it = args.into_iter();
    match it.next().as_deref() {
        Some("status") => simple(&cfg, Request::Status),
        Some("resolve") => simple(&cfg, Request::Resolve { addr: it.next().unwrap_or_else(|| usage()) }),
        Some("dns") if it.next().as_deref() == Some("flush") => simple(&cfg, Request::FlushDns),
        Some("lock") => {
            let repo = it.next().unwrap_or_else(|| usage());
            let rest: Vec<String> = it.collect();
            let cmd = match rest.first().map(String::as_str) {
                Some("--") => rest[1..].to_vec(),
                _ => rest,
            };
            lock(&cfg, repo, cmd)
        }
        Some("sync") => {
            let repo = match it.next().as_deref() {
                None | Some("--all") => None,
                Some(r) => Some(r.to_string()),
            };
            simple(&cfg, Request::Sync { repo })
        }
        _ => usage(),
    }
}
