//! `sha256sum [FILE...]`: print the SHA-256 of each file (of standard input without one, or for
//! `-`).
use std::io::Read;

fn digest(mut from: impl Read) -> std::io::Result<String> {
    let mut hash = accounts::Sha256::default();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hash.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(hash.finish().iter().map(|b| format!("{b:02x}")).collect())
}

fn main() {
    let mut files: Vec<String> = std::env::args().skip(1).collect();
    if files.is_empty() {
        files.push("-".into());
    }
    let mut ok = true;
    for name in files {
        let sum = if name == "-" { digest(std::io::stdin().lock()) } else { std::fs::File::open(&name).and_then(digest) };
        match sum {
            Ok(sum) => utils::outln(&format!("{sum}  {name}")),
            Err(e) => {
                eprintln!("sha256sum: {name}: {}", utils::msg(&e));
                ok = false;
            }
        }
    }
    std::process::exit(if ok { 0 } else { 1 });
}
