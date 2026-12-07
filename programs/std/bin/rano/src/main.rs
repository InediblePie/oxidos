//! `rano [-l] [-p] [FILE]`: a small nano-like editor with syntax highlighting, built on `ruit`.
//!
//! Ctrl-O writes the file, Ctrl-X exits, Ctrl-W searches, Ctrl-K/Ctrl-U cut and paste lines,
//! Ctrl-G goes to a line, Ctrl-T toggles syntax highlighting (Rust files), Ctrl-L line numbers,
//! Ctrl-Z / Alt-E undo and redo. `-l` starts with line numbers, `-p` with highlighting off.
#![cfg_attr(not(target_os = "rustos"), allow(dead_code))]

mod editor;
mod syntax;

#[cfg(target_os = "rustos")]
fn main() {
    use ruit::{SysBackend, Terminal};

    let mut path = None;
    let (mut numbers, mut plain) = (false, false);
    for a in std::env::args().skip(1) {
        match a.as_str() {
            "-l" | "--linenumbers" => numbers = true,
            "-p" | "--plain" => plain = true,
            "-h" | "--help" => {
                utils::outln("usage: rano [-l] [-p] [FILE]\n  -l  show line numbers\n  -p  no syntax highlighting\nCtrl-O save, Ctrl-X exit, Ctrl-W find, Ctrl-K cut, Ctrl-U paste, Ctrl-G go to line");
                return;
            }
            s if s.starts_with('-') && s.len() > 1 => utils::fail("rano", &format!("unknown option {s}")),
            _ if path.is_none() => path = Some(a),
            _ => utils::fail("rano", "only one file at a time"),
        }
    }
    let mut ed = match editor::Editor::open(path.clone()) {
        Ok(e) => e,
        Err(e) => utils::fail("rano", &format!("{}: {}", path.unwrap_or_default(), utils::msg(&e))),
    };
    ed.set_numbers(numbers);
    ed.set_highlight(!plain);
    let Some(backend) = SysBackend::open() else { utils::fail("rano", "needs a terminal") };
    let Ok(mut term) = Terminal::new(backend) else { utils::fail("rano", "cannot use the terminal") };
    loop {
        if term.draw(|f| ed.draw(f)).is_err() {
            break;
        }
        let Some(key) = term.read_key() else { break };
        if !ed.handle_key(key) {
            break;
        }
    }
}

#[cfg(not(target_os = "rustos"))]
fn main() {
    eprintln!("rano runs on rust_os (its logic is tested with `cargo test -p rano`)");
    std::process::exit(1);
}
