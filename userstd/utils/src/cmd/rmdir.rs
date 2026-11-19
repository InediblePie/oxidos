//! `rmdir DIR...`: remove empty directories.
pub fn main() {
    let mut status = 0;
    for d in std::env::args().skip(1) {
        if let Err(e) = std::fs::remove_dir(&d) {
            eprintln!("rmdir: {d}: {}", utils::msg(&e));
            status = 1;
        }
    }
    std::process::exit(status);
}
