//! Append-only log, one line per event, in the old shell.log style:
//! `[Sun Nov 30 22:14:00 2026 pid=123 s=1a2b3c4d] message`.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

struct Logger {
    path: Option<PathBuf>,
    stderr: bool,
    lock: Mutex<()>,
}

static LOGGER: OnceLock<Logger> = OnceLock::new();

/// `path = None` logs to stderr only.  Call once, early.
pub fn init(path: Option<PathBuf>, also_stderr: bool) {
    let stderr = also_stderr || path.is_none();
    let _ = LOGGER.set(Logger { path, stderr, lock: Mutex::new(()) });
}

pub fn write(tag: &str, msg: &str) {
    let line = format!(
        "[{} pid={}{}{}] {}\n",
        crate::time::ctime_utc(crate::time::now()),
        std::process::id(),
        if tag.is_empty() { "" } else { " s=" },
        tag,
        msg.trim_end_matches('\n'),
    );
    let Some(l) = LOGGER.get() else {
        eprint!("{line}");
        return;
    };
    let _g = l.lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = &l.path {
        // Reopened per line, so logrotate needs no signal.
        let r = OpenOptions::new().create(true).append(true).mode(0o640).open(p);
        match r {
            Ok(mut f) => {
                let _ = f.write_all(line.as_bytes());
            }
            Err(e) => eprint!("log {}: {e}: {line}", p.display()),
        }
    }
    if l.stderr {
        eprint!("{line}");
    }
}

/// `log!(session_tag, "fmt", args...)`
#[macro_export]
macro_rules! log {
    ($tag:expr, $($t:tt)*) => { $crate::log::write($tag, &format!($($t)*)) };
}
