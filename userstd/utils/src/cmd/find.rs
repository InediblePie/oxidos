//! `find [PATH...] [-name PATTERN] [-iname PATTERN] [-type f|d|l] [-maxdepth N] [-mindepth N]
//! [-newer FILE] [-size [+-]N[ckMG]] [-delete] [-print]`: walk directory trees and print the
//! paths that match all the tests.
use std::os::rustos::fs::MetadataExt;
use std::path::Path;

struct Tests {
    name: Option<(String, bool)>,
    kind: Option<char>,
    min: usize,
    max: usize,
    newer: Option<std::time::SystemTime>,
    size: Option<(std::cmp::Ordering, u64)>,
    delete: bool,
}

fn matches(t: &Tests, p: &Path, m: &std::fs::Metadata, depth: usize) -> bool {
    if depth < t.min {
        return false;
    }
    if let Some((pat, icase)) = &t.name {
        let n = p.file_name().map_or_else(|| p.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned());
        let ok = if *icase { shlang::glob::matches(&pat.to_lowercase(), &n.to_lowercase()) } else { shlang::glob::matches(pat, &n) };
        if !ok {
            return false;
        }
    }
    if let Some(k) = t.kind {
        let have = match m.kind() {
            2 => 'd',
            6 => 'l',
            1 => 'f',
            4 => 'p',
            _ => 'c',
        };
        if have != k {
            return false;
        }
    }
    if let Some(n) = t.newer {
        if m.modified().map_or(true, |mt| mt <= n) {
            return false;
        }
    }
    if let Some((ord, n)) = t.size {
        if m.len().cmp(&n) != ord && !(ord == std::cmp::Ordering::Equal && m.len().div_ceil(512) == n.div_ceil(512)) {
            return false;
        }
    }
    true
}

fn walk(t: &Tests, p: &Path, depth: usize, ok: &mut bool) {
    let m = match std::fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("find: {}: {}", p.display(), utils::msg(&e));
            *ok = false;
            return;
        }
    };
    let hit = matches(t, p, &m, depth);
    if m.is_dir() && depth < t.max {
        match std::fs::read_dir(p) {
            Ok(rd) => {
                let mut v: Vec<_> = rd.flatten().map(|e| e.path()).collect();
                v.sort();
                for e in v {
                    walk(t, &e, depth + 1, ok);
                }
            }
            Err(e) => {
                eprintln!("find: {}: {}", p.display(), utils::msg(&e));
                *ok = false;
            }
        }
    }
    if hit {
        if t.delete {
            let r = if m.is_dir() { std::fs::remove_dir(p) } else { std::fs::remove_file(p) };
            if let Err(e) = r {
                eprintln!("find: {}: {}", p.display(), utils::msg(&e));
                *ok = false;
            }
        } else {
            utils::outln(&p.to_string_lossy());
        }
    }
}

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut roots = Vec::new();
    let mut t = Tests { name: None, kind: None, min: 0, max: usize::MAX, newer: None, size: None, delete: false };
    let mut i = 0;
    let need = |i: usize| args.get(i + 1).cloned().unwrap_or_else(|| utils::usage_error("find", &format!("{} needs a value", args[i])));
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "-name" | "-iname" => {
                t.name = Some((need(i), a == "-iname"));
                i += 1;
            }
            "-type" => {
                t.kind = need(i).chars().next();
                i += 1;
            }
            "-maxdepth" | "-mindepth" => {
                let n: usize = need(i).parse().unwrap_or_else(|_| utils::usage_error("find", &format!("{a} needs a number")));
                if a == "-maxdepth" { t.max = n } else { t.min = n }
                i += 1;
            }
            "-newer" => {
                let f = need(i);
                t.newer = Some(std::fs::metadata(&f).and_then(|m| m.modified()).unwrap_or_else(|e| utils::fail("find", &format!("{f}: {}", utils::msg(&e)))));
                i += 1;
            }
            "-size" => {
                let s = need(i);
                let (ord, rest) = match s.chars().next() {
                    Some('+') => (std::cmp::Ordering::Greater, &s[1..]),
                    Some('-') => (std::cmp::Ordering::Less, &s[1..]),
                    _ => (std::cmp::Ordering::Equal, &s[..]),
                };
                let (num, mult) = match rest.chars().last() {
                    Some('c') => (&rest[..rest.len() - 1], 1),
                    Some('k') => (&rest[..rest.len() - 1], 1024),
                    Some('M') => (&rest[..rest.len() - 1], 1 << 20),
                    Some('G') => (&rest[..rest.len() - 1], 1 << 30),
                    _ => (rest, 512),
                };
                let n: u64 = num.parse().unwrap_or_else(|_| utils::usage_error("find", &format!("bad size '{s}'")));
                t.size = Some((ord, n * mult));
                i += 1;
            }
            "-delete" => t.delete = true,
            "-print" => {}
            p if p.starts_with('-') && p.len() > 1 => utils::usage_error("find", &format!("unknown test {p}")),
            p => roots.push(p.to_string()),
        }
        i += 1;
    }
    if roots.is_empty() {
        roots.push(".".into());
    }
    let mut ok = true;
    for r in &roots {
        walk(&t, Path::new(r), 0, &mut ok);
    }
    let _ = std::fs::metadata("/").map(|m| m.dev());
    std::process::exit(!ok as i32);
}
