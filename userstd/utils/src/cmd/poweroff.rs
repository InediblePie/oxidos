pub fn main() {
    // Only returns if the kernel refused (not root, ...).
    if let Err(e) = std::os::rustos::power::poweroff() {
        eprintln!("poweroff: {}", utils::msg(&e));
        std::process::exit(1);
    }
}
