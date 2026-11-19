//! `du [-s] [-h] [PATH...]`: disk usage of directory trees (in KiB, or human-readable).
use std::os::rustos::fs::MetadataExt;
use std::path::Path;
use utils::{Opts, human, outln};

fn size(p: &Path, dev: u64, depth: usize, show_all_dirs: bool, h: bool, ok: &mut bool) -> u64 {
    let m = match std::fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("du: {}: {}", p.display(), utils::msg(&e));
            *ok = false;
            return 0;
        }
    };
    let mut total = m.len().div_ceil(4096) * 4096;
    if m.is_dir() && m.dev() == dev {
        if let Ok(rd) = std::fs::read_dir(p) {
            for e in rd.flatten() {
                total += size(&e.path(), dev, depth + 1, show_all_dirs, h, ok);
            }
        }
        if show_all_dirs || depth == 0 {
            outln(&format!("{}\t{}", if h { human(total) } else { total.div_ceil(1024).to_string() }, p.display()));
        }
    } else if depth == 0 {
        outln(&format!("{}\t{}", if h { human(total) } else { total.div_ceil(1024).to_string() }, p.display()));
    }
    total
}

pub fn main() {
    let o = Opts::parse("du", &[]);
    let (summary, h) = (o.has(&["s"]), o.has(&["h"]));
    let paths = if o.rest.is_empty() { vec![".".to_string()] } else { o.rest.clone() };
    let mut ok = true;
    for p in &paths {
        let dev = std::fs::metadata(p).map_or(0, |m| m.dev());
        size(Path::new(p), dev, 0, !summary, h, &mut ok);
    }
    std::process::exit(!ok as i32);
}
