//! One ssh session: bin/sh's dispatch, run inside the daemon.  The
//! client's stdin/stdout/stderr arrived as file descriptors; git runs as
//! *our* child in its own session, so nothing that happens to the ssh
//! connection can stop the audit that follows it.

use crate::daemon::{Daemon, SessionInfo};
use crate::journal::{self, Entry};
use crate::lock::LockError;
use gish_core::acl::{self, A_OK, R_OK, S_OK, W_OK, X_OK};
use gish_core::git::Git;
use gish_core::ident::Person;
use gish_core::keys::{self, Identity};
use gish_core::paths;
use gish_core::refs;
use gish_core::words::shellwords;
use gish_core::{log, time};
use gish_meta::Store;
use gish_proto::{Env, Reply};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io::Write;
use std::os::fd::{OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Instant;

const GIT_OK: [&str; 6] = ["version", "upload-pack", "receive-pack", "upload-archive", "annex-version", "annex-shell"];
const DIR_CMDS: [&str; 6] = ["getacl", "listacl", "setacl", "delacl", "describe", "setbranch"];
const WRITER_CMDS: [&str; 4] = ["setacl", "delacl", "describe", "setbranch"];

enum Fail {
    /// Shown to the client as-is.
    User(String),
    /// Logged; the client gets "internal error, sorry".
    Internal(String),
}

type R<T> = Result<T, Fail>;
type Exit = (i32, Option<i32>);

macro_rules! user {
    ($($t:tt)*) => { Fail::User(format!($($t)*)) };
}
macro_rules! internal {
    ($($t:tt)*) => { Fail::Internal(format!($($t)*)) };
}

pub fn serve(d: &Arc<Daemon>, sock: &UnixStream, env: Env, fds: Vec<OwnedFd>) {
    let sid = Daemon::new_sid();
    let mut it = fds.into_iter();
    let (Some(stdin), Some(stdout), Some(stderr), None) = (it.next(), it.next(), it.next(), it.next()) else {
        log!(&sid, "E: session without exactly 3 descriptors");
        let _ = gish_proto::send(sock, &Reply::Error { message: "expected stdin, stdout, stderr".into() }, &[]);
        return;
    };
    let mut env_map = HashMap::new();
    for (k, v) in env {
        env_map.insert(String::from_utf8_lossy(&k).into_owned(), v);
    }
    let mut s = Session {
        d: d.clone(),
        sid: sid.clone(),
        env: env_map,
        stdin,
        stdout,
        stderr,
        peer_info: "???".into(),
        peer_short: "???".into(),
        child_env: BTreeMap::new(),
        ident: None,
    };
    let exit = match s.run() {
        Ok(x) => x,
        Err(Fail::User(m)) => {
            s.say(&m);
            (255, None)
        }
        Err(Fail::Internal(m)) => {
            log!(&sid, "from {}: {}", s.peer_info, m);
            s.say("internal error, sorry\n");
            (255, None)
        }
    };
    // Our copies of the client's descriptors must be closed before the
    // reply, or sshd keeps waiting for EOF on them.
    drop(s);
    d.sessions.lock().unwrap().remove(&sid);
    let _ = gish_proto::send(sock, &Reply::Exit { code: exit.0, signal: exit.1 }, &[]);
}

struct Session {
    d: Arc<Daemon>,
    sid: String,
    env: HashMap<String, Vec<u8>>,
    stdin: OwnedFd,
    stdout: OwnedFd,
    stderr: OwnedFd,
    peer_info: String,
    /// "addr" or "name", for lock holder descriptions.
    peer_short: String,
    child_env: BTreeMap<OsString, OsString>,
    ident: Option<Identity>,
}

impl Session {
    fn get(&self, k: &str) -> Option<String> {
        self.env.get(k).map(|v| String::from_utf8_lossy(v).into_owned())
    }

    fn set(&mut self, k: &str, v: impl Into<OsString>) {
        self.child_env.insert(k.into(), v.into());
    }

    fn log(&self, msg: impl AsRef<str>) {
        log!(&self.sid, "from {}: {}", self.peer_info, msg.as_ref());
    }

    fn say(&self, msg: &str) {
        if let Ok(fd) = self.stderr.try_clone() {
            let _ = std::fs::File::from(fd).write_all(msg.as_bytes());
        }
    }

    fn user_id(&self) -> &str {
        self.ident.as_ref().map(|i| i.id.as_str()).unwrap_or("?")
    }

    fn home(&self) -> &Path {
        &self.d.cfg.server.home
    }

    fn run(&mut self) -> R<Exit> {
        self.base_env();
        self.setup_peer()?;
        self.identify()?;

        let other_ok = self.cmd_list();
        let command = self.get("SSH_ORIGINAL_COMMAND");
        self.d.sessions.lock().unwrap().insert(
            self.sid.clone(),
            SessionInfo {
                peer: self.peer_info.clone(),
                command: command.clone().unwrap_or_default(),
                since: Instant::now(),
            },
        );
        let mut words = match &command {
            Some(c) => shellwords(c).ok_or_else(|| user!("error: unbalanced quotes\n"))?,
            None => vec![],
        };
        if words.is_empty() {
            self.log("exec (none)");
            let name = self.ident.as_ref().map(|i| i.name.clone()).unwrap_or_default();
            let mut list: Vec<String> = other_ok.clone();
            list.extend(GIT_OK.iter().map(|g| format!("git-{g}").replacen("-version", " version", 1)));
            return Err(user!(
                "Hello {name}. You've successfully authenticated to {},\n\
                 but I do not provide interactive shell access. Please\n\
                 pass one of the following sanctioned commands instead:\n\n{}\n",
                self.d.cfg.server.hostname,
                list.join("\n")
            ));
        }
        self.log(format!("exec {words:?} (originally {command:?})"));

        if words[0] == "git-version" {
            self.log("usage error (git-version)");
            return Err(user!("error: Use git version (two words)\n"));
        }
        if words[0] == "git" {
            if words.len() < 2 {
                self.log("REJ (insufficient git argv)");
                return Err(user!("error: git what?\n"));
            }
            if words[1] == "annex" {
                words.splice(0..2, ["git-annex".to_string()]);
            } else if words[1] == "version" {
                return self.version("git", &words[2..]);
            } else if GIT_OK.contains(&words[1].as_str()) {
                let w = format!("git-{}", words[1]);
                words.splice(0..2, [w]);
            } else {
                self.log(format!("REJ (bad git word {})", words[1]));
                return Err(user!("error: I do not allow this git subcommand.\n"));
            }
        }
        if words[0] == "git-annex-version" {
            self.log("usage error (git-annex-version)");
            return Err(user!("error: Use git-annex version or git annex version\n"));
        }
        if words[0] == "git-annex" {
            if words.len() < 2 {
                self.log("REJ (insufficient git-annex argv)");
                return Err(user!("git-annex what?\n"));
            }
            if words[1] == "version" {
                return self.version("git-annex", &words[2..]);
            }
        } else if other_ok.contains(&words[0]) {
            return self.command(words);
        }
        if !GIT_OK.iter().any(|g| format!("git-{g}") == words[0]) {
            self.log(format!("{:?} is a BAD word", words[0]));
            return Err(user!("invalid command: {}\n", words[0]));
        }
        match words[0].as_str() {
            "git-upload-pack" | "git-receive-pack" | "git-upload-archive" => self.transport(words),
            "git-annex-shell" => self.annex(words),
            w => Err(internal!("BUG (how did command {w} make it here?)")),
        }
    }

    /// The client environment we pass on, plus bin/sh's locale defaults.
    fn base_env(&mut self) {
        const KEEP: [&str; 15] = [
            "HOME",
            "USER",
            "LOGNAME",
            "SHELL",
            "MAIL",
            "TERM",
            "TZ",
            "LANG",
            "LANGUAGE",
            "GIT_PROTOCOL",
            "SSH_CONNECTION",
            "SSH_CLIENT",
            "SSH_ORIGINAL_COMMAND",
            "SSH_USER_AUTH",
            "SSH_TTY",
        ];
        let keep: Vec<(String, Vec<u8>)> = self
            .env
            .iter()
            .filter(|(k, _)| KEEP.contains(&k.as_str()) || k.starts_with("LC_"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (k, v) in keep {
            use std::os::unix::ffi::OsStringExt;
            self.child_env.insert(k.into(), OsString::from_vec(v));
        }
        let path = self.d.cfg.server.path.clone();
        self.set("PATH", path);
        if !self.child_env.contains_key(&OsString::from("HOME")) {
            let home = self.home().to_path_buf();
            self.set("HOME", home);
        }
        let lang = self.get("LANG");
        let language = self.get("LANGUAGE").or(lang.clone()).unwrap_or_else(|| "C.UTF-8".into());
        let lang = lang.unwrap_or_else(|| language.clone());
        if self.get("LANGUAGE").is_none() {
            self.set("LANGUAGE", &language);
        }
        if self.get("LANG").is_none() {
            self.set("LANG", &lang);
        }
        if self.get("LC_ALL").is_none() {
            self.set("LC_ALL", &lang);
        }
    }

    fn addr_port(&self, addr: &str, port: &str, host: Option<&str>) -> String {
        let a = if addr.contains(':') { format!("[{addr}]") } else { addr.to_string() };
        match host {
            Some(h) => format!("{a}:{port} ({h})"),
            None => format!("{a}:{port}"),
        }
    }

    fn setup_peer(&mut self) -> R<()> {
        let conn = self.get("SSH_CONNECTION").ok_or_else(|| user!("error: SSH_CONNECTION unset\n"))?;
        let f: Vec<String> = conn.split_whitespace().map(String::from).collect();
        if f.len() < 4 || f[..4].iter().any(|x| x.is_empty() || x == "0") {
            return Err(internal!("error parsing SSH_CONNECTION: some untrue values in: {f:?}"));
        }
        let (paddr, pport, haddr, hport) = (&f[0], &f[1], &f[2], &f[3]);
        let d = &self.d;
        let (pname, hname) = std::thread::scope(|sc| {
            let p = sc.spawn(|| d.rdns(paddr));
            let h = sc.spawn(|| d.rdns(haddr));
            (p.join().ok().flatten(), h.join().ok().flatten())
        });
        let from = self.addr_port(paddr, pport, pname.as_deref());
        let host = self.addr_port(haddr, hport, hname.as_deref());
        self.set("SSH_CONNECTION_FROM", &from);
        self.set("SSH_CONNECTION_PEER", &from);
        self.set("SSH_CONNECTION_HOST", &host);
        self.set("SSH_CONNECTION_PEERADDR", paddr);
        if let Some(n) = &pname {
            self.set("SSH_CONNECTION_PEERNAME", n);
        }
        self.set("SSH_CONNECTION_PEERPORT", pport);
        self.set("SSH_CONNECTION_HOSTADDR", haddr);
        if let Some(n) = &hname {
            self.set("SSH_CONNECTION_HOSTNAME", n);
        }
        self.set("SSH_CONNECTION_HOSTPORT", hport);
        self.peer_info = format!("{from} => {host}");
        self.peer_short = pname.unwrap_or_else(|| paddr.clone());

        // ANON_sh relays sessions over ssh to localhost and names the real
        // peer in front of the command.
        if (paddr == "127.0.0.1" || paddr == "::1")
            && let Some(cmd) = self.get("SSH_ORIGINAL_COMMAND")
            && let Some(rest) = cmd.strip_prefix("SSH_CONNECTION='")
            && let Some(end) = rest.find('\'')
        {
            let (px, tail) = (&rest[..end], &rest[end + 1..]);
            if !px.is_empty() && (tail.is_empty() || tail.starts_with(' ')) {
                log!(&self.sid, "proxy override {conn} => {px}");
                let p: Vec<&str> = px.split_whitespace().collect();
                if p.len() < 4 || p[..4].contains(&"0") {
                    return Err(internal!("error parsing proxied SSH_CONNECTION: {p:?}"));
                }
                let a = self.addr_port(p[0], p[1], self.d.rdns(p[0]).as_deref());
                let b = self.addr_port(p[2], p[3], self.d.rdns(p[2]).as_deref());
                self.peer_info = format!("{a} => {b} => {}", self.peer_info);
                let tail = tail.strip_prefix(' ').unwrap_or(tail).to_string();
                self.env.insert("SSH_ORIGINAL_COMMAND".into(), tail.clone().into_bytes());
                self.set("SSH_ORIGINAL_COMMAND", tail);
            }
        }
        Ok(())
    }

    fn identify(&mut self) -> R<()> {
        let auth = match self.get("NW_GISH_USER_AUTH") {
            Some(a) => a,
            None => {
                let p = self.get("SSH_USER_AUTH").ok_or_else(|| user!("error: SSH_USER_AUTH unset\n"))?;
                std::fs::read_to_string(&p).map_err(|e| internal!("error reading user auth at {p}: {e}"))?
            }
        };
        let Some(have) = keys::publickey_from_auth(&auth) else {
            self.log(format!("publickey authentication not found for auth info: {auth:?}"));
            return Err(user!("How did you make it here without publickey authentication?\n"));
        };
        self.set("REMOTE_AUTH_PUBLICKEY", &have);
        let ak = self.home().join(".ssh/authorized_keys");
        let sid = self.sid.clone();
        let pi = self.peer_info.clone();
        let found = keys::lookup(&ak, &have, &mut |w| log!(&sid, "[{pi}] {w}"))
            .map_err(|e| internal!("error processing authorized_keys: {e}"))?;
        let Some(id) = found else {
            return Err(internal!("could not look up who is: {have}"));
        };
        self.peer_info.push(' ');
        self.peer_info.push_str(&id.fullname);
        if id.fullname != "ANONYMOUS" {
            self.peer_info.push_str(&format!(" (publickey {have})"));
        }
        self.set("REMOTE_USER", &id.id);
        self.set("REMOTE_NAME", &id.name);
        self.set("REMOTE_IDENT", &id.fullname);
        self.ident = Some(id);
        Ok(())
    }

    /// Executables in the command directory a client may name.
    fn cmd_list(&self) -> Vec<String> {
        let dir = &self.d.cfg.server.cmd;
        let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
        let mut v: Vec<String> = rd
            .flatten()
            .filter(|e| {
                use std::os::unix::fs::PermissionsExt;
                e.metadata().map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
            })
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "no-interactive-login" && n != "git-annex-shell" && !n.starts_with('.'))
            .collect();
        v.sort();
        v
    }

    fn check_dir(&self, raw: &str, expandhome: bool) -> R<String> {
        paths::check_directory(raw, expandhome).map_err(|e| {
            self.log(e);
            user!("error: {e}\n")
        })
    }

    fn check_repo(&self, dir: &str) -> R<(PathBuf, String)> {
        let p = self.home().join(dir);
        if !paths::is_git_repo(&p) {
            self.log(format!("error: not a git repository: {dir:?}"));
            return Err(user!("error: not a git repository: {dir:?}\n"));
        }
        paths::repo_key(self.home(), Path::new(dir)).map_err(|e| internal!("lock: realpath {dir:?}: {e}"))
    }

    /// The guard borrows `d` (a clone of our Arc), not `self`, so the
    /// session stays mutable while it is held.
    fn lock<'d>(&self, d: &'d Daemon, dir: &str, real: &Path, what: &str) -> R<crate::lock::Guard<'d>> {
        let who = format!("{} from {}", self.user_id(), self.peer_short);
        let timeout = d.lock_timeout();
        let r = d.lock(real, what, &who, Some(timeout), &mut |m| {
            if m.starts_with("busy:") {
                self.say(&format!("nw-gish: {dir} is {m}\n"));
            } else {
                self.say(&format!("nw-gish: {m}\n"));
            }
            self.log(format!("lock {dir}: {m}"));
        });
        match r {
            Ok(g) => {
                self.log(format!("locked {dir} for {what}"));
                Ok(g)
            }
            Err(LockError::Busy) => {
                self.log(format!("gave up waiting for {dir}"));
                Err(user!("error: repository is busy; try again later\n"))
            }
            Err(LockError::Io(e)) => Err(internal!("lock: {e}")),
        }
    }

    fn version(&self, prog: &str, rest: &[String]) -> R<Exit> {
        let mut args = vec!["version".to_string()];
        for w in rest {
            // never --help: it execs a pager
            if w == "-h" || w == "--help" {
                args.push("-h".into());
                break;
            }
            if w == "--no-build-options" || w == "--build-options" {
                args.push(w.clone());
            } else {
                self.log("REJ (bad git version usage)");
                return Err(user!("usage: {prog} version [--[no]-build-options]\n"));
            }
        }
        self.exec(Path::new(prog), prog, &args, None)
    }

    /// A command from the command directory.
    fn command(&mut self, mut words: Vec<String>) -> R<Exit> {
        let d = self.d.clone();
        let mut guard = None;
        let mut repo = None;
        if DIR_CMDS.contains(&words[0].as_str()) {
            if words.len() < 2 {
                self.log(format!("{} takes at least one argument", words[0]));
                return Err(user!("error: {} takes at least one argument\n", words[0]));
            }
            let dir = self.check_dir(&words[1], false)?;
            let (real, key) = self.check_repo(&dir)?;
            words[1] = dir.clone();
            // Writers lock BEFORE looking at the ACL, so a concurrent setacl
            // can't change what we then act on.
            if WRITER_CMDS.contains(&words[0].as_str()) {
                guard = Some(self.lock(&d, &dir, &real, &words[0])?);
            }
            let perm = acl::get(&self.home().join(&dir), self.user_id());
            if acl::parse(&perm) & S_OK == 0 {
                self.log(format!("acl={perm} {} not super", words[0]));
                return Err(user!(
                    "error: {} is not authorized to run {} in {dir:?} (S_OK)\n",
                    self.user_id(),
                    words[0]
                ));
            }
            self.set("REMOTE_USER_PERMISSION", perm);
            let r = self.d.cfg.meta.ref_name.clone();
            self.set("STORE_META_REF", r);
            repo = Some((real, key));
        }
        let prog = words.remove(0);
        let exe = self.d.cfg.server.cmd.join(&prog);
        let r = self.exec(&exe, &prog, &words, None);
        // The command audited itself into the in-repository ref
        // (shell-audit); carry that over to info.git while still locked.
        if let (Some(_g), Some((real, key))) = (&guard, &repo) {
            match Store::new(&self.d.cfg).sync(real, key) {
                Ok(s) => self.log(format!("meta {key}: {s:?}")),
                Err(e) => self.log(format!("W: {e}")),
            }
        }
        drop(guard);
        r
    }

    fn transport(&mut self, words: Vec<String>) -> R<Exit> {
        if words.len() != 2 {
            self.log(format!("wrong number of args for {}", words[0]));
            return Err(user!("usage: {} <directory>\n", words[0]));
        }
        let dir = self.check_dir(&words[1], false)?;
        let (real, key) = self.check_repo(&dir)?;
        let push = words[0] == "git-receive-pack";
        let d = self.d.clone();
        let guard = if push { Some(self.lock(&d, &dir, &real, &words[0])?) } else { None };
        let perm = acl::get(&self.home().join(&dir), self.user_id());
        let f = acl::parse(&perm);
        let uid = self.user_id().to_string();
        let deny = match words[0].as_str() {
            "git-upload-pack" if f & R_OK == 0 => Some(format!("{uid} is not authorized to read {dir:?} (R_OK)\n")),
            "git-receive-pack" if f & (W_OK | A_OK) == 0 => {
                Some(format!("{uid} is not authorized to push to {dir:?} (W_OK | A_OK)\n"))
            }
            "git-upload-archive" if f & X_OK == 0 => {
                Some(format!("{uid} is not authorized to archive {dir:?} (X_OK)\n"))
            }
            _ => None,
        };
        if let Some(m) = deny {
            self.log(format!("acl={perm} {} DENY: {}", words[0], m.trim_end()));
            return Err(Fail::User(m));
        }
        self.set("REMOTE_USER_PERMISSION", perm);
        match guard {
            Some(g) => self.receive_pack(&dir, real, key, g),
            None => self.exec(Path::new(&words[0]), &words[0], &[dir], None),
        }
    }

    fn receive_pack(&mut self, dir: &str, real: PathBuf, key: String, guard: crate::lock::Guard<'_>) -> R<Exit> {
        let git = Git::new(&real);
        let before = refs::snapshot(&git).map_err(|e| internal!("snapshot {dir}: {e}"))?;
        let env = |k: &str| self.child_env.get(&OsString::from(k)).map(|v| v.to_string_lossy().into_owned());
        let mut trailers = Vec::new();
        if let Some(i) = env("REMOTE_IDENT").filter(|s| !s.is_empty()) {
            trailers.push(format!("Submitted-by: {i}"));
        }
        trailers.push(format!("From: {}", env("SSH_CONNECTION_FROM").unwrap_or_default()));
        trailers.push(format!("Host: {}", env("SSH_CONNECTION_HOST").unwrap_or_default()));
        trailers.push(format!("Session: {}", self.sid));
        let id = self.ident.as_ref().expect("identified");
        let entry = Entry {
            session: self.sid.clone(),
            repo: dir.into(),
            real: real.clone(),
            key,
            started: time::now(),
            before,
            author: Person { name: id.name.clone(), email: id.id.clone() },
            status: "Receive pack via ssh transport".into(),
            trailers,
        };
        let jpath = journal::write(&self.d.journal_dir(), &entry).map_err(|e| internal!("journal: {e}"))?;
        // The old post-receive hook stands down when it sees this.
        self.set("NW_GISHD_AUDIT", "1");
        let r = self.exec(Path::new("git-receive-pack"), "git-receive-pack", &[dir.to_string()], Some(guard.fd()));
        let extra = match &r {
            Ok((0, None)) => vec![],
            Ok((c, Some(s))) => vec![format!("Exit: {c} (signal {s})")],
            Ok((c, None)) => vec![format!("Exit: {c}")],
            Err(_) => vec!["Exit: did not start".into()],
        };
        self.d.settle(&jpath, &entry, &extra);
        drop(guard);
        self.d.gc_auto(&real);
        r
    }

    fn annex(&mut self, mut words: Vec<String>) -> R<Exit> {
        if words.len() < 3 {
            self.log(format!("wrong number of args for {}", words[0]));
            return Err(user!("usage: {} <command> <directory> ...\n", words[0]));
        }
        let dir = self.check_dir(&words[2], true)?;
        self.check_repo(&dir)?;
        if !paths::is_annex_repo(&self.home().join(&dir)) {
            self.log(format!("error: not a git-annex repository: {dir:?}"));
            return Err(user!("error: not a git-annex repository: {dir:?}\n"));
        }
        words[2] = dir.clone();
        let perm = acl::get(&self.home().join(&dir), self.user_id());
        let f = acl::parse(&perm);
        if f & (R_OK | W_OK | A_OK) == 0 {
            let m = format!("{} is not authorized to run git-annex-shell\n", self.user_id());
            self.log(format!("acl={perm} {} DENY: {}", words[0], m.trim_end()));
            return Err(Fail::User(m));
        }
        if f & (W_OK | A_OK) == 0 {
            self.set("GIT_ANNEX_SHELL_READONLY", "1");
        }
        if f & W_OK == 0 {
            self.set("GIT_ANNEX_SHELL_APPENDONLY", "1");
        }
        self.set("REMOTE_USER_PERMISSION", perm);
        let prog = words.remove(0);
        let local = self.d.cfg.server.cmd.join(&prog);
        let exe = if is_executable(&local) { local } else { PathBuf::from(&prog) };
        self.exec(&exe, &prog, &words, None)
    }

    fn exec(&self, exe: &Path, argv0: &str, args: &[String], lockfd: Option<RawFd>) -> R<Exit> {
        let dup = |fd: &OwnedFd| fd.try_clone().map(Stdio::from).map_err(|e| internal!("dup: {e}"));
        let mut c = Command::new(exe);
        c.arg0(argv0)
            .args(args)
            .env_clear()
            .envs(&self.child_env)
            .current_dir(self.home())
            .stdin(dup(&self.stdin)?)
            .stdout(dup(&self.stdout)?)
            .stderr(dup(&self.stderr)?);
        unsafe {
            c.pre_exec(move || {
                // Our own session: no signal from the client's side reaches it.
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if let Some(fd) = lockfd {
                    let fl = libc::fcntl(fd, libc::F_GETFD);
                    libc::fcntl(fd, libc::F_SETFD, fl & !libc::FD_CLOEXEC);
                }
                Ok(())
            });
        }
        log!(&self.sid, "exec {:?}", std::iter::once(argv0).chain(args.iter().map(|s| s.as_str())).collect::<Vec<_>>());
        let mut child = c.spawn().map_err(|e| internal!("error: exec {}: {e}", exe.display()))?;
        drop(c);
        let pid = child.id();
        self.log(format!("fork child {pid}"));
        let st = child.wait().map_err(|e| internal!("wait {pid}: {e}"))?;
        let code = st.code().unwrap_or(0);
        let sig = st.signal();
        self.log(format!(
            "child {pid} exited with code {code}{}{}",
            sig.map(|s| format!(" {}", sig_name(s))).unwrap_or_default(),
            if st.core_dumped() { " (core dumped)" } else { "" }
        ));
        Ok((code, sig))
    }
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

fn sig_name(s: i32) -> String {
    match s {
        libc::SIGHUP => "SIGHUP".into(),
        libc::SIGINT => "SIGINT".into(),
        libc::SIGQUIT => "SIGQUIT".into(),
        libc::SIGABRT => "SIGABRT".into(),
        libc::SIGKILL => "SIGKILL".into(),
        libc::SIGSEGV => "SIGSEGV".into(),
        libc::SIGPIPE => "SIGPIPE".into(),
        libc::SIGTERM => "SIGTERM".into(),
        n => format!("signal {n}"),
    }
}
