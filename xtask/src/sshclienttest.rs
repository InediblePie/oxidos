//! `cargo xtask ssh-client-test`: `ssh`, `ssh-keygen` and `scp` on rust_os, talking to the
//! machine's own `sshd` over loopback (ADR 0022). Covers key generation and the formats,
//! password login through `SSH_ASKPASS`, key login, exit status, standard error, data through
//! pipes, host key checking, `scp` both ways and a terminal session.

use super::*;

pub fn test() {
    let esp = image(false, "");
    let pw = format!("pw-{}", std::process::id());
    let hash = accounts::hash_password(&pw, b"xtask ssh-client-test", 1000);
    let disk = rootimg::disk_with("ssh-client-disk.img", &esp, false, None, |stage| {
        // root has a password nobody knows; alice's is what the askpass program prints.
        let other = accounts::hash_password("not-the-one", b"xtask other", 1000);
        fs::write(stage.join("etc/shadow"), format!("root:{other}\nalice:{hash}\n")).unwrap();
        let passwd = fs::read_to_string(stage.join("etc/passwd")).unwrap();
        fs::write(stage.join("etc/passwd"), format!("{passwd}alice:x:1000:100:Alice:/home/alice:/bin/sh\n")).unwrap();
        fs::create_dir_all(stage.join("home/alice")).unwrap();
        let enabled = stage.join("etc/service.d/enabled");
        let list = fs::read_to_string(&enabled).unwrap();
        fs::write(&enabled, format!("{list}ssh\n")).unwrap();
        fs::create_dir_all(stage.join("root")).unwrap();
        let askpass = stage.join("root/askpass.sh");
        fs::write(&askpass, format!("#!/bin/sh\necho {pw}\n")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&askpass, fs::Permissions::from_mode(0o755)).unwrap();
    });
    // Each case: a marker line, the program's output, the status.
    let case = |label: &str, cmd: &str| format!("echo \"BEGIN {label}\"; {cmd}; s=$?; echo \"END {label} status=$s\"");
    let o = "-o StrictHostKeyChecking=accept-new";
    let wait = "n=0; while [ $n -lt 40 ]; do if service status ssh; then break; fi; sleep 1; n=$((n+1)); done; sleep 1; echo \"SSHD waited $n\"";
    let commands = vec![
        wait.to_string(),
        "export SSH_ASKPASS=/root/askpass.sh SSH_ASKPASS_REQUIRE=force".to_string(),
        case("keygen", "ssh-keygen -N '' -C me@test -f /root/.ssh/id_ed25519"),
        case("keygen-twice", "ssh-keygen -q -f /root/.ssh/id_ed25519"),
        case("fingerprint", "ssh-keygen -l -f /root/.ssh/id_ed25519"),
        case("public", "ssh-keygen -y -f /root/.ssh/id_ed25519; cat /root/.ssh/id_ed25519.pub"),
        case("modes", "ls -l /root/.ssh"),
        case("passphrase", "ssh-keygen -N secret -f /root/.ssh/other"),
        // Password login (the account has no key yet); asks through SSH_ASKPASS.
        case("password-login", &format!("ssh {o} alice@127.0.0.1 'echo pw-login $((6*7)); id -u'")),
        case("known-hosts", "cat /root/.ssh/known_hosts"),
        case("wrong-user", &format!("ssh {o} -o BatchMode=yes nobody@127.0.0.1 id")),
        // Key login as root: the askpass password is alice's, so only the key can work.
        case("root-without-key", &format!("ssh {o} root@127.0.0.1 id -u")),
        "cp /root/.ssh/id_ed25519.pub /root/.ssh/authorized_keys; chmod 600 /root/.ssh/authorized_keys".to_string(),
        case("key-login", &format!("ssh {o} root@127.0.0.1 'echo key-login $((6*7)); id -u'")),
        case("exit-status", &format!("ssh {o} root@127.0.0.1 'exit 7'")),
        case("stderr", &format!("ssh {o} root@127.0.0.1 'ls /no-such-dir'")),
        case("pipe-in", &format!("seq 20000 | ssh {o} root@127.0.0.1 'wc -l'")),
        case("pipe-roundtrip", &format!("cat /etc/passwd | ssh {o} root@127.0.0.1 cat")),
        // The host key is recorded: a different one for the same name is refused.
        "echo '127.0.0.1 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMtjdysHEneocCmDNnYZDP26YKXqV+/p6DKOQEBqOGFx' > /root/kh-wrong".to_string(),
        case("changed-key", "ssh -o UserKnownHostsFile=/root/kh-wrong root@127.0.0.1 id"),
        case("strict-unknown", "ssh -o StrictHostKeyChecking=yes -o UserKnownHostsFile=/root/kh-empty root@127.0.0.1 id"),
        // scp, both ways, and a tree.
        case("scp-up", &format!("scp {o} /etc/passwd root@127.0.0.1:/tmp/up")),
        case("scp-down", &format!("scp {o} root@127.0.0.1:/etc/passwd /tmp/down")),
        case("scp-same", "sha256sum /etc/passwd /tmp/up /tmp/down"),
        case("scp-tree", &format!("scp -r {o} /etc/service.d root@127.0.0.1:/tmp/sd; ls /tmp/sd")),
        case("scp-missing", &format!("scp {o} root@127.0.0.1:/no-such-file /tmp/x")),
        // A terminal session on the console: raw mode on, command run, terminal back in order.
        case("tty", &format!("ssh -tt {o} root@127.0.0.1 'echo tty-$((6*7))'")),
        case("after-tty", "echo the terminal still works"),
        "poweroff".to_string(),
    ];
    let refs: Vec<&str> = commands.iter().map(String::as_str).collect();
    let out = usb::boot_script_with(qemu_base_with(&esp, &disk, &[]), &refs);
    let text: String = out.replace('\r', "");
    let line = |label: &str| {
        let lines: Vec<&str> = text.lines().collect();
        let begin = lines.iter().position(|l| *l == format!("BEGIN {label}")).unwrap_or_else(|| die(&format!("ssh-client-test: no result for {label}\n{text}")));
        let end = lines[begin..].iter().position(|l| l.starts_with(&format!("END {label} status="))).unwrap_or_else(|| die(&format!("ssh-client-test: {label} never finished\n{text}"))) + begin;
        format!("{} status={}", lines[begin + 1..end].join(" | "), lines[end].rsplit('=').next().unwrap_or("?").trim())
    };
    let failed = std::cell::Cell::new(false);
    let check = |label: &str, status: i32, needles: &[&str]| {
        let l = line(label);
        let ok = l.ends_with(&format!(" status={status}")) && needles.iter().all(|n| l.contains(n));
        println!("xtask: {} {label}: {l}", if ok { "ok:  " } else { "FAIL:" });
        failed.set(failed.get() | !ok);
    };
    check("keygen", 0, &["Your identification has been saved in /root/.ssh/id_ed25519", "SHA256:"]);
    check("keygen-twice", 1, &["already exists"]);
    check("fingerprint", 0, &["256 SHA256:", "me@test (ED25519)"]);
    check("public", 0, &["ssh-ed25519 AAAA", "me@test"]);
    check("modes", 0, &["-rw-------", "id_ed25519", "id_ed25519.pub"]);
    check("passphrase", 1, &["passphrases are not supported"]);
    check("password-login", 0, &["pw-login 42", "1000"]);
    check("known-hosts", 0, &["127.0.0.1 ssh-ed25519 AAAA"]);
    check("wrong-user", 255, &["Permission denied"]);
    check("root-without-key", 255, &["Permission denied"]);
    check("key-login", 0, &["key-login 42", " | 0 status"]);
    check("exit-status", 7, &[]);
    check("stderr", 1, &["no-such-dir"]);
    check("pipe-in", 0, &["20000"]);
    check("pipe-roundtrip", 0, &["root:x:0:0", "alice:x:1000"]);
    check("changed-key", 255, &["REMOTE HOST IDENTIFICATION HAS CHANGED", "Host key verification failed"]);
    check("strict-unknown", 255, &["Host key verification failed"]);
    check("scp-up", 0, &[]);
    check("scp-down", 0, &[]);
    // Three sums, two distinct lines of hash: the first field of each line is the same.
    let sums = line("scp-same");
    let hashes: Vec<&str> = sums.split(" | ").filter_map(|l| l.split_whitespace().next()).filter(|h| h.len() == 64).collect();
    let same = hashes.len() == 3 && hashes.iter().all(|h| *h == hashes[0]);
    println!("xtask: {} scp-same: {sums}", if same { "ok:  " } else { "FAIL:" });
    failed.set(failed.get() | !same);
    check("scp-tree", 0, &["dhcp.service"]);
    check("scp-missing", 1, &[]);
    check("tty", 0, &["tty-42", "Connection to 127.0.0.1 closed"]);
    check("after-tty", 0, &["the terminal still works"]);
    if failed.get() {
        die(&format!("ssh-client-test FAILED (console: {})", root().join("target/qemu/console.log").display()));
    }
    println!("xtask: ssh-client-test PASSED");
}
