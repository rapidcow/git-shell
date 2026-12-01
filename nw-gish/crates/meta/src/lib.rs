//! The meta store.
//!
//! * `info.git` (`[meta] store`) holds every repository's meta history at
//!   `refs/meta/<repo path>`.
//! * If mirroring is on, the repository's own `[meta] ref` holds the very
//!   same commits.  Both directions move by `git fetch` *without* `+`, so
//!   git itself refuses anything but a fast-forward: monotonic by
//!   construction.
//! * `refs/info/anchor` (an octopus chain) and `refs/info/keep/<oid>`
//!   keep every audited tip reachable, so gc never eats a rollback target.

pub mod delta;

use gish_core::config::Config;
use gish_core::git::Git;
use gish_core::ident::Person;
use gish_core::paths;
use gish_core::{Result, bail, err};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const ANCHOR_REF: &str = "refs/info/anchor";
pub const KEEP_PREFIX: &str = "refs/info/keep/";
const ANCHOR_CHUNK: usize = 50;

/// `upload-pack` that shows `refs/info` even where it is hidden.
const UNHIDE: &str = "git -c uploadpack.hideRefs=!refs/info upload-pack";

pub struct Store<'a> {
    cfg: &'a Config,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Sync {
    /// Both sides agree (or neither exists).
    Same,
    /// The repository's ref was ahead; info.git caught up.
    Imported,
    /// info.git was ahead; the mirror caught up.
    Mirrored,
}

impl<'a> Store<'a> {
    pub fn new(cfg: &'a Config) -> Self {
        Store { cfg }
    }

    pub fn dir(&self) -> PathBuf {
        self.cfg.at_home(&self.cfg.meta.store)
    }

    fn info(&self) -> Git {
        Git::new(self.dir())
    }

    /// Create `info.git` (and make the top of its path, `my/`, 0700).
    pub fn ensure(&self) -> Result<()> {
        let dir = self.dir();
        let rel = &self.cfg.meta.store;
        if rel.is_relative() {
            let top = rel.components().find(|c| matches!(c, std::path::Component::Normal(_)));
            if let Some(top) = top {
                let top = self.cfg.server.home.join(top);
                std::fs::create_dir_all(&top)?;
                std::fs::set_permissions(&top, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        if !paths::is_git_repo(&dir) {
            std::fs::create_dir_all(&dir)?;
            let st = Command::new("git")
                .args(["init", "-q", "--bare"])
                .arg(&dir)
                .env_remove("GIT_DIR")
                .stdin(Stdio::null())
                .status()?;
            if !st.success() {
                bail!("git init {}: {st}", dir.display());
            }
        }
        Ok(())
    }

    pub fn mirror_enabled(&self, repo: &Git) -> bool {
        repo.line(["config", "--bool", "nwgish.mirror"]).map(|v| v == "true").unwrap_or(self.cfg.meta.mirror)
    }

    /// fetch `src:src_ref` into `dst:dst_ref`, fast-forward only.
    fn ff(&self, src: &Path, src_ref: &str, dst: &Git, dst_ref: &str) -> Result<()> {
        dst.run([
            "fetch".as_ref(),
            "-q".as_ref(),
            "--no-tags".as_ref(),
            "--no-write-fetch-head".as_ref(),
            "--upload-pack".as_ref(),
            UNHIDE.as_ref(),
            src.as_os_str(),
            format!("{src_ref}:{dst_ref}").as_ref() as &std::ffi::OsStr,
        ])
        .map(|_| ())
    }

    /// Bring info.git and the in-repo ref into agreement.  Never rewinds
    /// either side; a real divergence is an error to look at by hand.
    pub fn sync(&self, repo_dir: &Path, key: &str) -> Result<Sync> {
        let info = self.info();
        let repo = Git::new(repo_dir);
        let mref = paths::meta_ref(key);
        let rref = &self.cfg.meta.ref_name;
        let a = info.resolve(&mref);
        let b = repo.resolve(rref);
        if a == b {
            return Ok(Sync::Same);
        }
        if b.is_some() && self.ff(repo_dir, rref, &info, &mref).is_ok() && info.resolve(&mref) == b {
            return Ok(Sync::Imported);
        }
        if a.is_some() && (b.is_some() || self.mirror_enabled(&repo)) {
            let abs = std::fs::canonicalize(self.dir())?;
            return match self.ff(&abs, &mref, &repo, rref) {
                Ok(()) => Ok(Sync::Mirrored),
                Err(e) => Err(err!("{key}: {mref} in info.git and {rref} have diverged: {e}")),
            };
        }
        Ok(Sync::Same)
    }

    /// Write one meta commit for `repo_dir` (caller holds its lock and
    /// has synced).  `paragraphs` become store-meta `-m` arguments.
    pub fn write(
        &self,
        repo_dir: &Path,
        key: &str,
        paragraphs: &[String],
        author: &Person,
        author_date: &str,
        committer: &Person,
    ) -> Result<String> {
        run_pre_update(repo_dir)?;
        let mref = paths::meta_ref(key);
        let store = std::fs::canonicalize(self.dir())?;
        let mut c = Command::new(&self.cfg.meta.store_meta);
        c.args(["-q", "-s"]);
        for p in paragraphs {
            c.arg("-m").arg(p);
        }
        c.arg("--").arg(repo_dir).arg(&store).arg(&mref);
        c.env_remove("GIT_DIR")
            .env("GIT_AUTHOR_NAME", &author.name)
            .env("GIT_AUTHOR_EMAIL", &author.email)
            .env("GIT_AUTHOR_DATE", author_date)
            .env("GIT_COMMITTER_NAME", &committer.name)
            .env("GIT_COMMITTER_EMAIL", &committer.email)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let out = c.output().map_err(|e| err!("{}: {e}", self.cfg.meta.store_meta.display()))?;
        if !out.status.success() {
            bail!("store-meta {key}: {}: {}", out.status, String::from_utf8_lossy(&out.stderr).trim());
        }
        let commit = self.info().resolve(&mref).ok_or_else(|| err!("store-meta left no {mref}"))?;
        let repo = Git::new(repo_dir);
        if self.mirror_enabled(&repo) {
            self.ff(&store, &mref, &repo, &self.cfg.meta.ref_name)?;
        }
        Ok(commit)
    }

    /// The meta history's tip for a repository, if any.
    pub fn tip(&self, key: &str) -> Option<String> {
        self.info().resolve(&paths::meta_ref(key))
    }
}

/// What store-meta did for the repository it snapshots (and our template's
/// pre-update hook does: `update-server-info; pack-refs --all`).
fn run_pre_update(repo_dir: &Path) -> Result<()> {
    for d in ["sm-hooks", "hooks"] {
        let hook = repo_dir.join(d).join("pre-update");
        let exec = std::fs::metadata(&hook).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
        if exec.unwrap_or(false) {
            let st = Command::new(Path::new(d).join("pre-update"))
                .current_dir(repo_dir)
                .env_remove("GIT_DIR")
                .env_remove("TERM")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .status()?;
            if !st.success() {
                bail!("{}: {st}", hook.display());
            }
            return Ok(());
        }
    }
    Ok(())
}

/// Keep `oids` reachable from the hidden anchor refs, and make sure
/// clients never see those refs.
pub fn anchor(repo: &Git, oids: &[String], who: &Person) -> Result<()> {
    let hidden = repo.try_run(["config", "--get-all", "uploadpack.hideRefs"]).unwrap_or_default();
    for r in [ANCHOR_REF, KEEP_PREFIX.trim_end_matches('/')] {
        if !hidden.lines().any(|l| l == r) {
            repo.run(["config", "--add", "uploadpack.hideRefs", r])?;
        }
    }
    if repo.line(["config", "receive.autoGc"]).is_none() {
        // gc runs from the daemon after the lock is released
        repo.run(["config", "receive.autoGc", "false"])?;
    }

    let mut parents = Vec::new();
    let mut keep = String::new();
    for oid in oids {
        match repo.line(["cat-file", "-t", oid]).as_deref() {
            Some("commit") => parents.push(oid.clone()),
            Some("tag") => {
                keep.push_str(&format!("update {KEEP_PREFIX}{oid} {oid}\n"));
                if let Some(p) = repo.line(["rev-parse", "-q", "--verify", &format!("{oid}^{{commit}}")]) {
                    parents.push(p);
                }
            }
            Some(_) => keep.push_str(&format!("update {KEEP_PREFIX}{oid} {oid}\n")),
            None => {}
        }
    }
    if !keep.is_empty() {
        repo.run_input(["update-ref", "--stdin"], Some(keep.as_bytes()))?;
    }
    parents.sort();
    parents.dedup();
    if parents.is_empty() {
        return Ok(());
    }
    let empty = repo.empty_tree()?;
    let ident = repo
        .clone()
        .env("GIT_AUTHOR_NAME", &who.name)
        .env("GIT_AUTHOR_EMAIL", &who.email)
        .env("GIT_COMMITTER_NAME", &who.name)
        .env("GIT_COMMITTER_EMAIL", &who.email);
    for chunk in parents.chunks(ANCHOR_CHUNK) {
        let prev = repo.resolve(ANCHOR_REF);
        let mut args: Vec<String> = vec!["commit-tree".into(), empty.clone()];
        for p in prev.iter().chain(chunk) {
            args.push("-p".into());
            args.push(p.clone());
        }
        args.push("-m".into());
        args.push("nw-gishd anchor".into());
        let new = ident.run(&args)?.trim().to_string();
        let old = prev.unwrap_or_else(|| repo.zero_oid());
        repo.run(["update-ref", "-m", "nw-gishd anchor", ANCHOR_REF, &new, &old])?;
    }
    Ok(())
}
