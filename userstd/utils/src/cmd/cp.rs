//! `cp [-r] [-f] [-v] SRC... DST`: copy files (and with `-r` directories). With several
//! sources, or a directory as `DST`, the copies go into `DST`.
use std::path::Path;
use utils::{Opts, msg, outln};

fn copy_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::copy(src, dst)?;
    // `copy` cannot set the mode of the new file by handle; do it by path.
    std::fs::set_permissions(dst, std::fs::metadata(src)?.permissions())
}

fn copy(src: &Path, dst: &Path, recursive: bool, verbose: bool) -> Result<(), String> {
    let m = std::fs::symlink_metadata(src).map_err(|e| format!("{}: {}", src.display(), msg(&e)))?;
    if verbose {
        outln(&format!("{} -> {}", src.display(), dst.display()));
    }
    if m.file_type().is_symlink() {
        let t = std::fs::read_link(src).map_err(|e| format!("{}: {}", src.display(), msg(&e)))?;
        let _ = std::fs::remove_file(dst);
        return std::os::rustos::fs::symlink(&t, dst).map_err(|e| format!("{}: {}", dst.display(), msg(&e)));
    }
    if !m.is_dir() {
        return copy_file(src, dst).map_err(|e| format!("{} -> {}: {}", src.display(), dst.display(), msg(&e)));
    }
    if !recursive {
        return Err(format!("{}: is a directory (use -r)", src.display()));
    }
    if let (Ok(s), Some(Ok(d))) = (std::fs::canonicalize(src), dst.parent().map(|p| std::fs::canonicalize(if p.as_os_str().is_empty() { std::path::Path::new(".") } else { p }))) {
        if d.starts_with(&s) {
            return Err(format!("cannot copy {} into itself", src.display()));
        }
    }
    match std::fs::create_dir(dst) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && dst.is_dir() => {}
        Err(e) => return Err(format!("{}: {}", dst.display(), msg(&e))),
    }
    let mut first_err = Ok(());
    let rd = std::fs::read_dir(src).map_err(|e| format!("{}: {}", src.display(), msg(&e)))?;
    for e in rd.flatten() {
        if let Err(err) = copy(&e.path(), &dst.join(e.file_name()), true, verbose) {
            eprintln!("cp: {err}");
            first_err = Err(String::new());
        }
    }
    let _ = std::fs::set_permissions(dst, m.permissions());
    first_err
}

pub fn main() {
    let o = Opts::parse("cp", &[]);
    let (recursive, verbose) = (o.has(&["r", "R", "a", "--recursive"]), o.has(&["v", "--verbose"]));
    if o.rest.len() < 2 {
        utils::usage_error("cp", "usage: cp [-r] [-v] SRC... DST");
    }
    let (dst, srcs) = o.rest.split_last().unwrap();
    let into = Path::new(dst).is_dir();
    if srcs.len() > 1 && !into {
        utils::fail("cp", &format!("{dst}: not a directory"));
    }
    let mut status = 0;
    for s in srcs {
        let src = Path::new(s);
        let target = if into { Path::new(dst).join(src.file_name().unwrap_or(src.as_os_str())) } else { Path::new(dst).to_path_buf() };
        if let Err(e) = copy(src, &target, recursive, verbose) {
            if !e.is_empty() {
                eprintln!("cp: {e}");
            }
            status = 1;
        }
    }
    std::process::exit(status);
}
