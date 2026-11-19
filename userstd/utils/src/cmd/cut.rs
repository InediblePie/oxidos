//! `cut -f LIST [-d SEP] | -c LIST [FILE...]`: select fields or characters. LIST is like
//! `1,3-5,7-`.
use utils::{Opts, out};

fn parse_list(s: &str) -> Vec<(usize, usize)> {
    s.split(',')
        .map(|r| {
            let (a, b) = r.split_once('-').unwrap_or((r, r));
            let a = if a.is_empty() { 1 } else { a.parse().unwrap_or_else(|_| utils::usage_error("cut", &format!("bad list '{s}'"))) };
            let b = if b.is_empty() { usize::MAX } else { b.parse().unwrap_or_else(|_| utils::usage_error("cut", &format!("bad list '{s}'"))) };
            (a, b)
        })
        .collect()
}

pub fn main() {
    let o = Opts::parse("cut", &["f", "d", "c"]);
    let sep = o.value(&["d"]).unwrap_or("\t").chars().next().unwrap_or('\t');
    let (data, ok) = utils::read_inputs("cut", &o.rest);
    let text = String::from_utf8_lossy(&data);
    let inl = |list: &[(usize, usize)], i: usize| list.iter().any(|&(a, b)| a <= i && i <= b);
    let mut s = String::new();
    if let Some(l) = o.value(&["c"]) {
        let list = parse_list(l);
        for line in text.lines() {
            s.extend(line.chars().enumerate().filter(|(i, _)| inl(&list, i + 1)).map(|(_, c)| c));
            s.push('\n');
        }
    } else if let Some(l) = o.value(&["f"]) {
        let list = parse_list(l);
        for line in text.lines() {
            if !line.contains(sep) {
                s.push_str(line);
            } else {
                let fields: Vec<&str> = line.split(sep).enumerate().filter(|(i, _)| inl(&list, i + 1)).map(|(_, f)| f).collect();
                s.push_str(&fields.join(&sep.to_string()));
            }
            s.push('\n');
        }
    } else {
        utils::usage_error("cut", "usage: cut -f LIST [-d SEP] | -c LIST [FILE...]");
    }
    out(s.as_bytes());
    std::process::exit(!ok as i32);
}
