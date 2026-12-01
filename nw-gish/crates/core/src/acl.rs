//! Permission letters.  Phase 1 still reads them from each repository's
//! config (`shell.<id>.permission`, else `shell.permission`).

use crate::git::Git;
use std::path::Path;

pub const R_OK: u32 = 1; // git-upload-pack
pub const W_OK: u32 = 2; // git-receive-pack (clobber not ok)
pub const X_OK: u32 = 4; // git-upload-archive
pub const A_OK: u32 = 8; // append only (subset of W_OK)
pub const S_OK: u32 = 16; // super on this repository

pub fn parse(acl: &str) -> u32 {
    let mut f = 0;
    for (c, bit) in [('r', R_OK), ('w', W_OK), ('x', X_OK), ('a', A_OK), ('s', S_OK)] {
        if acl.contains(c) {
            f |= bit;
        }
    }
    f
}

pub fn get(repo: &Path, user_id: &str) -> String {
    let git = Git::new(repo);
    git.line(["config", &format!("shell.{user_id}.permission")])
        .or_else(|| git.line(["config", "shell.permission"]))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters() {
        assert_eq!(parse("rwxs"), R_OK | W_OK | X_OK | S_OK);
        assert_eq!(parse(""), 0);
        assert_eq!(parse("RW"), 0, "case matters");
    }
}
