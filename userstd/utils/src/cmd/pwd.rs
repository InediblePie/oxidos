pub fn main() {
    match std::env::current_dir() {
        Ok(p) => utils::outln(&p.display().to_string()),
        Err(e) => {
            eprintln!("pwd: {}", utils::msg(&e));
            std::process::exit(1);
        }
    }
}
