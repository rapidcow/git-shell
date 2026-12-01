//! `Text::ParseWords::shellwords` as bin/sh used it: whitespace splits,
//! '...' is literal, "..." and bare text take backslash escapes.

/// `None` for an unbalanced quote.
pub fn shellwords(s: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut it = s.chars();
    while let Some(c) = it.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    out.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match it.next()? {
                        '\'' => break,
                        x => cur.push(x),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match it.next()? {
                        '"' => break,
                        '\\' => cur.push(it.next()?),
                        x => cur.push(x),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(x) = it.next() {
                    cur.push(x);
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        out.push(cur);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::shellwords;

    fn w(s: &str) -> Vec<String> {
        shellwords(s).unwrap()
    }

    #[test]
    fn splitting() {
        assert_eq!(w("git-upload-pack 'pub/x.git'"), ["git-upload-pack", "pub/x.git"]);
        assert_eq!(w("  a   b  "), ["a", "b"]);
        assert_eq!(w(r#"describe x "it's \"q\"""#), ["describe", "x", r#"it's "q""#]);
        assert_eq!(w(r"a\ b c"), ["a b", "c"]);
        assert_eq!(w("''"), [""]);
        assert!(w("").is_empty());
        assert!(shellwords("'open").is_none());
    }
}
