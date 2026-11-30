//! `whoami`: the name of the effective user.
fn main() {
    utils::outln(&utils::user_name(std::os::rustos::process::geteuid()));
}
