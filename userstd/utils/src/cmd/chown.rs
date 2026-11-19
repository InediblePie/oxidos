//! `chown [-R] USER[:GROUP] FILE...` (or `:GROUP`): change owner and group (root only).
use std::os::rustos::fs::chown;
use utils::{find_group, find_user, msg};

fn change(p: &std::path::Path, uid: Option<u32>, gid: Option<u32>, recursive: bool) -> bool {
    let mut ok = true;
    if let Err(e) = chown(p, uid, gid) {
        eprintln!("chown: {}: {}", p.display(), msg(&e));
        ok = false;
    }
    if recursive && std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()) {
        if let Ok(rd) = std::fs::read_dir(p) {
            for e in rd.flatten() {
                ok &= change(&e.path(), uid, gid, true);
            }
        }
    }
    ok
}

pub fn main() {
    let o = utils::Opts::parse("chown", &[]);
    let recursive = o.has(&["R"]);
    if o.rest.len() < 2 {
        utils::usage_error("chown", "usage: chown [-R] USER[:GROUP] FILE...");
    }
    let (user, group) = match o.rest[0].split_once(':') {
        Some((u, g)) => (u, Some(g)),
        None => (o.rest[0].as_str(), None),
    };
    let uid = (!user.is_empty()).then(|| find_user(user).unwrap_or_else(|| utils::usage_error("chown", &format!("unknown user '{user}'"))));
    let gid = match group {
        None => None,
        // `USER:` means USER's own group.
        Some("") => uid.as_ref().map(|u| u.gid),
        Some(g) => Some(find_group(g).unwrap_or_else(|| utils::usage_error("chown", &format!("unknown group '{g}'"))).gid),
    };
    let mut ok = true;
    for f in &o.rest[1..] {
        ok &= change(std::path::Path::new(f), uid.as_ref().map(|u| u.uid), gid, recursive);
    }
    std::process::exit(!ok as i32);
}
