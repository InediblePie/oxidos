//! Framebuffer text console (8x8 bitmap font drawn at 2x scale).
//!
//! The text lives in a character grid in ordinary RAM; the framebuffer is only ever *written*.
//! (Video memory is slow to read, especially on real hardware where it is uncached or
//! write-combining: scrolling by copying framebuffer rows made every new line visibly crawl.)
//! Scrolling shifts the grid and redraws just the cells whose character changed.
//!
//! The console understands the common ANSI/VT100 escape sequences (cursor movement, erasing,
//! the 16 colours, insert/delete; see `Console::csi`), enough for a line editor, a pager and a
//! full-screen text editor. The same bytes also go to the serial port, where the terminal
//! emulator on the other end interprets them. A block cursor marks the write position.

use font8x8::legacy::BASIC_LEGACY;
use limine::framebuffer::Framebuffer;
use crate::sync::SpinLock as Mutex;

const SCALE: usize = 2;
const CELL_W: usize = 8 * SCALE;
const CELL_H: usize = 8 * SCALE;

/// The 16 ANSI colours (0-7 normal, 8-15 bright). 0 is the screen background, 7 the text colour.
const PALETTE: [(u8, u8, u8); 16] = [
    (0x10, 0x10, 0x18),
    (0xCC, 0x48, 0x48),
    (0x58, 0xB8, 0x60),
    (0xC8, 0xA0, 0x40),
    (0x58, 0x88, 0xE0),
    (0xB8, 0x68, 0xC8),
    (0x48, 0xB0, 0xB8),
    (0xCC, 0xCC, 0xCC),
    (0x70, 0x70, 0x80),
    (0xFF, 0x70, 0x70),
    (0x80, 0xE8, 0x88),
    (0xF0, 0xD0, 0x60),
    (0x80, 0xB0, 0xFF),
    (0xE0, 0x90, 0xF0),
    (0x70, 0xE0, 0xE8),
    (0xFF, 0xFF, 0xFF),
];
const DEFAULT_ATTR: u8 = 0x07; // background 0, foreground 7

const MAX_COLS: usize = 256;
const MAX_ROWS: usize = 160;

/// A screen cell: character in the low byte, colours in the high byte (`bg << 4 | fg`).
type Cell = u16;
const BLANK: Cell = (DEFAULT_ATTR as u16) << 8 | b' ' as u16;
/// A value no cell ever has, to force a redraw.
const STALE: Cell = 0xFFFF;

/// What the program wants on screen and what is currently drawn, `rows x cols` cells each
/// (static: the console starts before the heap exists). Only touched under the `CONSOLE` lock.
static mut CELLS: [Cell; MAX_COLS * MAX_ROWS] = [BLANK; MAX_COLS * MAX_ROWS];
static mut SHOWN: [Cell; MAX_COLS * MAX_ROWS] = [BLANK; MAX_COLS * MAX_ROWS];

/// Escape-sequence parser state (the subset of ANSI/VT100 listed in `csi`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Parse {
    Text,
    Esc,
    Csi,
    /// A sequence we do not interpret (`ESC ]` ... BEL, `ESC (` x): skipped.
    Skip(u8),
}

const MAX_PARAMS: usize = 8;

struct Console {
    base: *mut u8,
    pitch: usize,
    width: usize,
    height: usize,
    shifts: (u8, u8, u8),
    cols: usize,
    rows: usize,
    x: usize,
    y: usize,
    cells: *mut Cell,
    shown: *mut Cell,
    /// Colours of the text being written, bold (drawn as the bright colour) and reverse video.
    fg: u8,
    bg: u8,
    bold: bool,
    reverse: bool,
    parse: Parse,
    params: [u16; MAX_PARAMS],
    nparams: usize,
    private: bool,
    saved: (usize, usize),
    cursor_on: bool,
    /// A program owns the screen (`gpu`): keep the text, draw nothing.
    suspended: bool,
    /// Cell the cursor block is currently drawn over.
    cursor_at: Option<(usize, usize)>,
}

// SAFETY: the framebuffer pointer is only used while holding the CONSOLE lock.
unsafe impl Send for Console {}

static CONSOLE: Mutex<Option<Console>> = Mutex::new(None);

impl Console {
    fn pack(&self, (r, g, b): (u8, u8, u8)) -> u32 {
        (r as u32) << self.shifts.0 | (g as u32) << self.shifts.1 | (b as u32) << self.shifts.2
    }

    fn put_pixel(&self, x: usize, y: usize, color: u32) {
        // SAFETY: callers keep x < width and y < height; framebuffer is 32bpp.
        unsafe {
            (self.base.add(y * self.pitch + x * 4) as *mut u32).write_volatile(color);
        }
    }

    fn fill_rows(&self, y0: usize, y1: usize, color: u32) {
        for y in y0..y1.min(self.height) {
            for x in 0..self.width {
                self.put_pixel(x, y, color);
            }
        }
    }

    fn draw_glyph(&self, col: usize, row: usize, cell: Cell, invert: bool) {
        if self.suspended {
            return;
        }
        let glyph = BASIC_LEGACY[(cell & 0x7F) as usize];
        let attr = (cell >> 8) as usize;
        let (mut fg, mut bg) = (self.pack(PALETTE[attr & 15]), self.pack(PALETTE[attr >> 4]));
        if invert {
            (fg, bg) = (bg, fg);
        }
        let (px, py) = (col * CELL_W, row * CELL_H);
        for (gy, bits) in glyph.iter().enumerate() {
            // Build one scanline of the cell, then write it out (SCALE times).
            let mut line = [0u32; CELL_W];
            for gx in 0..8 {
                let color = if bits >> gx & 1 == 1 { fg } else { bg };
                line[gx * SCALE..(gx + 1) * SCALE].fill(color);
            }
            for sy in 0..SCALE {
                let dst = self.base.wrapping_add((py + gy * SCALE + sy) * self.pitch + px * 4) as *mut u32;
                for (i, &c) in line.iter().enumerate() {
                    // SAFETY: the cell lies inside the framebuffer (col < cols, row < rows).
                    unsafe { dst.add(i).write_volatile(c) };
                }
            }
        }
    }

    fn cell(&self, col: usize, row: usize) -> usize {
        row * self.cols + col
    }

    /// The cell value for `ch` in the current colours.
    fn styled(&self, ch: u8) -> Cell {
        let fg = if self.bold { self.fg | 8 } else { self.fg };
        let (fg, bg) = if self.reverse { (self.bg, fg) } else { (fg, self.bg) };
        ((bg as u16) << 4 | fg as u16) << 8 | ch as u16
    }

    /// Store `cell` in the grid and draw it if the screen does not show it yet.
    fn set_cell(&mut self, col: usize, row: usize, cell: Cell) {
        let i = self.cell(col, row);
        // SAFETY: i < cols * rows <= MAX_COLS * MAX_ROWS; we hold the console lock.
        unsafe {
            *self.cells.add(i) = cell;
            if *self.shown.add(i) != cell {
                self.draw_glyph(col, row, cell, false);
                *self.shown.add(i) = cell;
            }
        }
    }

    /// Draw every cell of rows `r0..r1` whose content differs from what the screen shows.
    fn sync_rows(&mut self, r0: usize, r1: usize) {
        for row in r0..r1 {
            for col in 0..self.cols {
                let i = self.cell(col, row);
                // SAFETY: inside the grid; we hold the console lock.
                let (want, have) = unsafe { (*self.cells.add(i), *self.shown.add(i)) };
                if want != have {
                    self.draw_glyph(col, row, want, false);
                    // SAFETY: as above.
                    unsafe { *self.shown.add(i) = want };
                }
            }
        }
    }

    /// Move rows `top+n..rows` up by `n` (n > 0) or rows `top..rows-n` down by `-n`, filling
    /// the vacated rows with blanks in the current background.
    fn shift_rows(&mut self, top: usize, n: isize) {
        let (cols, rows) = (self.cols, self.rows);
        let count = n.unsigned_abs().min(rows - top);
        let keep = (rows - top - count) * cols;
        let blank = self.styled(b' ');
        // SAFETY: all ranges lie inside the grid; we hold the console lock.
        unsafe {
            let base = self.cells.add(top * cols);
            if n > 0 {
                core::ptr::copy(base.add(count * cols), base, keep);
                core::slice::from_raw_parts_mut(base.add(keep), count * cols).fill(blank);
            } else {
                core::ptr::copy(base, base.add(count * cols), keep);
                core::slice::from_raw_parts_mut(base, count * cols).fill(blank);
            }
        }
        self.sync_rows(top, rows);
    }

    fn newline(&mut self) {
        self.x = 0;
        self.linefeed();
    }

    fn linefeed(&mut self) {
        self.y += 1;
        if self.y >= self.rows {
            self.shift_rows(0, 1);
            self.y = self.rows - 1;
        }
    }

    /// Blank the cells `from..to` (grid indices) in the current background.
    fn erase(&mut self, from: usize, to: usize) {
        let blank = self.styled(b' ');
        for i in from..to.min(self.cols * self.rows) {
            self.set_cell(i % self.cols, i / self.cols, blank);
        }
    }

    fn param(&self, i: usize, default: usize) -> usize {
        match self.params.get(i) {
            Some(&v) if i < self.nparams && v != 0 => v as usize,
            _ => default,
        }
    }

    fn sgr(&mut self) {
        if self.nparams == 0 {
            self.nparams = 1; // `ESC [ m` = reset
        }
        let mut i = 0;
        while i < self.nparams {
            let p = self.params[i];
            match p {
                0 => (self.fg, self.bg, self.bold, self.reverse) = (DEFAULT_ATTR & 15, DEFAULT_ATTR >> 4, false, false),
                1 => self.bold = true,
                22 => self.bold = false,
                7 => self.reverse = true,
                27 => self.reverse = false,
                30..=37 => self.fg = (p - 30) as u8,
                39 => self.fg = DEFAULT_ATTR & 15,
                40..=47 => self.bg = (p - 40) as u8,
                49 => self.bg = DEFAULT_ATTR >> 4,
                90..=97 => self.fg = (p - 90) as u8 + 8,
                100..=107 => self.bg = (p - 100) as u8 + 8,
                // 256-colour form `38;5;n` / `48;5;n`: the first 16 are ours, the rest are skipped.
                38 | 48 if i + 2 < self.nparams && self.params[i + 1] == 5 => {
                    let n = self.params[i + 2];
                    if n < 16 {
                        if p == 38 { self.fg = n as u8 } else { self.bg = n as u8 }
                    }
                    i += 2;
                }
                _ => {}
            }
            i += 1;
        }
    }

    /// A complete `ESC [ params final` sequence. Supported: cursor movement (`A B C D E F G H
    /// d f`), erase (`J K X`), insert/delete (`@ P L M`), scroll (`S T`), colours (`m`), save
    /// and restore (`s u`) and cursor visibility (`?25h`, `?25l`). Others are ignored.
    fn csi(&mut self, cmd: u8) {
        let (cols, rows) = (self.cols, self.rows);
        let n = self.param(0, 1);
        self.x = self.x.min(cols - 1); // a pending wrap is cancelled by any cursor command
        match cmd {
            b'A' => self.y = self.y.saturating_sub(n),
            b'B' | b'e' => self.y = (self.y + n).min(rows - 1),
            b'C' | b'a' => self.x = (self.x + n).min(cols - 1),
            b'D' => self.x = self.x.saturating_sub(n),
            b'E' => (self.x, self.y) = (0, (self.y + n).min(rows - 1)),
            b'F' => (self.x, self.y) = (0, self.y.saturating_sub(n)),
            b'G' | b'`' => self.x = (n - 1).min(cols - 1),
            b'd' => self.y = (n - 1).min(rows - 1),
            b'H' | b'f' => {
                self.y = (n - 1).min(rows - 1);
                self.x = (self.param(1, 1) - 1).min(cols - 1);
            }
            b'J' => {
                let here = self.cell(self.x, self.y);
                match self.param(0, 0) {
                    0 => self.erase(here, cols * rows),
                    1 => self.erase(0, here + 1),
                    _ => self.erase(0, cols * rows),
                }
            }
            b'K' => {
                let row = self.cell(0, self.y);
                match self.param(0, 0) {
                    0 => self.erase(row + self.x, row + cols),
                    1 => self.erase(row, row + self.x + 1),
                    _ => self.erase(row, row + cols),
                }
            }
            b'X' => {
                let here = self.cell(self.x, self.y);
                self.erase(here, here + n.min(cols - self.x));
            }
            b'P' => {
                // Delete characters at the cursor: the rest of the row moves left.
                let row = self.cell(0, self.y);
                let blank = self.styled(b' ');
                for col in self.x..cols {
                    // SAFETY: col + n < cols is inside the current row; we hold the console lock.
                    let v = if col + n < cols { unsafe { *self.cells.add(row + col + n) } } else { blank };
                    self.set_cell(col, self.y, v);
                }
            }
            b'@' => {
                // Insert blanks at the cursor: the rest of the row moves right.
                let row = self.cell(0, self.y);
                let blank = self.styled(b' ');
                for col in (self.x..cols).rev() {
                    // SAFETY: col - n >= x is inside the current row; we hold the console lock.
                    let v = if col >= self.x + n { unsafe { *self.cells.add(row + col - n) } } else { blank };
                    self.set_cell(col, self.y, v);
                }
            }
            b'L' => self.shift_rows(self.y, -(n as isize)),
            b'M' => self.shift_rows(self.y, n as isize),
            b'S' => self.shift_rows(0, n as isize),
            b'T' => self.shift_rows(0, -(n as isize)),
            b'm' => self.sgr(),
            b's' => self.saved = (self.x, self.y),
            b'u' => (self.x, self.y) = (self.saved.0.min(cols - 1), self.saved.1.min(rows - 1)),
            b'h' | b'l' if self.private && self.param(0, 0) == 25 => self.cursor_on = cmd == b'h',
            _ => {}
        }
    }

    fn put_char(&mut self, c: char) {
        match self.parse {
            Parse::Text => {}
            Parse::Esc => {
                self.parse = Parse::Text;
                match c {
                    '[' => {
                        self.parse = Parse::Csi;
                        self.params = [0; MAX_PARAMS];
                        self.nparams = 0;
                        self.private = false;
                    }
                    ']' => self.parse = Parse::Skip(0x07),
                    '(' | ')' => self.parse = Parse::Skip(0),
                    '7' => self.saved = (self.x, self.y),
                    '8' => (self.x, self.y) = (self.saved.0.min(self.cols - 1), self.saved.1.min(self.rows - 1)),
                    'c' => {
                        (self.fg, self.bg, self.bold, self.reverse, self.cursor_on) = (DEFAULT_ATTR & 15, DEFAULT_ATTR >> 4, false, false, true);
                        self.erase(0, self.cols * self.rows);
                        (self.x, self.y) = (0, 0);
                    }
                    _ => {}
                }
                return;
            }
            Parse::Csi => {
                match c {
                    '0'..='9' => {
                        if self.nparams == 0 {
                            self.nparams = 1;
                        }
                        let p = &mut self.params[self.nparams - 1];
                        *p = p.saturating_mul(10).saturating_add(c as u16 - '0' as u16);
                    }
                    ';' => {
                        if self.nparams == 0 {
                            self.nparams = 1;
                        }
                        // Parameters beyond the ones we keep overwrite the last slot.
                        if self.nparams < MAX_PARAMS {
                            self.nparams += 1;
                        } else {
                            self.params[MAX_PARAMS - 1] = 0;
                        }
                    }
                    '?' | '>' | '=' | '<' => self.private = true,
                    ' '..='/' => {} // intermediate bytes
                    '@'..='~' => {
                        self.parse = Parse::Text;
                        self.csi(c as u8);
                    }
                    _ => self.parse = Parse::Text,
                }
                return;
            }
            Parse::Skip(end) => {
                if end == 0 || c as u32 == end as u32 || c == '\x1b' {
                    self.parse = if c == '\x1b' && end != 0 { Parse::Esc } else { Parse::Text };
                }
                return;
            }
        }
        match c {
            '\n' => self.newline(),
            '\r' => self.x = 0,
            '\x08' => self.x = self.x.min(self.cols - 1).saturating_sub(1),
            '\x1b' => self.parse = Parse::Esc,
            '\x07' | '\0' => {}
            '\t' => {
                let to = ((self.x / 8 + 1) * 8).min(self.cols - 1);
                self.x = to.max(self.x.min(self.cols - 1));
            }
            _ => {
                let byte = if c.is_ascii() && !c.is_ascii_control() { c as u8 } else { b'?' };
                if self.x >= self.cols {
                    self.newline();
                }
                let cell = self.styled(byte);
                self.set_cell(self.x, self.y, cell);
                self.x += 1;
            }
        }
    }

    /// Remove the cursor block (before the screen changes).
    fn hide_cursor(&mut self) {
        if let Some((col, row)) = self.cursor_at.take() {
            let i = self.cell(col, row);
            // SAFETY: inside the grid; we hold the console lock.
            unsafe {
                self.draw_glyph(col, row, *self.cells.add(i), false);
                *self.shown.add(i) = *self.cells.add(i);
            }
        }
    }

    /// Draw the cursor block at the current position (after the screen changed).
    fn show_cursor(&mut self) {
        if !self.cursor_on {
            return;
        }
        let (col, row) = (self.x.min(self.cols - 1), self.y.min(self.rows - 1));
        let i = self.cell(col, row);
        // SAFETY: inside the grid; we hold the console lock.
        unsafe {
            self.draw_glyph(col, row, *self.cells.add(i), true);
            *self.shown.add(i) = STALE;
        }
        self.cursor_at = Some((col, row));
    }
}

/// Take over a Limine framebuffer. Returns false if the format is unsupported.
pub fn init(fb: &Framebuffer) -> bool {
    if fb.bpp() != 32 {
        return false;
    }
    let console = Console {
        base: fb.addr(),
        pitch: fb.pitch() as usize,
        width: fb.width() as usize,
        height: fb.height() as usize,
        shifts: (fb.red_mask_shift(), fb.green_mask_shift(), fb.blue_mask_shift()),
        cols: (fb.width() as usize / CELL_W).min(MAX_COLS),
        rows: (fb.height() as usize / CELL_H).min(MAX_ROWS),
        x: 0,
        y: 0,
        cells: &raw mut CELLS as *mut Cell,
        shown: &raw mut SHOWN as *mut Cell,
        fg: DEFAULT_ATTR & 15,
        bg: DEFAULT_ATTR >> 4,
        bold: false,
        reverse: false,
        parse: Parse::Text,
        params: [0; MAX_PARAMS],
        nparams: 0,
        private: false,
        saved: (0, 0),
        cursor_on: true,
        suspended: false,
        cursor_at: None,
    };
    if console.cols < 2 || console.rows < 2 {
        return false;
    }
    console.fill_rows(0, console.height, console.pack(PALETTE[0]));
    *CONSOLE.lock() = Some(console);
    true
}

pub fn write_str(s: &str) {
    if let Some(c) = CONSOLE.lock().as_mut() {
        c.hide_cursor();
        for ch in s.chars() {
            c.put_char(ch);
        }
        c.show_cursor();
    }
}

/// Stop drawing: a program is taking the screen.
pub fn suspend() {
    if let Some(c) = CONSOLE.lock().as_mut() {
        c.suspended = true;
    }
}

/// Draw everything again.
pub fn resume() {
    if let Some(c) = CONSOLE.lock().as_mut() {
        if !core::mem::replace(&mut c.suspended, false) {
            return;
        }
        c.fill_rows(0, c.height, c.pack(PALETTE[0]));
        for i in 0..c.cols * c.rows {
            // SAFETY: inside the grid; we hold the console lock.
            unsafe { *c.shown.add(i) = STALE };
        }
        c.sync_rows(0, c.rows);
        c.cursor_at = None;
        c.show_cursor();
    }
}

/// Columns and rows of the text grid, if there is a framebuffer.
pub fn size() -> Option<(usize, usize)> {
    CONSOLE.lock().as_ref().map(|c| (c.cols, c.rows))
}

/// # Safety
/// Only call from the panic path, when no other code will run again.
pub unsafe fn force_unlock() {
    // SAFETY: forwarded to the caller.
    unsafe { CONSOLE.force_unlock() };
}
