//! Helpers shared by the core utilities.

use std::io::{self, Write};

/// The error text without std's trailing " (os error N)", e.g. "no such file or directory".
pub fn msg(e: &io::Error) -> String {
    let s = e.to_string();
    match s.find(" (os error") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

/// Write to stdout; a closed pipe ends the program quietly instead of panicking like `println!`.
pub fn out(bytes: &[u8]) {
    let mut o = io::stdout().lock();
    if o.write_all(bytes).and_then(|_| o.flush()).is_err() {
        std::process::exit(1);
    }
}

pub fn outln(s: &str) {
    let mut b = Vec::with_capacity(s.len() + 1);
    b.extend_from_slice(s.as_bytes());
    b.push(b'\n');
    out(&b);
}

/// `dst` itself, or `dst/<basename of src>` when `dst` is a directory.
pub fn target_path(src: &str, dst: &str) -> String {
    match std::fs::metadata(dst) {
        Ok(m) if m.is_dir() => {
            let base = src.trim_end_matches('/').rsplit('/').next().unwrap_or(src);
            format!("{}/{}", dst.trim_end_matches('/'), base)
        }
        _ => dst.to_string(),
    }
}

// ---- users and groups -------------------------------------------------------------------

pub use accounts::{Group, User};

pub const PASSWD: &str = "/etc/passwd";
pub const GROUP: &str = "/etc/group";
pub const SHADOW: &str = "/etc/shadow";

pub fn users() -> Vec<User> {
    accounts::parse_passwd(&std::fs::read_to_string(PASSWD).unwrap_or_default())
}

pub fn groups() -> Vec<Group> {
    accounts::parse_group(&std::fs::read_to_string(GROUP).unwrap_or_default())
}

/// The user called `name` (or, if `name` is a number, the one with that uid; an unknown
/// number is a nameless user with that uid and gid).
pub fn find_user(name: &str) -> Option<User> {
    let all = users();
    match name.parse::<u32>() {
        Ok(uid) => all.into_iter().find(|u| u.uid == uid).or(Some(User {
            name: name.to_string(),
            uid,
            gid: uid,
            gecos: String::new(),
            home: "/".into(),
            shell: "/bin/sh".into(),
        })),
        Err(_) => all.into_iter().find(|u| u.name == name),
    }
}

/// The group called `name`, or with that number.
pub fn find_group(name: &str) -> Option<Group> {
    let all = groups();
    match name.parse::<u32>() {
        Ok(gid) => Some(all.into_iter().find(|g| g.gid == gid).unwrap_or(Group { name: name.into(), gid, members: Vec::new() })),
        Err(_) => all.into_iter().find(|g| g.name == name),
    }
}

/// Display name for a uid: the passwd name, or the number if unknown.
pub fn user_name(uid: u32) -> String {
    users().into_iter().find(|u| u.uid == uid).map(|u| u.name).unwrap_or_else(|| uid.to_string())
}

/// Display name for a gid, or the number if unknown.
pub fn group_name(gid: u32) -> String {
    groups().into_iter().find(|g| g.gid == gid).map(|g| g.name).unwrap_or_else(|| gid.to_string())
}

/// Every group `user` belongs to: the primary one first, then those listing it as a member.
pub fn user_groups(user: &User) -> Vec<Group> {
    let all = groups();
    let mut out: Vec<Group> = all.iter().filter(|g| g.gid == user.gid).cloned().collect();
    if out.is_empty() {
        out.push(Group { name: user.gid.to_string(), gid: user.gid, members: Vec::new() });
    }
    out.extend(all.into_iter().filter(|g| g.gid != user.gid && g.members.iter().any(|m| *m == user.name)));
    out
}

/// May `user` use `sudo`? Root, and members of the `wheel` group.
pub fn is_admin(user: &User) -> bool {
    user.uid == 0 || user_groups(user).iter().any(|g| g.name == "wheel")
}

/// The shadow field of `name` (`None`: no entry, i.e. no password).
pub fn shadow_hash(name: &str) -> Option<String> {
    let text = std::fs::read_to_string(SHADOW).ok()?;
    accounts::parse_shadow(&text).into_iter().find(|s| s.name == name).map(|s| s.hash)
}

/// Replace an account file: write a new file next to it, then rename it over the old one, so
/// a crash never leaves a half-written `/etc/passwd`.
pub fn write_account_file(path: &str, text: &str, mode: u32) -> io::Result<()> {
    let tmp = format!("{path}.new");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::os::rustos::fs::chmod(&tmp, mode)?;
    std::fs::rename(&tmp, path)
}

/// Lock the account files against other programs editing them at the same time (held until
/// the returned file is dropped).
pub fn lock_accounts() -> io::Result<std::fs::File> {
    let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open("/etc/.accounts.lock")?;
    f.lock()?;
    Ok(f)
}

/// `n` random bytes from `/dev/random`.
pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    if let Ok(mut f) = std::fs::File::open("/dev/random") {
        let _ = std::io::Read::read_exact(&mut f, &mut b);
    }
    b
}

/// Where the generator's seed is kept between boots (`init` loads it, ADR 0022). Mode 0600
/// inside a 0700 directory: whoever reads it knows part of the next boot's seed.
pub const RANDOM_SEED: &str = "/var/lib/random-seed";

/// Write a fresh seed for the next boot (called before shutdown; `init` also writes one at every
/// boot, so a crash never leaves a seed that was already used). Errors are ignored: a machine
/// that cannot write it still starts, just without that source.
pub fn save_random_seed() {
    let _ = std::fs::create_dir_all("/var/lib");
    let _ = std::os::rustos::fs::chmod("/var/lib", 0o700);
    let tmp = format!("{RANDOM_SEED}.new");
    let write = || -> io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&random_bytes(64))?;
        f.sync_all()?;
        std::os::rustos::fs::chmod(&tmp, 0o600)?;
        std::fs::rename(&tmp, RANDOM_SEED)
    };
    if write().is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// A new shadow hash for `password`.
pub fn new_hash(password: &str) -> String {
    accounts::hash_password(password, &random_bytes(16), accounts::DEFAULT_ITERATIONS)
}

/// Ask for a password on the terminal without echoing it. Reads from the terminal on
/// standard input; `None` at end of input.
pub fn read_password(prompt: &str) -> Option<String> {
    use std::os::rustos::tty;
    let stdin = io::stdin();
    let saved = tty::modes(&stdin).ok();
    if let Some(m) = saved {
        let mut quiet = m;
        quiet.set_echo(false);
        let _ = tty::set_modes(&stdin, &quiet);
    }
    eprint!("{prompt}");
    let _ = io::stderr().flush();
    let mut line = String::new();
    let n = stdin.read_line(&mut line);
    if let Some(m) = saved {
        let _ = tty::set_modes(&stdin, &m);
        eprintln!();
    }
    match n {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line.trim_end_matches(['\n', '\r']).to_string()),
    }
}

/// Ask a question on the terminal; `None` at end of input.
pub fn ask(prompt: &str) -> Option<String> {
    eprint!("{prompt}");
    let _ = io::stderr().flush();
    let mut line = String::new();
    match io::stdin().read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line.trim().to_string()),
    }
}

/// The hostname (`/etc/hostname`, else "rustos").
pub fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname").ok().map(|h| h.trim().to_string()).filter(|h| !h.is_empty()).unwrap_or_else(|| "rustos".into())
}

// ---- arguments ----------------------------------------------------------------------------

/// Command-line options in the usual Unix form: `-abc` (several flags), `-n 5` / `-n5`
/// (a value), `--long`, `--long=value`, `--` (end of options). `with_value` lists the
/// options that take a value (single letters as `"n"`, long ones as `"--lines"`).
pub struct Opts {
    pub flags: Vec<String>,
    pub values: Vec<(String, String)>,
    pub rest: Vec<String>,
}

impl Opts {
    pub fn parse(prog: &str, with_value: &[&str]) -> Opts {
        Self::parse_from(prog, std::env::args().skip(1).collect(), with_value)
    }

    pub fn parse_from(prog: &str, args: Vec<String>, with_value: &[&str]) -> Opts {
        let mut o = Opts { flags: Vec::new(), values: Vec::new(), rest: Vec::new() };
        let mut it = args.into_iter();
        while let Some(a) = it.next() {
            if a == "--" {
                o.rest.extend(it);
                break;
            }
            if let Some(long) = a.strip_prefix("--") {
                let (name, val) = match long.split_once('=') {
                    Some((n, v)) => (format!("--{n}"), Some(v.to_string())),
                    None => (a.clone(), None),
                };
                if with_value.contains(&name.as_str()) {
                    let v = val.or_else(|| it.next()).unwrap_or_else(|| usage_error(prog, &format!("{name} needs a value")));
                    o.values.push((name, v));
                } else {
                    o.flags.push(name);
                }
                continue;
            }
            if a.len() > 1 && a.starts_with('-') && !a[1..].starts_with(|c: char| c.is_ascii_digit()) {
                let chars: Vec<char> = a[1..].chars().collect();
                for (i, c) in chars.iter().enumerate() {
                    let name = c.to_string();
                    if with_value.contains(&name.as_str()) {
                        let rest: String = chars[i + 1..].iter().collect();
                        let v = if rest.is_empty() { it.next().unwrap_or_else(|| usage_error(prog, &format!("-{c} needs a value"))) } else { rest };
                        o.values.push((name, v));
                        break;
                    }
                    o.flags.push(name);
                }
                continue;
            }
            o.rest.push(a);
        }
        o
    }

    /// Was any of these options given (`"l"`, `"--long"`)?
    pub fn has(&self, names: &[&str]) -> bool {
        self.flags.iter().any(|f| names.contains(&f.as_str()))
    }

    /// The last value of any of these options.
    pub fn value(&self, names: &[&str]) -> Option<&str> {
        self.values.iter().rev().find(|(n, _)| names.contains(&n.as_str())).map(|(_, v)| v.as_str())
    }

    /// A numeric option value (exits with a usage error if it is not a number).
    pub fn num(&self, prog: &str, names: &[&str]) -> Option<i64> {
        self.value(names).map(|v| v.trim_start_matches('+').parse().unwrap_or_else(|_| usage_error(prog, &format!("'{v}' is not a number"))))
    }
}

pub fn usage_error(prog: &str, m: &str) -> ! {
    eprintln!("{prog}: {m}");
    std::process::exit(2)
}

/// Print `m` as `prog: m` and exit with status 1.
pub fn fail(prog: &str, m: &str) -> ! {
    eprintln!("{prog}: {m}");
    std::process::exit(1)
}

/// The lines of the files named (or of standard input when there are none, or for `-`).
/// A file that cannot be read is reported and skipped; the bool says whether all were read.
pub fn read_inputs(prog: &str, files: &[String]) -> (Vec<u8>, bool) {
    use std::io::Read;
    let mut data = Vec::new();
    let mut ok = true;
    if files.is_empty() {
        let _ = io::stdin().read_to_end(&mut data);
        return (data, ok);
    }
    for f in files {
        let r = if f == "-" { io::stdin().read_to_end(&mut data).map(|_| ()) } else { std::fs::File::open(f).and_then(|mut h| h.read_to_end(&mut data)).map(|_| ()) };
        if let Err(e) = r {
            eprintln!("{prog}: {f}: {}", msg(&e));
            ok = false;
        }
    }
    (data, ok)
}

/// `1536` -> `1.5K` (powers of 1024).
pub fn human(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["", "K", "M", "G", "T", "P"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes}")
    } else if v < 10.0 {
        format!("{:.1}{}", v, UNITS[u])
    } else {
        format!("{:.0}{}", v, UNITS[u])
    }
}

/// Should output to standard output be coloured? Only on a terminal, and not with `NO_COLOR`.
pub fn color_stdout() -> bool {
    use std::io::IsTerminal;
    io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none() && std::env::var("TERM").map_or(true, |t| t != "dumb")
}

/// Wall-clock time as `YYYY-MM-DD HH:MM` (UTC).
pub fn format_time(secs: i64) -> String {
    let (y, m, d) = acpitab::civil_from_days(secs.div_euclid(86400));
    let t = secs.rem_euclid(86400);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", t / 3600, t / 60 % 60)
}

// ---- editing the account files --------------------------------------------------------------

/// The three account files, read for editing (call [`lock_accounts`] first).
pub struct Accounts {
    pub users: Vec<User>,
    pub groups: Vec<Group>,
    pub shadow: Vec<accounts::Shadow>,
}

impl Accounts {
    pub fn load() -> Accounts {
        Accounts {
            users: users(),
            groups: groups(),
            shadow: accounts::parse_shadow(&std::fs::read_to_string(SHADOW).unwrap_or_default()),
        }
    }

    /// Write all three files back (`/etc/shadow` readable by root only).
    pub fn save(&self) -> io::Result<()> {
        write_account_file(PASSWD, &accounts::format_passwd(&self.users), 0o644)?;
        write_account_file(GROUP, &accounts::format_group(&self.groups), 0o644)?;
        write_account_file(SHADOW, &accounts::format_shadow(&self.shadow), 0o600)
    }
}

/// Only root may change accounts: exit with a message otherwise.
pub fn require_root(prog: &str) {
    if std::os::rustos::process::geteuid() != 0 {
        fail(prog, "only root can do that (try: sudo)");
    }
}

/// Copy the tree `from` into `to` (made if missing), every node owned by `uid:gid`.
pub fn copy_tree_owned(from: &std::path::Path, to: &std::path::Path, uid: u32, gid: u32) -> io::Result<()> {
    if !to.exists() {
        std::fs::create_dir(to)?;
    }
    std::os::rustos::fs::chown(to, Some(uid), Some(gid))?;
    let Ok(rd) = std::fs::read_dir(from) else { return Ok(()) };
    for e in rd.flatten() {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        let m = std::fs::symlink_metadata(&src)?;
        if m.is_dir() {
            copy_tree_owned(&src, &dst, uid, gid)?;
        } else if m.is_file() {
            std::fs::copy(&src, &dst)?;
            std::fs::set_permissions(&dst, m.permissions())?;
            std::os::rustos::fs::chown(&dst, Some(uid), Some(gid))?;
        }
    }
    Ok(())
}

// ---- full-screen terminal programs ----------------------------------------------------------

/// A terminal in raw mode for a full-screen program; the old modes come back on drop (also
/// when the program panics and unwinds).
pub struct Term {
    handle: std::fs::File,
    saved: std::os::rustos::tty::Modes,
    keys: lineedit::KeyParser,
    pending: std::collections::VecDeque<lineedit::Key>,
}

impl Term {
    /// The terminal on standard input, or (when that is a pipe) on standard error.
    pub fn open() -> Option<Term> {
        use std::os::rustos::fs::MetadataExt;
        for h in [0u32, 2] {
            // Our own handle on it: dropping the `File` must not close standard input.
            let Ok(f) = std::os::rustos::io::dup(h) else { continue };
            if f.metadata().is_ok_and(|m| m.kind() == 5) {
                if let Ok(saved) = std::os::rustos::tty::modes(&f) {
                    let _ = std::os::rustos::tty::set_modes(&f, &saved.raw());
                    return Some(Term { handle: f, saved, keys: lineedit::KeyParser::new(), pending: Default::default() });
                }
            }
        }
        None
    }

    /// (columns, rows).
    pub fn size(&self) -> (usize, usize) {
        std::os::rustos::tty::window_size(&self.handle).map_or((80, 24), |(c, r)| (c.max(20) as usize, r.max(5) as usize))
    }

    /// The next key press (blocks).
    pub fn key(&mut self) -> Option<lineedit::Key> {
        use std::io::Read;
        use std::os::rustos::io::{PollFd, poll, poll_events as ev};
        use std::os::rustos::io::AsRawHandle;
        loop {
            if let Some(k) = self.pending.pop_front() {
                return Some(k);
            }
            if self.keys.pending() {
                let mut fds = [PollFd { handle: self.handle.as_raw_handle() as i32, events: ev::IN, revents: 0 }];
                if poll(&mut fds, 50).unwrap_or(0) == 0 {
                    if let Some(k) = self.keys.flush() {
                        return Some(k);
                    }
                }
            }
            let mut b = [0u8; 64];
            let n = match self.handle.read(&mut b) {
                Ok(0) => return None,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return None,
            };
            for &c in &b[..n] {
                if let Some(k) = self.keys.feed(c) {
                    self.pending.push_back(k);
                }
            }
        }
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        let _ = std::os::rustos::tty::set_modes(&self.handle, &self.saved);
    }
}

/// Characters of `s` from column `skip`, at most `width` of them, tabs expanded to `tab`.
pub fn clip_line(s: &str, skip: usize, width: usize, tab: usize) -> String {
    let mut col = 0;
    let mut out = String::new();
    for c in s.chars() {
        let cells: Vec<char> = if c == '\t' { vec![' '; tab - col % tab] } else if c.is_control() { vec!['?'] } else { vec![c] };
        for ch in cells {
            if col >= skip && col < skip + width {
                out.push(ch);
            }
            col += 1;
        }
        if col >= skip + width {
            break;
        }
    }
    out
}

// ---- signals --------------------------------------------------------------------------------

static SIGNALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn note_signal(_: i32, _: *const std::os::rustos::signal::SigInfo, _: *mut std::os::rustos::signal::SigContext) {
    SIGNALLED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Note the signals instead of dying of them; [`signalled`] tells whether one has arrived. A
/// blocking call they interrupt fails with `ErrorKind::Interrupted`.
pub fn catch_signals(signals: &[u32]) {
    use std::os::rustos::signal::{SigAction, sigaction};
    let act = SigAction { handler: note_signal as *const () as u64, ..Default::default() };
    for &s in signals {
        // SAFETY: the handler only stores to an atomic.
        let _ = unsafe { sigaction(s, Some(&act), None) };
    }
}

pub fn signalled() -> bool {
    SIGNALLED.load(std::sync::atomic::Ordering::SeqCst)
}
