pub fn main() {
    // Only returns if the kernel refused (not root, ...).
    if let Err(e) = std::os::rustos::power::reboot() {
        eprintln!("reboot: {}", utils::msg(&e));
        std::process::exit(1);
    }
}
