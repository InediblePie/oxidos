pub fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() != 1 {
        eprintln!("usage: readlink LINK");
        std::process::exit(2);
    }
    match std::fs::read_link(&a[0]) {
        Ok(t) => utils::outln(&t.to_string_lossy()),
        Err(e) => {
            eprintln!("readlink: {}: {}", a[0], utils::msg(&e));
            std::process::exit(1);
        }
    }
}
