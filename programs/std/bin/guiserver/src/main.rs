//! `startgui`: the display server of the GUI (ADR 0024, `docs/GUI.md`).
//!
//! It takes the screen (`/dev/gpu`) and the keyboard and pointer (`/dev/input`) from the
//! console, starts the programs of the session and stays until it is told to leave; then the
//! console comes back.

#![cfg_attr(not(target_os = "rustos"), allow(dead_code))]

mod damage;
mod keys;
mod look;
mod pointer;
#[cfg(any(target_os = "rustos", test))]
mod shell;
#[cfg(target_os = "rustos")]
mod server;
mod wm;

const USAGE: &str = "usage: startgui [PROGRAM...]
Take over the screen and run a graphical session: a desktop, and the programs
named, if any.

  Alt+Enter     new terminal          Alt+Tab       next window
  Alt+Q         close window          Alt+M         maximize window
  Ctrl+Alt+T    new terminal          Ctrl+Alt+F    files
  Ctrl+Alt+S    screenshot
  Ctrl+Alt+Q    end the session       Ctrl+Alt+Esc  give up (kills the server)
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{USAGE}");
        return;
    }
    #[cfg(target_os = "rustos")]
    if let Err(e) = server::run(args) {
        eprintln!("startgui: {e}");
        std::process::exit(1);
    }
}
