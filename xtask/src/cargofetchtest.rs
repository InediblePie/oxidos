//! `cargo xtask cargo-fetch-test`: cargo's network side on rust_os (ADR 0022). A Python script on the
//! host serves a one-crate sparse registry over HTTPS (a throw-away CA, reached through QEMU's NAT
//! as 10.0.2.2); the machine's cargo, whose libcurl is the shim in `tools/rustc/curl-shim.rs`, adds
//! the crate to a new package, downloads it, builds and runs the program, and a second build must
//! not need the network. With the wrong CA the same build must fail. Needs the toolchain built
//! (`tools/rustc/build.sh`, `build-cargo.sh`), `openssl` and `python3` on the host.

use super::*;
use std::io::{BufRead, BufReader};
use std::process::Stdio;

pub fn test() {
    if std::env::args().any(|a| a == "--real") {
        return real();
    }
    let dir = root().join("target/cargo-fetch-test");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let o = |args: &[&str]| tlstest::openssl(&dir, args);
    o(&["genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256", "-out", "ca.key"]);
    o(&["req", "-x509", "-new", "-key", "ca.key", "-sha256", "-days", "30", "-subj", "/CN=rust_os test CA", "-addext", "basicConstraints=critical,CA:TRUE", "-addext", "keyUsage=critical,keyCertSign,cRLSign", "-out", "ca.pem"]);
    o(&["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-keyout", "other.key", "-sha256", "-days", "30", "-subj", "/CN=other CA", "-out", "other.pem"]);
    tlstest::leaf(&dir, "registry", false, "IP:10.0.2.2", None);

    let port = remote::free_port();
    fs::write(
        dir.join("cargo-config.toml"),
        format!(
            "[source.crates-io]\nreplace-with = \"mock\"\n\n[source.mock]\nregistry = \"sparse+https://10.0.2.2:{port}/\"\n\n[http]\ncainfo = \"/root/ca.pem\"\n"
        ),
    )
    .unwrap();
    let mut server = Command::new("python3")
        .arg(root().join("tools/tls/registry.py"))
        .arg(&dir)
        .arg(port.to_string())
        .arg(dir.join("registry.pem"))
        .arg(dir.join("registry.key"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| die(&format!("python3: {e}")));
    let mut ready = String::new();
    BufReader::new(server.stdout.as_mut().unwrap()).read_line(&mut ready).unwrap();
    if ready.trim() != "ready" {
        die("cargo-fetch-test: the registry did not start");
    }

    let tools = root().join("tools/rustc");
    let cargo = toolchain::cargo_bin().unwrap_or_else(|| die("cargo-fetch-test: no cargo binary; run tools/rustc/build-cargo.sh"));
    // With a rustc built against the current std the machine builds and runs the program too (the
    // installed toolchain). Without one, `cargo fetch` only needs a program that answers `rustc -vV`:
    // any rustc for rustos will do (RUSTC_MAIN, or the Docker build's in dist/toolchain), put on the
    // test disk by hand and never installed into an image.
    let full = toolchain::rustc_bin().is_some();
    let mut files = vec![
        ("cargo-fetch.sh", tools.join("cargo-fetch.sh")),
        ("cargo-fetch-build.sh", tools.join("cargo-fetch-build.sh")),
        ("cargo-config.toml", dir.join("cargo-config.toml")),
        ("ca.pem", dir.join("ca.pem")),
        ("other-ca.pem", dir.join("other.pem")),
    ];
    let (clean, mode) = if full {
        println!("xtask: boot (cargo downloads and builds a crate on the machine; a few minutes)");
        let script = ["export CARGO=/usr/bin/cargo", "export RUSTC=/usr/bin/rustc", "sh /root/cargo-fetch.sh", "export CARGO_HOME=/root/.cargo", "unset CARGO_HTTP_CAINFO", "sh /root/cargo-fetch-build.sh", "poweroff"];
        (toolchain::boot_with_toolchain("cargo-fetch-disk.img", 800, 1500, &files, &[], &script), "built")
    } else {
        let rustc = std::env::var_os("RUSTC_MAIN").map(PathBuf::from).unwrap_or_else(|| root().join("dist/toolchain/rustc"));
        if !rustc.exists() {
            die("cargo-fetch-test: no rustc for rustos at all (tools/rustc/build.sh, or RUSTC_MAIN=...)");
        }
        println!("xtask: boot (no current rustc: `cargo fetch` only; rustc {} answers -vV)", rustc.display());
        files.push(("cargo", cargo));
        files.push(("rustc", rustc));
        let bins: Vec<String> = files.iter().map(|(n, p)| format!("{n}={}", p.display())).collect();
        // SAFETY: single-threaded at this point (no other thread reads the environment).
        unsafe {
            std::env::set_var("RUSTOS_MEM", std::env::var("RUSTOS_MEM").unwrap_or_else(|_| "3G".into()));
            std::env::set_var("RUSTOS_BOOT_TIMEOUT", "600");
            std::env::set_var("RUSTOS_DISK_BINS", bins.join(" "));
        }
        let esp = image(false, "");
        let img = rootimg::disk("cargo-fetch-disk.img", &esp, false, Some(400));
        let script = ["export CARGO=/root/cargo", "export RUSTC=/root/rustc", "sh /root/cargo-fetch.sh", "poweroff"];
        (usb::boot_script_with(qemu_base(&esp, &img), &script).replace('\r', ""), "fetched")
    };
    let _ = server.kill();
    let mut need = vec!["fetch-status 0", "pub fn answer", "fetched-source-status 0", "fetch-offline-status 0", "untrusted-status 101"];
    if full {
        need.extend(["fetch-build-status 0", "answer 42", "fetch-run-status 0"]);
    }
    toolchain::need(&clean, "cargo-fetch-test", &need);
    println!("xtask: cargo-fetch-test PASSED (cargo fetched a crate over HTTPS on rustos; {mode})");
}

/// `--real`: the same cargo against the real crates.io (needs the host's internet through QEMU's
/// NAT). Not part of the normal test: the network and the registry are outside our control.
fn real() {
    let cargo = toolchain::cargo_bin().unwrap_or_else(|| die("cargo-fetch-test: no cargo binary; run tools/rustc/build-cargo.sh"));
    let rustc = std::env::var_os("RUSTC_MAIN").map(PathBuf::from).unwrap_or_else(|| root().join("dist/toolchain/rustc"));
    let tools = root().join("tools/rustc");
    let files = [("cargo-fetch-real.sh", tools.join("cargo-fetch-real.sh")), ("cargo", cargo), ("rustc", rustc)];
    let bins: Vec<String> = files.iter().map(|(n, p)| format!("{n}={}", p.display())).collect();
    // SAFETY: single-threaded at this point (no other thread reads the environment).
    unsafe {
        std::env::set_var("RUSTOS_MEM", "3G");
        std::env::set_var("RUSTOS_BOOT_TIMEOUT", "600");
        std::env::set_var("RUSTOS_DISK_BINS", bins.join(" "));
    }
    let esp = image(false, "");
    let img = rootimg::disk("cargo-fetch-disk.img", &esp, false, Some(400));
    let script = ["export CARGO=/root/cargo", "export RUSTC=/root/rustc", "sh /root/cargo-fetch-real.sh", "poweroff"];
    let clean = usb::boot_script_with(qemu_base(&esp, &img), &script).replace('\r', "");
    toolchain::need(&clean, "cargo-fetch-real", &["real-fetch-status 0", "itoa v1.", "hex v0.4.", "real-listing-status 0"]);
    println!("xtask: cargo-fetch-test --real PASSED (crates.io)");
}
