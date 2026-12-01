//! Meta commit message bodies.  Everything except tags is rendered
//! exactly like the old post-receive's `delta()`; tags get their own
//! description (what they point at, and whether they moved).

use gish_core::git::Git;
use gish_core::refs::Change;

/// Refs post-receive never reported: store-meta does not index
/// `refs/info`, and `refs/swap` is deliberately discreet.
pub fn reported(name: &str) -> bool {
    !(name.starts_with("refs/info/") || name.starts_with("refs/swap/"))
}

/// post-receive's `(^|/)refs/(heads|remotes|notes|info|logs|infos|)/`
/// or `(^|/)HEAD$`: refs whose commits get counted and diffstat'd.
fn counted(r: &str) -> bool {
    if r == "HEAD" || r.ends_with("/HEAD") {
        return true;
    }
    const KINDS: [&str; 7] = ["heads", "remotes", "notes", "info", "logs", "infos", ""];
    r.match_indices("refs/").any(|(i, _)| {
        (i == 0 || r.as_bytes()[i - 1] == b'/')
            && r[i + 5..].find('/').is_some_and(|s| KINDS.contains(&&r[i + 5..i + 5 + s]))
    })
}

/// "updated:\n  ...", "created:\n  ...", "deleted:\n  ..." — each one a
/// separate message paragraph, in that order, only if non-empty.
pub fn render(git: &Git, changes: &[Change]) -> Vec<String> {
    let r = Renderer { git, empty: git.empty_tree().ok() };
    let (mut created, mut updated, mut deleted) = (vec![], vec![], vec![]);
    for c in changes.iter().filter(|c| reported(&c.name)) {
        match (&c.old, &c.new) {
            (None, Some(_)) => created.push(c),
            (Some(_), Some(_)) => updated.push(c),
            (Some(_), None) => deleted.push(c),
            (None, None) => {}
        }
    }
    let mut out = Vec::new();
    for (title, list) in [("updated:", updated), ("created:", created), ("deleted:", deleted)] {
        if list.is_empty() {
            continue;
        }
        let mut lines = vec![title.to_string()];
        let mut sorted = list;
        sorted.sort_by(|a, b| a.name.cmp(&b.name));
        for c in sorted {
            lines.extend(r.lines(c));
        }
        out.push(lines.join("\n"));
    }
    out
}

struct Renderer<'a> {
    git: &'a Git,
    empty: Option<String>,
}

struct Obj {
    short: String,
    annotated: bool,
    /// type of the (peeled) target
    kind: String,
    target: String,
    target_short: String,
    subject: Option<String>,
}

impl Renderer<'_> {
    /// post-receive ran `rev-parse --short` on the null oid as well, so
    /// its abbreviated length follows the repository's.
    fn short(&self, oid: Option<&String>) -> String {
        let o = oid.cloned().unwrap_or_else(|| self.git.zero_oid());
        self.git.line(["rev-parse", "--short", o.as_str()]).unwrap_or_else(|| o.chars().take(7).collect())
    }

    fn lines(&self, c: &Change) -> Vec<String> {
        if c.name.starts_with("refs/tags/") {
            return self.tag_lines(c);
        }
        let (o, n) = (self.short(c.old.as_ref()), self.short(c.new.as_ref()));
        let (count, diffs) = if counted(&c.name) { self.stats(c).unwrap_or((None, None)) } else { (None, None) };
        let mut v = vec![format!("  {} {o}..{n}{}", c.name, count.map(|x| format!(" ({x})")).unwrap_or_default())];
        if let Some(d) = diffs.filter(|d| !d.is_empty()) {
            v.push(format!("   {d}"));
        }
        v
    }

    /// All-or-nothing, like the Perl's eval block.
    fn stats(&self, c: &Change) -> Option<(Option<String>, Option<String>)> {
        let g = self.git;
        let tree = |oid: &str| g.line(["rev-parse", "--verify", &format!("{oid}^{{tree}}")]);
        let count = |args: &[&str]| -> Option<u64> { g.line(args)?.parse().ok() };
        let (a, b, oldt, newt) = match (&c.old, &c.new) {
            (None, Some(n)) => (0, count(&["rev-list", "--count", n])?, self.empty.clone()?, tree(n)?),
            (Some(o), None) => (count(&["rev-list", "--count", o])?, 0, tree(o)?, self.empty.clone()?),
            (Some(o), Some(n)) => {
                let lr = g.line(["rev-list", "--count", "--left-right", &format!("{o}...{n}")])?;
                let (a, b) = lr.split_once('\t')?;
                (a.parse().ok()?, b.parse().ok()?, tree(o)?, tree(n)?)
            }
            (None, None) => return None,
        };
        let count = if a == 0 {
            format!("+{b}")
        } else if b == 0 {
            format!("-{a}")
        } else {
            format!("-{a}+{b}")
        };
        let diffs = if oldt == newt {
            "(identical trees)".to_string()
        } else {
            let d = g.try_run(["diff", "--shortstat", &format!("{oldt}..{newt}")])?;
            let d = d.lines().next().unwrap_or("").trim().to_string();
            if d.is_empty() { "(almost-identical trees)".into() } else { d }
        };
        Some((Some(count), Some(diffs)))
    }

    fn obj(&self, oid: &str) -> Obj {
        let g = self.git;
        let kind = g.line(["cat-file", "-t", oid]).unwrap_or_else(|| "missing".into());
        let short = self.short(Some(&oid.to_string()));
        let (annotated, target, kind) = if kind == "tag" {
            let peeled = g.line(["rev-parse", "--verify", "-q", &format!("{oid}^{{}}")]).unwrap_or_else(|| oid.into());
            let pk = g.line(["cat-file", "-t", &peeled]).unwrap_or_else(|| "missing".into());
            (true, peeled, pk)
        } else {
            (false, oid.to_string(), kind)
        };
        let subject = (kind == "commit")
            .then(|| g.line(["log", "-1", "--format=%s", &target]))
            .flatten()
            .map(|s| truncate(&s, 60));
        let target_short = self.short(Some(&target));
        Obj { short, annotated, kind, target, target_short, subject }
    }

    fn describe(o: &Obj) -> String {
        let subj = o.subject.as_ref().map(|s| format!(" \"{s}\"")).unwrap_or_default();
        if o.annotated {
            format!("{} (annotated) -> {} {}{subj}", o.short, o.kind, o.target_short)
        } else if o.kind == "commit" {
            format!("{} (lightweight){subj}", o.short)
        } else {
            format!("{} (lightweight {})", o.short, o.kind)
        }
    }

    fn target(o: &Obj) -> String {
        let subj = o.subject.as_ref().map(|s| format!(" \"{s}\"")).unwrap_or_default();
        format!("{} {}{subj}", o.kind, o.target_short)
    }

    /// "N commits since <previous tag>"
    fn since(&self, commit: &str) -> String {
        let g = self.git;
        let prev = g.line(["describe", "--tags", "--abbrev=0", &format!("{commit}^")]);
        let range = match &prev {
            Some(p) => format!("{p}..{commit}"),
            None => commit.to_string(),
        };
        let n: u64 = g.line(["rev-list", "--count", &range]).and_then(|s| s.parse().ok()).unwrap_or(0);
        let commits = if n == 1 { "commit" } else { "commits" };
        match prev {
            Some(p) => format!("{n} {commits} since {p}"),
            None => format!("{n} {commits}, no earlier tag"),
        }
    }

    fn tag_lines(&self, c: &Change) -> Vec<String> {
        match (&c.old, &c.new) {
            (None, Some(n)) => {
                let o = self.obj(n);
                let mut v = vec![format!("  {} {}", c.name, Self::describe(&o))];
                if o.kind == "commit" {
                    v.push(format!("   {}", self.since(&o.target)));
                }
                v
            }
            (Some(old), None) => vec![format!("  {} {}", c.name, Self::describe(&self.obj(old)))],
            (Some(old), Some(new)) => {
                let (a, b) = (self.obj(old), self.obj(new));
                let kind = if b.annotated { "annotated" } else { "lightweight" };
                let mut v = vec![format!("  {} {}..{} ({kind})", c.name, a.short, b.short)];
                if a.target == b.target {
                    v.push(format!("   re-tagged; still -> {}", Self::target(&b)));
                } else {
                    let count = (a.kind == "commit" && b.kind == "commit")
                        .then(|| {
                            self.git.line([
                                "rev-list",
                                "--count",
                                "--left-right",
                                &format!("{}...{}", a.target, b.target),
                            ])
                        })
                        .flatten()
                        .and_then(|lr| {
                            let (x, y) = lr.split_once('\t')?;
                            Some(match (x, y) {
                                ("0", y) => format!(" (+{y})"),
                                (x, "0") => format!(" (-{x})"),
                                (x, y) => format!(" (-{x}+{y})"),
                            })
                        })
                        .unwrap_or_default();
                    v.push(format!("   MOVED: {} -> {}{count}", Self::target(&a), Self::target(&b)));
                }
                v
            }
            (None, None) => vec![],
        }
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max - 1).collect();
        t.push('…');
        t
    }
}

#[cfg(test)]
mod tests {
    use super::counted;

    #[test]
    fn counted_refs_match_post_receive() {
        for r in [
            "refs/heads/master",
            "refs/notes/commits",
            "refs/remotes/o/x",
            "HEAD",
            "refs/remotes/o/HEAD",
            "x/refs/heads/y",
        ] {
            assert!(counted(r), "{r}");
        }
        for r in ["refs/tags/v1", "refs/pull/1/head", "refs/headsx/y", "xrefs/heads/y", "refs/heads"] {
            assert!(!counted(r), "{r}");
        }
    }
}
