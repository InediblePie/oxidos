# third_party: patched copies of crates

`vendor/` holds crates exactly as published. A crate that has to differ from its published form
is copied here and wired in with `[patch.crates-io]`, so the difference is visible in one place.

| Crate | Differs by | Why |
|---|---|---|
| `rustls-webpki` 0.103.17 | `ring?/alloc` removed from the `alloc` feature in `Cargo.toml` | The weak reference makes cargo record `ring` (a C and assembly crate that rust_os does not use) in `Cargo.lock`, and with it about 80 MiB of Windows bindings that `vendor/` would have to carry (ADR 0022). Sources are unchanged. |
| `getrandom` 0.4.4 | new backend `src/backends/rustos.rs`, chosen for `target_os = "rustos"` in `src/backends.rs` | Reads `/dev/urandom`. The same change as `patches/rustc/021-getrandom-0.4.3.patch` for the on-target cargo. |
| `getrandom` 0.4.4 | new backend `src/backends/rustos.rs`, chosen for `target_os = "rustos"` in `src/backends.rs` | Reads `/dev/urandom`. The same change as `patches/rustc/021-getrandom-0.4.3.patch` for the on-target cargo. |

When rustls is updated, copy the new `rustls-webpki` here and repeat the one-line edit, or drop
the copy once the lock file no longer lists `ring`. After a `getrandom` version bump, add the
backend again. The same goes for `getrandom` once upstream
knows rust_os (it will not: add the backend again after a version bump).
