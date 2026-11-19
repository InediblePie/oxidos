# std-port

Files that turn the stock Rust `std` into one that runs on rustos. See `docs/adr/0001-std-port.md`.

- `x86_64-unknown-rustos.json` - the target spec.
- `sys/` - new platform modules, copied into `library/std/src/sys/` (`pal/rustos`, `fs/rustos.rs`, `thread/rustos.rs`, ...).
- `os/rustos/` - `std::os::rustos` extensions (`fs::MetadataExt`, `fs::{chmod,chown,sync}`, `process::{kill,getuid,getgid,setuid,setgid}`).

The wiring (adding `target_os = "rustos"` arms to std's `cfg_select!` chains) is done by `xtask/src/stdport.rs`.

```
cargo xtask std-setup   # prepare target/rustos-std/library
cargo xtask std-build   # build userstd/ programs (hello-std, utils, stdtest)
cargo xtask test        # boots QEMU and runs the stdtest program among the kernel self-tests
```
