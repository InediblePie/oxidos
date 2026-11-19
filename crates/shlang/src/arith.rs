//! Integer arithmetic for `$((...))`: 64-bit signed, C operators and precedence
//! (`|| && | ^ & == != < <= > >= << >> + - * / % ! ~` and unary minus), parentheses, decimal
//! and `0x` numbers, and variable names (unset or non-numeric = 0, a `$` prefix is allowed).

use alloc::{format, string::String, vec::Vec};

struct P<'a> {
    cs: Vec<char>,
    i: usize,
    var: &'a dyn Fn(&str) -> Option<String>,
}

type R = Result<i64, String>;

impl P<'_> {
    fn ws(&mut self) {
        while self.cs.get(self.i).is_some_and(|c| c.is_whitespace()) {
            self.i += 1;
        }
    }

    /// Consume `op` if it is next (and not the start of a longer operator in `not`).
    fn eat(&mut self, op: &str, not: &[&str]) -> bool {
        self.ws();
        let rest: String = self.cs[self.i..].iter().take(3).collect();
        if !rest.starts_with(op) || not.iter().any(|n| rest.starts_with(n)) {
            return false;
        }
        self.i += op.chars().count();
        true
    }

    fn primary(&mut self) -> R {
        self.ws();
        if self.eat("(", &[]) {
            let v = self.expr(0)?;
            return if self.eat(")", &[]) { Ok(v) } else { Err("expected ')'".into()) };
        }
        let start = self.i;
        if self.cs.get(self.i) == Some(&'$') {
            self.i += 1;
        }
        let name_start = self.i;
        while self.cs.get(self.i).is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_') {
            self.i += 1;
        }
        let tok: String = self.cs[name_start..self.i].iter().collect();
        if tok.is_empty() {
            self.i = start;
            return Err(match self.cs.get(self.i) {
                Some(c) => format!("unexpected '{c}'"),
                None => "expression ends early".into(),
            });
        }
        let text = if tok.starts_with(|c: char| c.is_ascii_digit()) { tok } else { (self.var)(&tok).unwrap_or_default() };
        let t = text.trim();
        let (neg, t) = match t.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, t),
        };
        let v = match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
            Some(h) => i64::from_str_radix(h, 16).ok(),
            None if t.is_empty() => Some(0),
            None => t.parse().ok(),
        };
        match v {
            Some(v) => Ok(if neg { v.wrapping_neg() } else { v }),
            None if text.starts_with(|c: char| c.is_ascii_digit()) => Err(format!("bad number '{text}'")),
            None => Ok(0),
        }
    }

    fn unary(&mut self) -> R {
        if self.eat("-", &[]) {
            return Ok(self.unary()?.wrapping_neg());
        }
        if self.eat("+", &[]) {
            return self.unary();
        }
        if self.eat("!", &["!="]) {
            return Ok((self.unary()? == 0) as i64);
        }
        if self.eat("~", &[]) {
            return Ok(!self.unary()?);
        }
        self.primary()
    }

    /// Precedence climbing: `level` 0 is `||`, the highest binds tightest.
    fn expr(&mut self, level: usize) -> R {
        const LEVELS: [&[(&str, &[&str])]; 10] = [
            &[("||", &[])],
            &[("&&", &[])],
            &[("|", &["||"])],
            &[("^", &[])],
            &[("&", &["&&"])],
            &[("==", &[]), ("!=", &[])],
            &[("<=", &[]), (">=", &[]), ("<", &["<<"]), (">", &[">>"])],
            &[("<<", &[]), (">>", &[])],
            &[("+", &[]), ("-", &[])],
            &[("*", &[]), ("/", &[]), ("%", &[])],
        ];
        if level == LEVELS.len() {
            return self.unary();
        }
        let mut a = self.expr(level + 1)?;
        'next: loop {
            for (op, not) in LEVELS[level] {
                if self.eat(op, not) {
                    let b = self.expr(level + 1)?;
                    a = match *op {
                        "||" => (a != 0 || b != 0) as i64,
                        "&&" => (a != 0 && b != 0) as i64,
                        "|" => a | b,
                        "^" => a ^ b,
                        "&" => a & b,
                        "==" => (a == b) as i64,
                        "!=" => (a != b) as i64,
                        "<=" => (a <= b) as i64,
                        ">=" => (a >= b) as i64,
                        "<" => (a < b) as i64,
                        ">" => (a > b) as i64,
                        "<<" => a.wrapping_shl(b as u32),
                        ">>" => a.wrapping_shr(b as u32),
                        "+" => a.wrapping_add(b),
                        "-" => a.wrapping_sub(b),
                        "*" => a.wrapping_mul(b),
                        _ if b == 0 => return Err("division by zero".into()),
                        "/" => a.wrapping_div(b),
                        _ => a.wrapping_rem(b),
                    };
                    continue 'next;
                }
            }
            return Ok(a);
        }
    }
}

/// Evaluate `src`; `var` supplies variable values.
pub fn eval(src: &str, var: &dyn Fn(&str) -> Option<String>) -> Result<i64, String> {
    let mut p = P { cs: src.chars().collect(), i: 0, var };
    p.ws();
    if p.i == p.cs.len() {
        return Ok(0);
    }
    let v = p.expr(0)?;
    p.ws();
    match p.cs.get(p.i) {
        None => Ok(v),
        Some(c) => Err(format!("unexpected '{c}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    fn ev(s: &str) -> Result<i64, String> {
        eval(s, &|n| match n {
            "x" => Some("5".to_string()),
            "neg" => Some("-3".to_string()),
            "word" => Some("hello".to_string()),
            _ => None,
        })
    }

    #[test]
    fn precedence_and_parentheses() {
        assert_eq!(ev("1 + 2 * 3"), Ok(7));
        assert_eq!(ev("(1 + 2) * 3"), Ok(9));
        assert_eq!(ev("10 - 4 - 3"), Ok(3));
        assert_eq!(ev("7 / 2"), Ok(3));
        assert_eq!(ev("7 % 4"), Ok(3));
        assert_eq!(ev("-2 * -3"), Ok(6));
        assert_eq!(ev("1 << 4 | 1"), Ok(17));
        assert_eq!(ev("0x10 + 1"), Ok(17));
        assert_eq!(ev(""), Ok(0));
    }

    #[test]
    fn comparisons_and_logic() {
        assert_eq!(ev("3 < 5"), Ok(1));
        assert_eq!(ev("3 >= 5"), Ok(0));
        assert_eq!(ev("1 == 1 && 2 != 3"), Ok(1));
        assert_eq!(ev("0 || 0"), Ok(0));
        assert_eq!(ev("!0"), Ok(1));
        assert_eq!(ev("!5 + 1"), Ok(1));
        assert_eq!(ev("~0"), Ok(-1));
    }

    #[test]
    fn variables() {
        assert_eq!(ev("x + 1"), Ok(6));
        assert_eq!(ev("$x * x"), Ok(25));
        assert_eq!(ev("neg + 1"), Ok(-2));
        assert_eq!(ev("unset + 1"), Ok(1));
        assert_eq!(ev("word + 1"), Ok(1));
    }

    #[test]
    fn errors() {
        assert!(ev("1 / 0").is_err());
        assert!(ev("1 % 0").is_err());
        assert!(ev("(1 + 2").is_err());
        assert!(ev("1 +").is_err());
        assert!(ev("1 2").is_err());
        assert!(ev("12abc").is_err());
    }
}
