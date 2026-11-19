// A std program that also links the C library statically, as rustc and cargo do (LLVM and the
// C parts of their dependencies need it). `RUSTOS_LIBDIR` (set by xtask on the host) holds
// libc.a; on rust_os itself it is in the toolchain tree.
fn main() {
    println!("cargo:rerun-if-env-changed=RUSTOS_LIBDIR");
    let dir = std::env::var("RUSTOS_LIBDIR").unwrap_or_else(|_| "/usr/lib/rustos/lib".into());
    println!("cargo:rustc-link-arg-bins={dir}/libc.a");
}
