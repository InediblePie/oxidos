//! `yes [TEXT]`: print TEXT (default `y`) forever.
pub fn main() {
    let t: Vec<String> = std::env::args().skip(1).collect();
    let line = if t.is_empty() { "y".to_string() } else { t.join(" ") };
    let block = format!("{line}\n").repeat(512);
    loop {
        utils::out(block.as_bytes());
    }
}
