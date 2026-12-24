# The graphical session

## Starting and leaving
`startgui` (as root; `sudo startgui` from a user's shell) takes the screen and shows the desktop.
`startgui PROGRAM...` or `GUI_SESSION="a; b"` also start programs.

Leave with **Start > Log out to console** or **Ctrl+Alt+Q**; **Start** also restarts and shuts
down (click twice). If the screen stops reacting, **Ctrl+Alt+Esc** makes the kernel take it back.

| Keys | |
|---|---|
| Alt+Enter, Ctrl+Alt+T | new terminal |
| Ctrl+Alt+F | files |
| Ctrl+Alt+S | screenshot, saved as PNG in `~/Pictures` |
| Alt+Tab | next window |
| Alt+M | maximize, or restore |
| Alt+Q | close window |
| Ctrl+Alt+Q | end the session |

With the pointer: drag a title bar to move; drop it at the top of the screen to maximize, or at a
side for half the screen. Drag the right or bottom edge (or their corner) to resize,
double-click a title bar to maximize. The buttons at the right of a title bar minimize, maximize
and close.

A program can ask for the whole screen (the browser does when a page's full-screen button is
used): its window has no frame then and the panel is hidden. Escape leaves it in the browser.
Alt+M and dragging do nothing to such a window.

The panel has the Start menu, the pinned programs, the windows (clicking the focused one
minimizes it), a graph of processor use, the volume, the network state and the clock with a
calendar. The speaker opens a slider and a mute button; the wheel over it turns the volume. The
desktop has icons (double-click) and a menu on the right button.

A session started from an SSH login ends when that login does.

## Touchpad
On an I2C touchpad (Latitude 7490, ADR 0030): one finger moves the pointer, faster strokes going
further; a tap clicks; two fingers scroll; the buttons under the pad work, also while dragging.
To drag without a button (move a window, select text): tap, then at once touch again in the same
place and move. The button is held until the finger lifts. Two quick taps are a double click.
Scrolling is "natural" (the page follows the fingers) unless turned off in Settings > Mouse.
There is no two-finger tap or pinch, and a drag ends when the finger lifts (no drag lock).

## Programs
| | |
|---|---|
| `gfiles [DIR]` | files: browse, open, copy, move, rename, delete, properties |
| `gtext [FILE]` | text editor: undo, find, Rust highlighting |
| `gview [FILE]` | PNG and PPM pictures; sets the wallpaper |
| `gcalc` | calculator, with history |
| `gmon [performance]` | task manager: processes (end, kill), and graphs for processor, memory, graphics, disk and network |
| `gsettings [PAGE]` | appearance, date and time, units, display, mouse, network and Wi-Fi, services, about |
| `browser [ADDRESS]` | web browser (a WebKit port in C++; in images only when built, `docs/BROWSER.md`) |
| `gterm [-e PROGRAM...]` | terminal (colours, alternate screen, scrollback with the wheel) |
| `guictl` | drive a running GUI: `guictl screenshot /tmp/a.png`, `guictl move 100 200 click`, `guictl type "ls\n"`, `guictl quit` |

Programs the desktop starts get a cookie that opens windows only. Typing, clicking, screenshots
and quitting need the other cookie in `/run/gui.display`, which only root can read, so a program
that gave up root (the browser) cannot drive the desktop.

## Settings
They are kept in `/etc/gui.conf` (only root can change them) and apply at once: accent colour,
wallpaper, time zone (a fixed offset from UTC; no daylight saving), clock form, units,
pointer speed and natural scrolling.

## Task manager figures
The kernel counts in `/sys/cpustat`, `gpustat`, `iostat` and `procstat`. Processor temperature
and power need a real Intel processor, and graphics use and clock need the Intel graphics
driver: in a virtual machine those show as "—".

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
`title` and `close_requested` (to ask about unsaved work). Widgets: `heading`, `label`, `dim`,
`colored`, `mono`, `button`, `segmented`, `tabs_at`, `checkbox`, `slider`, `progress`,
`text_field`, `list_at`, `menu`, `dialog`, `separator`, `space`, `row`, `area`; `gui::editor` is a
text area, `gui::chooser` picks files, `gui::prefs` has the user's units; `ui.canvas` draws anything else
(anti-aliased rounded rectangles, gradients, shadows, lines, circles) and `ui.fonts` text.

## How it fits together
```
program            draws into one of its window's two surfaces (CPU)
   | loopback TCP: "frame ready", "frame shown", pointer, keys
startgui           composes: wallpaper, windows, frames, panel
   | /dev/gpu: fill, copy, scale, video, present    /dev/input: keys, pointer
kernel/src/gpu     checks and clips; surfaces; owner
   Backend         soft (any framebuffer) | intel (Gen9)
```

- `crates/gfxabi`: the requests and events (kernel and userland).
- `crates/igpu`: Gen9 command and table formats, host-tested.
- `kernel/src/gpu/`: the layer, the two backends and a register report. `/sys/gpu` and
  `/sys/input` show what they are doing.
- `programs/std/lib/gui`: devices, drawing, fonts, window protocol, widgets.
- `programs/std/bin/guiserver`: the display server.

A driver for other hardware implements `gpu::Backend` (attach a surface, draw, present,
optionally a cursor) and is selected in `gpu::start`. Operations it cannot do it hands to the
CPU implementations on `Surface`.

## Drawing without the screen
Any program may open `/dev/gpu`, create surfaces and draw on them (`gui::device::Gpu`); only
root takes the screen. Besides `Fill` and `Copy` there are (ADR 0029):

- `Blit`: a part of one surface stretched over a rectangle of another, filtered, optionally
  blended (premultiplied alpha).
- `Video`: a 4:2:0 frame (I420 or NV12) lying in a surface's bytes, converted to RGB and
  stretched.

`Info::caps` says which the hardware does (`SCALE`, `VIDEO`); without it the kernel does them on
the processor. `gputest` checks and times them.

Host tests:
`cargo test -p gfxabi -p igpu`, and in `programs/std`,
`cargo test --offline -p gui -p guiserver -p gterm -p guictl -p gfiles -p gtext -p gview -p gcalc -p gmon -p gsettings`,
and `cargo test -p picture`.

## Limits
- One screen, in the mode the firmware set. No external displays or suspend. Backlight control
  needs the Intel driver.
- The session needs root and runs its programs as root.
- Windows are composed with fills and copies only, though the hardware also scales; the driver
  polls instead of using interrupts, and waits for each request.
- The clipboard holds text only; no drag and drop; US keyboard layout; a terminal does not
  re-wrap on resize.
- Gestures work on an I2C touchpad only (the one tried is the Latitude 7490's). Another is
  whatever its firmware makes of it as a PS/2 mouse, except a Synaptics pad, which is read in
  its own mode (written from the protocol's description, never run on one).
- No battery indicator.
