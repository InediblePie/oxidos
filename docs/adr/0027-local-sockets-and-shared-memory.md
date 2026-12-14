# ADR 0027: local sockets, descriptor passing, shared memory (ABI v12)

Status: accepted (2026-12-13).

## Context
The browser (ADR 0026) runs WebKit's multi-process architecture: a UI process, a network process
and page processes. They talk over Unix-domain `SOCK_SEQPACKET` pairs with descriptors passed by
`SCM_RIGHTS`, share memory through unnamed files, and wake each other with `eventfd`. rust_os had
pipes and Internet sockets only.

## Decision
Add what that needs, and no more (ABI calls 103-107, `docs/ABI.md`):

- **`socketpair`** of `STREAM` or `SEQPACKET`, with **`sendmsg`/`recvmsg`** carrying handles.
  No named Unix sockets (`bind`/`connect` to a path): nothing here needs them, and they would
  bring a socket file type into the filesystems.
- **`memfd`**: a tmpfs file that is in no directory. `ftruncate`, `mmap` (shared) and passing its
  handle already work on it, and tmpfs maps its own frames, so there is one copy of the data.
- **`eventfd`** for cross-process semaphores.

The socket calls of ADR 0019 (`sendto`, `recvfrom`, `shutdown`, timeouts) also act on a local
socket, so `send`/`recv` need no special case in the C library.

**Cycles are prevented at send time, not collected.** A queued handle keeps its file open, so a
socket queued into itself (directly or through others) would never be freed. Linux garbage
collects this; we refuse it with `Loop`: a local socket may be passed only while its own queue
holds no handles, and never into its own queue. Every "holds" edge is then made towards a node
with no edges, which cannot close a cycle. Programs that pass a socket before using it (WebKit,
and the usual hand-over of a fresh connection) are unaffected.

A chain of sockets each holding the next can be as long as a process likes, so queued files are
released from a list, not by recursion on the 96 KiB kernel stack.

## Consequences
- The per-process handle limit is 1024 (was 256): a browser holds many sockets and shared
  mappings.
- `close` and `dup2` drop the old file outside the handle table's lock.
- ABI v12: toolchains built for rust_os (`tools/rustc`) have to be rebuilt to match.
- rlibc gained `socketpair`, `sendmsg`, `recvmsg`, `readv`, `writev`, `memfd_create`,
  `shm_open(SHM_ANON)` (named shared memory is still missing) and `eventfd`.
- Rust `std` has no `UnixStream` here yet.
