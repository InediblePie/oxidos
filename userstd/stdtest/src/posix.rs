//! M16 POSIX-ish surface: fchmod/ftruncate/times, flock, poll, non-blocking pipes, process
//! groups and signals, `Command` options, pseudo-terminals.
#![allow(unused_imports)]
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::rustos::fs::MetadataExt;
use std::os::rustos::io::{self as rio, AsRawHandle, PollFd, poll_events as ev};
use std::os::rustos::process::{self as rproc, CommandExt};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Children used by the tests below (`stdtest posix-child <mode>`).
pub fn child(mode: &str) {
    match mode {
        "sleeper" => {
            std::thread::sleep(Duration::from_secs(60));
            std::process::exit(0);
        }
        "ignore-int" => {
            rproc::sigignore(1 << rproc::sig::INT).unwrap();
            std::thread::sleep(Duration::from_millis(600));
            std::process::exit(7);
        }
        "pwd" => {
            println!("{}", std::env::current_dir().unwrap().display());
        }
        "isatty" => {
            use std::io::IsTerminal;
            std::process::exit(if std::io::stdin().is_terminal() { 0 } else { 1 });
        }
        _ => panic!("unknown posix-child mode {mode}"),
    }
}

/// A command whose stdio does not depend on what the test runner gave us.
fn cmd(mode: &str) -> Command {
    let mut c = Command::new(exe());
    c.args(["posix-child", mode]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    c
}

fn exe() -> String {
    "/bin/stdtest".into()
}

pub fn run() {
    files("/tmp/posix");
    if let Some(d) = crate::fstest::disk_dir() {
        files(&format!("{d}/posix"));
    }
    locks();
    pipes_and_poll();
    processes();
    ptys();
    spawn_storm();
    println!("ok posix surface");
}

/// Many large programs started at once, as cargo does with a `curl` per download. The kernel
/// used to hold 1 MiB of its 32 MiB heap for each start in progress, and panicked.
fn spawn_storm() {
    let big = "/bin/curl";
    assert!(fs::metadata(big).unwrap().len() > 1 << 20, "{big} should be large");
    for _ in 0..3 {
        let starts: Vec<_> = (0..40)
            .map(|_| std::thread::spawn(move || Command::new(big).arg("--help").stdin(Stdio::null()).output().map(|_| ())))
            .collect();
        for s in starts {
            s.join().unwrap().unwrap();
        }
    }
}

fn files(root: &str) {
    let _ = fs::remove_dir_all(root);
    fs::create_dir(root).unwrap();
    let p = format!("{root}/f");
    let mut f = OpenOptions::new().read(true).write(true).create(true).open(&p).unwrap();
    f.write_all(b"0123456789").unwrap();
    // ftruncate: shrink, then grow with zeros.
    f.set_len(4).unwrap();
    assert_eq!(fs::read(&p).unwrap(), b"0123");
    f.set_len(8).unwrap();
    assert_eq!(fs::read(&p).unwrap(), b"0123\0\0\0\0", "{root}: grown part must be zero");
    // fchmod
    f.set_permissions(std::os::rustos::fs::permissions(0o600)).unwrap();
    assert_eq!(fs::metadata(&p).unwrap().mode(), 0o600, "{root}: fchmod");
    // futimes / utimes
    let t = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    f.set_times(fs::FileTimes::new().set_modified(t).set_accessed(t)).unwrap();
    assert_eq!(fs::metadata(&p).unwrap().modified().unwrap(), t, "{root}: futimes");
    let t2 = UNIX_EPOCH + Duration::from_secs(1_100_000_000);
    fs::File::options().write(true).open(&p).unwrap().set_modified(t2).unwrap();
    assert_eq!(fs::metadata(&p).unwrap().modified().unwrap(), t2, "{root}: set_modified");
    // Read-only descriptors cannot truncate.
    let ro = File::open(&p).unwrap();
    assert!(ro.set_len(1).is_err(), "{root}: ftruncate needs a writable handle");
    // Symlink times: utimes on the link itself leaves the target alone (set_times_nofollow isn't
    // public in std, so just check the follow case through a link).
    std::os::rustos::fs::symlink("f", format!("{root}/l")).unwrap();
    let lf = OpenOptions::new().write(true).open(format!("{root}/l")).unwrap();
    lf.set_modified(t).unwrap();
    assert_eq!(fs::metadata(&p).unwrap().modified().unwrap(), t);
    // Content survives a mapped-view round trip after truncate (page cache coherence).
    let mut f2 = OpenOptions::new().read(true).write(true).open(&p).unwrap();
    f2.set_len(0).unwrap();
    f2.write_all(b"fresh").unwrap();
    assert_eq!(fs::read(&p).unwrap(), b"fresh");
}

fn locks() {
    let p = "/tmp/posix-lock";
    fs::write(p, b"x").unwrap();
    let a = File::open(p).unwrap();
    let b = File::open(p).unwrap();
    a.lock().unwrap();
    assert!(matches!(b.try_lock(), Err(std::fs::TryLockError::WouldBlock)), "exclusive lock must exclude");
    assert!(matches!(b.try_lock_shared(), Err(std::fs::TryLockError::WouldBlock)));
    a.unlock().unwrap();
    b.lock_shared().unwrap();
    a.lock_shared().unwrap(); // shared locks coexist
    assert!(matches!(a.try_lock(), Err(std::fs::TryLockError::WouldBlock)), "upgrade blocked by the other reader");
    drop(a); // closing the description releases its lock
    b.lock().unwrap(); // upgrade works once alone
    // A blocked locker wakes up when the holder lets go.
    let c = File::open(p).unwrap();
    let h = std::thread::spawn(move || {
        let t = Instant::now();
        c.lock().unwrap();
        t.elapsed()
    });
    std::thread::sleep(Duration::from_millis(100));
    b.unlock().unwrap();
    assert!(h.join().unwrap() >= Duration::from_millis(80), "locker did not wait");
    fs::remove_file(p).unwrap();
}

fn pipes_and_poll() {
    use std::io::pipe;
    let (mut r, mut w) = pipe().unwrap();
    // Nothing to read yet: poll with a timeout says "not ready" after waiting.
    let mut fds = [PollFd { handle: r.as_raw_handle() as i32, events: ev::IN, revents: 0 }];
    let t = Instant::now();
    assert_eq!(rio::poll(&mut fds, 80).unwrap(), 0);
    assert!(t.elapsed() >= Duration::from_millis(60), "poll returned early");
    assert_eq!(rio::poll(&mut fds, 0).unwrap(), 0);
    // Writer in another thread wakes the poll.
    let h = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        w.write_all(b"hi").unwrap();
        w
    });
    assert_eq!(rio::poll(&mut fds, 5000).unwrap(), 1);
    assert_eq!(fds[0].revents & ev::IN, ev::IN);
    let mut buf = [0u8; 8];
    assert_eq!(r.read(&mut buf).unwrap(), 2);
    let w = h.join().unwrap();
    // Non-blocking read.
    rio::set_nonblocking(&r, true).unwrap();
    assert_eq!(r.read(&mut buf).unwrap_err().kind(), ErrorKind::WouldBlock);
    // Hang-up: closing the writer is reported and reads see EOF.
    drop(w);
    assert_eq!(rio::poll(&mut fds, 1000).unwrap(), 1);
    assert_ne!(fds[0].revents & ev::HUP, 0);
    assert_eq!(r.read(&mut buf).unwrap(), 0);

    // Pipe sizing and non-blocking writes against a full pipe.
    let (r2, mut w2) = pipe().unwrap();
    assert_eq!(rio::pipe_size(&w2).unwrap(), 4096);
    assert_eq!(rio::set_pipe_size(&w2, 16 * 1024).unwrap(), 16 * 1024);
    rio::set_nonblocking(&w2, true).unwrap();
    let chunk = [0u8; 1024];
    let mut total = 0;
    loop {
        match w2.write(&chunk) {
            Ok(n) => total += n,
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) => panic!("{e}"),
        }
    }
    assert_eq!(total, 16 * 1024, "resized pipe holds exactly its capacity");
    let mut wfds = [PollFd { handle: w2.as_raw_handle() as i32, events: ev::OUT, revents: 0 }];
    assert_eq!(rio::poll(&mut wfds, 0).unwrap(), 0, "full pipe is not writable");
    drop(r2);
    assert_eq!(rio::poll(&mut wfds, 0).unwrap(), 1, "no reader: error is reported");
    assert_ne!(wfds[0].revents & ev::ERR, 0);
    // A bad handle is NVAL.
    let mut bad = [PollFd { handle: 200, events: ev::IN, revents: 0 }];
    assert_eq!(rio::poll(&mut bad, 0).unwrap(), 1);
    assert_eq!(bad[0].revents, ev::NVAL);
}

fn processes() {
    assert!(std::thread::available_parallelism().unwrap().get() >= 1);
    // current_dir
    let out = Command::new(exe()).args(["posix-child", "pwd"]).current_dir("/tmp").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "/tmp");
    assert!(cmd("pwd").current_dir("/nonexistent").status().is_err());
    // try_wait + kill
    let mut c = cmd("sleeper").process_group(0).spawn().unwrap();
    assert!(c.try_wait().unwrap().is_none());
    let pid = c.id();
    assert_eq!(rproc::getpgid(pid).unwrap(), pid, "child leads a new group");
    assert_ne!(rproc::getpgid(0).unwrap(), pid);
    // Signals: SIGINT to the group terminates it with 128+2.
    rproc::signal(-(pid as i64), rproc::sig::INT).unwrap();
    let st = c.wait().unwrap();
    assert_eq!(st.code(), Some(130), "SIGINT status");
    assert!(rproc::signal(pid as i64, 0).is_err(), "reaped process is gone");
    // A process that ignores SIGINT survives it; SIGKILL cannot be ignored.
    let mut c = cmd("ignore-int").spawn().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    rproc::signal(c.id() as i64, rproc::sig::INT).unwrap();
    assert_eq!(c.wait().unwrap().code(), Some(7), "ignored signal must not kill");
    let mut c = cmd("ignore-int").spawn().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    rproc::signal(c.id() as i64, rproc::sig::KILL).unwrap();
    assert!(c.wait().unwrap().code().is_none());
    // Joining the caller's group by explicit id.
    let mine = rproc::getpgid(0).unwrap();
    let mut c = cmd("sleeper").process_group(mine).spawn().unwrap();
    assert_eq!(rproc::getpgid(c.id()).unwrap(), mine);
    c.kill().unwrap();
    c.wait().unwrap();
}

fn ptys() {
    let (mut master, slave) = rio::openpty().unwrap();
    let mut slave_r = slave.try_clone().unwrap();
    // A pty slave is a terminal.
    use std::io::IsTerminal;
    assert!(slave.is_terminal());
    // Keyboard side: cooked mode with echo.
    master.write_all(b"hello\n").unwrap();
    let mut buf = [0u8; 64];
    let n = slave_r.read(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"hello\n");
    let n = master.read(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"hello\r\n", "echo");
    // Line editing: backspace removes a character before the line is delivered.
    master.write_all(b"abx\x7fc\n").unwrap();
    let n = slave_r.read(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"abc\n");
    // Output side.
    let mut sw = slave.try_clone().unwrap();
    sw.write_all(b"out\n").unwrap();
    let mut got = Vec::new();
    // ONLCR (on by default, as on Unix): a newline reaches the master as CR LF.
    while !got.ends_with(b"out\r\n") {
        let n = master.read(&mut buf).unwrap();
        got.extend_from_slice(&buf[..n]);
    }
    assert!(got.ends_with(b"out\r\n"));
    // Raw mode: bytes arrive one at a time without a newline and are not echoed; VMIN 0 reads
    // return at once. The modes belong to the terminal, so both ends see them.
    {
        use std::os::rustos::tty;
        let cooked = tty::modes(&slave).unwrap();
        assert!(cooked.canonical() && cooked.echo() && cooked.signals());
        tty::set_modes(&slave, &cooked.raw()).unwrap();
        assert!(!tty::modes(&master).unwrap().canonical(), "modes are shared by both ends");
        master.write_all(b"x").unwrap();
        let n = slave_r.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"x", "raw mode delivers single bytes");
        master.write_all(&[3]).unwrap();
        let n = slave_r.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], &[3], "no ISIG: Ctrl-C is just a byte");
        rio::set_nonblocking(&master, true).unwrap();
        assert!(master.read(&mut buf).is_err(), "nothing echoed in raw mode");
        rio::set_nonblocking(&master, false).unwrap();
        tty::set_modes(&slave, &cooked).unwrap();
        // Window size: 80x24 until someone sets it.
        assert_eq!(tty::window_size(&slave).unwrap(), (80, 24));
        tty::set_window_size(&master, 132, 50).unwrap();
        assert_eq!(tty::window_size(&slave).unwrap(), (132, 50));
        assert!(tty::modes(&std::fs::File::open("/dev/null").unwrap()).is_err(), "not a terminal");
    }
    // A child whose stdin is the slave sees a terminal and gets Ctrl-C as SIGINT.
    let st = cmd("isatty").stdin(slave.try_clone().unwrap()).status().unwrap();
    assert!(st.success(), "child stdin on a pty is a terminal");
    let mut child = cmd("sleeper")
        .stdin(slave.try_clone().unwrap())
        .process_group(0)
        .foreground()
        .spawn()
        .unwrap();
    assert_eq!(rio::tcgetpgrp(&slave).unwrap(), child.id(), "foreground group");
    std::thread::sleep(Duration::from_millis(100));
    master.write_all(&[3]).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(130), "Ctrl-C on the pty kills the foreground group");
    // Hang-up: with the master gone the slave reads EOF and is reported hung up.
    drop(master);
    assert_eq!(slave_r.read(&mut buf).unwrap(), 0);
    let mut fds = [PollFd { handle: slave.as_raw_handle() as i32, events: ev::IN, revents: 0 }];
    assert_eq!(rio::poll(&mut fds, 0).unwrap(), 1);
    assert_ne!(fds[0].revents & ev::HUP, 0);
    // /dev/ptmx + /dev/pts/N
    let m = OpenOptions::new().read(true).write(true).open("/dev/ptmx").unwrap();
    let listed: Vec<_> = fs::read_dir("/dev/pts").unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(listed.len(), 1, "one live pty: {listed:?}");
    let sp = format!("/dev/pts/{}", listed[0].to_str().unwrap());
    let mut s = OpenOptions::new().read(true).write(true).open(&sp).unwrap();
    let mut m = m;
    m.write_all(b"via-ptmx\n").unwrap();
    let n = s.read(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"via-ptmx\n");
    drop(s);
    drop(m);
    assert_eq!(fs::read_dir("/dev/pts").unwrap().count(), 0, "pty disappears with its master");
}
