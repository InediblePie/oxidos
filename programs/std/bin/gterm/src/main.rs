//! `gterm [-e PROGRAM ARGS...]`: a terminal window running the shell (or a program).

#![cfg_attr(not(target_os = "rustos"), allow(dead_code))]

#[cfg(target_os = "rustos")]
mod term;
mod vt;

fn main() {
    #[cfg(target_os = "rustos")]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if let Err(e) = term::run(args) {
            eprintln!("gterm: {e}");
            std::process::exit(1);
        }
    }
}
