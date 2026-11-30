//! The rust_os shell language, as pure logic: text -> syntax tree ([`parse`]), words -> strings
//! ([`expand`]), plus the pattern matcher ([`glob`]) and integer arithmetic ([`arith`]) they use.
//! Running the tree (processes, pipes, files) is the shell's job (`programs/nostd/bin/sh`).
//!
//! The language is a practical subset of the POSIX shell:
//!
//! ```text
//! list      := and_or { (';' | '&' | newline) and_or }
//! and_or    := pipeline { ('&&' | '||') pipeline }
//! pipeline  := ['!'] command { '|' command }
//! command   := simple | '{' list '}' | '(' list ')' | if | while | until | for | case
//!            | name '()' command
//! simple    := { NAME=word } word { word | redirection }
//! redirection := [n]'<' word | [n]'>' word | [n]'>>' word | [n]'>&' m | '&>' word
//! ```
//!
//! Words support quoting (`'..'`, `".."`, `\x`), `$name`, `${name}`, `${name:-word}` and friends,
//! `$(command)` and backquotes, `$((arithmetic))`, `~`, and `* ? [..]` patterns.
#![no_std]
extern crate alloc;

pub mod arith;
pub mod expand;
pub mod glob;
mod lex;
mod parse;

use alloc::{rc::Rc, string::String, vec::Vec};

pub use expand::{Env, expand_pattern, expand_word, expand_words};
pub use parse::parse;

/// Why a text could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// The text ends inside a quote, a `$(`, or a compound command (`if` without `fi`, ...):
    /// an interactive shell asks for another line.
    Incomplete,
    Syntax(String),
}

/// One piece of a word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// Unquoted text: pattern characters in it are patterns, a leading `~` is the home directory.
    Lit(String),
    /// Text from quotes or after a backslash: taken literally.
    Quoted(String),
    /// `$name`, `${name}` or `${name<op>word}`. `quoted`: inside double quotes (no field
    /// splitting, no patterns).
    Var { name: String, op: Option<(VarOp, Word)>, quoted: bool },
    /// `$(command)` or `` `command` ``: the command's output with trailing newlines removed.
    Cmd { src: String, quoted: bool },
    /// `$((expression))`.
    Arith { src: String, quoted: bool },
}

/// The operators of `${name<op>word}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarOp {
    /// `:-` use `word` if unset or empty.
    Default,
    /// `:=` assign and use `word` if unset or empty.
    Assign,
    /// `:+` use `word` if set and not empty.
    Alt,
    /// `#name`: the length of the value.
    Length,
    /// `%` / `%%`: remove the shortest / longest suffix matching the pattern `word`.
    Suffix { longest: bool },
    /// `#` / `##`: remove the shortest / longest prefix matching the pattern `word`.
    Prefix { longest: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Word {
    pub parts: Vec<Part>,
}

impl Word {
    /// The word's text if it is a single unquoted literal (keywords, `NAME=` prefixes, fds).
    pub fn as_plain(&self) -> Option<&str> {
        match self.parts.as_slice() {
            [Part::Lit(s)] => Some(s),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirKind {
    /// `<`
    In,
    /// `>`
    Out,
    /// `>>`
    Append,
    /// `>&m` / `<&m`: make `fd` a copy of the handle the target names.
    Dup,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redir {
    pub fd: u32,
    pub kind: RedirKind,
    pub target: Word,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Simple { assigns: Vec<(String, Word)>, words: Vec<Word>, redirs: Vec<Redir> },
    /// `{ list; }`
    Group { body: List, redirs: Vec<Redir> },
    /// `( list )`: runs in a copy of the shell.
    Subshell { body: List, redirs: Vec<Redir> },
    /// `if c; then b; elif c; then b; else e; fi`
    If { clauses: Vec<(List, List)>, otherwise: Option<List>, redirs: Vec<Redir> },
    /// `while c; do b; done` (`until`: loop while `c` fails).
    While { until: bool, cond: List, body: List, redirs: Vec<Redir> },
    /// `for v in words; do b; done` (`items: None` = the positional parameters).
    For { var: String, items: Option<Vec<Word>>, body: List, redirs: Vec<Redir> },
    /// `case word in pat|pat) list;; ... esac`
    Case { word: Word, arms: Vec<(Vec<Word>, List)>, redirs: Vec<Redir> },
    /// `name() command`
    Func { name: String, body: Rc<Cmd> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pipeline {
    /// `! pipeline`: invert the exit status.
    pub negate: bool,
    pub cmds: Vec<Cmd>,
}

/// Pipelines joined by `&&` / `||`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndOr {
    pub first: Pipeline,
    /// (`true` for `&&`, `false` for `||`; the pipeline that follows).
    pub rest: Vec<(bool, Pipeline)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub and_or: AndOr,
    /// Ended with `&`.
    pub background: bool,
}

pub type List = Vec<Item>;

/// Is `s` a valid variable name?
pub fn is_name(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|f| f.is_ascii_alphabetic() || f == '_') && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
}


#[cfg(test)]
extern crate std;
#[cfg(test)]
mod tests;
