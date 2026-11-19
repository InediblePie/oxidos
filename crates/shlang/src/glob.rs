//! Shell patterns: `*` (any run of characters), `?` (one character), `[abc]`, `[a-z]`,
//! `[!abc]`; a backslash makes the next character literal. Used for file-name expansion,
//! `case` and `${name%pattern}`.

use alloc::{string::String, vec, vec::Vec};

/// Does `pat` contain an (unescaped) pattern character?
pub fn has_magic(pat: &str) -> bool {
    let mut cs = pat.chars();
    while let Some(c) = cs.next() {
        match c {
            '\\' => {
                cs.next();
            }
            '*' | '?' | '[' => return true,
            _ => {}
        }
    }
    false
}

/// `s` as a pattern that matches exactly `s`.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A pattern without pattern characters, with its escapes removed.
pub fn unescape(pat: &str) -> String {
    let mut out = String::with_capacity(pat.len());
    let mut cs = pat.chars();
    while let Some(c) = cs.next() {
        out.push(if c == '\\' { cs.next().unwrap_or('\\') } else { c });
    }
    out
}

/// Match a bracket expression starting after `[`; returns (matched, rest of the pattern after
/// `]`), or `None` if there is no closing bracket (the `[` is then an ordinary character).
fn bracket(pat: &[char], c: char) -> Option<(bool, &[char])> {
    let mut i = 0;
    let negate = matches!(pat.first(), Some('!' | '^'));
    if negate {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    loop {
        let mut lo = *pat.get(i)?;
        if lo == ']' && !first {
            return Some((matched != negate, &pat[i + 1..]));
        }
        first = false;
        if lo == '\\' {
            i += 1;
            lo = *pat.get(i)?;
        }
        i += 1;
        if pat.get(i) == Some(&'-') && pat.get(i + 1).is_some_and(|&h| h != ']') {
            let hi = pat[i + 1];
            i += 2;
            matched |= lo <= c && c <= hi;
        } else {
            matched |= lo == c;
        }
    }
}

fn match_chars(pat: &[char], text: &[char]) -> bool {
    match pat.split_first() {
        None => text.is_empty(),
        Some(('*', rest)) => {
            // Collapse runs of `*`, then try every split point.
            if rest.first() == Some(&'*') {
                return match_chars(rest, text);
            }
            (0..=text.len()).any(|n| match_chars(rest, &text[n..]))
        }
        Some(('?', rest)) => !text.is_empty() && match_chars(rest, &text[1..]),
        Some(('[', rest)) => match text.split_first() {
            Some((&c, t)) => match bracket(rest, c) {
                Some((m, after)) => m && match_chars(after, t),
                None => c == '[' && match_chars(rest, t), // no closing bracket: an ordinary character
            },
            None => false,
        },
        Some(('\\', rest)) if !rest.is_empty() => text.first() == Some(&rest[0]) && match_chars(&rest[1..], &text[1..]),
        Some((c, rest)) => text.first() == Some(c) && match_chars(rest, &text[1..]),
    }
}

/// Does the whole of `text` match `pat`?
pub fn matches(pat: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pat.chars().collect(), text.chars().collect());
    match_chars(&p, &t)
}

/// File-name expansion of `pat`: the existing paths that match, sorted. `read_dir` lists the
/// names in a directory (`None` if it cannot be read). Names starting with `.` only match a
/// pattern component that starts with `.`.
pub fn expand(pat: &str, read_dir: &mut dyn FnMut(&str) -> Option<Vec<String>>) -> Vec<String> {
    let absolute = pat.starts_with('/');
    let mut found: Vec<String> = vec![if absolute { "/".into() } else { String::new() }];
    let comps: Vec<&str> = pat.split('/').filter(|c| !c.is_empty()).collect();
    for comp in &comps {
        let mut next = Vec::new();
        for base in &found {
            let join = |name: &str| {
                let mut p = base.clone();
                if !p.is_empty() && !p.ends_with('/') {
                    p.push('/');
                }
                p.push_str(name);
                p
            };
            let dir = if base.is_empty() { "." } else { base.as_str() };
            if !has_magic(comp) {
                let name = unescape(comp);
                // `.` and `..` always exist; other names must be there.
                if name == "." || name == ".." || read_dir(dir).is_some_and(|l| l.contains(&name)) {
                    next.push(join(&name));
                }
                continue;
            }
            let Some(mut names) = read_dir(dir) else { continue };
            names.sort();
            for n in names {
                if (n.starts_with('.') && !comp.starts_with('.')) || !matches(comp, &n) {
                    continue;
                }
                next.push(join(&n));
            }
        }
        found = next;
        if found.is_empty() {
            break;
        }
    }
    if pat.ends_with('/') {
        for p in &mut found {
            p.push('/');
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn stars_and_question_marks() {
        assert!(matches("*.rs", "main.rs"));
        assert!(!matches("*.rs", "main.rc"));
        assert!(matches("a?c", "abc"));
        assert!(!matches("a?c", "ac"));
        assert!(matches("*", ""));
        assert!(matches("a*b*c", "aXXbYYc"));
        assert!(!matches("a*b*c", "aXXbYY"));
        assert!(matches("**", "x"));
    }

    #[test]
    fn brackets() {
        assert!(matches("[abc]x", "bx"));
        assert!(!matches("[abc]x", "dx"));
        assert!(matches("[a-c]x", "bx"));
        assert!(matches("[!a-c]x", "dx"));
        assert!(!matches("[!a-c]x", "ax"));
        assert!(matches("[]]", "]"));
        assert!(matches("x[", "x["), "an unclosed bracket is literal");
        assert!(matches("file[0-9][0-9]", "file42"));
    }

    #[test]
    fn escapes() {
        assert!(matches("a\\*b", "a*b"));
        assert!(!matches("a\\*b", "aXb"));
        assert!(has_magic("a*"));
        assert!(!has_magic("a\\*"));
        assert_eq!(escape("a*b?[c]"), "a\\*b\\?\\[c\\]");
        assert_eq!(unescape("a\\*b"), "a*b");
        assert!(matches(&escape("we[i]rd*"), "we[i]rd*"));
    }

    fn fake_fs(dir: &str) -> Option<Vec<String>> {
        let names: &[&str] = match dir {
            "." => &["Cargo.toml", "src", "README.md", ".git"],
            "src" => &["main.rs", "lib.rs", "bin"],
            "src/bin" => &["a.rs"],
            "/" => &["etc", "bin"],
            "/etc" => &["passwd", "group"],
            _ => return None,
        };
        Some(names.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn pathname_expansion() {
        let mut rd = |d: &str| fake_fs(d);
        assert_eq!(expand("*", &mut rd), ["Cargo.toml", "README.md", "src"]);
        assert_eq!(expand(".*", &mut rd), [".git"]);
        assert_eq!(expand("src/*.rs", &mut rd), ["src/lib.rs", "src/main.rs"]);
        assert_eq!(expand("*/*.rs", &mut rd), ["src/lib.rs", "src/main.rs"]);
        assert_eq!(expand("*/bin/*", &mut rd), ["src/bin/a.rs"]);
        assert_eq!(expand("/etc/p*", &mut rd), ["/etc/passwd"]);
        assert_eq!(expand("/*/group", &mut rd), ["/etc/group"]);
        assert!(expand("nothing*", &mut rd).is_empty());
        assert!(expand("*/nope", &mut rd).is_empty());
    }
}
