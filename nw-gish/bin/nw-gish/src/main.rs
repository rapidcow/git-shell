//! nw-gish: the git user's shell (sshd `command=` / ForceCommand).
//!
//! Deliberately thin: it hands the session -- environment and the
//! stdin/stdout/stderr descriptors -- to nw-gishd, then waits for the
//! exit status.  Everything else happens in the daemon, where an ssh
//! disconnect can't interrupt it.

use gish_core::config::Config;
use gish_proto::{Reply, Request};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::process::exit;

const EX_TEMPFAIL: i32 = 75;

fn main() {
    // `--fp SHA256:...` (from nw-gish-keys, phase 2) is accepted and, for
    // now, unused: identity still comes from authorized_keys comments.
    let args: Vec<String> = std::env::args().skip(1).collect();
    // As the git user's *login shell* without ForceCommand, sshd runs us as
    // `nw-gish -c CMD`.  With ForceCommand it runs `nw-gish -c FORCECOMMAND`
    // and the client's command is in SSH_ORIGINAL_COMMAND -- which then
    // must win, or we'd "run" our own path.
    if args.first().map(String::as_str) == Some("-c")
        && std::env::var_os("SSH_ORIGINAL_COMMAND").is_none()
        && let Some(c) = args.get(1)
    {
        // SAFETY: single-threaded at this point
        unsafe { std::env::set_var("SSH_ORIGINAL_COMMAND", c) };
    }

    let cfg = match Config::load(None) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("nw-gish: {e}");
            exit(EX_TEMPFAIL);
        }
    };

    let mut env: Vec<(Vec<u8>, Vec<u8>)> =
        std::env::vars_os().map(|(k, v)| (k.as_bytes().to_vec(), v.as_bytes().to_vec())).collect();
    // sshd removes this file when the session ends; read it while we can.
    if let Some(p) = std::env::var_os("SSH_USER_AUTH")
        && let Ok(text) = std::fs::read(&p)
    {
        env.push((b"NW_GISH_USER_AUTH".to_vec(), text));
    }

    let sock = match UnixStream::connect(&cfg.daemon.socket) {
        Ok(s) => s,
        Err(_) => {
            eprintln!("nw-gish: server restarting, try again in a moment");
            exit(EX_TEMPFAIL);
        }
    };
    let tty = unsafe { libc::isatty(0) } == 1;
    if let Err(e) = gish_proto::send(&sock, &Request::Session { env, tty }, &[0, 1, 2]) {
        eprintln!("nw-gish: {e}");
        exit(EX_TEMPFAIL);
    }
    // Not ours to use any more: the git child has them.  Keep them open
    // (sshd decides when the channel ends) but out of our way.
    match gish_proto::recv::<Reply>(&sock) {
        Ok(Some((Reply::Exit { code, signal }, _))) => {
            if let Some(sig) = signal {
                unsafe {
                    libc::signal(sig, libc::SIG_DFL);
                    libc::raise(sig);
                }
            }
            exit(code);
        }
        Ok(Some((Reply::Error { message }, _))) => {
            eprintln!("nw-gish: {message}");
            exit(EX_TEMPFAIL);
        }
        Ok(Some((other, _))) => {
            eprintln!("nw-gish: unexpected reply {other:?}");
            exit(255);
        }
        Ok(None) | Err(_) => {
            eprintln!("nw-gish: lost the server; your operation may still complete");
            exit(255);
        }
    }
}
