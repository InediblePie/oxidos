//! `id [-u] [-g] [-n] [USER]`: user and group ids.
use std::os::rustos::process::{getegid, geteuid, getgid, getuid};
use utils::{Opts, find_user, group_name, outln, user_groups, user_name};

pub fn main() {
    let o = Opts::parse("id", &[]);
    let (uid, gid, euid, egid) = match o.rest.first() {
        Some(name) => {
            let u = find_user(name).unwrap_or_else(|| utils::fail("id", &format!("{name}: no such user")));
            (u.uid, u.gid, u.uid, u.gid)
        }
        None => (getuid(), getgid(), geteuid(), getegid()),
    };
    let names = o.has(&["n"]);
    if o.has(&["u"]) {
        return outln(&if names { user_name(euid) } else { euid.to_string() });
    }
    if o.has(&["g"]) {
        return outln(&if names { group_name(egid) } else { egid.to_string() });
    }
    let mut s = format!("uid={uid}({}) gid={gid}({})", user_name(uid), group_name(gid));
    if euid != uid {
        s.push_str(&format!(" euid={euid}({})", user_name(euid)));
    }
    if egid != gid {
        s.push_str(&format!(" egid={egid}({})", group_name(egid)));
    }
    if let Some(u) = find_user(&uid.to_string()) {
        let gs: Vec<String> = user_groups(&u).iter().map(|g| format!("{}({})", g.gid, g.name)).collect();
        s.push_str(&format!(" groups={}", gs.join(",")));
    }
    outln(&s);
}
