//! Arithmetic as it is typed into a calculator: `+ - * / ^`, brackets, `%` for hundredths,
//! `mod`, `pi`, `e` and a few functions. `×`, `÷`, `−` and `√` are taken too.

#[derive(Debug, PartialEq)]
pub enum Error {
    /// The text is not an expression (yet).
    Syntax,
    DivideByZero,
    /// The result is not a finite number.
    Undefined,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Error::Syntax => "Not a calculation",
            Error::DivideByZero => "Cannot divide by zero",
            Error::Undefined => "No such number",
        })
    }
}

/// Deeper brackets than this are refused rather than recursed into.
const DEPTH: u32 = 100;

struct Parser<'a> {
    rest: &'a str,
    depth: u32,
}

impl Parser<'_> {
    fn peek(&mut self) -> Option<char> {
        self.rest = self.rest.trim_start();
        self.rest.chars().next()
    }

    /// Step over `c` if it is next.
    fn take(&mut self, c: char) -> bool {
        let next = self.peek() == Some(c);
        if next {
            self.rest = &self.rest[c.len_utf8()..];
        }
        next
    }

    fn word(&mut self) -> &str {
        self.peek();
        let end = self.rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(self.rest.len());
        let (word, rest) = self.rest.split_at(end);
        self.rest = rest;
        word
    }

    fn sum(&mut self) -> Result<f64, Error> {
        let mut value = self.product()?;
        loop {
            if self.take('+') {
                value += self.product()?;
            } else if self.take('-') || self.take('−') {
                value -= self.product()?;
            } else {
                return Ok(value);
            }
        }
    }

    fn product(&mut self) -> Result<f64, Error> {
        let mut value = self.signed()?;
        loop {
            if self.take('*') || self.take('×') {
                value *= self.signed()?;
            } else if self.take('/') || self.take('÷') {
                let by = self.signed()?;
                if by == 0.0 {
                    return Err(Error::DivideByZero);
                }
                value /= by;
            } else if self.rest.trim_start().starts_with("mod") {
                self.word();
                let by = self.signed()?;
                if by == 0.0 {
                    return Err(Error::DivideByZero);
                }
                value %= by;
            } else if self.peek() == Some('(') {
                // 2(3+4)
                value *= self.signed()?;
            } else {
                return Ok(value);
            }
        }
    }

    /// A sign binds less than a power: -2^2 is -4.
    fn signed(&mut self) -> Result<f64, Error> {
        self.depth += 1;
        if self.depth > DEPTH {
            return Err(Error::Syntax);
        }
        let value = if self.take('-') || self.take('−') {
            -self.signed()?
        } else if self.take('+') {
            self.signed()?
        } else {
            let base = self.percent()?;
            if self.take('^') { base.powf(self.signed()?) } else { base }
        };
        self.depth -= 1;
        Ok(value)
    }

    fn percent(&mut self) -> Result<f64, Error> {
        let mut value = self.atom()?;
        while self.take('%') {
            value /= 100.0;
        }
        Ok(value)
    }

    fn bracketed(&mut self) -> Result<f64, Error> {
        if !self.take('(') {
            return Err(Error::Syntax);
        }
        let value = self.sum()?;
        // Brackets left open at the end are taken as closed.
        if !self.take(')') && self.peek().is_some() {
            return Err(Error::Syntax);
        }
        Ok(value)
    }

    fn atom(&mut self) -> Result<f64, Error> {
        match self.peek() {
            Some('(') => self.bracketed(),
            Some('√') => {
                self.take('√');
                Ok(self.signed()?.sqrt())
            }
            Some(c) if c.is_ascii_digit() || c == '.' => {
                let mut end = self.rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(self.rest.len());
                // An exponent, as results of very large numbers are written: 1e+20.
                let tail = &self.rest[end..];
                if let Some(t) = tail.strip_prefix('e') {
                    let t_digits = t.strip_prefix(['+', '-']).unwrap_or(t);
                    let n = t_digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(t_digits.len());
                    if n > 0 {
                        end += 1 + (t.len() - t_digits.len()) + n;
                    }
                }
                let (number, rest) = self.rest.split_at(end);
                self.rest = rest;
                number.parse().map_err(|_| Error::Syntax)
            }
            Some(c) if c.is_ascii_alphabetic() => {
                let word = self.word().to_ascii_lowercase();
                let function: fn(f64) -> f64 = match word.as_str() {
                    "pi" => return Ok(std::f64::consts::PI),
                    "e" => return Ok(std::f64::consts::E),
                    "sqrt" => f64::sqrt,
                    "sin" => f64::sin,
                    "cos" => f64::cos,
                    "tan" => f64::tan,
                    "ln" => f64::ln,
                    "log" => f64::log10,
                    "abs" => f64::abs,
                    "exp" => f64::exp,
                    _ => return Err(Error::Syntax),
                };
                Ok(function(self.bracketed()?))
            }
            _ => Err(Error::Syntax),
        }
    }
}

pub fn evaluate(text: &str) -> Result<f64, Error> {
    let mut p = Parser { rest: text, depth: 0 };
    let value = p.sum()?;
    if p.peek().is_some() {
        return Err(Error::Syntax);
    }
    if value.is_finite() { Ok(value) } else { Err(Error::Undefined) }
}

/// A result with up to twelve figures, without noise such as 0.1 + 0.2 = 0.30000000000000004.
pub fn format(value: f64) -> String {
    if value == 0.0 {
        return "0".to_string();
    }
    let magnitude = value.abs().log10().floor() as i32;
    let trim = |s: &str| {
        if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s.to_string() }
    };
    if (-9..15).contains(&magnitude) {
        // Whole numbers keep every figure.
        let decimals = if value.fract() == 0.0 { 0 } else { (11 - magnitude).max(0) as usize };
        trim(&std::format!("{value:.decimals$}"))
    } else {
        let s = std::format!("{value:.11e}");
        match s.split_once('e') {
            Some((m, x)) => std::format!("{}e{x}", trim(m)),
            None => s,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calc(text: &str) -> String {
        evaluate(text).map_or_else(|e| e.to_string(), format)
    }

    #[test]
    fn the_usual_order() {
        assert_eq!(calc("2+3*4"), "14");
        assert_eq!(calc("(2+3)×4"), "20");
        assert_eq!(calc("-2^2"), "-4");
        assert_eq!(calc("2^3^2"), "512");
        assert_eq!(calc("10−4−3"), "3");
        assert_eq!(calc("2(3+1"), "8");
        assert_eq!(calc("17 mod 5"), "2");
        assert_eq!(calc("200*15%"), "30");
    }

    #[test]
    fn functions_and_numbers() {
        assert_eq!(calc("0.1+0.2"), "0.3");
        assert_eq!(calc("sqrt(16)+√9"), "7");
        assert_eq!(calc("1/3"), "0.333333333333");
        assert_eq!(calc("2*pi"), "6.28318530718");
        assert_eq!(calc("1e3+1"), "1001");
        assert_eq!(calc("10^20"), "1e20");
        assert_eq!(calc("123456789012"), "123456789012");
    }

    #[test]
    fn refusals() {
        assert_eq!(calc("1/0"), "Cannot divide by zero");
        assert_eq!(calc("sqrt(-1)"), "No such number");
        assert_eq!(calc("2+"), "Not a calculation");
        assert_eq!(calc("2)"), "Not a calculation");
        assert_eq!(calc(&"(".repeat(100_000)), "Not a calculation");
    }
}
