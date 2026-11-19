//! `useradd [-c NAME] [-d HOME] [-s SHELL] [-g GROUP] [-G GROUP,...] [-u UID] [-M] [-p] USER`:
//! add a user account (root only). The home directory (`/home/USER`, mode 0700) is made from
//! `/etc/skel` unless `-M` is given. The account is locked until a password is set (`-p` asks
//! for one now; otherwise run `passwd USER`).
use utils::{Accounts, Opts, User, fail, lock_accounts, require_root};

pub fn main() {
    let o = Opts::parse("useradd", &["c", "d", "s", "g", "G", "u"]);
    require_root("useradd");
    let [name] = &o.rest[..] else { utils::usage_error("useradd", "usage: useradd [-c NAME] [-d HOME] [-s SHELL] [-g GROUP] [-G GROUPS] [-u UID] [-M] [-p] USER") };
    if !accounts::valid_name(name) {
        fail("useradd", &format!("'{name}' is not a valid user name (lower-case letters, digits, '-', '_'; starting with a letter)"));
    }
    let _lock = lock_accounts().unwrap_or_else(|e| fail("useradd", &format!("cannot lock the account files: {}", utils::msg(&e))));
    let mut a = Accounts::load();
    if a.users.iter().any(|u| u.name == *name) {
        fail("useradd", &format!("user '{name}' already exists"));
    }
    let uid = match o.num("useradd", &["u"]) {
        Some(u) if a.users.iter().any(|x| x.uid as i64 == u) => fail("useradd", &format!("uid {u} is taken")),
        Some(u) => u32::try_from(u).unwrap_or_else(|_| fail("useradd", "bad uid")),
        None => accounts::next_free_id(a.users.iter().map(|u| u.uid)),
    };
    let gid = match o.value(&["g"]) {
        Some(g) => a.groups.iter().find(|x| x.name == g || x.gid.to_string() == g).map(|x| x.gid).unwrap_or_else(|| fail("useradd", &format!("no group '{g}'"))),
        None => a.groups.iter().find(|g| g.name == "users").map_or(accounts::USERS_GID, |g| g.gid),
    };
    let home = o.value(&["d"]).map_or_else(|| format!("/home/{name}"), String::from);
    let shell = o.value(&["s"]).unwrap_or("/bin/sh").to_string();
    let gecos = o.value(&["c"]).unwrap_or("").to_string();
    for f in [&home, &shell, &gecos] {
        if !accounts::valid_field(f) {
            fail("useradd", &format!("'{f}' may not contain ':' or line breaks"));
        }
    }
    if let Some(list) = o.value(&["G"]) {
        for g in list.split(',').filter(|g| !g.is_empty()) {
            let grp = a.groups.iter_mut().find(|x| x.name == g).unwrap_or_else(|| fail("useradd", &format!("no group '{g}'")));
            grp.members.push(name.clone());
        }
    }
    a.users.push(User { name: name.clone(), uid, gid, gecos, home: home.clone(), shell });
    accounts::set_hash(&mut a.shadow, name, accounts::LOCKED);
    if o.has(&["p"]) {
        let p1 = utils::read_password(&format!("New password for {name}: ")).unwrap_or_default();
        let p2 = utils::read_password("Retype it: ").unwrap_or_default();
        if p1 != p2 {
            fail("useradd", "the passwords differ; nothing was changed");
        }
        accounts::set_hash(&mut a.shadow, name, &if p1.is_empty() { String::new() } else { utils::new_hash(&p1) });
    }
    a.save().unwrap_or_else(|e| fail("useradd", &format!("cannot write the account files: {}", utils::msg(&e))));
    if !o.has(&["M"]) {
        let home = std::path::Path::new(&home);
        if let Some(p) = home.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        if let Err(e) = utils::copy_tree_owned(std::path::Path::new("/etc/skel"), home, uid, gid).and_then(|_| std::os::rustos::fs::chmod(home, 0o700)) {
            eprintln!("useradd: {}: {}", home.display(), utils::msg(&e));
        }
    }
    if !o.has(&["p"]) {
        eprintln!("useradd: added {name} (uid {uid}); set a password with: passwd {name}");
    }
}
