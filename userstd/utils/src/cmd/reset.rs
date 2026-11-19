//! `reset`: put the terminal back into its normal modes and clear it (after a program left
//! it in raw mode or with odd colours).
pub fn main() {
    let _ = std::os::rustos::tty::set_modes(&std::io::stdin(), &std::os::rustos::tty::Modes::cooked());
    utils::out(b"\x1bc\x1b[0m\x1b[?25h\x1b[H\x1b[2J");
}
