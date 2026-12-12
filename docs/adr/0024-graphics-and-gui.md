# ADR 0024: A graphics layer, an Intel driver and a GUI

Date: 2026-12-12. Status: accepted; runs in QEMU and on the Latitude 7490.

## Context
The system had a text console on the boot loader's framebuffer. A graphical session is wanted,
started by a command as `startx` starts X, with basic hardware acceleration, a driver for the
laptop's GPU, and a structure that carries over to other machines.

## Decisions
- **The kernel offers surfaces and four operations, not a GPU.** `/dev/gpu` (`gfxabi::proto`):
  create a surface, fill and copy rectangles between surfaces, present one, move the cursor. A
  `Backend` trait does them (`kernel/src/gpu`). The layer above the backend checks and clips
  every request, owns the surfaces and tracks who may use them, so a new GPU driver is only the
  drawing itself. No command buffers, shaders or GPU addresses reach userland.
- **A software backend that always works** (any 32-bit framebuffer). A hardware backend is chosen
  by PCI id when `/dev/gpu` is first used; nothing is touched at boot. If it stops answering, the
  layer switches to software and says why in `/sys/gpu`. `nogpu` on the command line never tries.
- **Surfaces are ordinary cached memory**, mapped into programs through `/dev/gpubuf` with a random
  key, so pixels pass from an application to the display server without a copy.
- **The Intel driver does what a compositor needs** (Gen9): fills and copies on the blitter
  engine, page flips at vertical blank, the hardware cursor. It keeps the display mode the
  firmware set; mode setting, outputs and power management are left alone. It polls: one batch is
  in flight at a time and the submitter waits for it.
- **No new system calls.** Device files, `mmap` and loopback TCP are enough, so neither the ABI
  nor the Rust toolchain changed. `/dev/input` takes the keyboard from the console while it is
  held and adds the pointer (PS/2 auxiliary port, or a USB boot mouse).
- **The display server is a program** (`startgui`): compositor, window frames, panel. Each window
  is a connection to it over loopback, authenticated by a secret it puts in its children's
  environment. A window has two surfaces; the program draws into one while the server reads the
  other, and is told when its frame is on the screen, which paces animation to the display.
- **Programs draw their own contents on the CPU**; the GPU composes. The toolkit (`gui`) is
  immediate mode: no widget objects, one function draws the window from the program's state.
- **Fonts are DejaVu**, fetched and pinned like other inputs, rasterized by our own small filler
  over `ttf-parser`. A library that prepares every glyph on loading cost tens of MiB a program,
  enough to run a 256 MiB machine out of memory.
- **A way out that the GUI cannot block:** Ctrl+Alt+Esc is handled by the kernel. It gives the
  keyboard and screen back to the console and kills the program that had them.

## Consequences
- The session needs root (`sudo startgui`): the screen and keyboard devices are root's. Its
  programs run as root too. Letting a normal user's session take the screen needs a rule for who
  may (the console's user), which does not exist yet.
- Only fills and copies are accelerated. Blending (shadows, the panel, text) is done on the CPU.
- On the laptop 1,000 random fills and copies match a CPU model, fills reach 9.8 GB/s and copies
  6.1 GB/s (`gpubench`), and animation runs at the display's 60 Hz.

## Alternatives
- **A kernel window system**: less code to move pixels, but policy and text in the kernel.
- **virtio-gpu first**: useful in virtual machines only; the software backend covers QEMU.
- **Linux-style DRM with command submission from userland**: needs per-process GPU contexts and
  command checking, for no benefit with one client of the GPU.
