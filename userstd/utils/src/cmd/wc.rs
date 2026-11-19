//! `wc [-l] [-w] [-c] [FILE...]`: count lines, words and bytes.
use utils::{Opts, outln};

pub fn main() {
    let o = Opts::parse("wc", &[]);
    let (mut l, mut w, mut c) = (o.has(&["l", "--lines"]), o.has(&["w", "--words"]), o.has(&["c", "m", "--bytes"]));
    if !(l || w || c) {
        (l, w, c) = (true, true, true);
    }
    let report = |d: &[u8], name: &str| -> (usize, usize, usize) {
        let counts = (d.iter().filter(|&&b| b == b'\n').count(), d.split(|b| b.is_ascii_whitespace()).filter(|w| !w.is_empty()).count(), d.len());
        let mut s = String::new();
        if l {
            s.push_str(&format!("{} ", counts.0));
        }
        if w {
            s.push_str(&format!("{} ", counts.1));
        }
        if c {
            s.push_str(&format!("{} ", counts.2));
        }
        s.push_str(name);
        outln(&s);
        counts
    };
    if o.rest.is_empty() {
        let (d, _) = utils::read_inputs("wc", &[]);
        report(&d, "");
        return;
    }
    let mut status = 0;
    let mut total = (0, 0, 0);
    for f in &o.rest {
        match std::fs::read(f) {
            Ok(d) => {
                let t = report(&d, f);
                total = (total.0 + t.0, total.1 + t.1, total.2 + t.2);
            }
            Err(e) => {
                eprintln!("wc: {f}: {}", utils::msg(&e));
                status = 1;
            }
        }
    }
    if o.rest.len() > 1 {
        let mut s = String::new();
        if l {
            s.push_str(&format!("{} ", total.0));
        }
        if w {
            s.push_str(&format!("{} ", total.1));
        }
        if c {
            s.push_str(&format!("{} ", total.2));
        }
        outln(&format!("{s}total"));
    }
    std::process::exit(status);
}
