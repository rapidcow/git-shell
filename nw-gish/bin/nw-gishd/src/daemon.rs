//! Shared daemon state and the audit itself.

use crate::journal::{self, Entry};
use crate::lock::{self, Guard, LockError, LockTable};
use gish_core::config::Config;
use gish_core::git::Git;
use gish_core::ident::Person;
use gish_core::refs;
use gish_core::{Result, log, time};
use gish_dns::Dns;
use gish_meta::{Store, delta};
use std::collections::BTreeMap;
use std::hash::{BuildHasher, Hasher};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

pub struct SessionInfo {
    pub peer: String,
    pub command: String,
    pub since: Instant,
}

pub struct Daemon {
    pub cfg: Config,
    pub dns: Dns,
    pub locks: LockTable,
    pub sessions: Mutex<BTreeMap<String, SessionInfo>>,
    pub committer: Person,
    pub uid: u32,
    pub started: Instant,
    pub stopping: AtomicBool,
}

impl Daemon {
    pub fn new(cfg: Config) -> Daemon {
        let d = &cfg.dns;
        let (dns, bad) = Dns::new(gish_dns::Options {
            nameservers: d.nameservers.clone(),
            timeout: Duration::from_millis(d.timeout_ms),
            attempts: d.attempts,
            recurse: d.recurse,
            system_fallback: d.system_fallback,
            min_ttl: d.min_ttl,
            max_ttl: d.max_ttl,
            neg_min_ttl: d.neg_min_ttl,
            neg_max_ttl: d.neg_max_ttl,
            canon: gish_dns::canon_table(&d.canon_case, &d.canon_zones),
        });
        for b in bad {
            log!("", "W: ignoring unparseable nameserver {b:?}");
        }
        Daemon {
            dns,
            locks: LockTable::default(),
            sessions: Mutex::new(BTreeMap::new()),
            committer: gish_core::ident::local_committer(),
            uid: unsafe { libc::geteuid() },
            started: Instant::now(),
            stopping: AtomicBool::new(false),
            cfg,
        }
    }

    pub fn new_sid() -> String {
        let r = std::collections::hash_map::RandomState::new().build_hasher().finish();
        format!("{:08x}", r as u32)
    }

    pub fn journal_dir(&self) -> PathBuf {
        self.cfg.at_home(&self.cfg.daemon.journal)
    }

    /// Display name for an address (confirmed or not).
    pub fn rdns(&self, addr: &str) -> Option<String> {
        let ip: IpAddr = addr.parse().ok()?;
        self.dns.lookup(ip).map(|h| h.name)
    }

    pub fn lock<'a>(
        &'a self,
        real: &Path,
        what: &str,
        who: &str,
        timeout: Option<Duration>,
        notify: &mut dyn FnMut(&str),
    ) -> std::result::Result<Guard<'a>, LockError> {
        let file = lock::lock_path(&self.cfg.server.home, &self.cfg.lock.dir, real);
        self.locks.acquire(real, &file, what, who, timeout, notify)
    }

    pub fn lock_timeout(&self) -> Duration {
        Duration::from_secs(self.cfg.lock.timeout)
    }

    /// Record whatever changed since `e.before` as one meta commit.
    /// Caller holds the repository lock.  `Ok(None)`: nothing changed.
    pub fn audit(&self, e: &Entry, extra_trailers: &[String]) -> Result<Option<String>> {
        let git = Git::new(&e.real);
        let after = refs::snapshot(&git)?;
        let changes: Vec<_> = refs::diff(&e.before, &after).into_iter().filter(|c| delta::reported(&c.name)).collect();
        if changes.is_empty() {
            return Ok(None);
        }
        let store = Store::new(&self.cfg);
        match store.sync(&e.real, &e.key) {
            Ok(s) if s != gish_meta::Sync::Same => log!(&e.session, "meta {}: {s:?}", e.key),
            Ok(_) => {}
            Err(err) => log!(&e.session, "W: {err}"),
        }
        let tips: Vec<String> = changes.iter().filter_map(|c| c.new.clone()).collect();
        if let Err(err) = gish_meta::anchor(&git, &tips, &self.committer) {
            log!(&e.session, "W: anchor {}: {err}", e.key);
        }
        let mut paragraphs = vec![e.status.clone()];
        paragraphs.extend(delta::render(&git, &changes));
        let trailers: Vec<&String> = e.trailers.iter().chain(extra_trailers).collect();
        if !trailers.is_empty() {
            paragraphs.push(trailers.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n"));
        }
        let commit =
            store.write(&e.real, &e.key, &paragraphs, &e.author, &time::git_date(time::now()), &self.committer)?;
        Ok(Some(commit))
    }

    /// Finish one journal entry: audit, then forget it.
    pub fn settle(&self, path: &Path, e: &Entry, extra: &[String]) {
        match self.audit(e, extra) {
            Ok(Some(c)) => log!(&e.session, "meta {} {c}", e.key),
            Ok(None) => log!(&e.session, "meta {}: no ref changes", e.key),
            Err(err) => {
                // Left in the journal: retried at the next start.
                log!(&e.session, "E: audit {} failed (kept {}): {err}", e.key, path.display());
                return;
            }
        }
        if let Err(err) = journal::remove(path) {
            log!(&e.session, "E: remove {}: {err}", path.display());
        }
    }

    /// `git gc --auto`, off the lock, in the background.
    pub fn gc_auto(&self, real: &Path) {
        let git = Git::new(real);
        std::thread::spawn(move || {
            let _ = git
                .cmd(["gc", "--auto", "--quiet"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        });
    }

    /// Audit whatever the journal says was in flight when we last died.
    /// Runs before the socket is bound, so nothing else can get in first;
    /// an orphaned receive-pack still holding the flock delays startup
    /// until it is done.
    pub fn recover(&self) {
        for (path, r) in journal::list(&self.journal_dir()) {
            let e = match r {
                Ok(e) => e,
                Err(err) => {
                    log!("", "E: unreadable journal entry {}: {err}", path.display());
                    continue;
                }
            };
            log!(&e.session, "recovering {} (started {})", e.key, time::iso_utc(e.started));
            let g = self.lock(&e.real, "recovery", "nw-gishd", None, &mut |m| {
                log!(&e.session, "recovery: {m}");
            });
            match g {
                Ok(_g) => self.settle(&path, &e, &["Recovered-by: nw-gishd after restart".into()]),
                Err(err) => log!(&e.session, "E: recovery lock {}: {err:?}", e.key),
            }
        }
    }
}
