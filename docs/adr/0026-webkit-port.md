# ADR 0026: a web browser by porting WebKit

Status: accepted (2026-12-13). Plan and progress: `docs/BROWSER.md`.

## Context
The system should browse modern websites, modern JavaScript included. Writing an engine is out of
the question; the candidates were WebKit, Gecko, Servo and Blitz.

## Decision
Port **WebKit** (WPE WebKit 2.54.4 sources), starting with its `JSCOnly` port (WTF, JavaScriptCore,
the `jsc` shell).

- Gecko supports embedding only on Android; porting it means porting most of Firefox.
- Servo's rendering path wants OpenGL, which rust_os does not have, and it needs SpiderMonkey.
- Blitz has no JavaScript.
- WebKit has separate platform layers, can paint on the CPU, and can run JavaScript without a
  JIT.

How the port is built:
- **The C library is extended, not emulated.** Gaps WebKit finds are filled in rlibc, as they
  were for LLVM.
- **rust_os is its own platform** (`OS(RUSTOS)`, compiled with `__rustos__` and `__unix__`), not
  a pretend Linux. Source changes are patches in `patches/webkit` (ADR 0015).
- **Static-PIE**, linked by `ld.lld` through `tools/webkit/rustos-cc`, which makes rust_os look
  like an ordinary target to CMake and to autotools-free build scripts.
- **System malloc** (`USE_SYSTEM_MALLOC`): bmalloc/libpas needs far more from the kernel.
- **Painting with Cairo, on the CPU, without compositing** (2026-12-13; the plan first said
  Skia). rust_os has no OpenGL, and in this release WebCore's Skia backend refers to GL contexts
  and displays in dozens of files while its Cairo backend refers to none. Cairo is what the
  PlayStation port uses, which is also the model for the rest of the port. If WebKit drops
  Cairo, moving to Skia's CPU rasteriser is the way forward.
- **A second build container** (stage `webkit-base` of `tools/docker/Dockerfile`): the pinned Debian 13 image of ADR 0015
  has clang 19, and the LLVM 23 libc++ needs clang 21 or newer. It is pinned by image digest and
  Ubuntu archive snapshot.

## Consequences
- `tools/docker/build.sh` builds the browser too (2026-12-24; `--no-browser` leaves it out).
  `tools/webkit/build.sh` remains for working on it. Images take `target/webkit/browser` when it
  has been built.
- One program serves as the window and, run again, as the page and network processes, so that an
  image carries the engine once.
- `tools/cxxrt` can build libc++ with `std::filesystem`.
- The port is a WebKit2 one (separate UI, network and page processes) with the curl network
  backend, no GLib; the kernel gained what that needs (ADR 0027).
