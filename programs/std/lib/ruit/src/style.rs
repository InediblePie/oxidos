//! Colours and text attributes.

/// A terminal colour. The sixteen named colours work everywhere (including this OS's console);
/// `Indexed` and `Rgb` need a terminal that understands them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    /// The terminal's default.
    Reset,
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    /// Light grey (ANSI 7).
    Gray,
    /// Dark grey (bright black).
    DarkGray,
    LightRed,
    LightGreen,
    LightYellow,
    LightBlue,
    LightMagenta,
    LightCyan,
    White,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl Color {
    /// Append the SGR parameters that select this colour (`fg` or background).
    fn push_sgr(self, fg: bool, out: &mut String) {
        use std::fmt::Write;
        let base = if fg { 30 } else { 40 };
        let n = match self {
            Color::Reset => base + 9,
            Color::Black => base,
            Color::Red => base + 1,
            Color::Green => base + 2,
            Color::Yellow => base + 3,
            Color::Blue => base + 4,
            Color::Magenta => base + 5,
            Color::Cyan => base + 6,
            Color::Gray => base + 7,
            Color::DarkGray => base + 60,
            Color::LightRed => base + 61,
            Color::LightGreen => base + 62,
            Color::LightYellow => base + 63,
            Color::LightBlue => base + 64,
            Color::LightMagenta => base + 65,
            Color::LightCyan => base + 66,
            Color::White => base + 67,
            Color::Indexed(i) => {
                let _ = write!(out, ";{};5;{i}", base + 8);
                return;
            }
            Color::Rgb(r, g, b) => {
                let _ = write!(out, ";{};2;{r};{g};{b}", base + 8);
                return;
            }
        };
        let _ = write!(out, ";{n}");
    }
}

/// A set of text attributes (combine with `|`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifier(u8);

impl Modifier {
    pub const NONE: Modifier = Modifier(0);
    pub const BOLD: Modifier = Modifier(1);
    pub const DIM: Modifier = Modifier(2);
    pub const ITALIC: Modifier = Modifier(4);
    pub const UNDERLINE: Modifier = Modifier(8);
    pub const REVERSE: Modifier = Modifier(16);

    pub fn contains(self, other: Modifier) -> bool {
        self.0 & other.0 == other.0
    }
}

impl std::ops::BitOr for Modifier {
    type Output = Modifier;
    fn bitor(self, rhs: Modifier) -> Modifier {
        Modifier(self.0 | rhs.0)
    }
}

/// Foreground, background and attributes of a cell. `None` leaves what is underneath alone
/// when styles are layered with [`Style::patch`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub fg: Option<Color>,
    pub bg: Option<Color>,
    pub modifier: Modifier,
}

impl Style {
    pub const fn new() -> Style {
        Style { fg: None, bg: None, modifier: Modifier::NONE }
    }

    pub const fn fg(mut self, c: Color) -> Style {
        self.fg = Some(c);
        self
    }

    pub const fn bg(mut self, c: Color) -> Style {
        self.bg = Some(c);
        self
    }

    pub const fn bold(mut self) -> Style {
        self.modifier = Modifier(self.modifier.0 | Modifier::BOLD.0);
        self
    }

    pub const fn dim(mut self) -> Style {
        self.modifier = Modifier(self.modifier.0 | Modifier::DIM.0);
        self
    }

    pub const fn italic(mut self) -> Style {
        self.modifier = Modifier(self.modifier.0 | Modifier::ITALIC.0);
        self
    }

    pub const fn underline(mut self) -> Style {
        self.modifier = Modifier(self.modifier.0 | Modifier::UNDERLINE.0);
        self
    }

    pub const fn reverse(mut self) -> Style {
        self.modifier = Modifier(self.modifier.0 | Modifier::REVERSE.0);
        self
    }

    /// Layer `other` on top: its colours win where set, attributes are added.
    pub fn patch(self, other: Style) -> Style {
        Style { fg: other.fg.or(self.fg), bg: other.bg.or(self.bg), modifier: self.modifier | other.modifier }
    }

    /// The escape sequence that sets exactly this style (starting from a reset).
    pub fn sgr(self) -> String {
        let mut s = String::from("\x1b[0");
        if let Some(c) = self.fg {
            c.push_sgr(true, &mut s);
        }
        if let Some(c) = self.bg {
            c.push_sgr(false, &mut s);
        }
        for (m, code) in [(Modifier::BOLD, 1), (Modifier::DIM, 2), (Modifier::ITALIC, 3), (Modifier::UNDERLINE, 4), (Modifier::REVERSE, 7)] {
            if self.modifier.contains(m) {
                s.push_str(&format!(";{code}"));
            }
        }
        s.push('m');
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sgr_sequences() {
        assert_eq!(Style::new().sgr(), "\x1b[0m");
        assert_eq!(Style::new().fg(Color::Red).bg(Color::Black).bold().sgr(), "\x1b[0;31;40;1m");
        assert_eq!(Style::new().fg(Color::DarkGray).sgr(), "\x1b[0;90m");
        assert_eq!(Style::new().bg(Color::Indexed(200)).sgr(), "\x1b[0;48;5;200m");
        assert_eq!(Style::new().fg(Color::Rgb(1, 2, 3)).reverse().sgr(), "\x1b[0;38;2;1;2;3;7m");
    }

    #[test]
    fn patch_layers() {
        let a = Style::new().fg(Color::Red).bold();
        let b = Style::new().bg(Color::Blue).reverse();
        let p = a.patch(b);
        assert_eq!((p.fg, p.bg), (Some(Color::Red), Some(Color::Blue)));
        assert!(p.modifier.contains(Modifier::BOLD | Modifier::REVERSE));
        assert_eq!(a.patch(Style::new().fg(Color::Green)).fg, Some(Color::Green));
    }
}
