//! `ls [-a] [-l] [-h] [-1] [-d] [-R] [PATH...]`: list directories. On a terminal names are
//! coloured by kind and laid out in columns.
use std::os::rustos::fs::MetadataExt;
use utils::{Opts, color_stdout, format_time, group_name, human, msg, outln, user_name};

struct Show {
    all: bool,
    long: bool,
    human: bool,
    one: bool,
    color: bool,
    cols: usize,
}

const KIND_DIR: u32 = 2;
const KIND_LINK: u32 = 6;

fn color_of(m: &std::fs::Metadata) -> &'static str {
    match m.kind() {
        KIND_DIR => "\x1b[1;34m",
        KIND_LINK => "\x1b[1;36m",
        3 | 5 => "\x1b[1;33m",
        4 => "\x1b[33m",
        _ if m.mode() & 0o4000 != 0 => "\x1b[37;41m",
        _ if m.mode() & 0o111 != 0 => "\x1b[1;32m",
        _ => "",
    }
}

fn mode_string(m: &std::fs::Metadata) -> String {
    let k = match m.kind() {
        KIND_DIR => 'd',
        3 | 5 => 'c',
        4 => 'p',
        KIND_LINK => 'l',
        _ => '-',
    };
    let mode = m.mode();
    let mut s = String::from(k);
    for (shift, special, ch) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
        let bits = (mode >> shift) & 7;
        s.push(if bits & 4 != 0 { 'r' } else { '-' });
        s.push(if bits & 2 != 0 { 'w' } else { '-' });
        s.push(match (bits & 1 != 0, mode & special != 0) {
            (true, true) => ch,
            (false, true) => ch.to_ascii_uppercase(),
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    s
}

impl Show {
    fn name(&self, name: &str, m: Option<&std::fs::Metadata>) -> String {
        match m.map(color_of) {
            Some(c) if self.color && !c.is_empty() => format!("{c}{name}\x1b[0m"),
            _ => name.to_string(),
        }
    }

    /// One listing: `entries` are (shown name, full path).
    fn list(&self, entries: &[(String, String)]) {
        let metas: Vec<Option<std::fs::Metadata>> = entries.iter().map(|(_, p)| std::fs::symlink_metadata(p).ok()).collect();
        if self.long {
            let rows: Vec<[String; 5]> = metas
                .iter()
                .map(|m| match m {
                    Some(m) => [
                        mode_string(m),
                        m.nlink().to_string(),
                        user_name(m.uid()),
                        group_name(m.gid()),
                        if self.human { human(m.len()) } else { m.len().to_string() },
                    ],
                    None => ["?".into(), "?".into(), "?".into(), "?".into(), "?".into()],
                })
                .collect();
            let w = |i: usize| rows.iter().map(|r| r[i].len()).max().unwrap_or(0);
            let (w1, w2, w3, w4) = (w(1), w(2), w(3), w(4));
            for ((r, (name, path)), m) in rows.iter().zip(entries).zip(&metas) {
                let when = m.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or("-".into(), |d| format_time(d.as_secs() as i64));
                let tail = if m.as_ref().is_some_and(|m| m.kind() == KIND_LINK) {
                    std::fs::read_link(path).map(|t| format!(" -> {}", t.display())).unwrap_or_default()
                } else {
                    String::new()
                };
                outln(&format!("{} {:>w1$} {:<w2$} {:<w3$} {:>w4$} {when} {}{tail}", r[0], r[1], r[2], r[3], r[4], self.name(name, m.as_ref())));
            }
            return;
        }
        if self.one || entries.is_empty() {
            for ((name, _), m) in entries.iter().zip(&metas) {
                outln(&self.name(name, m.as_ref()));
            }
            return;
        }
        // Columns, filled top to bottom like other systems' ls.
        let widths: Vec<usize> = entries.iter().map(|(n, _)| n.chars().count()).collect();
        let n = entries.len();
        let mut rows = n;
        for r in 1..=n {
            let cols = n.div_ceil(r);
            let total: usize = (0..cols).map(|c| (c * r..((c + 1) * r).min(n)).map(|i| widths[i]).max().unwrap_or(0) + 2).sum();
            if total <= self.cols {
                rows = r;
                break;
            }
        }
        let cols = n.div_ceil(rows);
        let col_w: Vec<usize> = (0..cols).map(|c| (c * rows..((c + 1) * rows).min(n)).map(|i| widths[i]).max().unwrap_or(0) + 2).collect();
        for r in 0..rows {
            let mut line = String::new();
            for c in 0..cols {
                let i = c * rows + r;
                if i >= n {
                    break;
                }
                line.push_str(&self.name(&entries[i].0, metas[i].as_ref()));
                if c + 1 < cols && (c + 1) * rows + r < n {
                    line.extend(std::iter::repeat_n(' ', col_w[c] - widths[i]));
                }
            }
            outln(&line);
        }
    }

    fn dir_entries(&self, p: &str) -> std::io::Result<Vec<(String, String)>> {
        let mut names: Vec<String> = std::fs::read_dir(p)?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        if self.all {
            names.push(".".into());
            names.push("..".into());
        }
        names.retain(|n| self.all || !n.starts_with('.'));
        names.sort();
        Ok(names.into_iter().map(|n| (n.clone(), format!("{}/{n}", p.trim_end_matches('/')))).collect())
    }
}

pub fn main() {
    let o = Opts::parse("ls", &[]);
    use std::io::IsTerminal;
    let tty = std::io::stdout().is_terminal();
    let cols = std::os::rustos::tty::window_size(&std::io::stdout()).map_or(80, |w| w.0 as usize);
    let s = Show {
        all: o.has(&["a", "--all"]),
        long: o.has(&["l"]),
        human: o.has(&["h", "--human-readable"]),
        one: o.has(&["1"]) || !tty,
        color: color_stdout(),
        cols,
    };
    let (dirs_as_files, recursive) = (o.has(&["d", "--directory"]), o.has(&["R", "--recursive"]));
    let mut paths = o.rest.clone();
    if paths.is_empty() {
        paths.push(".".into());
    }
    let mut status = 0;
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for p in &paths {
        match std::fs::metadata(p) {
            Ok(m) if m.is_dir() && !dirs_as_files => dirs.push(p.clone()),
            Ok(_) => files.push((p.clone(), p.clone())),
            Err(_) if std::fs::symlink_metadata(p).is_ok() => files.push((p.clone(), p.clone())),
            Err(e) => {
                eprintln!("ls: {p}: {}", msg(&e));
                status = 1;
            }
        }
    }
    if !files.is_empty() {
        s.list(&files);
    }
    let multi = paths.len() > 1 || recursive;
    let mut first = files.is_empty();
    while !dirs.is_empty() {
        let p = dirs.remove(0);
        if multi {
            if !first {
                outln("");
            }
            outln(&format!("{p}:"));
        }
        first = false;
        match s.dir_entries(&p) {
            Ok(entries) => {
                s.list(&entries);
                if recursive {
                    let subs: Vec<String> = entries
                        .iter()
                        .filter(|(n, path)| n != "." && n != ".." && std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()))
                        .map(|(_, path)| path.clone())
                        .collect();
                    for (i, d) in subs.into_iter().enumerate() {
                        dirs.insert(i, d);
                    }
                }
            }
            Err(e) => {
                eprintln!("ls: {p}: {}", msg(&e));
                status = 1;
            }
        }
    }
    std::process::exit(status);
}
