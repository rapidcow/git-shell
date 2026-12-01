//! Pending audits.  Written (and fsync'd) before a writer starts, removed
//! after its meta commit.  Anything left over at startup is recovered.

use gish_core::ident::Person;
use gish_core::refs::Snapshot;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub session: String,
    /// Home-relative (or absolute) path the client named, resolved.
    pub repo: PathBuf,
    /// Real path; the lock key.
    pub real: PathBuf,
    /// Meta key ("pub/gish.git").
    pub key: String,
    pub started: i64,
    pub before: Snapshot,
    pub author: Person,
    /// First message paragraph ("Receive pack via ssh transport").
    pub status: String,
    /// Trailer lines.
    pub trailers: Vec<String>,
}

pub fn write(dir: &Path, e: &Entry) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{}.json", e.session));
    let tmp = dir.join(format!(".{}.tmp", e.session));
    {
        let mut f = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(e)?)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, &path)?;
    File::open(dir)?.sync_all()?;
    Ok(path)
}

pub fn remove(path: &Path) -> std::io::Result<()> {
    std::fs::remove_file(path)?;
    if let Some(d) = path.parent() {
        File::open(d)?.sync_all()?;
    }
    Ok(())
}

/// Every pending entry, oldest first.  Unreadable ones come back as Err
/// so the caller can log them (they are left in place).
pub fn list(dir: &Path) -> Vec<(PathBuf, Result<Entry, String>)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut v: Vec<_> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .map(|p| {
            let r = std::fs::read(&p)
                .map_err(|e| e.to_string())
                .and_then(|b| serde_json::from_slice::<Entry>(&b).map_err(|e| e.to_string()));
            (p, r)
        })
        .collect();
    v.sort_by_key(|(_, r)| r.as_ref().map(|e| e.started).unwrap_or(0));
    v
}
