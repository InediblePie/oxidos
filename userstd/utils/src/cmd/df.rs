//! `df [-h] [PATH...]`: free space on the filesystems holding the paths (default `/`, `/tmp`).
use utils::{Opts, human, outln};

pub fn main() {
    let o = Opts::parse("df", &[]);
    let h = o.has(&["h"]);
    let paths = if o.rest.is_empty() { vec!["/".to_string(), "/tmp".to_string()] } else { o.rest.clone() };
    let f = |blocks: u64| if h { human(blocks * 4096) } else { (blocks * 4).to_string() };
    outln(&format!("{:<12} {:>10} {:>10} {:>10} {:>5} {:>10}", "Mounted on", if h { "Size" } else { "1K-blocks" }, "Used", "Avail", "Use%", "Inodes free"));
    let mut status = 0;
    for p in paths {
        match std::os::rustos::fs::statfs(&p) {
            Ok(s) => {
                let used = s.blocks - s.free_blocks;
                let pct = if s.blocks == 0 { 0 } else { (used * 100).div_ceil(s.blocks) };
                // tmpfs has no inode limit and reports the largest number.
                let inodes = if s.free_files >= u32::MAX as u64 { "-".to_string() } else { s.free_files.to_string() };
                outln(&format!("{:<12} {:>10} {:>10} {:>10} {:>4}% {:>10}", p, f(s.blocks), f(used), f(s.free_blocks), pct, inodes));
            }
            Err(e) => {
                eprintln!("df: {p}: {}", utils::msg(&e));
                status = 1;
            }
        }
    }
    std::process::exit(status);
}
