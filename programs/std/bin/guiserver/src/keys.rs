//! The keyboard's byte stream, split into the server's own shortcuts and what goes to the
//! window with the focus. Alt arrives as an Escape before the key.

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    NewTerminal,
    NextWindow,
    Close,
    Maximize,
    Files,
    Screenshot,
    Quit,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Piece {
    Keys(Vec<u8>),
    Do(Action),
}

fn shortcut(byte: u8) -> Option<Action> {
    Some(match byte {
        b'\r' | b'\n' => Action::NewTerminal,
        b'\t' => Action::NextWindow,
        b'q' => Action::Close,
        b'm' => Action::Maximize,
        // With Ctrl: T, F, S and Q.
        0x14 => Action::NewTerminal,
        0x06 => Action::Files,
        0x13 => Action::Screenshot,
        0x11 => Action::Quit,
        _ => return None,
    })
}

#[derive(Default)]
pub struct Splitter {
    /// An Escape that ended a batch: the key it belongs to may not be here yet.
    held: bool,
}

impl Splitter {
    pub fn holding(&self) -> bool {
        self.held
    }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<Piece> {
        let mut out = Vec::new();
        let mut plain = Vec::new();
        let mut escape = std::mem::take(&mut self.held);
        for &b in bytes {
            if escape {
                escape = false;
                if let Some(action) = shortcut(b) {
                    if !plain.is_empty() {
                        out.push(Piece::Keys(std::mem::take(&mut plain)));
                    }
                    out.push(Piece::Do(action));
                    continue;
                }
                plain.push(0x1b);
            }
            if b == 0x1b {
                escape = true;
            } else {
                plain.push(b);
            }
        }
        self.held = escape;
        if !plain.is_empty() {
            out.push(Piece::Keys(plain));
        }
        out
    }

    /// Nothing followed: the Escape was a key of its own.
    pub fn flush(&mut self) -> Vec<Piece> {
        if std::mem::take(&mut self.held) { vec![Piece::Keys(vec![0x1b])] } else { Vec::new() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_and_the_rest() {
        let mut s = Splitter::default();
        assert_eq!(s.push(b"ab\x1bq\x1b[A"), [Piece::Keys(b"ab".to_vec()), Piece::Do(Action::Close), Piece::Keys(b"\x1b[A".to_vec())]);
        assert_eq!(s.push(b"x\x1b"), [Piece::Keys(b"x".to_vec())]);
        assert!(s.holding());
        assert_eq!(s.push(b"\t"), [Piece::Do(Action::NextWindow)]);
        assert_eq!(s.push(b"\x1b"), []);
        assert_eq!(s.flush(), [Piece::Keys(vec![0x1b])]);
        assert_eq!(s.push(b"\x1b\x1b\n"), [Piece::Keys(vec![0x1b]), Piece::Do(Action::NewTerminal)]);
    }
}
