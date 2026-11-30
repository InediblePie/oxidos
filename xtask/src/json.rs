//! A small JSON reader, for the output of `cargo metadata` (`programs.rs`).

#[derive(Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    /// Kept as written: nothing here needs a number's value.
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

/// Deeper nesting than this is refused (the parser recurses).
const MAX_DEPTH: u32 = 128;

impl Json {
    pub fn parse(text: &str) -> Result<Json, String> {
        let mut p = Parser { s: text, at: 0 };
        let v = p.value(0)?;
        p.space();
        if p.at != text.len() {
            return Err(p.error("text after the value"));
        }
        Ok(v)
    }

    /// The member `key` of an object.
    pub fn get(&self, key: &str) -> Option<&Json> {
        self.object()?.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn array(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }

    pub fn object(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Obj(o) => Some(o),
            _ => None,
        }
    }
}

struct Parser<'a> {
    s: &'a str,
    at: usize,
}

impl Parser<'_> {
    fn error(&self, what: &str) -> String {
        format!("bad JSON at byte {}: {what}", self.at)
    }

    fn space(&mut self) {
        let rest = &self.s[self.at..];
        self.at += rest.len() - rest.trim_start_matches([' ', '\t', '\r', '\n']).len();
    }

    fn eat(&mut self, token: &str) -> bool {
        self.space();
        let found = self.s[self.at..].starts_with(token);
        if found {
            self.at += token.len();
        }
        found
    }

    fn next(&mut self) -> Result<char, String> {
        let c = self.s[self.at..].chars().next().ok_or_else(|| self.error("unexpected end"))?;
        self.at += c.len_utf8();
        Ok(c)
    }

    fn value(&mut self, depth: u32) -> Result<Json, String> {
        if depth > MAX_DEPTH {
            return Err(self.error("nested too deeply"));
        }
        if self.eat("{") {
            let mut members = Vec::new();
            if self.eat("}") {
                return Ok(Json::Obj(members));
            }
            loop {
                if !self.eat("\"") {
                    return Err(self.error("expected a member name"));
                }
                let key = self.string()?;
                if !self.eat(":") {
                    return Err(self.error("expected ':'"));
                }
                members.push((key, self.value(depth + 1)?));
                if self.eat("}") {
                    return Ok(Json::Obj(members));
                }
                if !self.eat(",") {
                    return Err(self.error("expected ',' or '}'"));
                }
            }
        }
        if self.eat("[") {
            let mut items = Vec::new();
            if self.eat("]") {
                return Ok(Json::Arr(items));
            }
            loop {
                items.push(self.value(depth + 1)?);
                if self.eat("]") {
                    return Ok(Json::Arr(items));
                }
                if !self.eat(",") {
                    return Err(self.error("expected ',' or ']'"));
                }
            }
        }
        if self.eat("\"") {
            return Ok(Json::Str(self.string()?));
        }
        for (word, v) in [("null", Json::Null), ("true", Json::Bool(true)), ("false", Json::Bool(false))] {
            if self.eat(word) {
                return Ok(v);
            }
        }
        let rest = &self.s[self.at..];
        let len = rest.find(|c: char| !matches!(c, '0'..='9' | '-' | '+' | '.' | 'e' | 'E')).unwrap_or(rest.len());
        if len == 0 {
            return Err(self.error("expected a value"));
        }
        self.at += len;
        Ok(Json::Num(rest[..len].to_string()))
    }

    /// The rest of a string, after the opening quote.
    fn string(&mut self) -> Result<String, String> {
        let mut out = String::new();
        loop {
            match self.next()? {
                '"' => return Ok(out),
                '\\' => match self.next()? {
                    c @ ('"' | '\\' | '/') => out.push(c),
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{c}'),
                    'u' => {
                        let mut code = self.hex4()?;
                        // Characters outside the basic plane come as a surrogate pair.
                        if (0xD800..0xDC00).contains(&code) {
                            if self.next()? != '\\' || self.next()? != 'u' {
                                return Err(self.error("unpaired surrogate"));
                            }
                            let low = self.hex4()?;
                            if !(0xDC00..0xE000).contains(&low) {
                                return Err(self.error("unpaired surrogate"));
                            }
                            code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                        }
                        out.push(char::from_u32(code).ok_or_else(|| self.error("bad character code"))?);
                    }
                    _ => return Err(self.error("unknown escape")),
                },
                c => out.push(c),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let mut v = 0;
        for _ in 0..4 {
            v = v * 16 + self.next()?.to_digit(16).ok_or_else(|| self.error("bad \\u escape"))?;
        }
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values() {
        let v = Json::parse(r#" {"a": [1, -2.5e3, true, false, null, {}], "b\n": "q\"\\\/é😀é", "e": []} "#).unwrap();
        assert_eq!(v.get("a").unwrap().array().unwrap().len(), 6);
        assert_eq!(v.get("a").unwrap().array().unwrap()[1], Json::Num("-2.5e3".into()));
        assert_eq!(v.get("b\n").unwrap().str(), Some("q\"\\/é😀é"));
        assert_eq!(v.get("e"), Some(&Json::Arr(Vec::new())));
        assert_eq!(v.get("missing"), None);
    }

    #[test]
    fn errors() {
        for bad in ["", "{", "[1,]", "{\"a\" 1}", "{a: 1}", "\"open", "nul", "1 2", r#""\x""#, r#""\ud800""#] {
            assert!(Json::parse(bad).is_err(), "{bad:?} was accepted");
        }
        assert!(Json::parse(&"[".repeat(10_000)).is_err());
    }
}
