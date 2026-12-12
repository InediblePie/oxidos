//! Keys from terminal input bytes (what `/dev/input` delivers: characters and VT100 escape
//! sequences).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Ctrl(char),
    Alt(char),
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Delete,
    PageUp,
    PageDown,
}

/// The keys in `bytes`, which hold whole sequences (one key press is delivered at once).
pub fn parse(bytes: &[u8]) -> Vec<Key> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &bytes[i..];
        let (key, used) = one(rest);
        out.extend(key);
        i += used;
    }
    out
}

fn one(b: &[u8]) -> (Option<Key>, usize) {
    if b[0] == 0x1B {
        if b.len() == 1 {
            return (Some(Key::Escape), 1);
        }
        if b[1] == b'[' && b.len() > 2 {
            let end = b[2..].iter().position(|c| (0x40..=0x7E).contains(c)).map(|p| p + 2);
            let Some(end) = end else { return (None, b.len()) };
            let key = match &b[2..=end] {
                b"A" => Some(Key::Up),
                b"B" => Some(Key::Down),
                b"C" => Some(Key::Right),
                b"D" => Some(Key::Left),
                b"H" => Some(Key::Home),
                b"F" => Some(Key::End),
                b"3~" => Some(Key::Delete),
                b"5~" => Some(Key::PageUp),
                b"6~" => Some(Key::PageDown),
                _ => None,
            };
            return (key, end + 1);
        }
        let (key, used) = one(&b[1..]);
        let alt = match key {
            Some(Key::Char(c)) => Some(Key::Alt(c)),
            Some(Key::Enter) => Some(Key::Alt('\n')),
            Some(Key::Tab) => Some(Key::Alt('\t')),
            Some(Key::Backspace) => Some(Key::Alt('\x08')),
            other => other,
        };
        return (alt, used + 1);
    }
    let key = match b[0] {
        b'\n' | b'\r' => Some(Key::Enter),
        b'\t' => Some(Key::Tab),
        0x08 | 0x7F => Some(Key::Backspace),
        c @ 1..=26 => Some(Key::Ctrl((b'a' + c - 1) as char)),
        c if c < 0x20 => None,
        c if c < 0x80 => Some(Key::Char(c as char)),
        _ => {
            // A UTF-8 sequence.
            let len = b.iter().skip(1).take_while(|&&c| c & 0xC0 == 0x80).count() + 1;
            let c = std::str::from_utf8(&b[..len]).ok().and_then(|s| s.chars().next());
            return (c.map(Key::Char), len);
        }
    };
    (key, 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sequences() {
        assert_eq!(parse(b"a\x1b[A\x1b[3~\n\x03"), [Key::Char('a'), Key::Up, Key::Delete, Key::Enter, Key::Ctrl('c')]);
        assert_eq!(parse(b"\x1b"), [Key::Escape]);
        assert_eq!(parse(b"\x1b\t\x1b\nx"), [Key::Alt('\t'), Key::Alt('\n'), Key::Char('x')]);
        assert_eq!(parse("é".as_bytes()), [Key::Char('é')]);
    }
}
