//! Text -> tokens. Words keep their structure (quoted and unquoted pieces, expansions) because
//! expansion happens later, when the command runs.

use crate::{ParseError, Part, VarOp, Word, is_name};
use alloc::{string::String, vec::Vec};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tok {
    Word(Word),
    /// `|`
    Pipe,
    /// `||`
    OrIf,
    /// `&&`
    AndIf,
    /// `&`
    Amp,
    /// `;`
    Semi,
    /// `;;`
    DSemi,
    LParen,
    RParen,
    Newline,
    /// A redirection operator with its optional explicit handle number.
    Redir(Option<u32>, RedirOp),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirOp {
    In,
    Out,
    Append,
    /// `>&`
    DupOut,
    /// `<&`
    DupIn,
    /// `&>`: stdout and stderr to a file.
    Both,
}

fn incomplete<T>() -> Result<T, ParseError> {
    Err(ParseError::Incomplete)
}

struct Lexer<'a> {
    cs: &'a [char],
    i: usize,
}

fn is_meta(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '|' | '&' | ';' | '<' | '>' | '(' | ')')
}

fn is_special_param(c: char) -> bool {
    matches!(c, '?' | '!' | '$' | '#' | '@' | '*') || c.is_ascii_digit()
}

fn push_lit(parts: &mut Vec<Part>, c: char, quoted: bool) {
    match (parts.last_mut(), quoted) {
        (Some(Part::Lit(s)), false) | (Some(Part::Quoted(s)), true) => s.push(c),
        (_, false) => parts.push(Part::Lit(String::from(c))),
        (_, true) => parts.push(Part::Quoted(String::from(c))),
    }
}

impl Lexer<'_> {
    fn peek(&self) -> Option<char> {
        self.cs.get(self.i).copied()
    }
    fn peek_at(&self, n: usize) -> Option<char> {
        self.cs.get(self.i + n).copied()
    }

    /// With the cursor just after an opening `(`, return the text up to the matching `)` and
    /// move past it. Quotes and nested parentheses are skipped over.
    fn balanced(&mut self, open: char, close: char) -> Result<String, ParseError> {
        let start = self.i;
        let mut depth = 1;
        while let Some(c) = self.peek() {
            self.i += 1;
            match c {
                '\\' => self.i += 1,
                '\'' => loop {
                    match self.peek() {
                        Some('\'') => {
                            self.i += 1;
                            break;
                        }
                        Some(_) => self.i += 1,
                        None => return incomplete(),
                    }
                },
                '"' => loop {
                    match self.peek() {
                        Some('"') => {
                            self.i += 1;
                            break;
                        }
                        Some('\\') => self.i += 2,
                        Some(_) => self.i += 1,
                        None => return incomplete(),
                    }
                },
                c if c == open => depth += 1,
                c if c == close => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(self.cs[start..self.i - 1].iter().collect());
                    }
                }
                _ => {}
            }
        }
        incomplete()
    }

    /// An expansion starting at `$` (the cursor is on it).
    fn dollar(&mut self, quoted: bool) -> Result<Part, ParseError> {
        self.i += 1;
        match self.peek() {
            Some('(') => {
                self.i += 1;
                let inner = self.balanced('(', ')')?;
                // `$((expr))`: the text between the outer parentheses is itself `(expr)`.
                if let Some(expr) = inner.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
                    if balanced_parens(expr) {
                        return Ok(Part::Arith { src: expr.into(), quoted });
                    }
                }
                Ok(Part::Cmd { src: inner, quoted })
            }
            Some('{') => {
                self.i += 1;
                let inner = self.balanced('{', '}')?;
                braced(&inner, quoted)
            }
            Some(c) if is_special_param(c) => {
                self.i += 1;
                Ok(Part::Var { name: String::from(c), op: None, quoted })
            }
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                let start = self.i;
                while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                    self.i += 1;
                }
                Ok(Part::Var { name: self.cs[start..self.i].iter().collect(), op: None, quoted })
            }
            _ => Ok(if quoted { Part::Quoted("$".into()) } else { Part::Lit("$".into()) }),
        }
    }

    fn backquote(&mut self, quoted: bool) -> Result<Part, ParseError> {
        self.i += 1;
        let mut src = String::new();
        loop {
            match self.peek() {
                Some('`') => {
                    self.i += 1;
                    return Ok(Part::Cmd { src, quoted });
                }
                Some('\\') if matches!(self.peek_at(1), Some('`' | '\\' | '$')) => {
                    src.push(self.peek_at(1).unwrap());
                    self.i += 2;
                }
                Some(c) => {
                    src.push(c);
                    self.i += 1;
                }
                None => return incomplete(),
            }
        }
    }

    /// The inside of double quotes (the cursor is after the opening quote).
    fn double_quoted(&mut self, parts: &mut Vec<Part>) -> Result<(), ParseError> {
        let before = parts.len();
        loop {
            match self.peek() {
                None => return incomplete(),
                Some('"') => {
                    self.i += 1;
                    if parts.len() == before {
                        // `""` contributes an empty quoted piece: the word exists.
                        parts.push(Part::Quoted(String::new()));
                    }
                    return Ok(());
                }
                Some('\\') => match self.peek_at(1) {
                    None => return incomplete(),
                    Some('\n') => self.i += 2,
                    Some(c @ ('$' | '`' | '"' | '\\')) => {
                        push_lit(parts, c, true);
                        self.i += 2;
                    }
                    Some(_) => {
                        push_lit(parts, '\\', true);
                        self.i += 1;
                    }
                },
                Some('$') => {
                    let p = self.dollar(true)?;
                    push_part(parts, p);
                }
                Some('`') => {
                    let p = self.backquote(true)?;
                    parts.push(p);
                }
                Some(c) => {
                    push_lit(parts, c, true);
                    self.i += 1;
                }
            }
        }
    }

    /// A word. `whole`: read to the end of the input (the word of `${x:-word}`), otherwise stop
    /// at white space and operators.
    fn word(&mut self, whole: bool) -> Result<Word, ParseError> {
        let mut parts = Vec::new();
        while let Some(c) = self.peek() {
            if !whole && is_meta(c) {
                break;
            }
            match c {
                '\'' => {
                    self.i += 1;
                    let start = self.i;
                    while self.peek().is_some_and(|c| c != '\'') {
                        self.i += 1;
                    }
                    if self.peek().is_none() {
                        return incomplete();
                    }
                    parts.push(Part::Quoted(self.cs[start..self.i].iter().collect()));
                    self.i += 1;
                }
                '"' => {
                    self.i += 1;
                    self.double_quoted(&mut parts)?;
                }
                '\\' => match self.peek_at(1) {
                    None => return incomplete(),
                    Some('\n') => self.i += 2,
                    Some(c) => {
                        push_lit(&mut parts, c, true);
                        self.i += 2;
                    }
                },
                '$' => {
                    let p = self.dollar(false)?;
                    push_part(&mut parts, p);
                }
                '`' => {
                    let p = self.backquote(false)?;
                    parts.push(p);
                }
                c => {
                    push_lit(&mut parts, c, false);
                    self.i += 1;
                }
            }
        }
        Ok(Word { parts })
    }
}

/// Append `p`, merging adjacent literals of the same kind.
fn push_part(parts: &mut Vec<Part>, p: Part) {
    match (parts.last_mut(), &p) {
        (Some(Part::Lit(a)), Part::Lit(b)) | (Some(Part::Quoted(a)), Part::Quoted(b)) => a.push_str(b),
        _ => parts.push(p),
    }
}

fn balanced_parens(s: &str) -> bool {
    let mut depth = 0i32;
    for c in s.chars() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

/// The inside of `${...}`.
fn braced(inner: &str, quoted: bool) -> Result<Part, ParseError> {
    let bad = || ParseError::Syntax(alloc::format!("bad substitution: ${{{inner}}}"));
    if let Some(name) = inner.strip_prefix('#') {
        if is_name(name) || (name.chars().count() == 1 && name.chars().all(is_special_param)) {
            return Ok(Part::Var { name: name.into(), op: Some((VarOp::Length, Word::default())), quoted });
        }
    }
    let first = inner.chars().next().ok_or_else(bad)?;
    let name_len = if is_special_param(first) {
        first.len_utf8()
    } else {
        inner.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(inner.len())
    };
    let (name, rest) = inner.split_at(name_len);
    if name.is_empty() || !(is_name(name) || is_special_param(first)) {
        return Err(bad());
    }
    if rest.is_empty() {
        return Ok(Part::Var { name: name.into(), op: None, quoted });
    }
    let (op, arg) = if let Some(a) = rest.strip_prefix(":-").or_else(|| rest.strip_prefix('-')) {
        (VarOp::Default, a)
    } else if let Some(a) = rest.strip_prefix(":=").or_else(|| rest.strip_prefix('=')) {
        (VarOp::Assign, a)
    } else if let Some(a) = rest.strip_prefix(":+").or_else(|| rest.strip_prefix('+')) {
        (VarOp::Alt, a)
    } else if let Some(a) = rest.strip_prefix("%%") {
        (VarOp::Suffix { longest: true }, a)
    } else if let Some(a) = rest.strip_prefix('%') {
        (VarOp::Suffix { longest: false }, a)
    } else if let Some(a) = rest.strip_prefix("##") {
        (VarOp::Prefix { longest: true }, a)
    } else if let Some(a) = rest.strip_prefix('#') {
        (VarOp::Prefix { longest: false }, a)
    } else {
        return Err(bad());
    };
    let cs: Vec<char> = arg.chars().collect();
    let word = Lexer { cs: &cs, i: 0 }.word(true)?;
    Ok(Part::Var { name: name.into(), op: Some((op, word)), quoted })
}

pub fn tokenize(src: &str) -> Result<Vec<Tok>, ParseError> {
    let cs: Vec<char> = src.chars().collect();
    let mut lx = Lexer { cs: &cs, i: 0 };
    let mut toks = Vec::new();
    // `2>file`: digits directly before a redirection operator are its handle number.
    let mut fd = None;
    while let Some(c) = lx.peek() {
        let next = lx.peek_at(1);
        let (tok, len) = match c {
            ' ' | '\t' | '\r' => {
                lx.i += 1;
                continue;
            }
            '\\' if next == Some('\n') => {
                lx.i += 2;
                continue;
            }
            '\\' if next.is_none() => return incomplete(),
            '#' => {
                while lx.peek().is_some_and(|c| c != '\n') {
                    lx.i += 1;
                }
                continue;
            }
            '\n' => (Tok::Newline, 1),
            '|' if next == Some('|') => (Tok::OrIf, 2),
            '|' => (Tok::Pipe, 1),
            '&' if next == Some('&') => (Tok::AndIf, 2),
            '&' if next == Some('>') => (Tok::Redir(None, RedirOp::Both), 2),
            '&' => (Tok::Amp, 1),
            ';' if next == Some(';') => (Tok::DSemi, 2),
            ';' => (Tok::Semi, 1),
            '(' => (Tok::LParen, 1),
            ')' => (Tok::RParen, 1),
            '<' if next == Some('&') => (Tok::Redir(None, RedirOp::DupIn), 2),
            '<' => (Tok::Redir(None, RedirOp::In), 1),
            '>' if next == Some('>') => (Tok::Redir(None, RedirOp::Append), 2),
            '>' if next == Some('&') => (Tok::Redir(None, RedirOp::DupOut), 2),
            '>' => (Tok::Redir(None, RedirOp::Out), 1),
            _ => {
                let w = lx.word(false)?;
                if let (Some(n), Some('<' | '>')) = (w.as_plain().and_then(|s| s.parse::<u32>().ok()), lx.peek()) {
                    fd = Some(n);
                } else {
                    toks.push(Tok::Word(w));
                }
                continue;
            }
        };
        lx.i += len;
        toks.push(match tok {
            Tok::Redir(None, op) => Tok::Redir(fd.take(), op),
            t => t,
        });
    }
    Ok(toks)
}
