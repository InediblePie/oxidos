//! `xargs [-n N] [COMMAND [ARGS...]]`: run COMMAND with words from standard input as extra
//! arguments (default command: echo).
use std::io::Read;

pub fn main() {
    let o = utils::Opts::parse("xargs", &["n"]);
    let per = o.num("xargs", &["n"]).map_or(usize::MAX, |n| n.max(1) as usize);
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let words: Vec<String> = input.split_whitespace().map(String::from).collect();
    let cmd = if o.rest.is_empty() { vec!["echo".to_string()] } else { o.rest.clone() };
    let mut status = 0;
    for chunk in words.chunks(per.min(words.len().max(1))) {
        match std::process::Command::new(&cmd[0]).args(&cmd[1..]).args(chunk).stdin(std::process::Stdio::null()).status() {
            Ok(s) if s.success() => {}
            Ok(_) => status = 123,
            Err(e) => utils::fail("xargs", &format!("{}: {}", cmd[0], utils::msg(&e))),
        }
    }
    std::process::exit(status);
}
