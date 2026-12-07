//! # ruit: rust-ui-terminal
//!
//! A small terminal UI library in the spirit of ncurses, written the Rust way: no global
//! state, no hidden screen, no manual `refresh()`. A program owns a [`Terminal`], and each
//! turn of its loop describes the whole screen as values:
//!
//! ```ignore
//! use ruit::{Block, Constraint::*, Paragraph, Style, Terminal, SysBackend};
//!
//! let mut term = Terminal::new(SysBackend::open().expect("needs a terminal"))?;
//! loop {
//!     term.draw(|f| {
//!         let [title, body] = f.area().rows(&[Length(1), Fill(1)])[..] else { return };
//!         f.render(Paragraph::new("my app").style(Style::new().reverse()), title);
//!         let frame = Block::new().title("Hello");
//!         let inner = frame.inner(body);
//!         f.render(&frame, body);
//!         f.render(Paragraph::new("press q"), inner);
//!     })?;
//!     if let Some(ruit::Key::Char('q')) = term.read_key() { break }
//! }
//! ```
//!
//! The pieces:
//!
//! * [`Rect`] and [`Constraint`]: layout by splitting rectangles.
//! * [`Style`], [`Color`], [`Modifier`]: how text looks (16 colours, bold, reverse, ...).
//! * [`Buffer`]: the grid of cells widgets draw into. [`Terminal::draw`] compares it with
//!   what the screen shows and writes only the differences.
//! * [`widgets`]: [`Block`], [`Paragraph`], [`List`], [`Input`], [`KeyHints`], and the
//!   [`Widget`] / [`StatefulWidget`] traits for your own.
//! * [`Backend`]: where bytes go and keys come from. [`SysBackend`] is this OS's console
//!   (raw mode restored on drop, even after a panic); [`TestBackend`] records output for
//!   tests. Everything but `SysBackend` builds and tests on the host.
//!
//! Limits: one cell per character (no wide or combining characters); no mouse; keys are
//! decoded by the `lineedit` crate ([`Key`]).

mod buffer;
mod geom;
mod style;
mod terminal;
pub mod widgets;

pub use buffer::{Buffer, Cell};
pub use geom::{Constraint, Direction, Rect};
pub use lineedit::Key;
pub use style::{Color, Modifier, Style};
#[cfg(target_os = "rustos")]
pub use terminal::SysBackend;
pub use terminal::{Backend, Frame, Terminal, TestBackend};
pub use widgets::{
    Align, Block, BorderKind, Input, InputEvent, KeyHints, Line, List, ListState, Paragraph, Span, StatefulWidget, Text, Widget,
};
