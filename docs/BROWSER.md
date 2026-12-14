# Web browser (WebKit port): plan and tracking

Goal: a browser on rust_os that runs modern websites, including modern JavaScript, built on
**WPE WebKit 2.54.4** (decided 2026-12-12; Gecko, Servo and Blitz were considered).

**Keep this file current**: it is how work resumes in a new session. Update "Status" and the
checklists as things land.

## Status

**There is a working browser** (2026-12-13, in QEMU and on the Latitude 7490). `browser` opens a window on the
desktop with an address bar, back, forward and reload, and takes mouse, wheel and keyboard. Over
HTTPS it loaded example.com, a Wikipedia article, Hacker News and a GitHub repository page, the
last two looking as they do elsewhere. JavaScript runs with all JIT tiers; `fetch`, cookies,
`localStorage`, modules and canvas work. With GitHub open its three processes hold about
215 MiB (window 9, page 172, network 29) and use about 1 % of the four virtual CPUs when idle.

**On the laptop** (2026-12-13, put there over SSH, cable network, Intel graphics): pages load over
HTTPS, the window takes clicks, keys and the wheel (driven by `guictl`), back works, a Wikipedia
article loads and is saved as a picture in about 4 s, 40 launches in a row succeeded. Not tried
there: the laptop's own touchpad and keyboard, how smooth scrolling feels, Wi-Fi. Nothing is
committed.

**Next:** run the page and network processes without root (below), then the other gaps under
"What the browser still lacks".

## Using it

- In QEMU: `cargo xtask run`, then `startgui` (the VM gets 2 GiB when the browser is built).
- From the desktop: the *Web Browser* icon, the taskbar or the Start menu (shown when
  `/bin/browser` exists). From a terminal in the desktop: `browser [ADDRESS]`.
- The address bar takes an address, a path to a file, or words to search for (DuckDuckGo).
  Addresses get `https://`, numbered ones and `localhost` get `http://`.
- Ctrl-L address bar, Ctrl-R reload, Ctrl-W or Ctrl-Q close, Alt-Left/Right back and forward.
- Without a window: `browser --screenshot ADDRESS FILE.png [WIDTH HEIGHT]`.
- Cookies and site storage are in `~/.local/share/browser`, the cache in `~/.cache/browser`.

## What the browser still lacks
- **No sandbox, and it runs as root from the desktop.** `startgui` needs root and its programs
  inherit it, so a flaw in WebKit that a page can reach gives the page the machine. The page and
  network processes should switch to an unprivileged user.
- Drop-down menus (`<select>`), context menus, JavaScript dialogs, file choosers, downloads.
- Copy and paste with the desktop's clipboard; tabs and more than one window; bookmarks, history.
- A certificate error shows curl's message on an error page; there is no way to see the
  certificate or go on anyway.
- Emoji, Chinese, Japanese, Korean and other scripts DejaVu lacks show as boxes (it covers Latin,
  Greek, Cyrillic, Arabic and Hebrew).
- Video, audio, WebGL, printing.
- Painting is on the CPU (no AVX yet), so large animated pages will be slow on the laptop.

## Build and test

```sh
tools/webkit/build.sh          # pinned sources -> target/webkit (about 20 minutes from nothing)
cargo xtask jsc-test           # JavaScript on rust_os in QEMU (tools/webkit/tests/jsc-test.js)
cargo xtask webkit-deps-test   # the libraries on rust_os (tools/webkit/tests/deps-test.cpp)
cargo xtask webkit-render-test # WebCore renders tools/webkit/tests/render-test.html to a PNG
cargo xtask webkit-browser-test # the browser loads pages from a server on the host and its window
                                # is clicked and typed into (pictures: target/webkit/browser-*.png)
RUSTOS_MEM=2G RUSTOS_DISK_BINS="jsc=$PWD/target/webkit/jsc x.js=x.js" \
  cargo xtask vm-run '/root/jsc /root/x.js'     # any script; a fresh disk, not target/root.img
```

| Script (`tools/webkit/`) | What it does |
|---|---|
| `build-webkit.sh`, `save-patches.sh` | WebCore (and WebKit) of the `RustOS` port; edits back into patches |
| `prepare.sh` | unpacks WebKit (with `patches/webkit`) and ICU into `target/webkit` |
| `run.sh` | runs a command in the `rustos-webkit` container (`--image` builds it) |
| `rustos-cc`, `rustos-c++` | compiler and linker for rust_os programs in C and C++ |
| `build-cxx.sh`, `build-icu.sh`, `build-jsc.sh`, `build-deps.sh` | libc++, ICU, JavaScriptCore, the libraries |
| `jsc-step.sh` | porting loop: rebuild libc, continue the build, summarise errors |
| `symbolize.sh` | names the addresses of a crash report |

`usb`, `installer` and `hwtest-installer` images, and `cargo xtask run`'s disk, include
`/bin/browser` once `target/webkit/browser` exists (`RUSTOS_BROWSER=0` leaves it out; it is about
135 MiB).

Changing WebKit: edit upstream files in `target/webkit/src`, the port's new files in
`tools/webkit/port`, then run `tools/webkit/save-patches.sh` (it copies the port files into the
tree, rewrites `0003-port-rustos.patch` with every other change and refreshes the checksums).
`prepare.sh` unpacks the tree again when the patch set changes, so save before running it.

## Gameplan

Each phase ends with something that runs on rust_os.

### Phase 0: build environment
- [x] Pin WebKit and ICU in `tools/sources.toml` (`cargo xtask fetch webkit icu`)
- [x] Build container with clang 21, Ruby, gperf (`tools/webkit/Dockerfile`, `tools/webkit/run.sh`)
- [x] libc++ / libc++abi with `std::filesystem` against rlibc (`tools/webkit/build-cxx.sh`)

### Phase 1: JavaScriptCore (`jsc` shell runs JavaScript on rust_os)
WebKit's `JSCOnly` port: WTF, bmalloc, JavaScriptCore and the `jsc` shell; needs only ICU.
- [x] ICU (`common`, `i18n`, data) as static libraries for rustos (`tools/webkit/build-icu.sh`)
- [x] rlibc gaps found by WTF and JSC
- [x] WTF, JavaScriptCore and `jsc` build and link (`tools/webkit/build-jsc.sh`; patches in `patches/webkit`)
- [x] `jsc` runs a script on rust_os (interpreter first, `ENABLE_JIT=OFF`)
- [x] test hook: `cargo xtask jsc-test`
- [x] JIT (all tiers) and WebAssembly; the kernel needed no change

### Phase 2: the libraries WebCore needs
- [x] zlib, libpng, libjpeg-turbo, libwebp
- [x] FreeType, HarfBuzz (with ICU); DejaVu as the font set
- [x] libxml2, SQLite
- [ ] fonts for more than Latin, Greek and Cyrillic; emoji; a serif face
- [x] TLS and HTTP: libcurl + OpenSSL, nghttp2, Brotli, libpsl (WebKit's curl backend, as on the
      Windows and PlayStation ports; no GLib/libsoup); Mozilla's root certificates in every image
- [x] Cairo with pixman and Fontconfig (`/etc/fonts/fonts.conf`)

### Phase 3a: what WebKit's processes need from the OS
- [x] `socketpair` (stream, seqpacket), `sendmsg`/`recvmsg` with `SCM_RIGHTS`
- [x] unnamed shared memory (`memfd_create`, `shm_open(SHM_ANON)`), `eventfd`

### Phase 3: WebCore renders a page
A rustos port of WebCore (`PORT=RustOS`): generic run loop, curl networking, Cairo painting into a
memory surface, no GPU compositing, no media, no WebGL to begin with. The port's own files are in
`tools/webkit/port` (copied over the source as overlays), its changes to upstream files in
`patches/webkit/0003-port-rustos.patch`.
- [x] `PORT=RustOS` configures (`tools/webkit/build-webkit.sh`)
- [x] WebCore builds and links (static libraries, about 150 MB of program before stripping)
- [x] headless tool: an HTML file in, PNG out (`renderpage`, `tools/webkit/port/Source/RenderPage`)

### Phase 3b: WebKit's processes
- [x] `PlatformRustOS.cmake` for WebKit: process launcher (`posix_spawn` of the same program),
      IPC (the connection's `select` thread), network process on the curl backend
- [x] a view in the UI process that receives the painted page (`DrawingAreaCoordinatedGraphics`
      without compositing), API in `UIProcess/rustos/BrowserView.h`
- [x] headless: URL in, PNG out, over the network

### Phase 4: the browser
- [x] window on the desktop (`tools/webkit/port/Source/Browser`: `Gui.cpp` speaks the GUI's
      protocol in C++, so nothing of the Rust toolkit is linked)
- [x] address bar, back/forward/reload, scrolling, mouse and keyboard input, links, text fields
- [x] cookies, cache, local storage; load errors shown as a page
- [x] in the images, desktop icon and Start-menu entry
- [x] tried on the Latitude (network over cable, the Intel graphics driver)
- [ ] on the Latitude: Wi-Fi, touchpad, scrolling speed
- [ ] the items under "What the browser still lacks"

## Decisions

| Topic | State |
|---|---|
| Engine: WebKit | decided (user) |
| Start with `JSCOnly`, interpreter only | decided: smallest thing that proves the port |
| libc: extend rlibc (not a POSIX emulation layer, not another libc) | decided, as for LLVM |
| Static linking, static-PIE | decided, as for rustc |
| Process model and port shape | decided (user, 2026-12-13): our own WebKit2 port, separate processes, curl, no GLib |
| Painting | Cairo on the CPU, no compositing (ADR 0026): WebCore's Skia backend is tied to OpenGL |
| Unix sockets | socket pairs only; no named sockets (ADR 0027) |

**One program.** `browser` is the window and, run again as `--webkit-web` or `--webkit-network`,
the page and network processes: one 135 MiB file instead of three.

**Process model and port shape.** WebKit2 with its own UI, network and page processes, the curl
network backend, Cairo and no GLib; the PlayStation port is the closest model. The WPE release
tarball lacks the curl backend (`WebCore/platform/network/curl`), so the source now comes from
WebKit's git tree at the same tag. The alternatives not taken were embedding WebCore in a single process (no kernel work,
but glue against internal APIs that change between releases, and a crashing page takes the
browser down) and the WPE port as it is (GLib and friends to port as well).

## What the port added to rust_os
rlibc: `openat`/`unlinkat`/`fchmodat` (`AT_FDCWD` and absolute paths only), `pathconf`, `flock`,
`fseeko`/`ftello`, `setbuf`, `memmem`, `mbstowcs`/`wcstombs`, `mkdtemp`/`mkostemp`, `tzname`
(UTC), CPU-time clock ids (elapsed time), `_SC_PHYS_PAGES` (from `/sys/mem`), `pthread_kill`,
`pthread_getattr_np`, `ucontext_t` (`sys/ucontext.h`: the kernel's `SigContext`), `long double`
math (double precision), `Elf64_Nhdr`, `sys/file.h`, `sys/param.h`. `__dso_handle` in `libc.a` is
weak, `uchar.h` was added. `tools/cxxrt` builds `std::filesystem` on request. For the browser:
`readlink("/proc/self/exe")`, `inet_pton`/`inet_ntop` for IPv6 text, `abort` raises `SIGABRT`,
and `printf` of zero with `%d`, `%u`, `%x` or `%o` now prints `0` (it printed nothing).

Kernel (ABI v12, ADR 0027): `socketpair`, `sendmsg`/`recvmsg` with handle passing, `memfd`,
`eventfd`; 1024 handles per process. JavaScript needed no kernel change.

## Known gaps in rust_os
- No named Unix-domain sockets and no named shared memory (`shm_open` with a name).
- The kernel saves SSE state only (`fxsave`): no AVX in any program. Enabling XSAVE would speed up
  painting and the JIT. (JSC is patched to check `OSXSAVE`; without that it crashed with `#UD`.)
- rlibc: one locale ("C"), no IPv6 sockets, stdio streams have no per-stream lock, `long double` math has
  double precision, `openat` and friends cannot use a directory handle.
- `exec` copies all program segments into fresh frames; `jsc` is 67 MB, a browser will be ~100 MB.
- The main thread's stack is 8 MiB with no ASLR; rlibc hard-codes its place
  (`pthread_getattr_np`).

## Porting notes
- `posix_spawn` in rlibc listed the open descriptors and then passed them by number: one closed
  by another thread in between made the launch fail (`EBADF`; about 4 launches in 10 on the laptop,
  rare in QEMU, and the browser then waited forever). It now uses `spawn2`'s `INHERIT`. A launch
  that fails is reported to WebKit (`ProcessLauncherRustOS.cpp`).
- There is no OpenGL: `PORT=RustOS` builds without texture mapper or coordinated graphics;
  `platform/rustos/GraphicsLayerRustOS.cpp` stands in for a compositor layer.
- Where PlayStation's platform code is plain (themes, MIME types, screen), the port compiles it.
  New upstream `PLATFORM(PLAYSTATION)` conditions may need `PLATFORM(RUSTOS)` beside them.
- A static program is loaded at a random address. To name a fault address, have the program print
  `&main`, then `tools/webkit/run.sh tools/webkit/symbolize.sh BIN MAIN ADDRESS...`.
- A `Page` needs `PlatformStrategies` (at least a loader) before it is created.
- libcurl 8.24 copies a header list when it is set, and WebKit appends to it afterwards: only the
  first header was sent (patched in `CurlContext.cpp`; no cookies, no `User-Agent`).
- A port that does not name a cookie file gets a jar that never opens (patched in
  `WebsiteDataStoreConfiguration.cpp`).
- Upstream functions with one `#if` branch per platform may have none for this one and fall off
  the end; clang then emits nothing for them (`fileTimes` crashed the network process). Look for
  such functions after an update: in `objdump -d`, a prologue followed directly by `int3`.
- `browser` prints a crash report from any of its processes: the signal, the role, `main`'s
  address, then the faulting address and the code addresses found on the stack. Name them with
  `tools/webkit/run.sh tools/webkit/symbolize.sh target/webkit/webkit-build/bin/browser MAIN ADDR...`
  (stale addresses are mixed in; disassemble to see which are real calls).

## Build layout
Everything is built on the host side in the container and lands in `target/webkit/`
(`src/`, `cxx/`, `icu/`, `icu-out/`, `jsc-build/`, `jsc`, `deps-src/`, `deps/`, `deps-test`,
`webkit-build/`, `renderpage`, `browser`, `pristine/` and `base/` (for making patches)). Nothing binary is committed. Use
`JOBS=7` or less: WebKit translation units take up to 2 GiB each and this host has 15 GiB.
