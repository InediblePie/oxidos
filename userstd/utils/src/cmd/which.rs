//! `which [-a] NAME...`: where in `$PATH` a command is.
use std::os::rustos::fs::MetadataExt;

pub fn main() {
    let o = utils::Opts::parse("which", &[]);
    let all = o.has(&["a"]);
    let path = std::env::var("PATH").unwrap_or_else(|_| "/bin:/usr/bin".into());
    let mut status = 0;
    for name in &o.rest {
        let mut found = false;
        let candidates: Vec<String> = if name.contains('/') { vec![name.clone()] } else { path.split(':').filter(|d| !d.is_empty()).map(|d| format!("{}/{name}", d.trim_end_matches('/'))).collect() };
        for c in candidates {
            if std::fs::metadata(&c).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0) {
                utils::outln(&c);
                found = true;
                if !all {
                    break;
                }
            }
        }
        if !found {
            eprintln!("which: no {name} in {path}");
            status = 1;
        }
    }
    std::process::exit(status);
}
