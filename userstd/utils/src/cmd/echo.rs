pub fn main() {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let (nl, words) = match words.split_first() {
        Some((first, rest)) if first == "-n" => (false, rest),
        _ => (true, &words[..]),
    };
    let mut s = words.join(" ");
    if nl {
        s.push('\n');
    }
    utils::out(s.as_bytes());
}
