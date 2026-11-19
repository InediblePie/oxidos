//! A small subset of the GNU linker-script language: what `kernel/linker.ld` and `user/link.ld`
//! use (`ENTRY`, `PHDRS`, `SECTIONS` with `. = expr;`, `sym = expr;`, output sections made of
//! `[KEEP(]*(patterns)[)]` statements, `:phdr` assignments and `/DISCARD/`). Anything else is an
//! error rather than being silently ignored.
use crate::Error;
use std::collections::BTreeMap;

/// `CONSTANT(MAXPAGESIZE)` and `CONSTANT(COMMONPAGESIZE)`.
pub const MAX_PAGE_SIZE: u64 = 4096;

#[derive(Debug, Clone)]
pub enum Expr {
    Num(u64),
    Dot,
    Sym(String),
    Align(Box<Expr>, Option<Box<Expr>>),
    Add(Box<Expr>, Box<Expr>),
    Sub(Box<Expr>, Box<Expr>),
}

impl Expr {
    pub fn eval(&self, dot: u64, syms: &BTreeMap<String, u64>) -> Result<u64, Error> {
        Ok(match self {
            Expr::Num(n) => *n,
            Expr::Dot => dot,
            Expr::Sym(s) => *syms.get(s).ok_or_else(|| Error::new(format!("linker script: symbol {s} used before it is defined")))?,
            Expr::Align(v, None) => {
                let a = v.eval(dot, syms)?.max(1);
                dot.div_ceil(a) * a
            }
            Expr::Align(v, Some(a)) => {
                let (v, a) = (v.eval(dot, syms)?, a.eval(dot, syms)?.max(1));
                v.div_ceil(a) * a
            }
            Expr::Add(a, b) => a.eval(dot, syms)?.wrapping_add(b.eval(dot, syms)?),
            Expr::Sub(a, b) => a.eval(dot, syms)?.wrapping_sub(b.eval(dot, syms)?),
        })
    }
}

#[derive(Debug, Clone)]
pub struct Phdr {
    pub name: String,
    pub ty: String,
    pub flags: Option<u32>,
}

/// `[KEEP(] * ( pat pat ... ) [)]`
#[derive(Debug, Clone)]
pub struct InputStmt {
    pub keep: bool,
    pub pats: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct OutSpec {
    pub name: String,
    pub inputs: Vec<InputStmt>,
    pub phdrs: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum Item {
    Assign(String, Expr),
    Section(OutSpec),
}

#[derive(Debug, Clone, Default)]
pub struct Script {
    pub entry: Option<String>,
    pub phdrs: Vec<Phdr>,
    pub items: Vec<Item>,
}

impl Script {
    /// Names of symbols the script defines (they are addresses, not undefined references).
    pub fn symbols(&self) -> Vec<String> {
        self.items
            .iter()
            .filter_map(|i| match i {
                Item::Assign(n, _) if n != "." => Some(n.clone()),
                _ => None,
            })
            .collect()
    }

    /// Does `name` match a `KEEP(...)` pattern (such sections are garbage-collection roots)?
    pub fn keeps(&self, name: &str) -> bool {
        self.items.iter().any(|i| match i {
            Item::Section(s) => s.inputs.iter().any(|st| st.keep && st.pats.iter().any(|p| glob(p, name))),
            _ => false,
        })
    }
}

/// Section-name pattern: a trailing `*` is a prefix match (all the scripts here need).
pub fn glob(pat: &str, name: &str) -> bool {
    match pat.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => pat == name,
    }
}

fn tokens(text: &str) -> Result<Vec<String>, Error> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if b[i..].starts_with(b"/*") {
            match text[i + 2..].find("*/") {
                Some(e) => i += e + 4,
                None => return Err(Error::new("linker script: unterminated comment")),
            }
        } else if b"{}();:=,+-".contains(&c) {
            out.push((c as char).to_string());
            i += 1;
        } else if c.is_ascii_alphanumeric() || b"._*$/\\".contains(&c) {
            let s = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b"._*$/\\".contains(&b[i])) {
                i += 1;
            }
            out.push(text[s..i].to_string());
        } else {
            return Err(Error::new(format!("linker script: unexpected character {:?}", c as char)));
        }
    }
    Ok(out)
}

struct P {
    t: Vec<String>,
    i: usize,
}

impl P {
    fn peek(&self) -> Option<&str> {
        self.t.get(self.i).map(String::as_str)
    }
    fn next(&mut self) -> Result<String, Error> {
        let t = self.t.get(self.i).cloned().ok_or_else(|| Error::new("linker script: unexpected end"))?;
        self.i += 1;
        Ok(t)
    }
    fn eat(&mut self, want: &str) -> bool {
        if self.peek() == Some(want) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, want: &str) -> Result<(), Error> {
        let got = self.next()?;
        if got == want { Ok(()) } else { Err(Error::new(format!("linker script: expected `{want}`, found `{got}`"))) }
    }

    fn primary(&mut self) -> Result<Expr, Error> {
        let t = self.next()?;
        Ok(match t.as_str() {
            "." => Expr::Dot,
            "ALIGN" => {
                self.expect("(")?;
                let a = self.expr()?;
                let b = if self.eat(",") { Some(Box::new(self.expr()?)) } else { None };
                self.expect(")")?;
                Expr::Align(Box::new(a), b)
            }
            "CONSTANT" => {
                self.expect("(")?;
                let n = self.next()?;
                self.expect(")")?;
                match n.as_str() {
                    "MAXPAGESIZE" | "COMMONPAGESIZE" => Expr::Num(MAX_PAGE_SIZE),
                    _ => return Err(Error::new(format!("linker script: unknown CONSTANT({n})"))),
                }
            }
            "(" => {
                let e = self.expr()?;
                self.expect(")")?;
                e
            }
            n if n.as_bytes()[0].is_ascii_digit() => {
                let (digits, radix, mult) = if let Some(h) = n.strip_prefix("0x").or_else(|| n.strip_prefix("0X")) {
                    (h, 16, 1)
                } else if let Some(d) = n.strip_suffix(['K', 'k']) {
                    (d, 10, 1024)
                } else if let Some(d) = n.strip_suffix(['M', 'm']) {
                    (d, 10, 1 << 20)
                } else {
                    (n, 10, 1)
                };
                Expr::Num(u64::from_str_radix(digits, radix).map_err(|_| Error::new(format!("linker script: bad number {n}")))? * mult)
            }
            _ => Expr::Sym(t),
        })
    }

    fn expr(&mut self) -> Result<Expr, Error> {
        let mut e = self.primary()?;
        loop {
            if self.eat("+") {
                e = Expr::Add(Box::new(e), Box::new(self.primary()?));
            } else if self.eat("-") {
                e = Expr::Sub(Box::new(e), Box::new(self.primary()?));
            } else {
                return Ok(e);
            }
        }
    }

    /// `* ( pat pat ... )`, optionally wrapped in `KEEP( ... )`.
    fn input(&mut self) -> Result<InputStmt, Error> {
        let keep = self.eat("KEEP");
        if keep {
            self.expect("(")?;
        }
        self.expect("*")?;
        self.expect("(")?;
        let mut pats = Vec::new();
        while !self.eat(")") {
            pats.push(self.next()?);
        }
        if keep {
            self.expect(")")?;
        }
        Ok(InputStmt { keep, pats })
    }

    fn section(&mut self, name: String) -> Result<OutSpec, Error> {
        self.expect(":")?;
        self.expect("{")?;
        let mut inputs = Vec::new();
        while !self.eat("}") {
            inputs.push(self.input()?);
        }
        let mut phdrs = Vec::new();
        while self.eat(":") {
            phdrs.push(self.next()?);
        }
        Ok(OutSpec { name, inputs, phdrs })
    }
}

pub fn parse(text: &str) -> Result<Script, Error> {
    let mut p = P { t: tokens(text)?, i: 0 };
    let mut sc = Script::default();
    while let Some(t) = p.peek().map(String::from) {
        p.i += 1;
        match t.as_str() {
            "OUTPUT_FORMAT" | "OUTPUT_ARCH" => {
                p.expect("(")?;
                while !p.eat(")") {
                    p.next()?;
                }
            }
            "ENTRY" => {
                p.expect("(")?;
                sc.entry = Some(p.next()?);
                p.expect(")")?;
            }
            "PHDRS" => {
                p.expect("{")?;
                while !p.eat("}") {
                    let name = p.next()?;
                    let ty = p.next()?;
                    let mut flags = None;
                    if p.eat("FLAGS") {
                        p.expect("(")?;
                        let e = p.expr()?;
                        flags = Some(e.eval(0, &BTreeMap::new())? as u32);
                        p.expect(")")?;
                    }
                    p.expect(";")?;
                    sc.phdrs.push(Phdr { name, ty, flags });
                }
            }
            "SECTIONS" => {
                p.expect("{")?;
                while !p.eat("}") {
                    let name = p.next()?;
                    if p.peek() == Some("=") {
                        p.i += 1;
                        let e = p.expr()?;
                        p.expect(";")?;
                        sc.items.push(Item::Assign(name, e));
                    } else {
                        let s = p.section(name)?;
                        sc.items.push(Item::Section(s));
                    }
                }
            }
            other => return Err(Error::new(format!("linker script: unsupported command `{other}`"))),
        }
    }
    Ok(sc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_kernel_script() {
        let sc = parse(include_str!("../../../kernel/linker.ld")).unwrap();
        assert_eq!(sc.entry.as_deref(), Some("_start"));
        assert_eq!(sc.phdrs.len(), 3);
        assert_eq!(sc.phdrs[0].flags, Some(5));
        assert_eq!(sc.symbols(), ["__kernel_start", "__kernel_end"]);
        assert!(sc.keeps(".requests") && !sc.keeps(".text"));
        let names: Vec<_> = sc.items.iter().filter_map(|i| if let Item::Section(s) = i { Some(s.name.as_str()) } else { None }).collect();
        assert_eq!(names, [".text", ".rodata", ".requests", ".data", ".bss", "/DISCARD/"]);
    }

    #[test]
    fn parses_the_user_script() {
        let sc = parse(include_str!("../../../user/link.ld")).unwrap();
        assert!(sc.phdrs.is_empty());
        let syms = BTreeMap::new();
        let assigns: Vec<_> = sc.items.iter().filter_map(|i| if let Item::Assign(l, e) = i { Some((l.as_str(), e)) } else { None }).collect();
        assert_eq!(assigns.len(), 3);
        assert!(assigns.iter().all(|(l, _)| *l == "."));
        assert_eq!(assigns[0].1.eval(0, &syms).unwrap(), 0x400000);
        assert_eq!(assigns[1].1.eval(0x400123, &syms).unwrap(), 0x401000);
    }

    #[test]
    fn expressions() {
        let e = parse("SECTIONS { . = 0x1000; x = ALIGN(. + 1, 16) - 1; }").unwrap();
        let syms = BTreeMap::new();
        let Item::Assign(_, a) = &e.items[0] else { panic!() };
        assert_eq!(a.eval(0, &syms).unwrap(), 0x1000);
        let Item::Assign(_, b) = &e.items[1] else { panic!() };
        assert_eq!(b.eval(0x1000, &syms).unwrap(), 0x100f);
    }

    #[test]
    fn rejects_unknown() {
        assert!(parse("MEMORY { }").is_err());
    }
}
