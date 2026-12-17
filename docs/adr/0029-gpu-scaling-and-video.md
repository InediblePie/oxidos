# ADR 0029: scaled copies and video on the render engine

## Context
ADR 0024's graphics layer knew fills, copies and page flips, all the Gen9 blitter can do. The web
browser converted every video frame to RGB and stretched it on the processor (about 6 ms for
480p shown at 1334x750), on the thread that also runs the page's scripts. Image viewers, games or
a compositor that scales windows would meet the same wall.

## Decision
- Two operations join `gfxabi::proto::Draw`: **Blit** (stretch part of a surface over a
  rectangle, filtered, optionally blended with premultiplied alpha) and **Video** (a 4:2:0 frame,
  I420 or NV12 in BT.601 or BT.709, studio or full range, held in a surface's bytes, converted to
  RGB and stretched). Capabilities `SCALE` and `VIDEO` say whether the hardware does them;
  without them the kernel does them on the processor, with the same result.
- `gfxabi::pixels` defines the result in integer arithmetic. It is the software backend and the
  reference that `gputest` compares the hardware against.
- On Gen9 they run on the render engine (`crates/igpu/src/render.rs`): the 3D pipeline with
  every stage off but the pixel shader, one rectangle per submission. The two shader programs are
  Intel's, from their VA-API driver (MIT; `shaders.rs` has the notice). The engine is tested when
  the driver starts; if it fails then or hangs later it is reset and left alone, and the processor
  takes over without the other engines noticing.
- `/dev/gpu` is now open to every user (mode 0666), so that programs without privileges (the
  browser's page process runs as its own user) can draw. Taking the screen, presenting and the
  backlight stay root's. A program may only name surfaces it created, and those of a program that
  is not root's are limited to 128 MiB per open file.
- The browser converts and stretches each frame into a surface of its own, which Cairo then
  draws like any picture. Clipping, rounded corners and controls on top keep working, and nothing
  has to be taught to draw into WebKit's buffers.

- The driver applies the Gen9 workarounds Linux's i915 applies before it uses the render engine:
  registers of the engine's context (loaded at the start of every batch) and of the GT (set once
  through MMIO). `norender` on the kernel command line leaves the engine alone.

## The first crash
The first long run on the laptop (YouTube, about 40 s of video) froze the whole machine, with
nothing left in any log. The same GPU operations passed on their own, and YouTube passed with the
processor doing the conversion. After the workarounds above were added, the same test and longer
ones passed (thousands of submissions). The missing workarounds are the likely cause, but that is
**inferred, not proven**: the crash was not reproduced under a debugger.

## Consequences
- On the Latitude 7490 (UHD 620), 480p to 1334x750 takes 1 ms, 480p to 1920x1080 2.2 ms,
  including the system call. In the browser, 1920x818 video shown at 1333x568 takes 1.3-1.8 ms
  a frame on the GPU against 6.6 ms on the processor; at 854x480 the processor needs only 2.2 ms,
  so the gain there is small. The sampler rounds differently from the reference by a few levels
  at hard edges.
- One submission waited for at a time: simple, and the other engine never races with it. A
  program drawing many small rectangles would want batching.
- A surface any user can create and have the GPU read or write is reached only through that
  user's own requests, validated by the kernel; the commands are the kernel's. The per-process
  GTT holds surfaces and one scratch page, so a wrong address cannot reach other memory.
- One PPGTT is shared by all programs' surfaces.

## Not done
Video is still decoded on the processor (Intel's fixed-function decoder, the VCS engine, would be
the next step), and the page itself is painted by Cairo without the GPU.
