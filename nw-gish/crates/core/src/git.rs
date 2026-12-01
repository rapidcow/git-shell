//! Running `git` against one repository.

use crate::{Result, err};
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Variables that would redirect a git child somewhere we did not mean.
const SCRUB: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_QUARANTINE_PATH",
];

#[derive(Clone, Debug)]
pub struct Git {
    dir: PathBuf,
    env: Vec<(OsString, OsString)>,
}

impl Git {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Git { dir: dir.into(), env: Vec::new() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn env(mut self, k: impl AsRef<OsStr>, v: impl AsRef<OsStr>) -> Self {
        self.env.push((k.as_ref().into(), v.as_ref().into()));
        self
    }

    pub fn cmd<I, S>(&self, args: I) -> Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut c = Command::new("git");
        for k in SCRUB {
            c.env_remove(k);
        }
        c.env("GIT_DIR", &self.dir);
        c.env("TERM", "dumb");
        for (k, v) in &self.env {
            c.env(k, v);
        }
        c.args(args).stdin(Stdio::null());
        c
    }

    /// Run; stdout on success, an error carrying stderr otherwise.
    pub fn run<I, S>(&self, args: I) -> Result<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.run_input(args, None)
    }

    pub fn run_input<I, S>(&self, args: I, input: Option<&[u8]>) -> Result<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let args: Vec<OsString> = args.into_iter().map(|a| a.as_ref().to_owned()).collect();
        let mut c = self.cmd(&args);
        c.stdout(Stdio::piped()).stderr(Stdio::piped());
        if input.is_some() {
            c.stdin(Stdio::piped());
        }
        let mut child = c.spawn().map_err(|e| err!("git: {e}"))?;
        if let Some(data) = input {
            let mut stdin = child.stdin.take().unwrap();
            let data = data.to_vec();
            // a thread, so a chatty child can't deadlock us
            std::thread::spawn(move || {
                let _ = stdin.write_all(&data);
            });
        }
        let out = child.wait_with_output().map_err(|e| err!("git: {e}"))?;
        if !out.status.success() {
            let what: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
            bail_status(&what.join(" "), out.status, &out.stderr)?;
        }
        String::from_utf8(out.stdout).map_err(|_| err!("git: output is not UTF-8"))
    }

    /// Like `run`, but any failure is just `None`.
    pub fn try_run<I, S>(&self, args: I) -> Option<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut c = self.cmd(args);
        c.stdout(Stdio::piped()).stderr(Stdio::null());
        let out = c.output().ok()?;
        if out.status.success() { String::from_utf8(out.stdout).ok() } else { None }
    }

    /// First line of `try_run`, trimmed.
    pub fn line<I, S>(&self, args: I) -> Option<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let s = self.try_run(args)?;
        let l = s.lines().next()?.trim();
        if l.is_empty() { None } else { Some(l.to_string()) }
    }

    /// `rev-parse -q --verify`
    pub fn resolve(&self, rev: &str) -> Option<String> {
        self.line(["rev-parse", "-q", "--verify", rev])
    }

    /// All-zero object id of this repository's hash.
    pub fn zero_oid(&self) -> String {
        let fmt = self.line(["rev-parse", "--show-object-format"]).unwrap_or_default();
        "0".repeat(if fmt == "sha256" { 64 } else { 40 })
    }

    /// The empty tree, written to the object store (post-receive's `$EMPTY`).
    pub fn empty_tree(&self) -> Result<String> {
        Ok(self.run_input(["hash-object", "-t", "tree", "-w", "--stdin"], Some(b""))?.trim().to_string())
    }
}

fn bail_status(what: &str, st: std::process::ExitStatus, stderr: &[u8]) -> Result<()> {
    let msg = String::from_utf8_lossy(stderr);
    let msg = msg.trim();
    Err(err!("git {what}: {st}{}{msg}", if msg.is_empty() { "" } else { ": " }))
}
