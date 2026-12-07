# ADR 0017: `ruit`, a terminal UI library, and `rano`, an editor built on it

Status: DECIDED (2026-12-05)

## Context

`utils::Term` gives full-screen programs raw mode and keys, but each one (`less`, `edit`) wrote
its own escape sequences and redrew by hand. We want a reusable way to build text-mode programs,
and a bigger program to prove it: a nano-like editor with syntax highlighting.

## Decision

- **`ruit`** (rust-ui-terminal), library `programs/std/lib/ruit`. No global state and no
  `refresh()`: a program owns a `Terminal<B: Backend>`; each loop turn calls `draw(|frame| ..)`,
  which describes the whole screen into a `Buffer` of cells. `draw` compares it with what is
  shown and writes only the changed cells, with the fewest cursor moves and style changes
  (`Buffer::diff`). Layout is `Rect::split` with `Length/Percentage/Fill`. Widgets are values
  implementing `Widget`/`StatefulWidget`: `Block`, `Paragraph`, `List`, `Input`, `KeyHints`.
- Keys are `lineedit::Key`, decoded by the parser the shell already uses.
- `Backend` is the only part that touches the OS: `SysBackend` (wraps `utils::Term`, compiled
  only for `target_os = "rustos"`) and `TestBackend` (records output, replays keys). Everything
  else is plain std, so `cargo test -p ruit` runs on the host from `programs/std`.
- Only what the console understands is relied on: 16 colours, bold, reverse, cursor movement,
  `?25`. Dim/italic/underline and 256/RGB colours exist in the API but are ignored there.
- One character is one cell: no wide or combining characters, no mouse. Tabs are expanded by
  the caller. These are limits of the console too.
- **`rano`**, program `programs/std/bin/rano`: `editor.rs` (text model, undo, search, prompts,
  drawing) and `syntax.rs` (highlighting). A highlighter lexes one line at a time from the state
  the previous line ended in (`LexState`: block comment depth, open string, raw string hashes).
  The editor caches the start state of each line and drops the cache below an edited line, so
  only visible lines are lexed per frame. Rust is the first language (`Language::from_path`);
  another is a new match arm in `Language` plus a line lexer.
- `edit` (and its `nano` link) stays as it is.

## Consequences

- `programs/std` gains two packages; `Cargo.lock` and `[workspace.dependencies]` list `ruit`.
- The editor is tested by feeding keys and reading the frame (`cargo test -p rano`, from
  `programs/std`); the lexer has its own unit tests.
- Undo keeps whole-text snapshots (typing on a line is one step; at most 200 steps and about
  4M characters), which is simple but costs memory on huge files.
