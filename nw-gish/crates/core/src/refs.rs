//! Ref snapshots and their differences: the audit is "what changed",
//! not "what a hook was told".

use crate::Result;
use crate::git::Git;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// `ref: refs/heads/x`, a detached object id, or None (unborn/broken).
    pub head: Option<String>,
    pub refs: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub name: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

pub fn snapshot(git: &Git) -> Result<Snapshot> {
    let out = git.run(["for-each-ref", "--format=%(objectname) %(refname)"])?;
    let mut refs = BTreeMap::new();
    for line in out.lines() {
        if let Some((oid, name)) = line.split_once(' ') {
            refs.insert(name.to_string(), oid.to_string());
        }
    }
    let head = match git.line(["symbolic-ref", "-q", "HEAD"]) {
        Some(r) => Some(format!("ref: {r}")),
        None => git.resolve("HEAD"),
    };
    Ok(Snapshot { head, refs })
}

/// Ref changes from `a` to `b`, sorted by name (HEAD is not a ref here).
pub fn diff(a: &Snapshot, b: &Snapshot) -> Vec<Change> {
    let mut names: Vec<&String> = a.refs.keys().chain(b.refs.keys()).collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .filter_map(|n| {
            let (o, w) = (a.refs.get(n), b.refs.get(n));
            (o != w).then(|| Change { name: n.clone(), old: o.cloned(), new: w.cloned() })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs() {
        let mut a = Snapshot::default();
        a.refs.insert("refs/heads/a".into(), "1".into());
        a.refs.insert("refs/heads/b".into(), "2".into());
        let mut b = a.clone();
        b.refs.insert("refs/heads/a".into(), "3".into());
        b.refs.remove("refs/heads/b");
        b.refs.insert("refs/tags/c".into(), "4".into());
        let d = diff(&a, &b);
        assert_eq!(d.len(), 3);
        assert_eq!(d[0], Change { name: "refs/heads/a".into(), old: Some("1".into()), new: Some("3".into()) });
        assert_eq!(d[1].new, None);
        assert_eq!(d[2].old, None);
        assert!(diff(&a, &a).is_empty());
    }
}
