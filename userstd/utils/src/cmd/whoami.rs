//! `whoami`: the name of the effective user.
pub fn main() {
    utils::outln(&utils::user_name(std::os::rustos::process::geteuid()));
}
