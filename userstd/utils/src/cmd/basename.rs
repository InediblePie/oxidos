//! `basename PATH [SUFFIX]`: the last component of PATH (without SUFFIX).
pub fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let Some(p) = a.first() else { utils::usage_error("basename", "usage: basename PATH [SUFFIX]") };
    let t = p.trim_end_matches('/');
    let mut b = if t.is_empty() && p.starts_with('/') { "/" } else { t.rsplit('/').next().unwrap_or("") }.to_string();
    if let Some(s) = a.get(1) {
        if b != *s && b.ends_with(s.as_str()) {
            b.truncate(b.len() - s.len());
        }
    }
    utils::outln(&b);
}
