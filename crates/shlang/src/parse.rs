//! Tokens -> syntax tree (recursive descent over the grammar in the crate documentation).

use crate::lex::{RedirOp, Tok, tokenize};
use crate::{AndOr, Cmd, Item, List, ParseError, Part, Pipeline, Redir, RedirKind, Word, is_name};
use alloc::{format, rc::Rc, string::String, vec, vec::Vec};

/// Parse a complete script or command line.
pub fn parse(src: &str) -> Result<List, ParseError> {
    let toks = tokenize(src)?;
    let mut p = Parser { toks: &toks, i: 0 };
    let list = p.list(&[])?;
    match p.peek() {
        None => Ok(list),
        Some(t) => Err(syntax(format!("unexpected {}", describe(t)))),
    }
}

fn syntax<T: Into<String>>(m: T) -> ParseError {
    ParseError::Syntax(m.into())
}

fn describe(t: &Tok) -> String {
    match t {
        Tok::Word(w) => match w.as_plain() {
            Some(s) => format!("'{s}'"),
            None => "word".into(),
        },
        Tok::Pipe => "'|'".into(),
        Tok::OrIf => "'||'".into(),
        Tok::AndIf => "'&&'".into(),
        Tok::Amp => "'&'".into(),
        Tok::Semi => "';'".into(),
        Tok::DSemi => "';;'".into(),
        Tok::LParen => "'('".into(),
        Tok::RParen => "')'".into(),
        Tok::Newline => "end of line".into(),
        Tok::Redir(..) => "redirection".into(),
    }
}

/// Words that end a list when they stand where a command would start.
const CLOSERS: [&str; 8] = ["then", "elif", "else", "fi", "do", "done", "esac", "}"];

struct Parser<'a> {
    toks: &'a [Tok],
    i: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.i)
    }

    /// The next token if it is a plain (unquoted) word, e.g. a keyword.
    fn peek_word(&self) -> Option<&str> {
        match self.peek() {
            Some(Tok::Word(w)) => w.as_plain(),
            _ => None,
        }
    }

    fn skip_newlines(&mut self) {
        while matches!(self.peek(), Some(Tok::Newline)) {
            self.i += 1;
        }
    }

    /// Consume the keyword `kw` or fail (`Incomplete` at the end of the input).
    fn expect(&mut self, kw: &str) -> Result<(), ParseError> {
        match self.peek() {
            None => Err(ParseError::Incomplete),
            Some(_) if self.peek_word() == Some(kw) => {
                self.i += 1;
                Ok(())
            }
            Some(t) => Err(syntax(format!("expected '{kw}', found {}", describe(t)))),
        }
    }

    /// Commands up to the end of the input or a closing keyword / `)` / `;;` (not consumed).
    /// `until` are the keywords that may legitimately end this list.
    fn list(&mut self, until: &[&str]) -> Result<List, ParseError> {
        let mut items = Vec::new();
        loop {
            self.skip_newlines();
            match self.peek() {
                None | Some(Tok::RParen | Tok::DSemi) => break,
                Some(Tok::Semi | Tok::Amp) => return Err(syntax(format!("unexpected {}", describe(self.peek().unwrap())))),
                _ => {}
            }
            if let Some(w) = self.peek_word() {
                if until.contains(&w) {
                    break;
                }
                if CLOSERS.contains(&w) {
                    return Err(syntax(format!("unexpected '{w}'")));
                }
            }
            let and_or = self.and_or()?;
            let background = match self.peek() {
                Some(Tok::Amp) => {
                    self.i += 1;
                    true
                }
                Some(Tok::Semi | Tok::Newline) => {
                    self.i += 1;
                    false
                }
                _ => false,
            };
            items.push(Item { and_or, background });
        }
        Ok(items)
    }

    fn and_or(&mut self) -> Result<AndOr, ParseError> {
        let first = self.pipeline()?;
        let mut rest = Vec::new();
        loop {
            let and = match self.peek() {
                Some(Tok::AndIf) => true,
                Some(Tok::OrIf) => false,
                _ => break,
            };
            self.i += 1;
            self.skip_newlines();
            if self.peek().is_none() {
                return Err(ParseError::Incomplete);
            }
            rest.push((and, self.pipeline()?));
        }
        Ok(AndOr { first, rest })
    }

    fn pipeline(&mut self) -> Result<Pipeline, ParseError> {
        let mut negate = false;
        while self.peek_word() == Some("!") {
            self.i += 1;
            negate = !negate;
        }
        let mut cmds = vec![self.command()?];
        while matches!(self.peek(), Some(Tok::Pipe)) {
            self.i += 1;
            self.skip_newlines();
            if self.peek().is_none() {
                return Err(ParseError::Incomplete);
            }
            cmds.push(self.command()?);
        }
        Ok(Pipeline { negate, cmds })
    }

    fn redir(&mut self, fd: Option<u32>, op: RedirOp, out: &mut Vec<Redir>) -> Result<(), ParseError> {
        let target = match self.peek() {
            Some(Tok::Word(w)) => w.clone(),
            None => return Err(ParseError::Incomplete),
            Some(t) => return Err(syntax(format!("expected a file name after the redirection, found {}", describe(t)))),
        };
        self.i += 1;
        let (kind, default_fd) = match op {
            RedirOp::In => (RedirKind::In, 0),
            RedirOp::Out | RedirOp::Both => (RedirKind::Out, 1),
            RedirOp::Append => (RedirKind::Append, 1),
            RedirOp::DupOut => (RedirKind::Dup, 1),
            RedirOp::DupIn => (RedirKind::Dup, 0),
        };
        // `>& file` (no handle number on either side) is the old spelling of `&> file`.
        let both = op == RedirOp::Both || (op == RedirOp::DupOut && fd.is_none() && target.as_plain().is_none_or(|s| s.parse::<u32>().is_err() && s != "-"));
        if both {
            out.push(Redir { fd: 1, kind: RedirKind::Out, target });
            out.push(Redir { fd: 2, kind: RedirKind::Dup, target: Word { parts: vec![Part::Lit("1".into())] } });
        } else {
            out.push(Redir { fd: fd.unwrap_or(default_fd), kind, target });
        }
        Ok(())
    }

    fn redirs(&mut self) -> Result<Vec<Redir>, ParseError> {
        let mut out = Vec::new();
        while let Some(&Tok::Redir(fd, op)) = self.peek() {
            self.i += 1;
            self.redir(fd, op, &mut out)?;
        }
        Ok(out)
    }

    /// `cond-list then-keyword body-list` pieces shared by `if` and loops: a list that must be
    /// followed by `kw`.
    fn list_then(&mut self, kw: &str) -> Result<List, ParseError> {
        let l = self.list(&[kw])?;
        self.expect(kw)?;
        Ok(l)
    }

    fn command(&mut self) -> Result<Cmd, ParseError> {
        match self.peek() {
            None => return Err(ParseError::Incomplete),
            Some(Tok::LParen) => {
                self.i += 1;
                let body = self.list(&[])?;
                match self.peek() {
                    Some(Tok::RParen) => self.i += 1,
                    None => return Err(ParseError::Incomplete),
                    Some(t) => return Err(syntax(format!("expected ')', found {}", describe(t)))),
                }
                return Ok(Cmd::Subshell { body, redirs: self.redirs()? });
            }
            _ => {}
        }
        match self.peek_word() {
            Some("{") => {
                self.i += 1;
                let body = self.list_then("}")?;
                Ok(Cmd::Group { body, redirs: self.redirs()? })
            }
            Some("if") => {
                self.i += 1;
                let mut clauses = Vec::new();
                let mut otherwise = None;
                loop {
                    let cond = self.list_then("then")?;
                    let body = self.list(&["elif", "else", "fi"])?;
                    clauses.push((cond, body));
                    match self.peek_word() {
                        Some("elif") => self.i += 1,
                        Some("else") => {
                            self.i += 1;
                            otherwise = Some(self.list_then("fi")?);
                            break;
                        }
                        _ => {
                            self.expect("fi")?;
                            break;
                        }
                    }
                }
                Ok(Cmd::If { clauses, otherwise, redirs: self.redirs()? })
            }
            Some(kw @ ("while" | "until")) => {
                let until = kw == "until";
                self.i += 1;
                let cond = self.list_then("do")?;
                let body = self.list_then("done")?;
                Ok(Cmd::While { until, cond, body, redirs: self.redirs()? })
            }
            Some("for") => {
                self.i += 1;
                let var = match self.peek_word() {
                    Some(v) if is_name(v) => String::from(v),
                    _ if self.peek().is_none() => return Err(ParseError::Incomplete),
                    _ => return Err(syntax("expected a variable name after 'for'")),
                };
                self.i += 1;
                self.skip_newlines();
                let items = if self.peek_word() == Some("in") {
                    self.i += 1;
                    let mut items = Vec::new();
                    while let Some(Tok::Word(w)) = self.peek() {
                        items.push(w.clone());
                        self.i += 1;
                    }
                    Some(items)
                } else {
                    None
                };
                if matches!(self.peek(), Some(Tok::Semi)) {
                    self.i += 1;
                }
                self.skip_newlines();
                self.expect("do")?;
                let body = self.list_then("done")?;
                Ok(Cmd::For { var, items, body, redirs: self.redirs()? })
            }
            Some("case") => {
                self.i += 1;
                let word = match self.peek() {
                    Some(Tok::Word(w)) => w.clone(),
                    None => return Err(ParseError::Incomplete),
                    Some(t) => return Err(syntax(format!("expected a word after 'case', found {}", describe(t)))),
                };
                self.i += 1;
                self.skip_newlines();
                self.expect("in")?;
                let mut arms = Vec::new();
                loop {
                    self.skip_newlines();
                    if self.peek_word() == Some("esac") {
                        self.i += 1;
                        break;
                    }
                    if matches!(self.peek(), Some(Tok::LParen)) {
                        self.i += 1;
                    }
                    let mut pats = Vec::new();
                    loop {
                        match self.peek() {
                            Some(Tok::Word(w)) => pats.push(w.clone()),
                            None => return Err(ParseError::Incomplete),
                            Some(t) => return Err(syntax(format!("expected a pattern, found {}", describe(t)))),
                        }
                        self.i += 1;
                        match self.peek() {
                            Some(Tok::Pipe) => self.i += 1,
                            Some(Tok::RParen) => {
                                self.i += 1;
                                break;
                            }
                            None => return Err(ParseError::Incomplete),
                            Some(t) => return Err(syntax(format!("expected ')' after the pattern, found {}", describe(t)))),
                        }
                    }
                    let body = self.list(&["esac"])?;
                    arms.push((pats, body));
                    match self.peek() {
                        Some(Tok::DSemi) => self.i += 1,
                        None => return Err(ParseError::Incomplete),
                        _ => {} // the last arm may omit `;;` before `esac`
                    }
                }
                Ok(Cmd::Case { word, arms, redirs: self.redirs()? })
            }
            Some("function") => {
                self.i += 1;
                let name = match self.peek_word() {
                    Some(n) => String::from(n),
                    None => return Err(if self.peek().is_none() { ParseError::Incomplete } else { syntax("expected a function name") }),
                };
                self.i += 1;
                if matches!((self.peek(), self.toks.get(self.i + 1)), (Some(Tok::LParen), Some(Tok::RParen))) {
                    self.i += 2;
                }
                self.skip_newlines();
                Ok(Cmd::Func { name, body: Rc::new(self.command()?) })
            }
            Some(name) if matches!((self.toks.get(self.i + 1), self.toks.get(self.i + 2)), (Some(Tok::LParen), Some(Tok::RParen))) => {
                let name = String::from(name);
                self.i += 3;
                self.skip_newlines();
                Ok(Cmd::Func { name, body: Rc::new(self.command()?) })
            }
            _ => self.simple(),
        }
    }

    fn simple(&mut self) -> Result<Cmd, ParseError> {
        let (mut assigns, mut words, mut redirs) = (Vec::new(), Vec::new(), Vec::new());
        loop {
            match self.peek() {
                Some(Tok::Word(w)) => {
                    let w = w.clone();
                    self.i += 1;
                    match (words.is_empty(), assignment(&w)) {
                        (true, Some(a)) => assigns.push(a),
                        _ => words.push(w),
                    }
                }
                Some(&Tok::Redir(fd, op)) => {
                    self.i += 1;
                    self.redir(fd, op, &mut redirs)?;
                }
                _ => break,
            }
        }
        if assigns.is_empty() && words.is_empty() && redirs.is_empty() {
            return Err(match self.peek() {
                None => ParseError::Incomplete,
                Some(t) => syntax(format!("unexpected {}", describe(t))),
            });
        }
        Ok(Cmd::Simple { assigns, words, redirs })
    }
}

/// `NAME=value` at the start of a command: the name and the value word.
fn assignment(w: &Word) -> Option<(String, Word)> {
    let Some(Part::Lit(first)) = w.parts.first() else { return None };
    let (name, rest) = first.split_once('=')?;
    if !is_name(name) {
        return None;
    }
    let mut parts = Vec::new();
    if !rest.is_empty() {
        parts.push(Part::Lit(rest.into()));
    }
    parts.extend(w.parts[1..].iter().cloned());
    Some((name.into(), Word { parts }))
}
