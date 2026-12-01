//! Phase 1 identity lookup, ported from bin/sh: find the key sshd says
//! was used (`SSH_USER_AUTH`) in `~/.ssh/authorized_keys`, and read the
//! identity out of its comment: `Full Name <id>` or `id@somewhere`.

use std::io::BufRead;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// REMOTE_USER: what ACLs are keyed on.
    pub id: String,
    /// REMOTE_NAME
    pub name: String,
    /// REMOTE_IDENT: "Name <id>" or just the id.
    pub fullname: String,
    /// "type base64", as matched.
    pub publickey: String,
}

/// The `publickey type key` line of an `ExposeAuthInfo` file.
pub fn publickey_from_auth(user_auth: &str) -> Option<String> {
    user_auth.lines().find_map(|l| l.strip_prefix("publickey ")).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

const OPTION_WORDS: &[&str] = &[
    "agent-forwarding",
    "no-agent-forwarding",
    "cert-authority",
    "command",
    "environment",
    "expiry-time",
    "from",
    "permitlisten",
    "permitopen",
    "port-forwarding",
    "no-port-forwarding",
    "principals",
    "pty",
    "no-pty",
    "no-touch-required",
    "verify-required",
    "restrict",
    "tunnel",
    "user-rc",
    "no-user-rc",
    "x11-forwarding",
    "no-x11-forwarding",
];

/// Skip an authorized_keys options field: a run of (quoted string | non-space).
fn skip_options(line: &str) -> &str {
    let lower = line.to_ascii_lowercase();
    if !OPTION_WORDS.iter().any(|w| lower.starts_with(w)) {
        return line;
    }
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() && !b[i].is_ascii_whitespace() {
        if b[i] == b'"' {
            i += 1;
            while i < b.len() && b[i] != b'"' {
                if b[i] == b'\\' && b.get(i + 1) == Some(&b'"') {
                    i += 1;
                }
                i += 1;
            }
        }
        i += 1;
    }
    let rest = &line[i.min(line.len())..];
    if rest.starts_with(|c: char| c.is_ascii_whitespace()) { rest.trim_start() } else { line }
}

/// Split a comment into (id, name, fullname) the way bin/sh does.
pub fn parse_comment(comment: &str) -> Option<(String, String, String)> {
    // "Name <id>"
    if let Some(lt) = comment.find('<') {
        let name = comment[..lt].trim_end();
        if let Some(gt) = comment[lt + 1..].find('>') {
            let id = &comment[lt + 1..lt + 1 + gt];
            if !name.is_empty() && !id.is_empty() {
                return Some((id.into(), name.into(), format!("{name} <{id}>")));
            }
        }
    }
    // "<id@host>" / "id@host" / "id": name is the local part
    let s = comment.strip_prefix('<').unwrap_or(comment);
    let local_end = s.find('@').unwrap_or(s.len());
    let name = &s[..local_end];
    let id = if local_end < s.len() {
        let rest = &s[local_end + 1..];
        let host = &rest[..rest.find('>').unwrap_or(rest.len())];
        format!("{name}@{host}")
    } else {
        name.trim_end_matches('>').to_string()
    };
    let name = name.trim_end_matches('>');
    if name.is_empty() || id.is_empty() {
        return None;
    }
    Some((id.clone(), name.to_string(), id))
}

/// Look `have` ("type base64") up.  Unparseable lines are reported
/// through `warn` and skipped, like bin/sh did.
pub fn lookup(authorized_keys: &Path, have: &str, warn: &mut dyn FnMut(String)) -> std::io::Result<Option<Identity>> {
    let f = std::fs::File::open(authorized_keys)?;
    for (n, line) in std::io::BufReader::new(f).lines().enumerate() {
        let line = line?;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let rest = skip_options(line);
        let mut it = rest.splitn(2, char::is_whitespace);
        let ty = it.next().unwrap_or("");
        let rest = it.next().unwrap_or("").trim_start();
        let mut it = rest.splitn(2, char::is_whitespace);
        let key = it.next().unwrap_or("");
        let comment = it.next().unwrap_or("").trim();
        if ty.is_empty() || key.is_empty() {
            warn(format!("error parse line {}: missing everything", n + 1));
            continue;
        }
        if comment.is_empty() {
            warn(format!("error parse line {}: key must be commented", n + 1));
            continue;
        }
        if have != format!("{ty} {key}") {
            continue;
        }
        match parse_comment(comment) {
            Some((id, name, fullname)) => {
                return Ok(Some(Identity { id, name, fullname, publickey: have.to_string() }));
            }
            None => warn(format!("BUG parse line {}: comment {comment:?}", n + 1)),
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments() {
        assert_eq!(
            parse_comment("Ethan Meng <ethan>").unwrap(),
            ("ethan".into(), "Ethan Meng".into(), "Ethan Meng <ethan>".into())
        );
        assert_eq!(
            parse_comment("ethan@RCs-T480s").unwrap(),
            ("ethan@RCs-T480s".into(), "ethan".into(), "ethan@RCs-T480s".into())
        );
        assert_eq!(parse_comment("ANONYMOUS").unwrap().0, "ANONYMOUS");
        assert_eq!(parse_comment("<ci@cooper>").unwrap().0, "ci@cooper");
    }

    #[test]
    fn options_are_skipped() {
        assert_eq!(skip_options(r#"command="a b",no-pty ssh-ed25519 AAA c"#), "ssh-ed25519 AAA c");
        assert_eq!(skip_options(r#"from="x\"y z" ssh-ed25519 AAA c"#), "ssh-ed25519 AAA c");
        assert_eq!(skip_options("ssh-ed25519 AAA c"), "ssh-ed25519 AAA c");
    }

    #[test]
    fn lookup_file() {
        let dir = std::env::temp_dir().join(format!("gish-keys-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("authorized_keys");
        std::fs::write(
            &p,
            "# comment\n\nssh-ed25519 NOCOMMENT\nrestrict,pty ssh-ed25519 AAAAk1 Ethan Meng <ethan>\nssh-rsa AAAAk2 ci@cooper\n",
        )
        .unwrap();
        let mut warnings = vec![];
        let id = lookup(&p, "ssh-ed25519 AAAAk1", &mut |w| warnings.push(w)).unwrap().unwrap();
        assert_eq!(id.id, "ethan");
        assert_eq!(id.fullname, "Ethan Meng <ethan>");
        assert_eq!(warnings.len(), 1);
        assert_eq!(lookup(&p, "ssh-rsa AAAAk2", &mut |_| {}).unwrap().unwrap().name, "ci");
        assert!(lookup(&p, "ssh-rsa nope", &mut |_| {}).unwrap().is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn user_auth() {
        assert_eq!(publickey_from_auth("password\npublickey ssh-ed25519 AAAA\n").as_deref(), Some("ssh-ed25519 AAAA"));
        assert!(publickey_from_auth("password\n").is_none());
    }
}
