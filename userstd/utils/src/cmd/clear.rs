//! `clear`: clear the terminal screen.
pub fn main() {
    utils::out(b"\x1b[H\x1b[2J");
}
