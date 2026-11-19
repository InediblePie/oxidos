//! `rm [-r] [-f] [-v] PATH...`: remove files (`-r`: directories with everything in them;
//! `-f`: no complaint about missing files).
use utils::{Opts, outln};

pub fn main() {
    let o = Opts::parse("rm", &[]);
    let (recursive, force, verbose) = (o.has(&["r", "R", "--recursive"]), o.has(&["f", "--force"]), o.has(&["v"]));
    if o.rest.is_empty() && !force {
        utils::usage_error("rm", "usage: rm [-r] [-f] PATH...");
    }
    let mut status = 0;
    for a in &o.rest {
        if a == "/" || a.trim_end_matches('/').is_empty() {
            eprintln!("rm: refusing to remove /");
            status = 1;
            continue;
        }
        let r = match std::fs::symlink_metadata(a) {
            Ok(m) if m.is_dir() && recursive => std::fs::remove_dir_all(a),
            Ok(m) if m.is_dir() => {
                eprintln!("rm: {a}: is a directory (use -r)");
                status = 1;
                continue;
            }
            Ok(_) => std::fs::remove_file(a),
            Err(e) if force && e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => Err(e),
        };
        match r {
            Ok(()) if verbose => outln(&format!("removed {a}")),
            Ok(()) => {}
            Err(e) => {
                eprintln!("rm: {a}: {}", utils::msg(&e));
                status = 1;
            }
        }
    }
    std::process::exit(status);
}
