//! `/etc/nw-gish/config.toml`.  Every site-specific value lives here; the
//! only thing compiled in is where to look for the file.

use crate::{Result, err};
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const DEFAULT_PATH: &str = "/etc/nw-gish/config.toml";
pub const ENV_PATH: &str = "NW_GISH_CONFIG";

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub server: Server,
    pub meta: Meta,
    pub admin: Admin,
    pub dns: Dns,
    pub lock: Lock,
    pub create: Create,
    pub log: Log,
    pub daemon: Daemon,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Server {
    /// Shown in messages and (later) clone URLs.
    pub hostname: String,
    pub aliases: Vec<String>,
    /// git's $HOME: repositories, my/, var/, lock/.
    pub home: PathBuf,
    /// Root-owned install tree.
    pub libexec: PathBuf,
    /// Programs (this package, store-meta, ...).
    pub bin: PathBuf,
    /// Commands a client may name over ssh (was git-shell-commands/).
    pub cmd: PathBuf,
    /// PATH for everything the daemon spawns on a client's behalf.
    pub path: String,
}

impl Default for Server {
    fn default() -> Self {
        Server {
            hostname: "localhost".into(),
            aliases: vec![],
            home: "/var/db/git".into(),
            libexec: "/srv/git".into(),
            bin: "/srv/git/bin".into(),
            cmd: "/srv/git/cmd".into(),
            path: "/usr/local/bin:/usr/bin:/bin".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Meta {
    /// Name of the in-repository mirror of a repository's meta history.
    #[serde(rename = "ref")]
    pub ref_name: String,
    /// Central record of every repository's meta history (relative to home).
    pub store: PathBuf,
    /// Default for keeping `ref` mirrored inside each repository.  A
    /// repository can override it with `git config nwgish.mirror`.
    pub mirror: bool,
    /// The snapshotter (phase 1 still uses the Perl one).
    pub store_meta: PathBuf,
}

impl Default for Meta {
    fn default() -> Self {
        Meta {
            ref_name: "refs/info/rpi-self".into(),
            store: "my/self/info.git".into(),
            mirror: true,
            store_meta: "/srv/git/bin/store-meta".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Admin {
    /// Identities, keys, ACL.  `s` on this repository = admin.
    pub repo: PathBuf,
}

impl Default for Admin {
    fn default() -> Self {
        Admin { repo: "my/self.git".into() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Dns {
    /// Queried directly, in order.  Empty = only the system resolver.
    pub nameservers: Vec<String>,
    pub timeout_ms: u64,
    pub attempts: u32,
    /// Set the RD bit.  Off by default (the old Net::DNS setup had
    /// `recurse => 0`).
    pub recurse: bool,
    /// Fall back to getnameinfo(3) when the pinned servers have nothing.
    /// Names found that way are *not* forward-confirmed and are used for
    /// display only.
    pub system_fallback: bool,
    pub canon_case: Vec<String>,
    pub canon_zones: Vec<String>,
    pub min_ttl: u32,
    pub max_ttl: u32,
    pub neg_min_ttl: u32,
    pub neg_max_ttl: u32,
}

impl Default for Dns {
    fn default() -> Self {
        Dns {
            nameservers: vec![],
            timeout_ms: 1000,
            attempts: 3,
            recurse: false,
            system_fallback: true,
            canon_case: vec![],
            canon_zones: vec![],
            min_ttl: 30,
            max_ttl: 86400,
            neg_min_ttl: 10,
            neg_max_ttl: 300,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Lock {
    /// Seconds to wait for a busy repository.
    pub timeout: u64,
    /// flock files (relative to home), same scheme as the old bin/sh.
    pub dir: PathBuf,
}

impl Default for Lock {
    fn default() -> Self {
        Lock { timeout: 120, dir: "lock".into() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Create {
    pub default_branch: String,
    pub object_format: String,
    pub template: PathBuf,
}

impl Default for Create {
    fn default() -> Self {
        Create { default_branch: "master".into(), object_format: "sha1".into(), template: "/srv/git/template".into() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Log {
    pub path: PathBuf,
}

impl Default for Log {
    fn default() -> Self {
        Log { path: "/var/log/git/nw-gishd.log".into() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Daemon {
    pub socket: PathBuf,
    /// Pending audits (relative to home).
    pub journal: PathBuf,
    /// Seconds to let running sessions finish on SIGTERM.
    pub drain: u64,
}

impl Default for Daemon {
    fn default() -> Self {
        Daemon { socket: "/run/nw-gishd/sock".into(), journal: "var/journal".into(), drain: 60 }
    }
}

impl Config {
    /// Load from `explicit`, else `$NW_GISH_CONFIG`, else the default path.
    /// Only a missing *default* file is tolerated (built-in defaults).
    pub fn load(explicit: Option<&Path>) -> Result<Config> {
        let from_env = std::env::var_os(ENV_PATH).map(PathBuf::from);
        let optional = explicit.is_none() && from_env.is_none();
        let path = explicit.map(Path::to_path_buf).or(from_env).unwrap_or_else(|| DEFAULT_PATH.into());
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text).map_err(|e| err!("{}: {}", path.display(), e)),
            Err(e) if optional && e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(err!("{}: {}", path.display(), e)),
        }
    }

    pub fn parse(text: &str) -> Result<Config> {
        toml::from_str(text).map_err(|e| err!("{}", e.message()))
    }

    /// Resolve a home-relative path.
    pub fn at_home(&self, p: impl AsRef<Path>) -> PathBuf {
        let p = p.as_ref();
        if p.is_absolute() { p.to_path_buf() } else { self.server.home.join(p) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_overrides() {
        let c = Config::parse(
            r#"
            [server]
            hostname = "git.rapidcow.org"
            [meta]
            ref = "refs/info/other"
            "#,
        )
        .unwrap();
        assert_eq!(c.server.hostname, "git.rapidcow.org");
        assert_eq!(c.meta.ref_name, "refs/info/other");
        assert!(c.meta.mirror);
        assert_eq!(c.lock.timeout, 120);
        assert_eq!(c.at_home("pub/x.git"), PathBuf::from("/var/db/git/pub/x.git"));
    }

    #[test]
    fn rejects_typos() {
        assert!(Config::parse("[server]\nhostnme = \"x\"\n").is_err());
    }

    #[test]
    fn shipped_example_parses() {
        let text = include_str!("../../../dist/config.toml");
        Config::parse(text).unwrap();
    }
}
