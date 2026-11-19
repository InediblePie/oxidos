//! Word expansion: tilde, parameters, command substitution, arithmetic, field splitting and
//! file-name patterns, in that order, as in the POSIX shell.

use crate::{Part, VarOp, Word, arith, glob};
use alloc::{format, string::String, vec::Vec};

/// What expansion needs from the shell.
pub trait Env {
    /// Value of a variable or special parameter (`?`, `!`, `$`, `#`, `0`..`9`); `None` if unset.
    fn var(&self, name: &str) -> Option<String>;
    fn set_var(&mut self, name: &str, value: &str);
    /// The positional parameters (`$@`).
    fn positional(&self) -> Vec<String>;
    /// Run `src` and return what it wrote to its standard output.
    fn command_output(&mut self, src: &str) -> String;
    /// Home directory of `user` (empty = the current user).
    fn home(&self, user: &str) -> Option<String>;
    /// Names in a directory, for file-name patterns (`None` if it cannot be read).
    fn read_dir(&self, path: &str) -> Option<Vec<String>>;
}

/// A field being built: characters with a flag saying "literal" (from quotes: not a pattern
/// character, not a field separator).
#[derive(Default)]
struct Fields {
    done: Vec<Vec<(char, bool)>>,
    cur: Option<Vec<(char, bool)>>,
}

impl Fields {
    fn push_str(&mut self, s: &str, literal: bool) {
        self.cur.get_or_insert_with(Vec::new).extend(s.chars().map(|c| (c, literal)));
    }
    fn end_field(&mut self) {
        if let Some(f) = self.cur.take() {
            self.done.push(f);
        }
    }
    /// Unquoted expansion result: split at white space.
    fn push_split(&mut self, s: &str) {
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == ' ' || c == '\t' || c == '\n' {
                self.end_field();
            } else {
                self.cur.get_or_insert_with(Vec::new).push((c, false));
            }
        }
    }
}

fn tilde(text: &str, env: &dyn Env) -> Option<(String, usize)> {
    let rest = text.strip_prefix('~')?;
    let end = rest.find('/').unwrap_or(rest.len());
    let user = &rest[..end];
    if !user.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.') {
        return None;
    }
    Some((env.home(user)?, 1 + end))
}

/// The value of a `Part::Var`, before splitting (`None`: the parameter expands to nothing at
/// all, like an unset variable).
fn var_value(name: &str, op: &Option<(VarOp, Word)>, env: &mut dyn Env) -> Result<Option<String>, String> {
    let base = match name {
        "@" | "*" => Some(env.positional().join(" ")),
        _ => env.var(name),
    };
    let Some((op, word)) = op else { return Ok(base) };
    let empty = base.as_deref().is_none_or(str::is_empty);
    Ok(match op {
        VarOp::Default => {
            if empty {
                Some(expand_word(word, env)?)
            } else {
                base
            }
        }
        VarOp::Assign => {
            if empty {
                let v = expand_word(word, env)?;
                env.set_var(name, &v);
                Some(v)
            } else {
                base
            }
        }
        VarOp::Alt => {
            if empty {
                None
            } else {
                Some(expand_word(word, env)?)
            }
        }
        VarOp::Length => Some(format!("{}", base.unwrap_or_default().chars().count())),
        VarOp::Suffix { longest } => {
            let v = base.unwrap_or_default();
            let pat = expand_pattern(word, env)?;
            // Candidate suffixes start at each character boundary; the shortest is the last.
            let mut starts: Vec<usize> = v.char_indices().map(|(i, _)| i).collect();
            starts.push(v.len());
            if !*longest {
                starts.reverse();
            }
            let cut = starts.into_iter().find(|&i| glob::matches(&pat, &v[i..]));
            Some(cut.map_or(v.clone(), |i| v[..i].into()))
        }
        VarOp::Prefix { longest } => {
            let v = base.unwrap_or_default();
            let pat = expand_pattern(word, env)?;
            let mut ends: Vec<usize> = v.char_indices().map(|(i, _)| i).collect();
            ends.push(v.len());
            if *longest {
                ends.reverse();
            }
            let cut = ends.into_iter().find(|&i| glob::matches(&pat, &v[..i]));
            Some(cut.map_or(v.clone(), |i| v[i..].into()))
        }
    })
}

fn substitute(src: &str, env: &mut dyn Env) -> String {
    let mut out = env.command_output(src);
    while out.ends_with('\n') {
        out.pop();
    }
    out
}

fn arithmetic(src: &str, env: &mut dyn Env) -> Result<String, String> {
    let v = arith::eval(src, &|n| env.var(n)).map_err(|e| format!("arithmetic: {e}: {src}"))?;
    Ok(format!("{v}"))
}

fn expand_into(word: &Word, env: &mut dyn Env, f: &mut Fields) -> Result<(), String> {
    for (i, part) in word.parts.iter().enumerate() {
        match part {
            Part::Lit(s) => {
                let mut rest = s.as_str();
                if i == 0 {
                    if let Some((home, used)) = tilde(s, env) {
                        f.push_str(&home, true);
                        rest = &s[used..];
                    }
                }
                f.push_str(rest, false);
            }
            Part::Quoted(s) => f.push_str(s, true),
            Part::Var { name, op, quoted } => {
                if name == "@" && op.is_none() && *quoted {
                    // "$@": one field per positional parameter.
                    let args = env.positional();
                    for (n, a) in args.iter().enumerate() {
                        if n > 0 {
                            f.end_field();
                        }
                        f.push_str(a, true);
                    }
                    continue;
                }
                match (var_value(name, op, env)?, quoted) {
                    (Some(v), true) => f.push_str(&v, true),
                    (None, true) => f.push_str("", true),
                    (Some(v), false) => f.push_split(&v),
                    (None, false) => {}
                }
            }
            Part::Cmd { src, quoted } => {
                let out = substitute(src, env);
                if *quoted { f.push_str(&out, true) } else { f.push_split(&out) }
            }
            Part::Arith { src, quoted } => {
                let v = arithmetic(src, env)?;
                f.push_str(&v, *quoted);
            }
        }
    }
    Ok(())
}

/// Expand command words into arguments: every expansion, then field splitting and file names.
/// A pattern that matches nothing stays as it is.
pub fn expand_words(words: &[Word], env: &mut dyn Env) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for w in words {
        let mut f = Fields::default();
        expand_into(w, env, &mut f)?;
        f.end_field();
        for field in f.done {
            let plain: String = field.iter().map(|&(c, _)| c).collect();
            if field.iter().any(|&(c, lit)| !lit && matches!(c, '*' | '?' | '[')) {
                let mut pat = String::new();
                for &(c, lit) in &field {
                    if lit && matches!(c, '*' | '?' | '[' | ']' | '\\') {
                        pat.push('\\');
                    }
                    pat.push(c);
                }
                let found = glob::expand(&pat, &mut |d| env.read_dir(d));
                if !found.is_empty() {
                    out.extend(found);
                    continue;
                }
            }
            out.push(plain);
        }
    }
    Ok(out)
}

/// Expand a word into exactly one string: no field splitting, no file names (assignment
/// values, redirection targets, the word of `case`).
pub fn expand_word(word: &Word, env: &mut dyn Env) -> Result<String, String> {
    Ok(expand_single(word, env)?.into_iter().map(|(c, _)| c).collect())
}

/// Expand a word into a pattern for [`glob::matches`]: quoted characters match themselves.
pub fn expand_pattern(word: &Word, env: &mut dyn Env) -> Result<String, String> {
    let mut pat = String::new();
    for (c, lit) in expand_single(word, env)? {
        if lit && matches!(c, '*' | '?' | '[' | ']' | '\\') {
            pat.push('\\');
        }
        pat.push(c);
    }
    Ok(pat)
}

fn expand_single(word: &Word, env: &mut dyn Env) -> Result<Vec<(char, bool)>, String> {
    let mut out: Vec<(char, bool)> = Vec::new();
    for (i, part) in word.parts.iter().enumerate() {
        let mut push = |s: &str, lit: bool| out.extend(s.chars().map(|c| (c, lit)));
        match part {
            Part::Lit(s) => match tilde(s, env).filter(|_| i == 0) {
                Some((home, used)) => {
                    push(&home, true);
                    push(&s[used..], false);
                }
                None => push(s, false),
            },
            Part::Quoted(s) => push(s, true),
            Part::Var { name, op, quoted } => push(&var_value(name, op, env)?.unwrap_or_default(), *quoted),
            Part::Cmd { src, quoted } => push(&substitute(src, env), *quoted),
            Part::Arith { src, .. } => push(&arithmetic(src, env)?, true),
        }
    }
    Ok(out)
}
