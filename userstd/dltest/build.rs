// Link dynamically: the interpreter provides dlopen & co. `RUSTOS_LIBDIR` (set by xtask on the
// host) holds ld-rustos.so; on rust_os itself it is /lib.
fn main() {
    println!("cargo:rerun-if-env-changed=RUSTOS_LIBDIR");
    let dir = std::env::var("RUSTOS_LIBDIR").unwrap_or_else(|_| "/lib".into());
    println!("cargo:rustc-link-arg-bins=-L{dir}");
    println!("cargo:rustc-link-arg-bins=-l:ld-rustos.so");
    println!("cargo:rustc-link-arg-bins=--dynamic-linker=/lib/ld-rustos.so");
}
