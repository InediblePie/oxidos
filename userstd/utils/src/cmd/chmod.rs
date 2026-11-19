//! `chmod [-R] MODE FILE...`: change permission bits. MODE is octal (`755`) or symbolic
//! (`u+x`, `go-w`, `a=r`, `+x`, `u+s`, several separated by commas).
use std::os::rustos::fs::{MetadataExt, chmod};
use utils::{Opts, msg};

/// Apply a symbolic mode to `mode` (`is_dir` matters for `X`).
fn apply(spec: &str, mut mode: u32, is_dir: bool) -> Option<u32> {
    for clause in spec.split(',') {
        let who_end = clause.find(['+', '-', '=']).unwrap_or(clause.len());
        let (who, mut rest) = clause.split_at(who_end);
        let mut mask = 0;
        for c in who.chars() {
            mask |= match c {
                'u' => 0o4700,
                'g' => 0o2070,
                'o' => 0o1007,
                'a' => 0o7777,
                _ => return None,
            };
        }
        if who.is_empty() {
            mask = 0o7777;
        }
        if rest.is_empty() {
            return None;
        }
        while let Some(op) = rest.chars().next() {
            rest = &rest[1..];
            let perm_end = rest.find(['+', '-', '=']).unwrap_or(rest.len());
            let (perms, tail) = rest.split_at(perm_end);
            rest = tail;
            let mut bits = 0;
            for c in perms.chars() {
                bits |= match c {
                    'r' => 0o444,
                    'w' => 0o222,
                    'x' => 0o111,
                    'X' if is_dir || mode & 0o111 != 0 => 0o111,
                    'X' => 0,
                    's' => 0o6000,
                    't' => 0o1000,
                    _ => return None,
                };
            }
            let bits = bits & mask;
            mode = match op {
                '+' => mode | bits,
                '-' => mode & !bits,
                '=' => (mode & !(mask & 0o777)) | bits,
                _ => return None,
            };
        }
    }
    Some(mode)
}

fn change(path: &std::path::Path, spec: &str, recursive: bool) -> bool {
    let m = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("chmod: {}: {}", path.display(), msg(&e));
            return false;
        }
    };
    if m.file_type().is_symlink() {
        return true; // links have no permissions of their own
    }
    let new = match u32::from_str_radix(spec, 8) {
        Ok(n) if spec.bytes().all(|b| b.is_ascii_digit()) => Some(n),
        _ => apply(spec, m.mode() & 0o7777, m.is_dir()),
    };
    let Some(new) = new else { utils::usage_error("chmod", &format!("invalid mode '{spec}'")) };
    let mut ok = true;
    if let Err(e) = chmod(path, new) {
        eprintln!("chmod: {}: {}", path.display(), msg(&e));
        ok = false;
    }
    if recursive && m.is_dir() {
        if let Ok(rd) = std::fs::read_dir(path) {
            for e in rd.flatten() {
                ok &= change(&e.path(), spec, true);
            }
        }
    }
    ok
}

pub fn main() {
    // A leading `-x`-style mode is a mode, not an option.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (recursive, args) = match args.first().map(String::as_str) {
        Some("-R") => (true, args[1..].to_vec()),
        _ => (false, args),
    };
    let o = Opts { flags: Vec::new(), values: Vec::new(), rest: args };
    if o.rest.len() < 2 {
        utils::usage_error("chmod", "usage: chmod [-R] MODE FILE...");
    }
    let mut ok = true;
    for f in &o.rest[1..] {
        ok &= change(std::path::Path::new(f), &o.rest[0], recursive);
    }
    std::process::exit(!ok as i32);
}
