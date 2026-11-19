use std::os::rustos::fs::MetadataExt;

pub fn main() {
    let mut status = 0;
    for p in std::env::args().skip(1) {
        match std::fs::symlink_metadata(&p) {
            Ok(m) => {
                let kind = match m.kind() {
                    1 => "file",
                    2 => "directory",
                    3 => "char device",
                    4 => "pipe",
                    5 => "terminal",
                    6 => "symlink",
                    _ => "unknown",
                };
                utils::outln(&format!("  file: {p}"));
                utils::outln(&format!("  type: {kind}  size: {}  inode: {}  links: {}", m.len(), m.inode(), m.nlink()));
                utils::outln(&format!("  mode: {:04o}  uid: {}  gid: {}", m.mode(), m.uid(), m.gid()));
                utils::outln(&format!("  mtime: {}", ts(m.modified().ok())));
                utils::outln(&format!("  atime: {}", ts(m.accessed().ok())));
                utils::outln(&format!("  ctime: {}", ts(Some(std::time::UNIX_EPOCH + std::time::Duration::from_nanos(m.ctime_ns())).filter(|_| m.ctime_ns() != 0))));
            }
            Err(e) => {
                eprintln!("stat: {p}: {}", utils::msg(&e));
                status = 1;
            }
        }
    }
    std::process::exit(status);
}

fn ts(t: Option<std::time::SystemTime>) -> String {
    match t.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()) {
        Some(d) => format!("{}.{:09} (unix)", d.as_secs(), d.subsec_nanos()),
        None => "-".into(),
    }
}
