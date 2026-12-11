//! `cargo xtask ssh-test`: the `ssh` service seen from outside by the host's OpenSSH client
//! (ADR 0022), through QEMU's port forwarding. Passwords go in through `SSH_ASKPASS`. Covers
//! commands and their exit status, a terminal session, a refused password, another account,
//! big transfers in both directions (the flow-control windows), and the host key staying the
//! same from one connection to the next.

use super::*;
use std::io::Read;
use std::net::TcpStream;
use std::process::Stdio;
use std::time::{Duration, Instant};

pub fn test() {
    let esp = image(false, "");
    let root_pw = format!("root-{}", std::process::id());
    let alice_pw = format!("alice-{}", std::process::id());
    let root_hash = accounts::hash_password(&root_pw, b"xtask ssh-test r", 1000);
    let alice_hash = accounts::hash_password(&alice_pw, b"xtask ssh-test a", 1000);
    let disk = rootimg::disk_with("ssh-disk.img", &esp, false, None, |stage| {
        fs::write(stage.join("etc/shadow"), format!("root:{root_hash}\nalice:{alice_hash}\n")).unwrap();
        let passwd = fs::read_to_string(stage.join("etc/passwd")).unwrap();
        fs::write(stage.join("etc/passwd"), format!("{passwd}alice:x:1000:100:Alice:/home/alice:/bin/sh\n")).unwrap();
        let enabled = stage.join("etc/service.d/enabled");
        let list = fs::read_to_string(&enabled).unwrap();
        fs::write(&enabled, format!("{list}ssh\n")).unwrap();
    });
    let port = remote::free_port();
    let serial = root().join("target/qemu/console.log");
    fs::create_dir_all(serial.parent().unwrap()).unwrap();
    let mut cmd = qemu_base_with(&esp, &disk, &[(port, 22)]);
    cmd.args(["-display", "none", "-serial"]).arg(format!("file:{}", serial.display()));
    let mut vm = cmd.spawn().unwrap_or_else(|e| die(&format!("failed to start qemu: {e}")));

    // The service is up when it sends its identification line.
    let end = Instant::now() + Duration::from_secs(90);
    loop {
        let talks = TcpStream::connect(("127.0.0.1", port)).is_ok_and(|mut s| {
            let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
            let mut b = [0u8; 8];
            matches!(s.read(&mut b), Ok(8) if &b[..4] == b"SSH-")
        });
        if talks {
            break;
        }
        if Instant::now() > end || vm.try_wait().unwrap().is_some() {
            let _ = vm.kill();
            die(&format!("ssh never answered (console: {})", serial.display()));
        }
        std::thread::sleep(Duration::from_millis(300));
    }

    let work = root().join("target/qemu/ssh-test");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).unwrap();
    let askpass = work.join("askpass.sh");
    fs::write(&askpass, "#!/bin/sh\nprintf '%s\\n' \"$SSH_TEST_PASSWORD\"\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&askpass, fs::Permissions::from_mode(0o755)).unwrap();
    let known = work.join("known_hosts");

    // (status, stdout, stderr)
    let client = |user: &str, password: &str, args: &[&str], stdin: Option<&[u8]>| -> (i32, Vec<u8>, String) {
        let mut c = Command::new("ssh");
        c.args(["-F", "/dev/null", "-p", &port.to_string()])
            .args(["-o", "PreferredAuthentications=password", "-o", "PubkeyAuthentication=no"])
            .args(["-o", "NumberOfPasswordPrompts=1", "-o", "ConnectTimeout=30"])
            .args(["-o", "StrictHostKeyChecking=accept-new"])
            .args(["-o", &format!("UserKnownHostsFile={}", known.display())])
            .args(["-o", &format!("LogLevel={}", env::var("RUSTOS_SSH_LOG").unwrap_or_else(|_| "ERROR".into()))])
            .args(args.iter().filter(|a| a.starts_with('-')))
            .arg(format!("{user}@127.0.0.1"))
            .args(args.iter().filter(|a| !a.starts_with('-')))
            .env("SSH_ASKPASS", &askpass)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env("SSH_TEST_PASSWORD", password)
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().unwrap_or_else(|e| die(&format!("ssh: {e}")));
        let writer = stdin.map(|data| {
            let mut pipe = child.stdin.take().unwrap();
            let data = data.to_vec();
            std::thread::spawn(move || {
                use std::io::Write;
                let _ = pipe.write_all(&data);
            })
        });
        let out = child.wait_with_output().unwrap();
        if let Some(w) = writer {
            let _ = w.join();
        }
        (out.status.code().unwrap_or(-1), out.stdout, String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let mut check = |what: &str, ok: bool, detail: &dyn Fn() -> String| {
        if !ok {
            let _ = vm.kill();
            die(&format!("ssh-test: {what}: {}", detail()));
        }
        println!("xtask: ok: {what}");
    };

    let r = client("root", &root_pw, &["echo it\\'s $((6*7)); id -u"], None);
    check("a command and its output", r.0 == 0 && r.1 == b"it's 42\n0\n", &|| format!("{r:?}"));
    let r = client("root", &root_pw, &["false"], None);
    check("the exit status", r.0 == 1, &|| format!("{r:?}"));
    let r = client("root", "not it", &["id"], None);
    check("a wrong password is refused", r.0 == 255 && r.2.contains("Permission denied"), &|| format!("{r:?}"));
    let r = client("nobody-here", &root_pw, &["id"], None);
    check("an unknown user is refused", r.0 == 255 && r.2.contains("Permission denied"), &|| format!("{r:?}"));
    let r = client("alice", &alice_pw, &["id -u; pwd"], None);
    check("another account runs as itself", r.0 == 0 && r.1.starts_with(b"1000\n"), &|| format!("{r:?}"));
    let r = client("alice", &root_pw, &["id"], None);
    check("the password of another account does not work", r.0 == 255, &|| format!("{r:?}"));

    // The same key every time, and it is the one `sshd -k` prints.
    let r = client("root", &root_pw, &["/bin/sshd -k"], None);
    let line = String::from_utf8_lossy(&r.1).trim().to_string();
    let recorded = fs::read_to_string(&known).unwrap_or_default();
    let blob = line.split(' ').nth(1).unwrap_or("?");
    check("the host key is the one in known_hosts", r.0 == 0 && line.starts_with("ssh-ed25519 ") && recorded.contains(blob), &|| format!("{r:?} known_hosts: {recorded}"));

    let r = client("root", &root_pw, &["seq 20000"], None);
    let text = String::from_utf8_lossy(&r.1).into_owned();
    check("long output", r.0 == 0 && text.starts_with("1\n2\n") && text.ends_with("\n19999\n20000\n"), &|| format!("status {} {} bytes {}", r.0, r.1.len(), r.2));

    // A megabyte up, flow control in the other direction, then back down.
    let data: Vec<u8> = (0..1_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    let r = client("root", &root_pw, &["cat > /var/tmp/up; wc -c /var/tmp/up"], Some(&data));
    check("a megabyte up", r.0 == 0 && String::from_utf8_lossy(&r.1).contains("1000000"), &|| format!("{r:?}"));
    let r = client("root", &root_pw, &["cat /var/tmp/up"], None);
    check("and the same back, byte for byte", r.0 == 0 && r.1 == data, &|| format!("status {} {} bytes {}", r.0, r.1.len(), r.2));

    // A terminal session: -tt makes one even though stdin is a pipe. The shell's line editor
    // redraws as the input arrives, so only what the commands print can be
    // recognised, and the title the interactive shell sets shows that it ran on a terminal.
    let r = client("alice", &alice_pw, &["-tt"], Some(b"echo $((6*7))ok; exit 3\n"));
    let text = String::from_utf8_lossy(&r.1).into_owned();
    check("a terminal session", r.0 == 3 && text.contains("42ok") && text.contains("\x1b]0;alice@rustos"), &|| format!("status {} output {text:?} stderr {}", r.0, r.2));

    // Ends with the connection, not with an answer.
    let _ = client("root", &root_pw, &["poweroff"], None);
    let end = Instant::now() + Duration::from_secs(30);
    while vm.try_wait().unwrap().is_none() {
        if Instant::now() > end {
            let _ = vm.kill();
            die("ssh-test: the machine did not power off");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let img = disk.to_str().unwrap();
    if !rfstool(&["fsck", img]) {
        die("ssh-test: the root disk is inconsistent");
    }
    println!("xtask: ssh-test PASSED");
}
