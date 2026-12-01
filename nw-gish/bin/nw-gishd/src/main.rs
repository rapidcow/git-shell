//! nw-gishd: the supervisor behind nw-gish.

mod ctl;
mod daemon;
mod journal;
mod lock;
mod session;

use daemon::Daemon;
use gish_core::config::Config;
use gish_core::log;
use gish_proto::{Reply, Request};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn usage() -> ! {
    eprintln!("usage: nw-gishd [--config PATH] [-v]");
    std::process::exit(64);
}

fn main() {
    let mut config = None;
    let mut verbose = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--config" | "-c" => config = Some(PathBuf::from(args.next().unwrap_or_else(|| usage()))),
            "-v" | "--verbose" => verbose = true,
            "-h" | "--help" => usage(),
            _ => usage(),
        }
    }
    let cfg = match Config::load(config.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("nw-gishd: {e}");
            std::process::exit(78); // EX_CONFIG
        }
    };
    gish_core::log::init(Some(cfg.log.path.clone()), verbose);
    if let Err(e) = std::env::set_current_dir(&cfg.server.home) {
        log!("", "E: chdir {}: {e}", cfg.server.home.display());
        std::process::exit(1);
    }

    // Signals are taken synchronously by one thread; block them everywhere
    // else first (children get a clean mask from std's spawn).
    let sigset = block_signals();

    let d = Arc::new(Daemon::new(cfg));
    if let Err(e) = gish_meta::Store::new(&d.cfg).ensure() {
        log!("", "E: meta store: {e}");
        std::process::exit(1);
    }
    d.recover();

    let sock = d.cfg.daemon.socket.clone();
    let listener = match bind(&sock) {
        Ok(l) => l,
        Err(e) => {
            log!("", "E: bind {}: {e}", sock.display());
            std::process::exit(1);
        }
    };
    log!("", "nw-gishd {} listening on {} as uid {}", env!("CARGO_PKG_VERSION"), sock.display(), d.uid);

    {
        let d = d.clone();
        std::thread::spawn(move || signals(d, sigset));
    }

    for conn in listener.incoming() {
        match conn {
            Ok(s) => {
                let d = d.clone();
                std::thread::spawn(move || handle(&d, s));
            }
            Err(e) => {
                log!("", "W: accept: {e}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

fn bind(path: &std::path::Path) -> std::io::Result<UnixListener> {
    if UnixStream::connect(path).is_ok() {
        return Err(std::io::Error::new(std::io::ErrorKind::AddrInUse, "another nw-gishd is running"));
    }
    let _ = std::fs::remove_file(path);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // umask only around bind: git children must keep the usual one
    let old = unsafe { libc::umask(0o077) };
    let l = UnixListener::bind(path);
    unsafe { libc::umask(old) };
    let l = l?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(l)
}

fn block_signals() -> libc::sigset_t {
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for s in [libc::SIGHUP, libc::SIGTERM, libc::SIGINT] {
            libc::sigaddset(&mut set, s);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    }
}

fn signals(d: Arc<Daemon>, set: libc::sigset_t) {
    loop {
        let mut sig = 0;
        if unsafe { libc::sigwait(&set, &mut sig) } != 0 {
            continue;
        }
        match sig {
            libc::SIGHUP => {
                d.dns.flush();
                log!("", "SIGHUP: DNS cache flushed");
            }
            _ => {
                d.stopping.store(true, Ordering::SeqCst);
                let _ = std::fs::remove_file(&d.cfg.daemon.socket);
                let n = d.sessions.lock().unwrap().len();
                log!("", "stopping (signal {sig}); draining {n} session(s)");
                let deadline = Instant::now() + Duration::from_secs(d.cfg.daemon.drain);
                while !d.sessions.lock().unwrap().is_empty() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(200));
                }
                let left = d.sessions.lock().unwrap().len();
                if left > 0 {
                    log!("", "W: exiting with {left} session(s) running; the journal will recover them");
                }
                log!("", "stopped");
                std::process::exit(0);
            }
        }
    }
}

fn handle(d: &Arc<Daemon>, s: UnixStream) {
    match gish_proto::peer_uid(&s) {
        Ok(uid) if uid == d.uid || uid == 0 => {}
        Ok(uid) => {
            log!("", "W: refused connection from uid {uid}");
            return;
        }
        Err(e) => {
            log!("", "W: peer credentials: {e}");
            return;
        }
    }
    let (req, fds) = match gish_proto::recv::<Request>(&s) {
        Ok(Some(x)) => x,
        Ok(None) => return,
        Err(e) => {
            log!("", "W: bad request: {e}");
            return;
        }
    };
    if d.stopping.load(Ordering::SeqCst) {
        let _ = gish_proto::send(&s, &Reply::Error { message: "server restarting, try again".into() }, &[]);
        return;
    }
    match req {
        Request::Session { env, tty: _ } => session::serve(d, &s, env, fds),
        Request::Status => ctl::status(d, &s),
        Request::Resolve { addr } => ctl::resolve(d, &s, &addr),
        Request::FlushDns => {
            d.dns.flush();
            let _ = gish_proto::send(&s, &Reply::Done { ok: true }, &[]);
        }
        Request::Lock { repo, what, author } => ctl::lock(d, &s, &repo, &what, author),
        Request::Sync { repo } => ctl::sync(d, &s, repo.as_deref()),
    }
}
