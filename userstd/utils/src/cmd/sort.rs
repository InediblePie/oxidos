//! `sort [-r] [-n] [-u] [-f] [-k N] [-t SEP] [FILE...]`: sort lines.
use utils::{Opts, out};

pub fn main() {
    let o = Opts::parse("sort", &["k", "t"]);
    let (rev, num, uniq, fold) = (o.has(&["r"]), o.has(&["n"]), o.has(&["u"]), o.has(&["f"]));
    let key = o.num("sort", &["k"]).map(|k| (k.max(1) - 1) as usize);
    let sep = o.value(&["t"]).and_then(|s| s.chars().next());
    let (data, ok) = utils::read_inputs("sort", &o.rest);
    let text = String::from_utf8_lossy(&data);
    let field = |l: &str| -> String {
        let k = match key {
            None => l.to_string(),
            Some(k) => match sep {
                Some(c) => l.split(c).skip(k).collect::<Vec<_>>().join(&c.to_string()),
                None => l.split_whitespace().skip(k).collect::<Vec<_>>().join(" "),
            },
        };
        if fold { k.to_lowercase() } else { k }
    };
    let number = |s: &str| -> f64 {
        let t = s.trim_start();
        let end = t.char_indices().find(|&(i, c)| !(c.is_ascii_digit() || c == '.' || (i == 0 && c == '-'))).map_or(t.len(), |(i, _)| i);
        t[..end].parse().unwrap_or(0.0)
    };
    let mut lines: Vec<&str> = text.lines().collect();
    lines.sort_by(|a, b| {
        let (ka, kb) = (field(a), field(b));
        let ord = if num { number(&ka).partial_cmp(&number(&kb)).unwrap_or(std::cmp::Ordering::Equal).then_with(|| ka.cmp(&kb)) } else { ka.cmp(&kb) };
        if rev { ord.reverse() } else { ord }
    });
    if uniq {
        lines.dedup_by(|a, b| field(a) == field(b));
    }
    let mut s = String::new();
    for l in lines {
        s.push_str(l);
        s.push('\n');
    }
    out(s.as_bytes());
    std::process::exit(!ok as i32);
}
