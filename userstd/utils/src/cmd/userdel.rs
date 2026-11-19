//! `userdel [-r] USER`: remove a user account (root only); `-r` also removes its home.
use utils::{Accounts, Opts, fail, lock_accounts, require_root};

pub fn main() {
    let o = Opts::parse("userdel", &[]);
    require_root("userdel");
    let [name] = &o.rest[..] else { utils::usage_error("userdel", "usage: userdel [-r] USER") };
    if name == "root" {
        fail("userdel", "root cannot be removed");
    }
    let _lock = lock_accounts().unwrap_or_else(|e| fail("userdel", &utils::msg(&e)));
    let mut a = Accounts::load();
    let Some(i) = a.users.iter().position(|u| u.name == *name) else { fail("userdel", &format!("no user '{name}'")) };
    let user = a.users.remove(i);
    let running = std::fs::read_to_string("/sys/procs").unwrap_or_default().lines().skip(1).any(|l| l.split(' ').nth(2) == Some(&user.uid.to_string()));
    if running {
        eprintln!("userdel: warning: {name} still has running processes");
    }
    a.shadow.retain(|s| s.name != *name);
    for g in &mut a.groups {
        g.members.retain(|m| m != name);
    }
    a.save().unwrap_or_else(|e| fail("userdel", &utils::msg(&e)));
    if o.has(&["r"]) && user.home.starts_with("/home/") {
        if let Err(e) = std::fs::remove_dir_all(&user.home) {
            eprintln!("userdel: {}: {}", user.home, utils::msg(&e));
        }
    }
}
