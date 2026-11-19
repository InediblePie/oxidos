pub fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() != 2 {
        eprintln!("usage: mv SRC DST");
        std::process::exit(2);
    }
    let dst = utils::target_path(&a[0], &a[1]);
    if let Err(e) = std::fs::rename(&a[0], &dst) {
        eprintln!("mv: {}", utils::msg(&e));
        std::process::exit(1);
    }
}
