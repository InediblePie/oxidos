//! `usermod [-c NAME] [-d HOME] [-s SHELL] [-g GROUP] [-G GROUPS [-a]] [-L] [-U] USER`:
//! change a user account (root only). `-aG wheel USER` adds USER to `wheel` (may use sudo);
//! `-G` alone sets the complete list; `-L`/`-U` lock and unlock the password.
use utils::{Accounts, Opts, fail, lock_accounts, require_root};

pub fn main() {
    let o = Opts::parse("usermod", &["c", "d", "s", "g", "G"]);
    require_root("usermod");
    let [name] = &o.rest[..] else { utils::usage_error("usermod", "usage: usermod [-c NAME] [-d HOME] [-s SHELL] [-g GROUP] [-a] [-G GROUPS] [-L] [-U] USER") };
    let _lock = lock_accounts().unwrap_or_else(|e| fail("usermod", &utils::msg(&e)));
    let mut a = Accounts::load();
    let groups = a.groups.clone();
    let Some(u) = a.users.iter_mut().find(|u| u.name == *name) else { fail("usermod", &format!("no user '{name}'")) };
    for (opt, field) in [("c", &mut u.gecos), ("d", &mut u.home), ("s", &mut u.shell)] {
        if let Some(v) = o.value(&[opt]) {
            if !accounts::valid_field(v) {
                fail("usermod", &format!("'{v}' may not contain ':' or line breaks"));
            }
            *field = v.to_string();
        }
    }
    if let Some(g) = o.value(&["g"]) {
        u.gid = groups.iter().find(|x| x.name == g || x.gid.to_string() == g).map(|x| x.gid).unwrap_or_else(|| fail("usermod", &format!("no group '{g}'")));
    }
    if let Some(list) = o.value(&["G"]) {
        let wanted: Vec<&str> = list.split(',').filter(|g| !g.is_empty()).collect();
        for w in &wanted {
            if !a.groups.iter().any(|g| g.name == *w) {
                fail("usermod", &format!("no group '{w}'"));
            }
        }
        for g in &mut a.groups {
            let member = g.members.iter().any(|m| m == name);
            let want = wanted.contains(&g.name.as_str());
            if want && !member {
                g.members.push(name.clone());
            } else if !want && member && !o.has(&["a"]) {
                g.members.retain(|m| m != name);
            }
        }
    }
    if o.has(&["L", "U"]) {
        let entry = a.shadow.iter_mut().find(|s| s.name == *name);
        match entry {
            Some(s) if o.has(&["L"]) && !s.hash.starts_with('!') => s.hash.insert(0, '!'),
            Some(s) if o.has(&["U"]) && s.hash.starts_with('!') && s.hash.len() > 1 => {
                s.hash.remove(0);
            }
            Some(_) if o.has(&["U"]) => fail("usermod", &format!("{name} has no password to unlock; set one with passwd")),
            None if o.has(&["L"]) => accounts::set_hash(&mut a.shadow, name, accounts::LOCKED),
            _ => {}
        }
    }
    a.save().unwrap_or_else(|e| fail("usermod", &utils::msg(&e)));
}
