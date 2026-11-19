use std::fs::OpenOptions;

pub fn main() {
    let mut status = 0;
    for f in std::env::args().skip(1) {
        if let Err(e) = OpenOptions::new().write(true).create(true).open(&f) {
            eprintln!("touch: {f}: {}", utils::msg(&e));
            status = 1;
        }
    }
    std::process::exit(status);
}
