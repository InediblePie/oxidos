# ADR 0030: the laptop's touchpad over I2C

## Context
The Latitude 7490's touchpad answered as a plain PS/2 mouse: no scrolling, no gestures. It is in
fact a HID-over-I2C Precision Touchpad (ALPS `044E:121F`) on an Intel LPSS I2C controller; the
PS/2 mouse is an imitation by the Dell embedded controller, which reads the pad over the same
wires.

## Decision
- The kernel drives the I2C controller (`i2c.rs`, polled transfers) and the pad (`i2chid.rs`),
  starting when `/dev/input` is first read. Report descriptor, report assembly and gestures are
  pure logic in `crates/gfxabi` (`hid.rs`, `touchpad.rs`), tested with reports recorded from the
  pad. `/dev/input` gains a scroll event in 120ths of a wheel notch; direction is left to the
  desktop.
- There is no AML interpreter: the pad is looked for at the few addresses the firmware's tables
  use, never by scanning a bus. Its interrupt line is found the way those tables compute it (a
  GPIO pad wired to the IO-APIC), for this chipset and a Dell only.
- The embedded controller is told that the OS has the pad by writing 0 to its register `0x20`,
  as the firmware's `ECTP` method does, and only where the firmware has that method.

## What had to be found out on the machine
- With the controller still reading, both get some of the reports: lifts, button releases and
  second fingers go missing, reads come back empty, and the desktop also gets the imitation's
  movement. It looked like a broken decoder.
- Register `0x20` already reads 0 while the controller is reading. The write is what stops it, so
  it must be made whatever was read.
- Disabling the PS/2 mouse or its port does not stop the controller reading.
- A contact that lifts is still counted in the report's contact count, with its tip switch off.
  The buttons below the pad are buttons 2 and 3 of the touchpad report, sent on their own.

## Consequences
- The pointer comes from one source, and gestures are ours to define.
- On another laptop the pad may be at another address, have no interrupt found (it is then polled
  every 10 ms) or stay shared with its controller. `/sys/input` says which; `/sys/touchpad` holds
  the last reads of the pad with their times.
- Boot flags: `noi2chid`, `noectp`, `noi2cirq`, `noi2c`, `notap`.
