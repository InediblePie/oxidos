//! The colours and sizes of the desktop. The accent colour is the user's choice
//! ([`crate::prefs`]).

use crate::canvas::{rgb, rgba};
use std::sync::atomic::{AtomicUsize, Ordering};

pub const WINDOW: u32 = rgb(0x1E, 0x22, 0x2E);
/// Behind lists, text and graphs: a step darker than the window.
pub const WELL: u32 = rgb(0x17, 0x1A, 0x24);
pub const SIDEBAR: u32 = rgb(0x1A, 0x1D, 0x28);
pub const SURFACE: u32 = rgb(0x2A, 0x2F, 0x3F);
pub const SURFACE_HOVER: u32 = rgb(0x35, 0x3C, 0x50);
pub const BORDER: u32 = rgb(0x3D, 0x45, 0x5C);
pub const TEXT: u32 = rgb(0xE6, 0xE9, 0xF2);
pub const DIM: u32 = rgb(0x93, 0x9B, 0xB3);
pub const GOOD: u32 = rgb(0x5F, 0xD3, 0x8D);
pub const WARN: u32 = rgb(0xF2, 0xC1, 0x4E);
pub const BAD: u32 = rgb(0xF0, 0x6B, 0x6B);
pub const PURPLE: u32 = rgb(0xB9, 0x8C, 0xFF);

pub const TITLE_ACTIVE: u32 = rgb(0x32, 0x39, 0x4E);
pub const TITLE_INACTIVE: u32 = rgb(0x26, 0x2A, 0x37);
pub const PANEL: u32 = rgba(0x14, 0x17, 0x22, 0xE6);

pub const RADIUS: i32 = 8;
pub const FONT: u16 = 15;
pub const FONT_SMALL: u16 = 13;
pub const FONT_HEADING: u16 = 22;
pub const MONO: u16 = 15;

/// Name, colour and darker colour of each accent.
pub const ACCENTS: [(&str, u32, u32); 6] = [
    ("Blue", rgb(0x6C, 0x9B, 0xFF), rgb(0x47, 0x6F, 0xD6)),
    ("Purple", rgb(0xA7, 0x8B, 0xFA), rgb(0x76, 0x59, 0xCF)),
    ("Teal", rgb(0x3F, 0xC9, 0xB0), rgb(0x26, 0x8E, 0x7D)),
    ("Green", rgb(0x6C, 0xC8, 0x6C), rgb(0x42, 0x90, 0x4A)),
    ("Orange", rgb(0xF2, 0xA0, 0x54), rgb(0xBE, 0x70, 0x2E)),
    ("Pink", rgb(0xF0, 0x6B, 0xA8), rgb(0xBC, 0x45, 0x7E)),
];

static ACCENT_CHOICE: AtomicUsize = AtomicUsize::new(0);

/// The built-in wallpapers: name and the colours at the top and bottom.
pub const WALLPAPERS: [(&str, u32, u32); 6] = [
    ("Aurora", rgb(0x17, 0x1C, 0x3A), rgb(0x3A, 0x1E, 0x4F)),
    ("Midnight", rgb(0x0B, 0x10, 0x20), rgb(0x16, 0x22, 0x40)),
    ("Ember", rgb(0x24, 0x12, 0x1E), rgb(0x4A, 0x1F, 0x22)),
    ("Forest", rgb(0x0E, 0x1F, 0x1C), rgb(0x1B, 0x35, 0x2A)),
    ("Slate", rgb(0x22, 0x26, 0x31), rgb(0x2E, 0x33, 0x42)),
    ("Plain", rgb(0x1B, 0x1F, 0x2B), rgb(0x1B, 0x1F, 0x2B)),
];

pub fn set_accent(index: usize) {
    ACCENT_CHOICE.store(index.min(ACCENTS.len() - 1), Ordering::Relaxed);
}

pub fn accent() -> u32 {
    ACCENTS[ACCENT_CHOICE.load(Ordering::Relaxed)].1
}

/// The accent behind white text.
pub fn accent_dark() -> u32 {
    ACCENTS[ACCENT_CHOICE.load(Ordering::Relaxed)].2
}
