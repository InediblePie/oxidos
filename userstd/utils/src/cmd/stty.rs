//! `stty [-a] | [raw|sane|cooked] [-]echo [-]icanon [-]isig [rows N] [cols N] [size]`:
//! show or change the terminal's modes and size.
use std::os::rustos::tty::{self, Modes};

pub fn main() {
    let stdin = std::io::stdin();
    let mut m = tty::modes(&stdin).unwrap_or_else(|e| utils::fail("stty", &format!("standard input: {}", utils::msg(&e))));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut cols, mut rows) = tty::window_size(&stdin).unwrap_or((80, 24));
    if args.is_empty() || args[0] == "-a" {
        let flag = |on: bool, n: &str| if on { n.to_string() } else { format!("-{n}") };
        utils::outln(&format!("rows {rows}; columns {cols}; {} {} {}", flag(m.canonical(), "icanon"), flag(m.echo(), "echo"), flag(m.signals(), "isig")));
        return;
    }
    let mut size_changed = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "raw" => m = m.raw(),
            "sane" | "cooked" => m = Modes::cooked(),
            "echo" | "-echo" => m.set_echo(!a.starts_with('-')),
            "icanon" | "-icanon" => m.set_canonical(!a.starts_with('-')),
            "isig" | "-isig" => m.set_signals(!a.starts_with('-')),
            "size" => utils::outln(&format!("{rows} {cols}")),
            "rows" | "cols" | "columns" => {
                let n: u16 = it.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| utils::usage_error("stty", &format!("{a} needs a number")));
                if a == "rows" { rows = n } else { cols = n }
                size_changed = true;
            }
            o => utils::usage_error("stty", &format!("unknown setting '{o}'")),
        }
    }
    if let Err(e) = tty::set_modes(&stdin, &m) {
        utils::fail("stty", &utils::msg(&e));
    }
    if size_changed {
        if let Err(e) = tty::set_window_size(&stdin, cols, rows) {
            utils::fail("stty", &utils::msg(&e));
        }
    }
}
