//! `box`: the core utilities in one program. `/bin/ls`, `/bin/cp`, ... are links to it and it
//! runs the command its name (`argv[0]`) says; `box CMD ARGS...` works too, and `box` alone
//! lists the commands. One binary instead of fifty copies of std keeps the system small.
//! Each command is a module in `src/cmd/` (see `build.rs`).

include!(concat!(env!("OUT_DIR"), "/commands.rs"));

use std::os::rustos::process::CommandExt;

fn main() {
    let argv0 = std::env::args().next().unwrap_or_default();
    let name = argv0.rsplit('/').next().unwrap_or("").trim_start_matches('-').to_string();
    if let Some((_, f)) = COMMANDS.iter().find(|(n, _)| *n == name) {
        return f();
    }
    // `box CMD ARGS...`: run again under the command's name, so it sees normal arguments.
    let mut args = std::env::args().skip(1);
    match args.next() {
        Some(cmd) if COMMANDS.iter().any(|(n, _)| *n == cmd) => {
            let exe = std::env::current_exe().unwrap_or_else(|_| "/bin/box".into());
            let e = std::process::Command::new(exe).arg0(&cmd).args(args).exec();
            eprintln!("box: {cmd}: {}", utils::msg(&e));
            std::process::exit(126);
        }
        Some(cmd) => {
            eprintln!("box: {cmd}: no such command");
            std::process::exit(127);
        }
        None => {
            let names: Vec<&str> = COMMANDS.iter().map(|c| c.0).collect();
            utils::outln(&format!("box: the core utilities. Commands:\n{}", names.join(" ")));
        }
    }
}
