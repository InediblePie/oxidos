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
    Insert,
}

/// Held with a navigation key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
}

/// The keys in `bytes`, which hold whole sequences (one key press is delivered at once).
pub fn parse(bytes: &[u8]) -> Vec<Key> {
    parse_mods(bytes).into_iter().map(|k| k.0).collect()
}

/// The keys with what was held with them (Shift and Ctrl are only seen with navigation keys;
/// Ctrl with a letter is [`Key::Ctrl`]).
pub fn parse_mods(bytes: &[u8]) -> Vec<(Key, Mods)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &bytes[i..];
        let (key, mods, used) = one(rest);
        out.extend(key.map(|k| (k, mods)));
        i += used;
    }
    out
}

/// `1;5A`, `3~` or `A` (after `ESC [`) as a key.
fn navigation(sequence: &[u8]) -> (Option<Key>, Mods) {
    let Some((&last, parameters)) = sequence.split_last() else { return (None, Mods::default()) };
    let mut fields = parameters.split(|&c| c == b';');
    let first = fields.next().unwrap_or_default();
    // 1 plus 1 for Shift and 4 for Ctrl.
    let held = fields.next().and_then(|f| f.first()).map_or(0, |&d| d.saturating_sub(b'1'));
    let mods = Mods { shift: held & 1 != 0, ctrl: held & 4 != 0 };
    let key = match (last, first) {
        (b'A', _) => Some(Key::Up),
        (b'B', _) => Some(Key::Down),
        (b'C', _) => Some(Key::Right),
        (b'D', _) => Some(Key::Left),
        (b'H', _) => Some(Key::Home),
        (b'F', _) => Some(Key::End),
        (b'~', b"2") => Some(Key::Insert),
        (b'~', b"3") => Some(Key::Delete),
        (b'~', b"5") => Some(Key::PageUp),
        (b'~', b"6") => Some(Key::PageDown),
        _ => None,
    };
    (key, mods)
}

fn one(b: &[u8]) -> (Option<Key>, Mods, usize) {
    let plain = Mods::default();
    if b[0] == 0x1B {
        if b.len() == 1 {
            return (Some(Key::Escape), plain, 1);
        }
        if b[1] == b'[' && b.len() > 2 {
            let end = b[2..].iter().position(|c| (0x40..=0x7E).contains(c)).map(|p| p + 2);
            let Some(end) = end else { return (None, plain, b.len()) };
            let (key, mods) = navigation(&b[2..=end]);
            return (key, mods, end + 1);
        }
        let (key, mods, used) = one(&b[1..]);
        let alt = match key {
            Some(Key::Char(c)) => Some(Key::Alt(c)),
            Some(Key::Enter) => Some(Key::Alt('\n')),
            Some(Key::Tab) => Some(Key::Alt('\t')),
            Some(Key::Backspace) => Some(Key::Alt('\x08')),
            other => other,
        };
        return (alt, mods, used + 1);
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
            return (c.map(Key::Char), plain, len);
        }
    };
    (key, plain, 1)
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
        let shift = Mods { shift: true, ctrl: false };
        let both = Mods { shift: true, ctrl: true };
        assert_eq!(parse_mods(b"\x1b[1;2A\x1b[3;6~\x1b[2;2~"), [(Key::Up, shift), (Key::Delete, both), (Key::Insert, shift)]);
    }
}
