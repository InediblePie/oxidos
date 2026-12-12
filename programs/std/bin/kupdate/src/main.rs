//! kupdate: replace the kernel of an installed system without reflashing, keeping a kernel that is
//! known to start as a second entry of the boot menu (shown for three seconds).
//!
//!   kupdate KERNEL       boot KERNEL from the next reboot on
//!   kupdate --good       the running kernel works: make it the fallback
//!   kupdate --disk diskN from a stick: put the stick's kernel on an installed disk
#![cfg_attr(not(target_os = "rustos"), allow(dead_code))]

mod boot;
#[cfg(target_os = "rustos")]
mod os;

#[cfg(target_os = "rustos")]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["--good"] => os::good(),
        ["--disk", disk] => os::other_disk(disk.trim_start_matches("/dev/")),
        [path] if !path.starts_with('-') => os::update(path),
        _ => Err("usage: kupdate KERNEL | kupdate --good | kupdate --disk diskN".into()),
    };
    if let Err(e) = result {
        eprintln!("kupdate: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "rustos"))]
fn main() {
    eprintln!("kupdate runs on rust_os (its logic is tested with `cargo test -p kupdate`)");
    std::process::exit(1);
}
