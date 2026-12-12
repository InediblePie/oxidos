//! The GUI framework of rust_os (ADR 0024, `docs/GUI.md`).
//!
//! A program with a window implements [`App`] and calls [`run`]; its [`App::ui`] draws the
//! whole window each time something happens, with the widgets of [`Ui`] or directly on the
//! [`Canvas`]. The display server (`startgui`) owns the screen, decorates and stacks the
//! windows and passes input on.
//!
//! ```no_run
//! struct Counter(u32);
//! impl gui::App for Counter {
//!     fn ui(&mut self, ui: &mut gui::Ui) {
//!         ui.heading("Counter");
//!         if ui.button("Add one") {
//!             self.0 += 1;
//!         }
//!         ui.label(&format!("{}", self.0));
//!     }
//! }
//! fn main() -> std::io::Result<()> {
//!     gui::run(gui::Window::new("Counter", 320, 200), Counter(0))
//! }
//! ```
//!
//! Drawing, fonts, widgets and the wire format work on any host, so they are tested there.

pub mod canvas;
pub mod client;
#[cfg(target_os = "rustos")]
pub mod device;
pub mod font;
pub mod keys;
pub mod proto;
mod raster;
pub mod theme;
pub mod ui;

pub use canvas::{Canvas, rgb, rgba};
pub use client::{App, Waker, Window, run};
pub use font::{Face, Fonts};
pub use gfxabi::Rect;
pub use keys::Key;
pub use ui::{Input, Ui};
