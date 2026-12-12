//! The classic scp protocol, as run by `scp -f` (source) and `scp -t` (sink) at the far end of
//! an SSH connection (ADR 0022). Every control line (`C0644 SIZE NAME`, `D0755 0 NAME`, `E`,
//! `T...`) is answered by one byte: 0 for yes, 1 or 2 and a message line for a warning or a
//! fatal error. Newer OpenSSH clients use SFTP by default, but `scp -O` speaks this one.
//!
//! No `std::os::rustos` here, so it is tested on the host: a source and a sink talk to each
//! other through pipes.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

fn other(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::Other, msg.into())
}

// ---- file modes: the one place that differs between rustos and the host ----

#[cfg(target_os = "rustos")]
fn set_mode(p: &Path, mode: u32) -> io::Result<()> {
    std::os::rustos::fs::chmod(p, mode)
}
#[cfg(all(unix, not(target_os = "rustos")))]
fn set_mode(p: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p, fs::Permissions::from_mode(mode))
}
#[cfg(target_os = "rustos")]
fn mode_of(m: &fs::Metadata) -> u32 {
    use std::os::rustos::fs::MetadataExt;
    m.mode() & 0o777
}
#[cfg(all(unix, not(target_os = "rustos")))]
fn mode_of(m: &fs::Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt;
    m.mode() & 0o777
}

// ---- reading and writing control messages ----

fn read_byte(input: &mut impl Read) -> io::Result<Option<u8>> {
    let mut b = [0u8];
    loop {
        match input.read(&mut b) {
            Ok(0) => return Ok(None),
            Ok(_) => return Ok(Some(b[0])),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

/// The rest of a line (up to a line feed), limited in length.
fn read_line(input: &mut impl Read, first: Option<u8>) -> io::Result<String> {
    let mut line: Vec<u8> = first.into_iter().collect();
    loop {
        match read_byte(input)? {
            None | Some(b'\n') => break,
            Some(b) => line.push(b),
        }
        if line.len() > 4096 {
            return Err(other("control line too long"));
        }
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

/// The answer to a control line: nothing to report, or the peer's complaint.
fn read_response(input: &mut impl Read) -> io::Result<()> {
    match read_byte(input)? {
        Some(0) => Ok(()),
        Some(1 | 2) => Err(other(read_line(input, None)?)),
        Some(_) => Err(other("protocol error: unexpected answer")),
        None => Err(other("connection closed")),
    }
}

fn ack(out: &mut impl Write) -> io::Result<()> {
    out.write_all(&[0])?;
    out.flush()
}

fn complain(out: &mut impl Write, fatal: bool, msg: &str) -> io::Result<()> {
    out.write_all(&[if fatal { 2 } else { 1 }])?;
    out.write_all(msg.replace('\n', " ").as_bytes())?;
    out.write_all(b"\n")?;
    out.flush()
}

/// A name from the other side is used as a file name, so it must be one.
fn safe_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0'])
}

// ---- the source: scp -f ----

/// Send `paths` to a sink on the other end of `input`/`output`. Directories are walked when
/// `recursive`. Problems with single files are reported on standard error and the transfer goes
/// on; the result is an error if there were any.
pub fn source(paths: &[PathBuf], recursive: bool, input: &mut impl Read, output: &mut impl Write) -> io::Result<()> {
    read_response(input)?; // the sink is ready
    let mut failed = false;
    for p in paths {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        if let Err(e) = send_path(p, &name, recursive, input, output) {
            if e.kind() == io::ErrorKind::Other && e.to_string().starts_with("scp: ") {
                eprintln!("{e}");
                failed = true;
            } else {
                return Err(e);
            }
        }
    }
    if failed { Err(other("some files were not sent")) } else { Ok(()) }
}

fn send_path(path: &Path, name: &str, recursive: bool, input: &mut impl Read, output: &mut impl Write) -> io::Result<()> {
    let md = fs::metadata(path).map_err(|e| other(format!("scp: {}: {e}", path.display())))?;
    if md.is_dir() {
        if !recursive {
            return Err(other(format!("scp: {}: not a regular file", path.display())));
        }
        write!(output, "D{:04o} 0 {name}\n", mode_of(&md))?;
        output.flush()?;
        read_response(input)?;
        let mut entries: Vec<_> = fs::read_dir(path).map_err(|e| other(format!("scp: {}: {e}", path.display())))?.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let n = e.file_name().to_string_lossy().into_owned();
            if safe_name(&n) {
                match send_path(&e.path(), &n, true, input, output) {
                    Err(err) if err.to_string().starts_with("scp: ") => eprintln!("{err}"),
                    other => other?,
                }
            }
        }
        output.write_all(b"E\n")?;
        output.flush()?;
        return read_response(input);
    }
    if !md.is_file() {
        return Err(other(format!("scp: {}: not a regular file", path.display())));
    }
    let mut f = File::open(path).map_err(|e| other(format!("scp: {}: {e}", path.display())))?;
    let size = md.len();
    write!(output, "C{:04o} {size} {name}\n", mode_of(&md))?;
    output.flush()?;
    read_response(input)?;
    let sent = io::copy(&mut (&mut f).take(size), output)?;
    // A file that shrank meanwhile is padded: the sink counts bytes.
    io::copy(&mut io::repeat(0).take(size - sent), output)?;
    output.write_all(&[0])?;
    output.flush()?;
    read_response(input)
}

// ---- the sink: scp -t ----

/// Receive into `target`: an existing directory (files go inside it), or the name for a single
/// file or (with `recursive`) a single directory. `must_be_dir` is what `scp -d` says: several
/// files are coming.
pub fn sink(target: &Path, recursive: bool, must_be_dir: bool, input: &mut impl Read, output: &mut impl Write) -> io::Result<()> {
    if must_be_dir && !target.is_dir() {
        complain(output, true, &format!("scp: {}: Not a directory", target.display()))?;
        return Err(other("target is not a directory"));
    }
    ack(output)?;
    // The directories being filled, innermost last. The target itself when it is a directory.
    let mut stack: Vec<PathBuf> = Vec::new();
    let mut first = true;
    while let Some(c) = read_byte(input)? {
        let line = read_line(input, Some(c))?;
        let kind = line.chars().next().unwrap_or(' ');
        match kind {
            '\x01' | '\x02' => {
                eprintln!("scp: {}", &line[1..]);
                if kind == '\x02' {
                    return Err(other(line[1..].to_string()));
                }
            }
            'T' => ack(output)?,
            'E' => {
                stack.pop();
                ack(output)?;
            }
            'C' | 'D' => {
                // C0644 SIZE NAME
                let mut f = line[1..].splitn(3, ' ');
                let (mode, size, name) = (f.next().unwrap_or(""), f.next().unwrap_or(""), f.next().unwrap_or(""));
                let (Ok(mode), Ok(size)) = (u32::from_str_radix(mode, 8), size.parse::<u64>()) else {
                    complain(output, true, "scp: protocol error: bad control line")?;
                    return Err(other("bad control line"));
                };
                if !safe_name(name) {
                    complain(output, true, &format!("scp: protocol error: unsafe file name {name:?}"))?;
                    return Err(other("unsafe file name"));
                }
                let mode = mode & 0o777;
                // Where it goes.
                let place = match stack.last() {
                    Some(dir) => dir.join(name),
                    None if target.is_dir() => target.join(name),
                    None if first && !must_be_dir => target.to_path_buf(),
                    None => target.join(name),
                };
                first = false;
                if kind == 'D' {
                    if !recursive {
                        complain(output, true, "scp: received a directory without -r")?;
                        return Err(other("directory without -r"));
                    }
                    let made = if place.is_dir() { Ok(()) } else { fs::create_dir(&place).and_then(|()| set_mode(&place, mode | 0o700)) };
                    match made {
                        Ok(()) => {
                            stack.push(place);
                            ack(output)?;
                        }
                        Err(e) => {
                            complain(output, true, &format!("scp: {}: {e}", place.display()))?;
                            return Err(e);
                        }
                    }
                    continue;
                }
                receive_file(&place, mode, size, input, output)?;
            }
            _ => {
                complain(output, true, "scp: protocol error: unexpected control line")?;
                return Err(other("unexpected control line"));
            }
        }
    }
    Ok(())
}

fn receive_file(place: &Path, mode: u32, size: u64, input: &mut impl Read, output: &mut impl Write) -> io::Result<()> {
    let existed = place.exists();
    let file = OpenOptions::new().write(true).create(true).truncate(true).open(place);
    let mut file = match file {
        Ok(f) => Some(f),
        Err(e) => {
            // Say so, but read the data anyway to stay in step.
            complain(output, false, &format!("scp: {}: {e}", place.display()))?;
            None
        }
    };
    if file.is_some() {
        ack(output)?;
    }
    let mut left = size;
    let mut buf = vec![0u8; 32 * 1024];
    while left > 0 {
        let want = left.min(buf.len() as u64) as usize;
        let n = input.read(&mut buf[..want])?;
        if n == 0 {
            return Err(other("connection closed in the middle of a file"));
        }
        if let Some(f) = file.as_mut() {
            f.write_all(&buf[..n])?;
        }
        left -= n as u64;
    }
    // The source ends each file with a zero byte.
    match read_byte(input)? {
        Some(0) => {}
        _ => return Err(other("protocol error: file not terminated")),
    }
    if let Some(f) = file {
        drop(f);
        if !existed {
            let _ = set_mode(place, mode);
        }
        ack(output)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::pipe;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("scpproto-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// Run a source and a sink against each other.
    fn transfer(paths: Vec<PathBuf>, recursive: bool, target: PathBuf, must_be_dir: bool) -> (io::Result<()>, io::Result<()>) {
        let (sink_in, mut src_out) = pipe().unwrap();
        let (mut src_in, sink_out) = pipe().unwrap();
        let t = std::thread::spawn(move || {
            let (mut i, mut o) = (sink_in, sink_out);
            sink(&target, recursive, must_be_dir, &mut i, &mut o)
        });
        let s = source(&paths, recursive, &mut src_in, &mut src_out);
        drop(src_out);
        drop(src_in);
        (s, t.join().unwrap())
    }

    #[test]
    fn one_file_into_a_directory_and_under_a_new_name() {
        let d = scratch("one");
        fs::write(d.join("a.txt"), b"hello\n").unwrap();
        set_mode(&d.join("a.txt"), 0o640).unwrap();
        fs::create_dir(d.join("dest")).unwrap();
        let (s, k) = transfer(vec![d.join("a.txt")], false, d.join("dest"), false);
        s.unwrap();
        k.unwrap();
        assert_eq!(fs::read(d.join("dest/a.txt")).unwrap(), b"hello\n");
        assert_eq!(mode_of(&fs::metadata(d.join("dest/a.txt")).unwrap()), 0o640);
        let (s, k) = transfer(vec![d.join("a.txt")], false, d.join("renamed"), false);
        s.unwrap();
        k.unwrap();
        assert_eq!(fs::read(d.join("renamed")).unwrap(), b"hello\n");
    }

    #[test]
    fn an_existing_file_is_overwritten_and_keeps_its_mode() {
        let d = scratch("over");
        fs::write(d.join("new"), b"new contents").unwrap();
        fs::write(d.join("old"), b"old old old old old").unwrap();
        set_mode(&d.join("old"), 0o600).unwrap();
        let (s, k) = transfer(vec![d.join("new")], false, d.join("old"), false);
        s.unwrap();
        k.unwrap();
        assert_eq!(fs::read(d.join("old")).unwrap(), b"new contents");
        assert_eq!(mode_of(&fs::metadata(d.join("old")).unwrap()), 0o600);
    }

    #[test]
    fn a_big_file_and_an_empty_one_arrive_intact() {
        let d = scratch("big");
        let data: Vec<u8> = (0..1_500_000u32).map(|i| (i.wrapping_mul(2654435761) >> 9) as u8).collect();
        fs::write(d.join("big"), &data).unwrap();
        fs::write(d.join("empty"), b"").unwrap();
        fs::create_dir(d.join("out")).unwrap();
        let (s, k) = transfer(vec![d.join("big"), d.join("empty")], false, d.join("out"), true);
        s.unwrap();
        k.unwrap();
        assert!(fs::read(d.join("out/big")).unwrap() == data);
        assert_eq!(fs::read(d.join("out/empty")).unwrap(), b"");
    }

    #[test]
    fn a_directory_tree() {
        let d = scratch("tree");
        fs::create_dir_all(d.join("src/sub/deeper")).unwrap();
        fs::write(d.join("src/top"), b"1").unwrap();
        fs::write(d.join("src/sub/mid"), b"22").unwrap();
        fs::write(d.join("src/sub/deeper/low"), b"333").unwrap();
        fs::create_dir(d.join("out")).unwrap();
        let (s, k) = transfer(vec![d.join("src")], true, d.join("out"), false);
        s.unwrap();
        k.unwrap();
        assert_eq!(fs::read(d.join("out/src/top")).unwrap(), b"1");
        assert_eq!(fs::read(d.join("out/src/sub/mid")).unwrap(), b"22");
        assert_eq!(fs::read(d.join("out/src/sub/deeper/low")).unwrap(), b"333");
        // To a name that does not exist: the tree becomes that name.
        let (s, k) = transfer(vec![d.join("src")], true, d.join("copy"), false);
        s.unwrap();
        k.unwrap();
        assert_eq!(fs::read(d.join("copy/sub/mid")).unwrap(), b"22");
    }

    #[test]
    fn a_directory_without_r_is_refused() {
        let d = scratch("nor");
        fs::create_dir(d.join("src")).unwrap();
        fs::create_dir(d.join("out")).unwrap();
        let (s, _) = transfer(vec![d.join("src")], false, d.join("out"), false);
        assert!(s.is_err());
    }

    #[test]
    fn a_missing_file_is_reported_and_the_rest_still_goes() {
        let d = scratch("missing");
        fs::write(d.join("here"), b"x").unwrap();
        fs::create_dir(d.join("out")).unwrap();
        let (s, k) = transfer(vec![d.join("gone"), d.join("here")], false, d.join("out"), true);
        assert!(s.is_err(), "the failure is reported");
        k.unwrap();
        assert_eq!(fs::read(d.join("out/here")).unwrap(), b"x");
    }

    #[test]
    fn the_sink_refuses_names_that_climb_out() {
        for name in ["../escape", "a/b", "..", "."] {
            let d = scratch("evil");
            fs::create_dir(d.join("out")).unwrap();
            let mut from_sink = Vec::new();
            let mut input = io::Cursor::new(format!("C0644 1 {name}\nx\0").into_bytes());
            let r = sink(&d.join("out"), true, false, &mut input, &mut from_sink);
            assert!(r.is_err(), "{name}");
            assert!(!d.join("escape").exists());
            assert_eq!(from_sink[0], 0, "ready");
            assert_eq!(from_sink[1], 2, "fatal");
        }
    }

    #[test]
    fn setuid_bits_are_not_taken_from_the_wire() {
        let d = scratch("suid");
        let mut sunk = Vec::new();
        let mut input = io::Cursor::new(b"C4755 1 prog\nx\0".to_vec());
        sink(&d, false, false, &mut input, &mut sunk).unwrap();
        assert_eq!(mode_of(&fs::metadata(d.join("prog")).unwrap()), 0o755);
    }

    #[test]
    fn a_cut_off_transfer_is_an_error() {
        let d = scratch("cut");
        let mut sunk = Vec::new();
        let mut input = io::Cursor::new(b"C0644 100 f\nonly a little".to_vec());
        assert!(sink(&d, false, false, &mut input, &mut sunk).is_err());
    }
}
