//! `cargo xtask tls-test`: TLS from the machine's side (ADR 0022). A throw-away CA and several
//! servers (a Python script on the host, reached through QEMU's NAT as 10.0.2.2) exercise `curl
//! https://` on a booted rust_os: a good chain with an ECDSA and an RSA certificate, TLS 1.2
//! and 1.3, ChaCha20-Poly1305, and the failures that must fail: an unknown CA, a wrong host name,
//! an expired certificate, a certificate that is not valid yet, a server that does not speak TLS.
//! Needs `openssl` and `python3` on the host.

use super::*;
use std::io::{BufRead, BufReader};
use std::process::Stdio;

pub(crate) fn openssl(dir: &Path, args: &[&str]) {
    let ok = Command::new("openssl").current_dir(dir).args(args).stdout(Stdio::null()).stderr(Stdio::piped()).output();
    match ok {
        Ok(o) if o.status.success() => {}
        Ok(o) => die(&format!("openssl {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr))),
        Err(e) => die(&format!("openssl: {e} (tls-test needs the openssl command)")),
    }
}

/// A leaf certificate `name` signed by the CA in `dir`, valid for `san` (`IP:...`), in the given
/// period (None: the next 30 days).
pub(crate) fn leaf(dir: &Path, name: &str, rsa: bool, san: &str, period: Option<(&str, &str)>) {
    let (key, csr, cert, ext) = (format!("{name}.key"), format!("{name}.csr"), format!("{name}.pem"), format!("{name}.ext"));
    if rsa {
        openssl(dir, &["genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048", "-out", &key]);
    } else {
        openssl(dir, &["genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256", "-out", &key]);
    }
    openssl(dir, &["req", "-new", "-key", &key, "-subj", &format!("/CN={name}"), "-out", &csr]);
    let usage = if rsa { "digitalSignature,keyEncipherment" } else { "digitalSignature" };
    fs::write(dir.join(&ext), format!("subjectAltName={san}\nbasicConstraints=CA:FALSE\nkeyUsage={usage}\nextendedKeyUsage=serverAuth\n")).unwrap();
    let mut args = vec!["x509", "-req", "-in", &csr, "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial", "-sha256", "-extfile", &ext, "-out", &cert];
    match period {
        Some((from, to)) => args.extend(["-not_before", from, "-not_after", to]),
        None => args.extend(["-days", "30"]),
    }
    openssl(dir, &args);
}

pub fn test() {
    let dir = root().join("target/tls-test");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    openssl(&dir, &["genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256", "-out", "ca.key"]);
    openssl(
        &dir,
        &["req", "-x509", "-new", "-key", "ca.key", "-sha256", "-days", "30", "-subj", "/CN=rust_os test CA", "-addext", "basicConstraints=critical,CA:TRUE", "-addext", "keyUsage=critical,keyCertSign,cRLSign", "-out", "ca.pem"],
    );
    // A second CA the machine does not trust.
    openssl(&dir, &["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-keyout", "other.key", "-sha256", "-days", "30", "-subj", "/CN=other CA", "-out", "other.pem"]);
    leaf(&dir, "ec", false, "IP:10.0.2.2", None);
    leaf(&dir, "rsa", true, "IP:10.0.2.2", None);
    leaf(&dir, "wrongname", false, "IP:10.9.9.9,DNS:example.invalid", None);
    leaf(&dir, "expired", false, "IP:10.0.2.2", Some(("20200101000000Z", "20200102000000Z")));
    leaf(&dir, "future", false, "IP:10.0.2.2", Some(("20990101000000Z", "20990102000000Z")));
    // The "untrusted" server: a certificate signed by the other CA (reuse `ec.key`).
    openssl(&dir, &["x509", "-req", "-in", "ec.csr", "-CA", "other.pem", "-CAkey", "other.key", "-CAcreateserial", "-sha256", "-extfile", "ec.ext", "-days", "30", "-out", "untrusted.pem"]);

    let ports: Vec<u16> = (0..9).map(|_| remote::free_port()).collect();
    let servers = [
        ("ec13", "ec.pem", "ec.key", "tls13"),
        ("ec12", "ec.pem", "ec.key", "tls12"),
        ("rsa", "rsa.pem", "rsa.key", "default"),
        ("chacha", "ec.pem", "ec.key", "chacha12"),
        ("wrongname", "wrongname.pem", "wrongname.key", "default"),
        ("expired", "expired.pem", "expired.key", "default"),
        ("future", "future.pem", "future.key", "default"),
        ("untrusted", "untrusted.pem", "ec.key", "default"),
        ("plain", "ec.pem", "ec.key", "plain"),
    ];
    let port = |name: &str| ports[servers.iter().position(|s| s.0 == name).unwrap()];
    let list: String = servers.iter().zip(&ports).map(|(s, p)| format!("{p} {} {} {}\n", s.1, s.2, s.3)).collect();
    fs::write(dir.join("servers.txt"), list).unwrap();
    let mut server = Command::new("python3")
        .arg(root().join("tools/tls/testserver.py"))
        .arg(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| die(&format!("python3: {e}")));
    let mut ready = String::new();
    BufReader::new(server.stdout.as_mut().unwrap()).read_line(&mut ready).unwrap();
    if ready.trim() != "ready" {
        die("tls-test: the test servers did not start");
    }

    let esp = image(false, "");
    let ca = fs::read(dir.join("ca.pem")).unwrap();
    let disk = rootimg::disk_with("tls-disk.img", &esp, false, None, |stage| {
        let certs = stage.join("etc/ssl/certs");
        fs::create_dir_all(&certs).unwrap();
        fs::write(certs.join("test-ca.pem"), &ca).unwrap();
        fs::write(stage.join("etc/ssl/other-ca.pem"), fs::read(dir.join("other.pem")).unwrap()).unwrap();
    });
    // Per case: a marker, curl's output (the error message goes to the same console), and its
    // status. (The shell gives `$?` = 0 after `r=$(cmd)`, so no capture into a variable.)
    let case = |label: &str, flags: &str, name: &str, host: &str| {
        format!("echo \"BEGIN {label}\"; read t < /sys/uptime; curl -sS -m 40 {flags} https://{host}:{}/; s=$?; read u < /sys/uptime; echo \"TIME {label} $t -> $u\"; echo \"END {label} status=$s\"", port(name))
    };
    let wait_net = "n=0; while [ $n -lt 40 ]; do if grep -q 'ipv4 10' /sys/net; then break; fi; sleep 1; n=$((n+1)); done; echo \"NET waited $n\"";
    let commands = vec![
        wait_net.to_string(),
        case("ec13", "", "ec13", "10.0.2.2"),
        case("ec12", "", "ec12", "10.0.2.2"),
        case("rsa", "", "rsa", "10.0.2.2"),
        case("chacha", "", "chacha", "10.0.2.2"),
        case("insecure-untrusted", "-k", "untrusted", "10.0.2.2"),
        case("untrusted", "", "untrusted", "10.0.2.2"),
        case("cacert-only", "--cacert /etc/ssl/other-ca.pem", "ec13", "10.0.2.2"),
        case("cacert-other", "--cacert /etc/ssl/other-ca.pem", "untrusted", "10.0.2.2"),
        case("wrongname", "", "wrongname", "10.0.2.2"),
        case("expired", "", "expired", "10.0.2.2"),
        case("future", "", "future", "10.0.2.2"),
        case("plain", "", "plain", "10.0.2.2"),
        case("verbose", "-v", "ec13", "10.0.2.2"),
        case("localhost-name", "", "ec13", "localhost"),
        "poweroff".to_string(),
    ];
    let refs: Vec<&str> = commands.iter().map(String::as_str).collect();
    let out = usb::boot_script_with(qemu_base_with(&esp, &disk, &[]), &refs);
    let _ = server.kill();
    let text: String = out.replace('\r', "");
    // What the case printed (between its markers, which start a line: the typed command echoes
    // do not) plus its status line, joined.
    let line = |label: &str| {
        let lines: Vec<&str> = text.lines().collect();
        let begin = lines.iter().position(|l| *l == format!("BEGIN {label}")).unwrap_or_else(|| die(&format!("tls-test: no result for {label}\n{text}")));
        let end = lines[begin..].iter().position(|l| l.starts_with(&format!("END {label} status="))).unwrap_or_else(|| die(&format!("tls-test: {label} never finished\n{text}"))) + begin;
        format!("{} status={}", lines[begin + 1..end].join(" | "), lines[end].rsplit('=').next().unwrap_or("?").trim())
    };
    let mut failed = false;
    let mut check = |label: &str, status: i32, needles: &[&str]| {
        let l = line(label);
        let ok = l.ends_with(&format!(" status={status}")) && needles.iter().all(|n| l.contains(n));
        println!("xtask: {} {label}: {l}", if ok { "ok:  " } else { "FAIL:" });
        failed |= !ok;
    };
    // An IP address is not sent as a server name.
    check("ec13", 0, &["HELLO tls=TLSv1.3", "sni=None"]);
    check("ec12", 0, &["HELLO tls=TLSv1.2"]);
    check("rsa", 0, &["HELLO tls=TLSv1."]);
    check("chacha", 0, &["TLSv1.2", "CHACHA20"]);
    check("insecure-untrusted", 0, &["HELLO"]);
    check("untrusted", 60, &["not issued by a trusted authority"]);
    check("cacert-only", 60, &["not issued by a trusted authority"]);
    check("cacert-other", 0, &["HELLO"]);
    check("wrongname", 60, &["different host name"]);
    check("expired", 60, &["expired", "clock reads"]);
    check("future", 60, &["not valid yet"]);
    check("plain", 35, &["SSL connect error"]);
    check("verbose", 0, &["SSL connection using TLSv1.3"]);
    // "localhost" resolves to the guest itself, where nothing listens: a connection failure, not a TLS one.
    check("localhost-name", 7, &["failed to connect"]);
    if failed {
        die(&format!("tls-test FAILED (console: {})", root().join("target/qemu/console.log").display()));
    }
    println!("xtask: tls-test PASSED");
}
