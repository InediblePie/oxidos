# Web browser (WebKit port): plan and tracking

Goal: a browser on rust_os that runs modern websites, including modern JavaScript, built on
**WPE WebKit 2.54.4** (decided 2026-12-12; Gecko, Servo and Blitz were considered).

**Keep this file current**: it is how work resumes in a new session. Update "Status" and the
checklists as things land.

## Status

**Hidden tabs are unloaded when memory is low** (2026-12-24, QEMU and the laptop, ADR 0031). The tab left
longest ago loses its page process and is drawn fainter; selecting it loads it again with its
history. Page processes are also the first the kernel ends when RAM runs out, and a tab on screen
whose process ended says so and waits for reload. Covered by `webkit-browser-test`, which forces
it with `BROWSER_LOW_MEMORY_MIB`. On the laptop (8 GiB) real pressure unloaded two hidden tabs of
three with about 900 MiB left, and a program that allocated everything had the visible page's
process ended before itself. Not tried: many heavy tabs over a long session.

**Tabs and a default search** (2026-12-17, QEMU and the laptop). The window has a strip of tabs above
the toolbar; links with a target and `window.open` open a tab, a new tab shows a start page with a
DuckDuckGo search box, and the address bar searches DuckDuckGo for anything that is not an address
(`searchAddress` in `Browser/Window.cpp`, its scriptless `html` page: light for a CPU that paints
everything). Each tab is a page of its own (its own page process: about 100-200 MiB each, so at most
20 tabs); a tab that is not shown is hidden to its page (`visibilitychange`, timers slow down) and a
tab that is closed ends its page (`~WebViewRustOS` calls `WebPageProxy::close`). Covered by
`webkit-browser-test` (link opens a tab, hide/show events, clicks on tabs, `+` and crosses). Not
done: dragging tabs, reordering, session restore, favicons.

**Video and sound work, YouTube included** (2026-12-14, ADR 0028). On the laptop a watch page
plays 480p in the maximized window at 30 of 30 frames a second and 1080p at 24 of 24, with no
audio underruns. Video plays through Media Source Extensions only (not a plain `<video src>`),
decoded on the processor; there is no AV1 and no DRM. YouTube's home and watch pages render.
On Intel graphics the decoded frames are converted and stretched by the GPU (ADR 0029).
Sound is audible on the laptop's speaker (confirmed by the user, 2026-12-17). Signed in to a Google
account, YouTube plays on the laptop again (see "Known issues").

**Full-screen video is fast** (2026-12-17, laptop, YouTube signed in). It was 5 frames a second; the
cause was YouTube's "ambient mode" glow (a blurred canvas twice the screen size under the video,
`#cinematics`), which the processor blurred again for every frame: 160 ms of the 190 ms it took to
paint one. It is hidden by the site style sheet (`BrowserView.cpp`) now. Full screen at 480p holds
30 of 30 frames, 1080p60 shows about 53 of 60 (windowed, scaled to 640x360, 60 of 60). Along the way
the frame pipeline got shorter (see "Where a frame's time goes" under "Porting notes").

**A page can have the whole screen** (2026-12-14): element full screen is on
(`ENABLE_FULLSCREEN_API`), the window asks the desktop for the screen without frame or panel, and
Escape leaves. `navigator.platform` now says `Linux x86_64` (it was empty) and
`outerWidth`/`outerHeight` the window's size (they were 0). On the laptop it works (confirmed by
the user); the video in it was slow until the fix above. The current kernel is marked good
(`kupdate --good`, user, 2026-12-17).

**There is a working browser** (2026-12-13, in QEMU and on the Latitude 7490). `browser` opens a window on the
desktop with an address bar, back, forward and reload, and takes mouse, wheel and keyboard. Over
HTTPS it loaded example.com, a Wikipedia article, Hacker News and a GitHub repository page, the
last two looking as they do elsewhere. JavaScript runs with all JIT tiers; `fetch`, cookies,
`localStorage`, modules and canvas work. With GitHub open its three processes hold about
215 MiB (window 9, page 172, network 29) and use about 1 % of the four virtual CPUs when idle.

**On the laptop** (2026-12-13, put there over SSH, cable network, Intel graphics): pages load over
HTTPS, the window takes clicks, keys and the wheel (driven by `guictl`), back works, 40 launches
in a row succeeded. After the fixes noted under "Porting notes", one session went through Wikipedia, GitHub, Hacker
News, DuckDuckGo, YouTube and copy.sh/v86 and back to Wikipedia with no error. Not tried there:
the laptop's own touchpad and keyboard, how smooth scrolling feels, Wi-Fi.

**It does not run as root.** `startgui` needs root, so the window process connects to the desktop
and then, like a screenshot run, switches to user 900 with its home in `/var/browser`
(`Browser/Privileges.cpp`) before WebKit starts. Its desktop cookie cannot type, click, take
screenshots or quit (`docs/GUI.md`). This is one unprivileged user for all three processes, not a
sandbox between them.

**Next:** the items under "Known issues", then the gaps under "What the browser still lacks".

## Known issues

To be fixed or explained; missing features are listed further down.

**Pages**
- [x] **Full-screen video was slow** (user, 2026-12-17, laptop, YouTube): 5 frames a second. A
      sampling profile of the page process (`BROWSER_PROFILE=web`) put 55 % of its time in
      `FEGaussianBlurSoftwareApplier::boxBlur` under `RenderLayer::applyFilters`;
      `BROWSER_DEBUG_FILTERS=1` named the element: a 3840x2160 `<div>` inside `#cinematics`
      (ambient mode, on by default in the account's settings). The CSS filter is computed on the
      processor each time anything under it changes, so every video frame. Fixed by hiding
      `#cinematics` for YouTube (`addSiteStyles`); a page of paint cost 163 ms before, 10 ms after.
      Other sites with large animated filters or `backdrop-filter` will cost the same: see "What the
      browser still lacks".
- [ ] **The browser flickers every little while** (user, 2026-12-17, seen on YouTube only; other
      sites not tried). **Not reproduced.** Tried on the laptop, signed in with ambient mode on, old
      and new browser, windowed and full screen: 300 screenshots each (`guictl screenshot X.ppm`,
      8 a second) compared region by region (title bar, panel, desktop, address bar, the page
      beside the video, the video's brightness against its neighbours) showed nothing but scene
      changes; 250 s of playback logged no draw more than 56 ms after the one before, no black
      video frame after the first, no discarded backing store, no unpainted area. What was seen:
      entering full screen shows the white page background for about 80 ms (fixed: black in full
      screen, `View::setBackdropBlack`) and the window needs 300-400 ms to settle when it enters
      or leaves full screen. The ambient-mode blur (above) may have been the flicker if it was
      uneven paint times; if it comes back, say what it looks like (whole window or the video,
      white or black, with the pointer over the player or not) and try `BROWSER_MEDIA_STATS=1`
      (`window:` lines now give the longest wait for a draw) and `guictl screenshot` bursts.
- [x] YouTube stopped after about a minute of video with "Something went wrong" (2026-12-14, on
      the laptop, signed out). The server answered `STREAM_PROTECTION_STATUS` 3 and sent no more
      media: it rejected the player's proof-of-origin token. A stock Firefox ESR on the same
      network stopped the same way, so it was not specific to the port. **Fixed on the user's
      side**: the user could reproduce it on the laptop, and signing in to a Google account
      made it play (2026-12-17). Probably YouTube treated the signed-out sessions from that
      address as suspicious (dozens of test sessions); keep signed-out test runs few.
- [ ] The user saw YouTube crash with the first build; no crash since, but no cause was tied to
      that report.
- [ ] One playback stall of about 1.8 s in QEMU, at the time `sntp` first stepped the clock. It did
      not happen when the browser started later. Cause not confirmed.
- [ ] copy.sh/v86: the machine list shows, but booting the Linux image in the emulator stopped at
      "Booting the kernel" with 0.0 mIPS (seen in QEMU before the `Loop` fix; not retried since).
      Not diagnosed.
- [ ] Seen once on the laptop, before the `Loop` fix: "Error sending IPC message: bad file
      descriptor", then every further site showed "WebKit encountered an internal error"
      (`internallyFailedLoadTimerFired`). It may have followed from that bug; the cause was never
      shown. If it returns, find which connection was closed while still in use.
- [ ] The window is unresponsive for about 1.5 s when the browser starts: the first three paints
      each wait up to 500 ms for the page process, which is still starting
      (`DrawingAreaProxyCoordinatedGraphics::forceUpdateIfNeeded` blocks the main thread). An
      asynchronous `ForceUpdate` and a backing store that is never discarded would end it.
- [ ] Emoji show as boxes, for example on Wikipedia's donation banner.

**Security**
- [ ] No sandbox between the three processes: they all run as user 900, so a page that takes over
      its page process can reach the cookies and storage of every site.
- [ ] Everyone who starts the browser from the desktop shares one profile, `/var/browser`.
- [ ] Started as root, `file://` addresses open only what user 900 can read, so not files in
      `/root` or in a closed home directory. A file chooser or downloads will need a way around it.

**Testing**
- [ ] `webkit-browser-test` does not cover a long session or a cache left by an earlier run, where
      the tree crash and the `Loop` hang (see "Porting notes") showed up. `user/ctest` covers the
      kernel's side of the hang and of `MAP_FIXED`.
- [ ] On the laptop, not tried: its own touchpad and keyboard, scrolling smoothness, Wi-Fi.

**System limits that affect it** are under "Known gaps in rust_os" (no AVX, one locale, no IPv6).

## Using it

- In QEMU: `cargo xtask run`, then `startgui` (the VM gets 2 GiB when the browser is built).
- From the desktop: the *Web Browser* icon, the taskbar or the Start menu (shown when
  `/bin/browser` exists). From a terminal in the desktop: `browser [ADDRESS]`.
- The address bar takes an address, a path to a file, or words to search for (DuckDuckGo).
  Addresses get `https://`, numbered ones and `localhost` get `http://`.
- Tabs: Ctrl-T new tab, Ctrl-W close the tab (the last one closes the browser), Ctrl-PageDown/PageUp
  next/previous, Alt-1 to Alt-8 the first eight, Alt-9 the last; or click a tab, its cross, the
  `+`; the middle button closes a tab. Not in a page's full screen, where keys are the page's.
- With little memory left (under an eighth of RAM, between 192 MiB and 1 GiB) hidden tabs are
  unloaded, one a second; anything typed into their pages is lost. `BROWSER_LOW_MEMORY_MIB=N`
  sets the mark.
- Ctrl-L address bar, Ctrl-R reload, Ctrl-Q quit, Alt-Left/Right back and forward.
- Without a window: `browser --screenshot ADDRESS FILE.png [WIDTH HEIGHT]`.
- Looking at what it does (environment variables, on the processor that runs it):
  `BROWSER_MEDIA_STATS=1` every 5 s on stderr: `media:` (frames decoded, dropped, painted, conversion
  and draw times, GPU or CPU), `window:` (draws per second, time until on the screen, longest wait
  for a draw), `page:` (updates per second and the page process's time per update: updating the
  rendering, making the bitmap, painting; pixels), `ui:` (time to take in an update);
  `BROWSER_CONSOLE=1` page console messages; `BROWSER_DEBUG_FILTERS=1` the elements that have a CSS
  filter (size, place, ancestors); `BROWSER_NO_GPU=1` video on the processor;
  `BROWSER_PROFILE=ROLE` (`browser`, `web` or `network`) a sampling profile of that process's main
  thread every 10 s, named with `tools/webkit/profile-report.sh`. Over SSH, start the browser from
  a root shell script after `startgui &` and `guictl` for the keys (`guictl type f` is YouTube's
  full-screen key).
- Cookies and site storage are in `~/.local/share/browser`, the cache in `~/.cache/browser`; started
  as root, `~` is `/var/browser`, and a screenshot file is still written where root asked.

## What the browser still lacks
- Drop-down menus (`<select>`), context menus, JavaScript dialogs, file choosers, downloads.
- Copy and paste of page content with the desktop's clipboard; more than one window; bookmarks,
  history; a choice of search engine (it is DuckDuckGo).
- A certificate error shows curl's message on an error page; there is no way to see the
  certificate or go on anyway.
- Emoji, Chinese, Japanese, Korean and other scripts DejaVu lacks show as boxes (it covers Latin,
  Greek, Cyrillic, Arabic and Hebrew).
- `<video src>` without Media Source, AV1, DRM, picture-in-picture, microphone and camera.
- WebGL, printing.
- Painting the page and decoding video are on the processor (no AVX yet), so large animated
  pages will be slow on the laptop. A CSS `filter: blur()` or `backdrop-filter` over a big area that
  changes every frame costs 100 ms or more (YouTube's ambient mode did; its glow is hidden by a
  style sheet for that site only). Only the conversion and stretching of video use the GPU.

## Build and test

`tools/docker/build.sh` builds the browser and puts it in the images it makes. To work on it, build
it on the host:

```sh
tools/webkit/build.sh          # pinned sources -> target/webkit (about 20 minutes from nothing)
cargo xtask jsc-test           # JavaScript on rust_os in QEMU (tools/webkit/tests/jsc-test.js)
cargo xtask webkit-deps-test   # the libraries on rust_os (tools/webkit/tests/deps-test.cpp)
cargo xtask webkit-render-test # WebCore renders tools/webkit/tests/render-test.html to a PNG
cargo xtask audio-test          # sound on QEMU's HD Audio controller, checked in a recording
cargo xtask webkit-browser-test # the browser loads pages from a server on the host and its window
                                # is clicked and typed into (pictures: target/webkit/browser-*.png)
RUSTOS_MEM=2G RUSTOS_DISK_BINS="jsc=$PWD/target/webkit/jsc x.js=x.js" \
  cargo xtask vm-run '/root/jsc /root/x.js'     # any script; a fresh disk, not target/root.img
```

| Script (`tools/webkit/`) | What it does |
|---|---|
| `build-webkit.sh`, `save-patches.sh` | WebCore (and WebKit) of the `RustOS` port; edits back into patches |
| `prepare.sh` | unpacks WebKit (with `patches/webkit`) and ICU into `target/webkit` |
| `build-ffmpeg.sh` | the FFmpeg libraries media playback uses |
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
- [x] Build container with clang 21, Ruby, gperf (stage `webkit-base` of `tools/docker/Dockerfile`, `tools/webkit/run.sh`)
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
- Video on the GPU: `media/engine/GpuVideo.cpp` speaks `/dev/gpu`'s requests
  (`crates/gfxabi/src/proto.rs`; keep the two in step). It uploads the planes into a surface, has
  the kernel draw them at the size shown, and wraps the result as a Cairo surface, one that nobody
  else still holds. Without the `VIDEO` capability, for other pixel formats, or with
  `BROWSER_NO_GPU=1`, FFmpeg's swscale does it on the processor.
- To watch playback: run with `BROWSER_MEDIA_STATS=1` (frames decoded, dropped and painted every
  5 s, conversion and window drawing times) and `BROWSER_CONSOLE=1` (page console messages).
  `tools/webkit/tests/media.html` exercises Media Source with clips served beside it (by hand: it
  is not part of an xtask test).
- A WebM initialisation segment alone does not open in FFmpeg: the demuxer appends an empty
  Cluster. Opus priming samples are trimmed only at the start of the stream, not at every cluster.
- Engine sources need `config.h` first, or WebCore's `new`/`delete` macros do not compile.
- A process may pass a connection that already has handles queued on it. The kernel refused that
  with `Loop` (to prevent cycles), WebKit printed "Error sending IPC message: error" and the load
  hung: mostly with a warm cache, when answers are queued before the other end is handed over. The
  kernel now refuses only real cycles.
- bmalloc (WebAssembly memory) needs `MAP_FIXED` to replace what is there: rlibc treated the
  address as a hint. `prot::FIXED` does it now.
- WTF's `RedBlackTree::remove` leaves links in the removed node; with `CheckedPtr` links the
  browser process aborted after many page loads. Patched to clear them.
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

### Where a frame's time goes (laptop, full screen, 1920x1080)
Page process (`DrawingAreaCoordinatedGraphics::display`) -> `Update` with a fresh shared bitmap of
the changed area (8 MB at full screen) -> UI process (`BackingStore::incorporateUpdate` copies it) ->
`Window::render` copies the backing store into a surface shared with the desktop -> `Commit` ->
the desktop composes and flips on the next vertical blank -> `Presented`. The costs at 1080p60:
painting in the page process about 11.5 ms (video conversion no longer in it, see below; first
touch of the new bitmap about 4 ms: `memfd` pages cost 2 us each to fault in, anonymous ones 1.2 us;
unmapping 1.4 ms), taking the update in 8 ms, drawing the window 3 ms, the desktop one blank (16.7
ms) after the commit. What shortened it, in order of effect:
- Removing a site's blur (above): 163 ms -> 10 ms a page paint.
- The UI process acknowledges an update (`DisplayDidRefresh`) when it starts on it, not when it is
  done (`DrawingAreaProxyCoordinatedGraphics::update`): the page paints the next one meanwhile.
  Each update has a bitmap of its own and the page sends at most one before the next answer, so at
  most one is waiting. 41 -> 53 updates a second at 1080p60.
- `Window::draw` renders the next frame into the spare surface while the desktop still presents the
  last one, and commits when `Presented` arrives (only the committed surface is read by the
  desktop, so the spare is free). The protocol is unchanged. 46 -> 49 draws a second.
- The conversion of the decoded picture (GPU, 3.3 ms at 1080p, a synchronous request) runs on a
  thread of its own (`MediaPlayerPrivateRustOS::converterRun`): the tick asks for it, paint uses the
  newest picture of the size last painted (a frame late at most) and the thread asks for the
  repaint. Painting 15.5 -> 11.5 ms.
What is left to gain at 1080p60 (53 of 60 shown): about 8 ms of page faults and unmapping per frame
in the two processes (a kernel fault-around for `memfd` and anonymous memory, or reusing the
bitmaps), the main thread's 8 ms timer (sleeps over 5 ms end on a 10 ms kernel tick, so the frame
clock is coarse), and the desktop's one blank of latency. Sampling profiles (`BROWSER_PROFILE`) are
biased to system calls, so time the suspects with `MonotonicTime` and `BROWSER_MEDIA_STATS`
instead.

## Build layout
Everything is built on the host side in the container and lands in `target/webkit/`
(`src/`, `cxx/`, `icu/`, `icu-out/`, `jsc-build/`, `jsc`, `deps-src/`, `deps/`, `deps-test`,
`webkit-build/`, `renderpage`, `browser`, `pristine/` and `base/` (for making patches)). Nothing binary is committed. Use
`JOBS=7` or less: WebKit translation units take up to 2 GiB each and this host has 15 GiB.
