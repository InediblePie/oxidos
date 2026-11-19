//! `uname [-a] [-s] [-n] [-r] [-m]`: system name, host name, release, machine.
use utils::Opts;

pub fn main() {
    let o = Opts::parse("uname", &[]);
    let version = std::fs::read_to_string("/sys/version").unwrap_or_default();
    let release = version.split_whitespace().nth(1).unwrap_or("0.1").to_string();
    let all = o.has(&["a", "--all"]);
    let mut parts = Vec::new();
    if all || o.has(&["s"]) || o.flags.is_empty() {
        parts.push("rustos".to_string());
    }
    if all || o.has(&["n"]) {
        parts.push(utils::hostname());
    }
    if all || o.has(&["r"]) {
        parts.push(release);
    }
    if all || o.has(&["m"]) {
        parts.push("x86_64".into());
    }
    utils::outln(&parts.join(" "));
}
