# ADR 0025: Desktop applications, shared settings and machine statistics

Date: 2026-12-12. Status: accepted; checked in QEMU.

## Context
The graphical session (ADR 0024) had a terminal, a widget demonstration and a small monitor. A
desktop needs the everyday programs (files, editor, pictures, calculator, settings, a task
manager) and a panel and desktop to reach them from.

## Decisions
- **Applications are ordinary toolkit programs**, one package each under `programs/std/bin`
  (ADR 0016). What several of them need is in `gui`: lists, scrolling, menus, dialogs, a file
  chooser, a text area over a text buffer, icons, a clipboard and preferences.
- **One preferences file, `/etc/gui.conf`.** A program that changes it saves it and tells the
  display server, which reads it and tells every window to. Units (°C/°F, 1024/1000, GHz/MHz,
  bytes/bits), the time zone, the clock's form, accent colour, wallpaper and pointer speed are
  there. The time zone is an offset in minutes: there is no zone database and no daylight saving.
- **Statistics are text files in `/sys`** (`cpustat`, `gpustat`, `iostat`, `procstat`): counters
  that only grow, from which a program works out rates. No system call was added, so the ABI and
  the Rust toolchain are unchanged.
- **Sensor registers are read only where they are known to exist**: real (not virtual) Intel
  processors for temperatures, and a list of models for the energy counters. Reading a register
  that is not there would stop the kernel.
- **Backlight** is a `/dev/gpu` request answered by the backend, never below 5 %.
- **Screenshots are PNG**, written by `crates/picture`, which also reads PNG and PPM for the
  viewer and for wallpapers.
- **An empty desktop by default.** `startgui` opens icons and a panel; `startgui PROGRAM...` and
  `GUI_SESSION` start programs as before.
- **Long sleeps no longer busy-wait.** `nanosleep` spun for its last 10-20 ms, so every program
  sleeping in a loop held a processor for much of its time (the task manager showed it). Sleeps
  of 5 ms or less still spin and end on time; longer ones end on the next tick, up to 10 ms late.

## Not done
- A web browser. Today's web needs an HTML and CSS engine, a JavaScript engine, the web's APIs,
  text shaping and media codecs; porting an existing engine is the realistic way and is a project
  of its own.
- A battery indicator: reading the battery needs an ACPI AML interpreter.
- An office suite.
