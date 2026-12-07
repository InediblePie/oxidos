//! Syntax highlighting: a small lexer per language that colours one line at a time.
//!
//! A line is lexed from the state the previous line ended in (inside a block comment, inside a
//! string that continues), so the editor can re-lex from any line and cache the states.

/// What a character is, for colouring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Normal,
    Keyword,
    Type,
    Function,
    Macro,
    String,
    Char,
    Number,
    Comment,
    DocComment,
    Lifetime,
    Attribute,
    Constant,
}

/// Where a line starts: what the previous line left open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LexState {
    #[default]
    Normal,
    /// Inside `/* */` comments nested `depth` deep (`doc`: it began as `/**` or `/*!`).
    Block { depth: u32, doc: bool },
    /// Inside a `"..."` string that runs over the end of the line.
    Str,
    /// Inside a raw string closed by `"` and this many `#`.
    RawStr(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Plain,
    Rust,
}

impl Language {
    /// By file extension.
    pub fn from_path(path: &str) -> Language {
        match path.rsplit_once('.') {
            Some((stem, "rs")) if !stem.is_empty() && !stem.ends_with('/') => Language::Rust,
            _ => Language::Plain,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Language::Plain => "Plain text",
            Language::Rust => "Rust",
        }
    }

    /// Colour one line: `out` gets one [`Kind`] per character of `line`; `state` goes in as the
    /// state at the start of the line and leaves as the state at its end.
    pub fn highlight_line(self, line: &[char], state: &mut LexState, out: &mut Vec<Kind>) {
        out.clear();
        out.resize(line.len(), Kind::Normal);
        match self {
            Language::Plain => *state = LexState::Normal,
            Language::Rust => rust_line(line, state, out),
        }
    }
}

const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "fn", "for", "if", "impl", "in", "let", "loop", "match",
    "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "type", "union", "unsafe", "use", "where", "while",
    "yield",
];
const PRIMITIVES: &[&str] = &[
    "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128", "isize", "f32", "f64",
];
const CONSTANTS: &[&str] = &["true", "false"];

fn is_ident_start(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}

fn is_ident(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

fn paint(out: &mut [Kind], from: usize, to: usize, k: Kind) {
    let to = to.min(out.len());
    for slot in &mut out[from..to] {
        *slot = k;
    }
}

/// End (exclusive) of a `"` string body starting at `i`, and whether the closing quote was found.
fn string_end(line: &[char], mut i: usize) -> (usize, bool) {
    while i < line.len() {
        match line[i] {
            '\\' => i += 2,
            '"' => return (i + 1, true),
            _ => i += 1,
        }
    }
    (line.len(), false)
}

/// End of a raw string body starting at `i` closed by `"` + `hashes` `#`.
fn raw_end(line: &[char], mut i: usize, hashes: u8) -> (usize, bool) {
    while i < line.len() {
        if line[i] == '"' && line[i + 1..].iter().take(hashes as usize).filter(|&&c| c == '#').count() == hashes as usize && line.len() - (i + 1) >= hashes as usize {
            return (i + 1 + hashes as usize, true);
        }
        i += 1;
    }
    (line.len(), false)
}

/// End of a block comment body from `i` at `depth`; returns (end, depth after).
fn block_end(line: &[char], mut i: usize, mut depth: u32) -> (usize, u32) {
    while i < line.len() {
        if line[i] == '/' && line.get(i + 1) == Some(&'*') {
            depth += 1;
            i += 2;
        } else if line[i] == '*' && line.get(i + 1) == Some(&'/') {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return (i, 0);
            }
        } else {
            i += 1;
        }
    }
    (line.len(), depth)
}

/// If `line[i..]` starts a raw string (`r"`, `r#"`, `br##"`...) after the prefix at `i`, the
/// index of the first body character and the number of hashes.
fn raw_start(line: &[char], mut i: usize) -> Option<(usize, u8)> {
    let mut hashes = 0u8;
    while line.get(i) == Some(&'#') {
        hashes = hashes.checked_add(1)?;
        i += 1;
    }
    (line.get(i) == Some(&'"')).then_some((i + 1, hashes))
}

fn rust_line(line: &[char], state: &mut LexState, out: &mut Vec<Kind>) {
    let n = line.len();
    let mut i = 0;
    let mut prev_word = String::new(); // the identifier before this token, for `fn name`
    loop {
        // Finish what the previous line left open.
        match *state {
            LexState::Normal => {}
            LexState::Block { depth, doc } => {
                let (end, d) = block_end(line, i, depth);
                paint(out, i, end, if doc { Kind::DocComment } else { Kind::Comment });
                *state = if d == 0 { LexState::Normal } else { LexState::Block { depth: d, doc } };
                i = end;
                if d != 0 {
                    return;
                }
            }
            LexState::Str => {
                let (end, closed) = string_end(line, i);
                paint(out, i, end, Kind::String);
                i = end;
                if !closed {
                    return;
                }
                *state = LexState::Normal;
            }
            LexState::RawStr(h) => {
                let (end, closed) = raw_end(line, i, h);
                paint(out, i, end, Kind::String);
                i = end;
                if !closed {
                    return;
                }
                *state = LexState::Normal;
            }
        }
        break;
    }
    while i < n {
        let c = line[i];
        let next = line.get(i + 1).copied();
        match c {
            '/' if next == Some('/') => {
                let doc = (line.get(i + 2) == Some(&'/') && line.get(i + 3) != Some(&'/')) || line.get(i + 2) == Some(&'!');
                paint(out, i, n, if doc { Kind::DocComment } else { Kind::Comment });
                return;
            }
            '/' if next == Some('*') => {
                let doc = (line.get(i + 2) == Some(&'*') && !matches!(line.get(i + 3), Some('*') | Some('/'))) || line.get(i + 2) == Some(&'!');
                let (end, d) = block_end(line, i + 2, 1);
                paint(out, i, end, if doc { Kind::DocComment } else { Kind::Comment });
                if d != 0 {
                    *state = LexState::Block { depth: d, doc };
                    return;
                }
                i = end;
            }
            '"' => {
                let (end, closed) = string_end(line, i + 1);
                paint(out, i, end, Kind::String);
                if !closed {
                    *state = LexState::Str;
                    return;
                }
                i = end;
            }
            '\'' => {
                // A character literal (`'a'`, `'\n'`, `'\u{1F600}'`) or a lifetime (`'a`, `'static`).
                let end = if next == Some('\\') {
                    line.get(i + 3..).and_then(|r| r.iter().position(|&c| c == '\'')).map(|p| i + 3 + p + 1)
                } else if line.get(i + 2) == Some(&'\'') && next.is_some() {
                    Some(i + 3)
                } else {
                    None
                };
                match end {
                    Some(e) => {
                        paint(out, i, e, Kind::Char);
                        i = e;
                    }
                    None if next.is_some_and(is_ident_start) => {
                        let mut e = i + 1;
                        while e < n && is_ident(line[e]) {
                            e += 1;
                        }
                        paint(out, i, e, Kind::Lifetime);
                        i = e;
                    }
                    None => i += 1,
                }
            }
            '#' if next == Some('[') || (next == Some('!') && line.get(i + 2) == Some(&'[')) => {
                let mut depth = 0;
                let mut e = i;
                while e < n {
                    match line[e] {
                        '[' => depth += 1,
                        ']' => {
                            depth -= 1;
                            if depth == 0 {
                                e += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                    e += 1;
                }
                paint(out, i, e, Kind::Attribute);
                i = e;
            }
            c if c.is_ascii_digit() => {
                let mut e = i + 1;
                let hex = c == '0' && matches!(next, Some('x') | Some('X'));
                while e < n {
                    let d = line[e];
                    let exp_sign = (d == '+' || d == '-') && !hex && matches!(line[e - 1], 'e' | 'E') && line.get(e + 1).is_some_and(|x| x.is_ascii_digit());
                    let frac = d == '.' && line.get(e + 1).is_some_and(|x| x.is_ascii_digit()) && !line[i..e].contains(&'.');
                    if d.is_alphanumeric() || d == '_' || exp_sign || frac {
                        e += 1;
                    } else {
                        break;
                    }
                }
                // `1.` (a float with nothing after the point) but not `1..2` or `1.max(2)`.
                if e < n && line[e] == '.' && line.get(e + 1).is_none_or(|&x| x != '.' && !is_ident_start(x)) && !line[i..e].contains(&'.') {
                    e += 1;
                }
                paint(out, i, e, Kind::Number);
                i = e;
            }
            c if is_ident_start(c) => {
                let mut e = i + 1;
                while e < n && is_ident(line[e]) {
                    e += 1;
                }
                let word: String = line[i..e].iter().collect();
                // String prefixes: r"..", r#".."#, b"..", br"..", b'x', c"..".
                if matches!(word.as_str(), "r" | "br" | "cr") {
                    if let Some((body, hashes)) = raw_start(line, e) {
                        let (end, closed) = raw_end(line, body, hashes);
                        paint(out, i, end, Kind::String);
                        if !closed {
                            *state = LexState::RawStr(hashes);
                            return;
                        }
                        i = end;
                        prev_word.clear();
                        continue;
                    }
                }
                if matches!(word.as_str(), "b" | "c") && line.get(e) == Some(&'"') {
                    let (end, closed) = string_end(line, e + 1);
                    paint(out, i, end, Kind::String);
                    if !closed {
                        *state = LexState::Str;
                        return;
                    }
                    i = end;
                    prev_word.clear();
                    continue;
                }
                if word == "b" && line.get(e) == Some(&'\'') {
                    let close = if line.get(e + 1) == Some(&'\\') { line.get(e + 3..).and_then(|r| r.iter().position(|&c| c == '\'')).map(|p| e + 3 + p + 1) } else { (line.get(e + 2) == Some(&'\'')).then_some(e + 3) };
                    if let Some(end) = close {
                        paint(out, i, end, Kind::Char);
                        i = end;
                        prev_word.clear();
                        continue;
                    }
                }
                let mut j = e;
                while j < n && line[j] == ' ' {
                    j += 1;
                }
                let after = line.get(j).copied();
                let kind = if KEYWORDS.contains(&word.as_str()) {
                    Kind::Keyword
                } else if CONSTANTS.contains(&word.as_str()) {
                    Kind::Constant
                } else if PRIMITIVES.contains(&word.as_str()) {
                    Kind::Type
                } else if after == Some('!') && line.get(j + 1) != Some(&'=') {
                    Kind::Macro
                } else if after == Some('(') || prev_word == "fn" {
                    Kind::Function
                } else if word.chars().next().is_some_and(char::is_uppercase) {
                    Kind::Type
                } else {
                    Kind::Normal
                };
                paint(out, i, e, kind);
                prev_word = word;
                i = e;
                continue;
            }
            _ => i += 1,
        }
        if !c.is_whitespace() {
            prev_word.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Kind::{Attribute, Char, Comment, Constant, DocComment, Function, Keyword, Lifetime, Macro, Normal, Number, Type};

    fn lex(src: &str) -> Vec<(String, Kind)> {
        let mut state = LexState::Normal;
        let mut out = Vec::new();
        group(src, &mut state, &mut out)
    }

    fn group(src: &str, state: &mut LexState, kinds: &mut Vec<Kind>) -> Vec<(String, Kind)> {
        let line: Vec<char> = src.chars().collect();
        Language::Rust.highlight_line(&line, state, kinds);
        let mut runs: Vec<(String, Kind)> = Vec::new();
        for (c, &k) in line.iter().zip(kinds.iter()) {
            match runs.last_mut() {
                Some((s, rk)) if *rk == k => s.push(*c),
                _ => runs.push((c.to_string(), k)),
            }
        }
        runs
    }

    fn only(runs: &[(String, Kind)], kind: Kind) -> Vec<&str> {
        runs.iter().filter(|(_, k)| *k == kind).map(|(s, _)| s.as_str()).collect()
    }

    #[test]
    fn language_by_extension() {
        assert_eq!(Language::from_path("src/main.rs"), Language::Rust);
        assert_eq!(Language::from_path("main.rs"), Language::Rust);
        assert_eq!(Language::from_path("notes.txt"), Language::Plain);
        assert_eq!(Language::from_path("Makefile"), Language::Plain);
        assert_eq!(Language::from_path(".rs"), Language::Plain);
    }

    #[test]
    fn function_signature() {
        let r = lex("pub fn add(a: u32, b: &str) -> Vec<i64> {");
        assert_eq!(only(&r, Keyword), vec!["pub", "fn"]);
        assert_eq!(only(&r, Function), vec!["add"]);
        assert_eq!(only(&r, Type), vec!["u32", "str", "Vec", "i64"]);
    }

    #[test]
    fn fn_name_before_generics() {
        assert_eq!(only(&lex("fn id<T>(t: T) -> T"), Function), vec!["id"]);
    }

    #[test]
    fn macros_and_not_equals() {
        let r = lex("println!(\"x\"); if a != b {}");
        assert_eq!(only(&r, Macro), vec!["println"]);
        assert_eq!(only(&r, Keyword), vec!["if"]);
        assert!(!r.iter().any(|(s, k)| s == "a" && *k == Macro));
    }

    #[test]
    fn strings_with_escapes() {
        let r = lex(r#"let s = "a\"b"; let t = 1;"#);
        assert_eq!(only(&r, Kind::String), vec![r#""a\"b""#]);
        assert_eq!(only(&r, Number), vec!["1"]);
    }

    #[test]
    fn string_continues_over_lines() {
        let mut st = LexState::Normal;
        let mut k = Vec::new();
        let a = group("let s = \"abc", &mut st, &mut k);
        assert_eq!(st, LexState::Str);
        assert_eq!(only(&a, Kind::String), vec!["\"abc"]);
        let b = group("def\" + x;", &mut st, &mut k);
        assert_eq!(st, LexState::Normal);
        assert_eq!(only(&b, Kind::String), vec!["def\""]);
    }

    #[test]
    fn raw_strings() {
        let r = lex(r###"let s = r#"a"b"#; let t = 2;"###);
        assert_eq!(only(&r, Kind::String), vec![r###"r#"a"b"#"###]);
        assert_eq!(only(&r, Number), vec!["2"]);
        let mut st = LexState::Normal;
        let mut k = Vec::new();
        group("let s = r##\"one", &mut st, &mut k);
        assert_eq!(st, LexState::RawStr(2));
        group("two\"# still\"## ;", &mut st, &mut k);
        assert_eq!(st, LexState::Normal);
    }

    #[test]
    fn comments() {
        let r = lex("let a = 1; // note");
        assert_eq!(only(&r, Comment), vec!["// note"]);
        assert_eq!(only(&lex("/// docs"), DocComment), vec!["/// docs"]);
        assert_eq!(only(&lex("//! inner"), DocComment), vec!["//! inner"]);
        assert_eq!(only(&lex("//// not doc"), Comment), vec!["//// not doc"]);
        // A `//` inside a string is not a comment.
        assert!(only(&lex("\"http://x\""), Comment).is_empty());
    }

    #[test]
    fn nested_block_comments_across_lines() {
        let mut st = LexState::Normal;
        let mut k = Vec::new();
        group("a /* x /* y", &mut st, &mut k);
        assert_eq!(st, LexState::Block { depth: 2, doc: false });
        group("still */ in", &mut st, &mut k);
        assert_eq!(st, LexState::Block { depth: 1, doc: false });
        let r = group("end */ let", &mut st, &mut k);
        assert_eq!(st, LexState::Normal);
        assert_eq!(only(&r, Comment), vec!["end */"]);
        assert_eq!(only(&r, Keyword), vec!["let"]);
        assert_eq!(only(&lex("/** doc */"), DocComment).len(), 1);
        assert_eq!(only(&lex("/**/ x"), Comment), vec!["/**/"]);
    }

    #[test]
    fn chars_and_lifetimes() {
        let r = lex("fn f<'a>(x: &'a str) -> char { 'x' } let n = '\\n'; let q = '\\'';");
        assert_eq!(only(&r, Lifetime), vec!["'a", "'a"]);
        assert_eq!(only(&r, Char), vec!["'x'", "'\\n'", "'\\''"]);
        assert_eq!(only(&lex("&'static str"), Lifetime), vec!["'static"]);
        assert_eq!(only(&lex("b'a' b\"hi\""), Char), vec!["b'a'"]);
        assert_eq!(only(&lex("b'a' b\"hi\""), Kind::String), vec!["b\"hi\""]);
    }

    #[test]
    fn numbers() {
        assert_eq!(only(&lex("0xFF_u8 + 1_000 + 3.14e-2f32 + 7"), Number), vec!["0xFF_u8", "1_000", "3.14e-2f32", "7"]);
        // Ranges and method calls on integers keep the dot out of the number.
        assert_eq!(only(&lex("0..10"), Number), vec!["0", "10"]);
        assert_eq!(only(&lex("1.max(2)"), Number), vec!["1", "2"]);
        assert_eq!(only(&lex("x = 2."), Number), vec!["2."]);
        assert!(only(&lex("let v1 = a2;"), Number).is_empty());
    }

    #[test]
    fn attributes() {
        let r = lex("#[derive(Debug, Clone)] struct S;");
        assert_eq!(only(&r, Attribute), vec!["#[derive(Debug, Clone)]"]);
        assert_eq!(only(&lex("#![allow(dead_code)]"), Attribute), vec!["#![allow(dead_code)]"]);
        assert_eq!(only(&lex("#[a[0]] x"), Attribute), vec!["#[a[0]]"]);
    }

    #[test]
    fn constants_types_and_self() {
        let r = lex("Some(true) => self.x, None, Self::new()");
        assert_eq!(only(&r, Constant), vec!["true"]);
        assert_eq!(only(&r, Keyword), vec!["self", "Self"]);
        assert!(only(&r, Type).contains(&"None"));
        assert_eq!(only(&r, Function), vec!["Some", "new"]);
    }

    #[test]
    fn plain_has_no_colours() {
        let mut st = LexState::Block { depth: 1, doc: false };
        let mut k = Vec::new();
        Language::Plain.highlight_line(&['f', 'n'], &mut st, &mut k);
        assert_eq!(k, vec![Normal, Normal]);
        assert_eq!(st, LexState::Normal);
    }

    #[test]
    fn unicode_does_not_panic() {
        let r = lex("let ünï = \"héllo→\"; // ✓");
        assert_eq!(only(&r, Kind::String), vec!["\"héllo→\""]);
        lex("'é' '→ x");
    }

    #[test]
    fn truncated_input_does_not_panic() {
        for s in ["'", "'\\", "\"\\", "r#", "r#\"", "b'", "#[", "0x", "1e", "1e+", "/*", "x!", "'a", "\\"] {
            lex(s);
        }
    }
}
