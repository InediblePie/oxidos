//! `dirname PATH`: PATH without its last component.
pub fn main() {
    let Some(p) = std::env::args().nth(1) else { utils::usage_error("dirname", "usage: dirname PATH") };
    let t = p.trim_end_matches('/');
    let d = match t.rfind('/') {
        Some(0) => "/",
        Some(i) => t[..i].trim_end_matches('/'),
        None if p.starts_with('/') => "/",
        None => ".",
    };
    utils::outln(if d.is_empty() { "/" } else { d });
}
