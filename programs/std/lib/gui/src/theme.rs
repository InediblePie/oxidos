//! The colours and sizes of the desktop.

use crate::canvas::{rgb, rgba};

pub const WINDOW: u32 = rgb(0x1E, 0x22, 0x2E);
pub const SURFACE: u32 = rgb(0x2A, 0x2F, 0x3F);
pub const SURFACE_HOVER: u32 = rgb(0x35, 0x3C, 0x50);
pub const BORDER: u32 = rgb(0x3D, 0x45, 0x5C);
pub const TEXT: u32 = rgb(0xE6, 0xE9, 0xF2);
pub const DIM: u32 = rgb(0x93, 0x9B, 0xB3);
pub const ACCENT: u32 = rgb(0x6C, 0x9B, 0xFF);
pub const ACCENT_DARK: u32 = rgb(0x47, 0x6F, 0xD6);
pub const GOOD: u32 = rgb(0x5F, 0xD3, 0x8D);
pub const WARN: u32 = rgb(0xF2, 0xC1, 0x4E);
pub const BAD: u32 = rgb(0xF0, 0x6B, 0x6B);

pub const TITLE_ACTIVE: u32 = rgb(0x32, 0x39, 0x4E);
pub const TITLE_INACTIVE: u32 = rgb(0x26, 0x2A, 0x37);
pub const PANEL: u32 = rgba(0x14, 0x17, 0x22, 0xE6);

pub const RADIUS: i32 = 8;
pub const FONT: u16 = 15;
pub const FONT_SMALL: u16 = 13;
pub const FONT_HEADING: u16 = 22;
pub const MONO: u16 = 15;
