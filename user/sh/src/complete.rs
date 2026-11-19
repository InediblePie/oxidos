//! Tab completion: command names for the first word of a command, file names elsewhere.

use crate::exec::Shell;
use alloc::{format, string::String, vec::Vec};
use libsys::abi::FileKind;
use libsys::io;

pub struct Completion {
    /// Character index where the word being completed starts.
    pub start: usize,
    /// What may replace it, sorted, in the form to insert (directories end in `/`).
    pub candidates: Vec<String>,
}

/// Characters that end a word on the command line.
fn breaks(c: char) -> bool {
    matches!(c, ' ' | '\t' | '|' | '&' | ';' | '<' | '>' | '(' | '=')
}

/// Text to insert for a file name: characters the shell would interpret get a backslash.
fn escape(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if matches!(c, ' ' | '\t' | '\'' | '"' | '\\' | '$' | '&' | ';' | '|' | '<' | '>' | '(' | ')' | '*' | '?' | '[' | '#' | '`') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn unescape(word: &str) -> String {
    let mut out = String::new();
    let mut cs = word.chars();
    while let Some(c) = cs.next() {
        out.push(if c == '\\' { cs.next().unwrap_or('\\') } else { c });
    }
    out
}

/// Completions for the word that ends at character index `cursor` of `line`.
pub fn complete(sh: &Shell, line: &str, cursor: usize) -> Completion {
    let chars: Vec<char> = line.chars().take(cursor).collect();
    // The word starts after the last unescaped break character.
    let mut start = 0;
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' {
            i += 2;
            continue;
        }
        if breaks(chars[i]) {
            start = i + 1;
        }
        i += 1;
    }
    let start = start.min(chars.len());
    let word: String = chars[start..].iter().collect();
    let before: String = chars[..start].iter().collect();
    let before = before.trim_end();
    // A command name is expected at the start of the line and after `|`, `;`, `&`, `(`.
    let command = (before.is_empty() || before.ends_with(['|', ';', '&', '('])) && !word.contains('/') && !word.starts_with('~');
    let mut candidates = if command { commands(sh, &word) } else { files(sh, &word, before.ends_with("cd") || before.ends_with("rmdir")) };
    candidates.sort();
    candidates.dedup();
    Completion { start, candidates }
}

fn commands(sh: &Shell, prefix: &str) -> Vec<String> {
    let mut out: Vec<String> = crate::builtins::BUILTINS.iter().map(|b| b.0).filter(|n| n.len() > 1).map(String::from).collect();
    out.extend(sh.aliases.keys().cloned());
    out.extend(sh.funcs.keys().cloned());
    for dir in sh.get("PATH").unwrap_or(crate::DEFAULT_PATH).split(':').filter(|d| !d.is_empty()) {
        if let Ok(entries) = io::list_dir(dir) {
            out.extend(entries.into_iter().filter(|(_, k)| *k != Some(FileKind::Dir)).map(|(n, _)| n));
        }
    }
    out.retain(|n| n.starts_with(prefix));
    out.iter().map(|n| format!("{n} ")).collect()
}

fn files(sh: &Shell, word: &str, dirs_only: bool) -> Vec<String> {
    let word = unescape(word);
    let (dir_part, prefix) = match word.rfind('/') {
        Some(i) => (&word[..=i], &word[i + 1..]),
        None => ("", word.as_str()),
    };
    // `~` and `~/...` are looked up in the home directory but stay as typed.
    let real_dir = match dir_part.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", sh.get("HOME").unwrap_or("/")),
        None if dir_part.is_empty() => ".".into(),
        None => dir_part.into(),
    };
    let Ok(entries) = io::list_dir(&real_dir) else { return Vec::new() };
    let mut out = Vec::new();
    for (name, kind) in entries {
        if !name.starts_with(prefix) || (name.starts_with('.') && !prefix.starts_with('.')) {
            continue;
        }
        // A link may point at a directory: ask.
        let is_dir = match kind {
            Some(FileKind::Dir) => true,
            Some(FileKind::Symlink) => io::stat(&format!("{real_dir}/{name}")).is_ok_and(|s| s.kind == FileKind::Dir as u32),
            _ => false,
        };
        if dirs_only && !is_dir {
            continue;
        }
        out.push(format!("{}{}{}", escape(dir_part), escape(&name), if is_dir { "/" } else { " " }));
    }
    out
}

/// The longest text all candidates start with.
pub fn common_prefix(candidates: &[String]) -> String {
    let Some(first) = candidates.first() else { return String::new() };
    let mut n = first.chars().count();
    for c in &candidates[1..] {
        n = n.min(first.chars().zip(c.chars()).take_while(|(a, b)| a == b).count());
    }
    first.chars().take(n).collect()
}
