fn main() {
    // A fresh generator seed for the next boot (ADR 0022); ignored when we are not root.
    utils::save_random_seed();
    // Only returns if the kernel refused (not root, ...).
    if let Err(e) = std::os::rustos::power::poweroff() {
        eprintln!("poweroff: {}", utils::msg(&e));
        std::process::exit(1);
    }
}
