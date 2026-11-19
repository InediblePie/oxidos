//! `uniq [-c] [-d] [-u] [FILE]`: drop repeated adjacent lines (`-c` counts them, `-d` shows
//! only repeated ones, `-u` only unique ones).
use utils::{Opts, out};

pub fn main() {
    let o = Opts::parse("uniq", &[]);
    let (count, dups, uniques) = (o.has(&["c"]), o.has(&["d"]), o.has(&["u"]));
    let (data, ok) = utils::read_inputs("uniq", &o.rest);
    let text = String::from_utf8_lossy(&data);
    let mut s = String::new();
    let mut emit = |l: &str, n: usize| {
        if (dups && n < 2) || (uniques && n > 1) {
            return;
        }
        if count {
            s.push_str(&format!("{n:7} "));
        }
        s.push_str(l);
        s.push('\n');
    };
    let mut prev: Option<(&str, usize)> = None;
    for l in text.lines() {
        match &mut prev {
            Some((p, n)) if *p == l => *n += 1,
            _ => {
                if let Some((p, n)) = prev {
                    emit(p, n);
                }
                prev = Some((l, 1));
            }
        }
    }
    if let Some((p, n)) = prev {
        emit(p, n);
    }
    out(s.as_bytes());
    std::process::exit(!ok as i32);
}
