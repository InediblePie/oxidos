//! `hostname [NAME]`: print the machine's name, or (root) change it (`/etc/hostname`).
pub fn main() {
    match std::env::args().nth(1) {
        None => utils::outln(&utils::hostname()),
        Some(n) => {
            if !accounts::valid_name(&n.to_lowercase()) && !n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.') {
                utils::usage_error("hostname", &format!("'{n}' is not a valid host name"));
            }
            if let Err(e) = std::fs::write("/etc/hostname", format!("{n}\n")) {
                utils::fail("hostname", &format!("/etc/hostname: {}", utils::msg(&e)));
            }
        }
    }
}
