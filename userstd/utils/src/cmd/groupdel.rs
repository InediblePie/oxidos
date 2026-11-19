//! `groupdel GROUP`: remove a group (root only; not while it is someone's primary group).
use utils::{Accounts, fail, lock_accounts, require_root};

pub fn main() {
    require_root("groupdel");
    let Some(name) = std::env::args().nth(1) else { utils::usage_error("groupdel", "usage: groupdel GROUP") };
    let _lock = lock_accounts().unwrap_or_else(|e| fail("groupdel", &utils::msg(&e)));
    let mut a = Accounts::load();
    let Some(g) = a.groups.iter().find(|g| g.name == name).cloned() else { fail("groupdel", &format!("no group '{name}'")) };
    if let Some(u) = a.users.iter().find(|u| u.gid == g.gid) {
        fail("groupdel", &format!("it is the primary group of {}", u.name));
    }
    a.groups.retain(|x| x.name != name);
    a.save().unwrap_or_else(|e| fail("groupdel", &utils::msg(&e)));
}
