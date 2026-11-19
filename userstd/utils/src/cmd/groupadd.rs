//! `groupadd [-g GID] GROUP`: add a group (root only).
use utils::{Accounts, Group, Opts, fail, lock_accounts, require_root};

pub fn main() {
    let o = Opts::parse("groupadd", &["g"]);
    require_root("groupadd");
    let [name] = &o.rest[..] else { utils::usage_error("groupadd", "usage: groupadd [-g GID] GROUP") };
    if !accounts::valid_name(name) {
        fail("groupadd", &format!("'{name}' is not a valid group name"));
    }
    let _lock = lock_accounts().unwrap_or_else(|e| fail("groupadd", &utils::msg(&e)));
    let mut a = Accounts::load();
    if a.groups.iter().any(|g| g.name == *name) {
        fail("groupadd", &format!("group '{name}' already exists"));
    }
    let gid = match o.num("groupadd", &["g"]) {
        Some(g) if a.groups.iter().any(|x| x.gid as i64 == g) => fail("groupadd", &format!("gid {g} is taken")),
        Some(g) => u32::try_from(g).unwrap_or_else(|_| fail("groupadd", "bad gid")),
        None => accounts::next_free_id(a.groups.iter().map(|g| g.gid)),
    };
    a.groups.push(Group { name: name.clone(), gid, members: Vec::new() });
    a.save().unwrap_or_else(|e| fail("groupadd", &utils::msg(&e)));
}
