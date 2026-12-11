//! `cargo xtask telnet-test`: the `telnet` service seen from outside, through QEMU's port
//! forwarding, with the client of `tools/telnet/rtel.py` (ADR 0021). Logging in, running
//! commands, pushing a program to the machine and running it, then powering off from afar.

use super::*;
use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

/// A port on the host that is free right now.
pub fn free_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0)).and_then(|l| l.local_addr()).unwrap_or_else(|e| die(&format!("no free port: {e}"))).port()
}

pub fn test() {
    let esp = image(false, "");
    // A password for root and the service enabled: neither is so in any image.
    let password = format!("remote-{}", std::process::id());
    let hash = accounts::hash_password(&password, b"xtask telnet-test", 1000);
    let disk = rootimg::disk_with("telnet-disk.img", &esp, false, None, |stage| {
        fs::write(stage.join("etc/shadow"), format!("root:{hash}\n")).unwrap();
        let enabled = stage.join("etc/service.d/enabled");
        let list = fs::read_to_string(&enabled).unwrap();
        fs::write(&enabled, format!("{list}telnet\n")).unwrap();
    });
    let (telnet, push) = (free_port(), free_port());
    let serial = root().join("target/qemu/console.log");
    fs::create_dir_all(serial.parent().unwrap()).unwrap();
    let mut cmd = qemu_base_with(&esp, &disk, &[(telnet, 23), (push, 9000)]);
    cmd.args(["-display", "none", "-serial"]).arg(format!("file:{}", serial.display()));
    let mut vm = cmd.spawn().unwrap_or_else(|e| die(&format!("failed to start qemu: {e}")));

    // The forwarded port accepts at once; the service is up when it says something.
    let end = Instant::now() + Duration::from_secs(90);
    loop {
        let talks = TcpStream::connect(("127.0.0.1", telnet)).is_ok_and(|mut s| {
            let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
            matches!(s.read(&mut [0; 16]), Ok(n) if n > 0)
        });
        if talks {
            break;
        }
        if Instant::now() > end || vm.try_wait().unwrap().is_some() {
            let _ = vm.kill();
            die(&format!("telnet never answered (console: {})", serial.display()));
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    let client = |password: &str, args: &[&str]| {
        let out = Command::new("python3")
            .arg(root().join("tools/telnet/rtel.py"))
            .args(["-p", &telnet.to_string(), "-t", "30", "127.0.0.1"])
            .args(args)
            .env("RUSTOS_PASSWORD", password)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap_or_else(|e| die(&format!("python3: {e}")));
        let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
        (out.status.code().unwrap_or(-1), text)
    };
    let mut expect = |what: &str, got: (i32, String), status: i32, needle: &str| {
        if got.0 != status || !got.1.contains(needle) {
            let _ = vm.kill();
            die(&format!("telnet-test: {what}: wanted status {status} and {needle:?}, got status {} and:\n{}", got.0, got.1));
        }
        println!("xtask: ok: {what}");
    };

    expect("a command and its output", client(&password, &["run", "echo it\\'s $((6*7)); id -u"]), 0, "it's 42\n0\n");
    expect("the exit status", client(&password, &["run", "false"]), 1, "");
    expect("a wrong password is refused", client("not it", &["run", "id"]), 255, "refused");
    expect("long output", client(&password, &["run", "seq 20000"]), 0, "\n19999\n20000\n");
    // Push a program under another name (the loader does not care) and run it.
    let program = root().join("target/initramfs/bin/echo");
    let (push_port, connect_port) = ("9000".to_string(), push.to_string());
    let args = ["push", program.to_str().unwrap(), "/bin/pushed-echo", "--push-port", &push_port, "--connect-port", &connect_port];
    expect("push a program", client(&password, &args), 0, "/bin/pushed-echo: ");
    expect("run what was pushed", client(&password, &["run", "pushed-echo from afar"]), 0, "from afar\n");
    expect("change its mode", client(&password, &["run", "chmod 4750 /bin/pushed-echo"]), 0, "");
    expect("push over an existing file", client(&password, &args), 0, "/bin/pushed-echo: ");
    expect("a replaced file keeps its mode", client(&password, &["run", "stat /bin/pushed-echo"]), 0, "mode: 4750");
    // Ends with the connection or the client's wait, not with an answer.
    let _ = client(&password, &["run", "poweroff"]);

    let end = Instant::now() + Duration::from_secs(30);
    while vm.try_wait().unwrap().is_none() {
        if Instant::now() > end {
            let _ = vm.kill();
            die("telnet-test: the machine did not power off");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let img = disk.to_str().unwrap();
    if !rfstool(&["fsck", img]) {
        die("telnet-test: the root disk is inconsistent");
    }
    println!("xtask: telnet-test PASSED");
}
