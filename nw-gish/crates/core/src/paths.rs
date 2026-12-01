//! Repository paths as clients name them, and the names nw-gish derives
//! from them (lock files, meta refs).

use std::path::{Path, PathBuf};

/// bin/sh's `check_directory`: client path → home-relative path.
///
/// `~` → `pub`, `~user` → `usr/user`; absolute paths, too many `..`,
/// and control characters are refused.  With `expandhome` (git-annex
/// writes `~/x` meaning "home-relative"), a leading `~/` is just
/// stripped.  Errors are client-facing text without the `error: ` prefix.
pub fn check_directory(dir: &str, expandhome: bool) -> Result<String, &'static str> {
    let mut d = dir;
    if expandhome {
        let s = d.strip_prefix('/').unwrap_or(d);
        if let Some(rest) = s.strip_prefix('~') {
            if rest.is_empty() {
                d = "";
            } else if let Some(r) = rest.strip_prefix('/') {
                d = r;
            }
        }
    }
    let owned;
    {
        let s = d.strip_prefix('/').unwrap_or(d);
        if let Some(rest) = s.strip_prefix('~') {
            let (user, tail) = match rest.find('/') {
                Some(i) => rest.split_at(i),
                None => (rest, ""),
            };
            owned = if user.is_empty() { format!("pub{tail}") } else { format!("usr/{user}{tail}") };
            d = &owned;
        }
    }
    if d.starts_with('/') {
        return Err("absolute path");
    }
    let mut out: Vec<&str> = Vec::new();
    for seg in d.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if out.pop().is_none() {
                    return Err("too many ..");
                }
            }
            s => {
                if s.chars().any(|c| c < ' ' || c == '\x7f') {
                    return Err("ASCII controls found in directory");
                }
                out.push(s);
            }
        }
    }
    if out.is_empty() {
        return Err("empty directory path");
    }
    Ok(out.join("/"))
}

pub fn is_git_repo(dir: &Path) -> bool {
    dir.join("HEAD").exists() && dir.join("config").exists() && dir.join("objects").exists()
}

pub fn is_annex_repo(dir: &Path) -> bool {
    dir.join("annex").exists()
}

/// The repository's canonical name: its real path relative to the real
/// home ("pub/gish.git"), or the absolute real path if it lives elsewhere.
pub fn repo_key(home: &Path, dir: &Path) -> std::io::Result<(PathBuf, String)> {
    let real = std::fs::canonicalize(home.join(dir))?;
    let home_real = std::fs::canonicalize(home)?;
    let key = match real.strip_prefix(&home_real) {
        Ok(rel) => rel.to_string_lossy().into_owned(),
        Err(_) => real.to_string_lossy().into_owned(),
    };
    Ok((real, key))
}

/// bin/sh's lock file name for a repository's real path.
pub fn lock_stem(real: &Path) -> String {
    let s = real.to_string_lossy();
    let s = s.trim_start_matches('/');
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"._-".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    if out.len() > 200 { crate::sha1::hex(real.to_string_lossy().as_bytes()) } else { out }
}

/// `pub/gish.git` → `refs/meta/pub/gish.git`, %-escaping whatever
/// `git check-ref-format` would reject.
pub fn meta_ref(key: &str) -> String {
    let mut out = String::from("refs/meta");
    for seg in key.split('/').filter(|s| !s.is_empty()) {
        out.push('/');
        out.push_str(&escape_ref_component(seg));
    }
    out
}

fn escape_ref_component(seg: &str) -> String {
    let b = seg.as_bytes();
    let mut out = String::with_capacity(b.len());
    for (i, ch) in seg.char_indices() {
        if !ch.is_ascii() {
            out.push(ch); // non-ASCII is fine in refnames
            continue;
        }
        let c = ch as u8;
        let bad = match c {
            b'.' => i == 0 || b[i - 1] == b'.' || i + 1 == b.len() || &b[i..] == b".lock",
            b'@' => b.get(i + 1) == Some(&b'{') || b.len() == 1,
            b'%' | b' ' | b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\' | 0x7f => true,
            c => c < 0x20,
        };
        if bad {
            out.push_str(&format!("%{c:02X}"));
        } else {
            out.push(ch);
        }
    }
    out
}

/// Every git repository under `home`, as home-relative keys, sorted.
/// Does not descend into repositories or dot-directories.
pub fn find_repos(home: &Path, skip: &[PathBuf]) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let abs = home.join(&rel);
        if skip.iter().any(|s| s == &abs) {
            continue;
        }
        if !rel.as_os_str().is_empty() && is_git_repo(&abs) {
            out.push(rel.to_string_lossy().into_owned());
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&abs) else { continue };
        for e in rd.flatten() {
            let name = e.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                stack.push(rel.join(name));
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_directory_like_bin_sh() {
        assert_eq!(check_directory("pub/x.git", false).unwrap(), "pub/x.git");
        assert_eq!(check_directory("~/x.git", false).unwrap(), "pub/x.git");
        assert_eq!(check_directory("/~/x.git", false).unwrap(), "pub/x.git");
        assert_eq!(check_directory("~ethan/b.git", false).unwrap(), "usr/ethan/b.git");
        assert_eq!(check_directory("~/x.git", true).unwrap(), "x.git");
        assert_eq!(check_directory("a/./b/../c//", false).unwrap(), "a/c");
        assert_eq!(check_directory("/etc", false), Err("absolute path"));
        assert_eq!(check_directory("a/../..", false), Err("too many .."));
        assert_eq!(check_directory("a\x1bb", false), Err("ASCII controls found in directory"));
        assert_eq!(check_directory("a\x1fb", false), Err("ASCII controls found in directory"));
        assert_eq!(check_directory(".", false), Err("empty directory path"));
    }

    #[test]
    fn lock_stem_like_bin_sh() {
        assert_eq!(lock_stem(Path::new("/var/db/git/pub/a b.git")), "var%2Fdb%2Fgit%2Fpub%2Fa%20b.git");
        let long = format!("/{}", "x".repeat(300));
        assert_eq!(lock_stem(Path::new(&long)).len(), 40);
    }

    #[test]
    fn meta_refs() {
        assert_eq!(meta_ref("pub/gish.git"), "refs/meta/pub/gish.git");
        assert_eq!(meta_ref("pub/.hidden"), "refs/meta/pub/%2Ehidden");
        assert_eq!(meta_ref("pub/a..b"), "refs/meta/pub/a.%2Eb");
        assert_eq!(meta_ref("pub/x.lock"), "refs/meta/pub/x%2Elock");
        assert_eq!(meta_ref("pub/a b:c"), "refs/meta/pub/a%20b%3Ac");
        assert_eq!(meta_ref("pub/50%"), "refs/meta/pub/50%25");
        assert_eq!(meta_ref("usr/é.git"), "refs/meta/usr/é.git");
    }
}
