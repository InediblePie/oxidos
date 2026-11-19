pub fn main() {
    if let Err(e) = std::os::rustos::fs::sync() {
        eprintln!("sync: {}", utils::msg(&e));
        std::process::exit(1);
    }
}
