//! Per-repository writer lock: a FIFO queue in the daemon, plus the same
//! flock file the old bin/sh used, so out-of-band tools that flock still
//! line up behind us (and an orphaned receive-pack keeps it across a
//! daemon crash).

use gish_core::paths;
use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Seek, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Holder {
    pub what: String,
    pub who: String,
    pub since: Instant,
}

#[derive(Default)]
struct Slot {
    holder: Option<Holder>,
    queue: VecDeque<u64>,
}

#[derive(Default)]
pub struct LockTable {
    slots: Mutex<HashMap<String, Slot>>,
    cv: Condvar,
    next: Mutex<u64>,
}

pub struct Guard<'a> {
    table: &'a LockTable,
    key: String,
    file: File,
}

impl Guard<'_> {
    /// The flock'd descriptor (inherited by receive-pack only).
    pub fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        // Explicit unlock: anything a hook left running in the background
        // may still hold a copy of this descriptor, and must not keep the
        // repository locked.
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
        let mut slots = self.table.slots.lock().unwrap();
        if let Some(s) = slots.get_mut(&self.key) {
            s.holder = None;
            if s.queue.is_empty() {
                slots.remove(&self.key);
            }
        }
        self.table.cv.notify_all();
    }
}

#[derive(Debug)]
pub enum LockError {
    Busy,
    Io(String),
}

pub fn lock_path(home: &Path, dir: &Path, real: &Path) -> PathBuf {
    home.join(dir).join(format!("{}.lock", paths::lock_stem(real)))
}

impl LockTable {
    /// Wait our turn (FIFO), then take the flock.  `notify` is called
    /// with progress lines meant for whoever is waiting.
    pub fn acquire(
        &self,
        real: &Path,
        lockfile: &Path,
        what: &str,
        who: &str,
        timeout: Option<Duration>,
        notify: &mut dyn FnMut(&str),
    ) -> Result<Guard<'_>, LockError> {
        let key = real.to_string_lossy().into_owned();
        let deadline = timeout.map(|t| Instant::now() + t);
        let ticket = {
            let mut n = self.next.lock().unwrap();
            *n += 1;
            *n
        };
        let mut slots = self.slots.lock().unwrap();
        slots.entry(key.clone()).or_default().queue.push_back(ticket);
        let mut told = false;
        loop {
            let s = slots.get_mut(&key).unwrap();
            if s.holder.is_none() && s.queue.front() == Some(&ticket) {
                s.queue.pop_front();
                s.holder = Some(Holder { what: what.into(), who: who.into(), since: Instant::now() });
                break;
            }
            if !told {
                told = true;
                let pos = s.queue.iter().position(|t| *t == ticket).unwrap_or(0) + 1;
                if let Some(h) = &s.holder {
                    notify(&format!(
                        "busy: {} by {} (running {})",
                        h.what,
                        h.who,
                        gish_core::time::age(h.since.elapsed().as_secs())
                    ));
                }
                notify(&format!(
                    "you are #{pos} in line; waiting{}",
                    timeout.map(|t| format!(" up to {}s", t.as_secs())).unwrap_or_default()
                ));
            }
            let wait = match deadline {
                Some(d) => match d.checked_duration_since(Instant::now()) {
                    Some(left) if !left.is_zero() => left,
                    _ => {
                        s.queue.retain(|t| *t != ticket);
                        self.cv.notify_all();
                        return Err(LockError::Busy);
                    }
                },
                None => Duration::from_secs(3600),
            };
            slots = self.cv.wait_timeout(slots, wait).unwrap().0;
        }
        drop(slots);

        // We hold the in-daemon slot; now the file (someone outside the
        // daemon -- or an orphan from before a restart -- may have it).
        let release = |table: &LockTable| {
            let mut slots = table.slots.lock().unwrap();
            if let Some(s) = slots.get_mut(&key) {
                s.holder = None;
                if s.queue.is_empty() {
                    slots.remove(&key);
                }
            }
            table.cv.notify_all();
        };
        let file = match open_lockfile(lockfile) {
            Ok(f) => f,
            Err(e) => {
                release(self);
                return Err(LockError::Io(format!("open {}: {e}", lockfile.display())));
            }
        };
        let mut said = false;
        loop {
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                break;
            }
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EWOULDBLOCK) && e.kind() != std::io::ErrorKind::Interrupted {
                release(self);
                return Err(LockError::Io(format!("flock {}: {e}", lockfile.display())));
            }
            if !said {
                said = true;
                notify("waiting for a lock held outside the daemon");
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                release(self);
                return Err(LockError::Busy);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut file = file;
        let _ = file.set_len(0);
        let _ = file.rewind();
        let _ = writeln!(file, "{} {what} ({who})", std::process::id());
        Ok(Guard { table: self, key, file })
    }

    /// (repository, holder, queue length) for status output.
    pub fn snapshot(&self) -> Vec<(String, Option<Holder>, usize)> {
        let slots = self.slots.lock().unwrap();
        let mut v: Vec<_> = slots.iter().map(|(k, s)| (k.clone(), s.holder.clone(), s.queue.len())).collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }
}

fn open_lockfile(p: &Path) -> std::io::Result<File> {
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // close-on-exec (std's default); receive-pack is handed it explicitly
    OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn fifo_and_timeout() {
        let dir = std::env::temp_dir().join(format!("gish-lock-{}", std::process::id()));
        let lf = dir.join("x.lock");
        let t = Arc::new(LockTable::default());
        let real = PathBuf::from("/repo/x.git");
        let g = t.acquire(&real, &lf, "receive-pack", "a", None, &mut |_| {}).unwrap();

        // a waiter with a short timeout gives up, and says why
        let mut msgs = vec![];
        let r =
            t.acquire(&real, &lf, "setacl", "b", Some(Duration::from_millis(100)), &mut |m| msgs.push(m.to_string()));
        assert!(matches!(r, Err(LockError::Busy)));
        assert!(msgs[0].contains("receive-pack by a"), "{msgs:?}");
        assert!(msgs[1].contains("#1 in line"), "{msgs:?}");

        // queued waiters get in, in order
        let order = Arc::new(Mutex::new(vec![]));
        let started = Arc::new(AtomicUsize::new(0));
        let mut hs = vec![];
        for i in 0..3 {
            let (t, real, lf, order, started) = (t.clone(), real.clone(), lf.clone(), order.clone(), started.clone());
            hs.push(std::thread::spawn(move || {
                let g = t.acquire(&real, &lf, "w", &i.to_string(), None, &mut |_| {}).unwrap();
                order.lock().unwrap().push(i);
                drop(g);
                started.fetch_add(1, Ordering::SeqCst);
            }));
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(t.snapshot()[0].2, 3);
        drop(g);
        for h in hs {
            h.join().unwrap();
        }
        assert_eq!(*order.lock().unwrap(), vec![0, 1, 2]);
        assert!(t.snapshot().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
