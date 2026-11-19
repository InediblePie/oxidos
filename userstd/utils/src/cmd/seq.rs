//! `seq [FIRST [STEP]] LAST`: print numbers.
pub fn main() {
    let a: Vec<i64> = std::env::args().skip(1).map(|s| s.parse().unwrap_or_else(|_| utils::usage_error("seq", &format!("'{s}' is not a number")))).collect();
    let (first, step, last) = match a[..] {
        [l] => (1, 1, l),
        [f, l] => (f, 1, l),
        [f, s, l] => (f, s, l),
        _ => utils::usage_error("seq", "usage: seq [FIRST [STEP]] LAST"),
    };
    if step == 0 {
        utils::usage_error("seq", "the step must not be 0");
    }
    let mut s = String::new();
    let mut i = first;
    while (step > 0 && i <= last) || (step < 0 && i >= last) {
        s.push_str(&format!("{i}\n"));
        if s.len() > 64 * 1024 {
            utils::out(s.as_bytes());
            s.clear();
        }
        i += step;
    }
    utils::out(s.as_bytes());
}
