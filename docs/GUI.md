# The graphical session

## Starting and leaving
`startgui` (as root; `sudo startgui` from a user's shell) takes the screen and starts a terminal,
a widget demonstration and a system monitor. `startgui PROGRAM...` or `GUI_SESSION="a; b"` start
other programs instead.

Leave with **Start > Exit to console** or **Ctrl+Alt+Q**. If the screen stops reacting,
**Ctrl+Alt+Esc** makes the kernel take it back.

| Keys | |
|---|---|
| Alt+Enter | new terminal |
| Alt+Tab | next window |
| Alt+M | maximize, or restore |
| Alt+Q | close window |
| Ctrl+Alt+Q | end the session |

With the pointer: drag a title bar to move, the right or bottom edge (or their corner) to resize,
double-click a title bar to maximize. The buttons at the right of a title bar minimize, maximize
and close. The panel lists the windows; clicking the focused one minimizes it.

A session started from an SSH login ends when that login does.

## Programs
| | |
|---|---|
| `gterm [-e PROGRAM...]` | terminal (colours, alternate screen, scrollback with the wheel) |
| `gdemo` | the toolkit's widgets and an animation |
| `gmon` | memory, processes, graphics backend |
| `guictl` | drive a running GUI: `guictl screenshot /tmp/a.ppm`, `guictl move 100 200 click`, `guictl type "ls\n"`, `guictl quit` |

`gpubench [present]` (not part of the GUI) checks the graphics layer against a CPU model and
times it.

## Writing a program
A package under `programs/std/bin/` that depends on `gui`:

```rust
struct Counter(u32);

impl gui::App for Counter {
    fn ui(&mut self, ui: &mut gui::Ui) {
        ui.heading("Counter");
        if ui.button("Add one") {
            self.0 += 1;
        }
        ui.label(&format!("{}", self.0));
    }
}

fn main() -> std::io::Result<()> {
    gui::run(gui::Window::new("Counter", 320, 200), Counter(0))
}
```

`ui` draws the whole window and is called when something happens. `App` also has `animating`
(draw every frame), `refresh` (draw periodically), `started`/`woken` (another thread has news) and
`title`. Widgets: `heading`, `label`, `dim`, `colored`, `mono`, `button`, `checkbox`, `slider`,
`progress`, `text_field`, `separator`, `space`, `row`, `area`; `ui.canvas` draws anything else
(anti-aliased rounded rectangles, gradients, shadows, lines, circles) and `ui.fonts` text.

## How it fits together
```
program            draws into one of its window's two surfaces (CPU)
   | loopback TCP: "frame ready", "frame shown", pointer, keys
startgui           composes: wallpaper, windows, frames, panel
   | /dev/gpu: fill, copy, present, cursor          /dev/input: keys, pointer
kernel/src/gpu     checks and clips; surfaces; owner
   Backend         soft (any framebuffer) | intel (Gen9)
```

- `crates/gfxabi`: the requests and events (kernel and userland).
- `crates/igpu`: Gen9 command and table formats, host-tested.
- `kernel/src/gpu/`: the layer, the two backends and a register report. `/sys/gpu` and
  `/sys/input` show what they are doing.
- `programs/std/lib/gui`: devices, drawing, fonts, window protocol, widgets.
- `programs/std/bin/guiserver`: the display server.

A driver for other hardware implements `gpu::Backend` (attach a surface, fill and copy, present,
optionally a cursor) and is selected in `gpu::start`.

Host tests:
`cargo test -p gfxabi -p igpu`, and in `programs/std`,
`cargo test --offline -p gui -p guiserver -p gterm -p guictl`.

## Limits
- One screen, in the mode the firmware set. No external displays, backlight or suspend.
- The session needs root and runs its programs as root.
- Only fills and copies are accelerated; the driver polls instead of using interrupts.
- No clipboard, no drag and drop, US keyboard layout; a terminal does not re-wrap on resize.
- A touchpad is used as a PS/2 mouse: no gestures and no two-finger scrolling.
