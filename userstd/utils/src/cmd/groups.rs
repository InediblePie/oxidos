//! `groups [USER]`: the groups a user is in.
pub fn main() {
    let name = std::env::args().nth(1).unwrap_or_else(|| utils::user_name(std::os::rustos::process::getuid()));
    let u = utils::find_user(&name).unwrap_or_else(|| utils::fail("groups", &format!("{name}: no such user")));
    let gs: Vec<String> = utils::user_groups(&u).into_iter().map(|g| g.name).collect();
    utils::outln(&gs.join(" "));
}
