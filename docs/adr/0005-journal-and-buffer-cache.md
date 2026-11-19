# ADR 0005: RFS journal, unified buffer cache, symlinks, persistent root (M15)

Status: accepted; the persistent root (bind mounts from `/data/root`) is superseded by ADR 0012, which makes the disk the root filesystem.

## Context
RFS v1 had no crash protection (a power cut could leave leaked blocks or dangling entries), no timestamps or symlinks, files limited to about 4 GiB, and a block cache that duplicated the memory of the page cache used for file mappings. M15 asked for durability, the missing file features, and a root that survives reboots.

## Decisions

**Journal: physical redo log, one transaction at a time, metadata only ("ordered mode").** Alternatives: a full log-structured design (too big), soft updates (hard to get right and to test), data journaling (doubles write traffic). Redo logging of whole metadata blocks is easy to reason about and replay is idempotent. Data blocks are written in place and flushed before the commit that makes them reachable. The running transaction is an in-memory overlay of metadata blocks; each operation is undoable so errors roll back instead of leaving half-done state. A single-slot journal is simple (no wrap-around, no transaction ordering) and costs one extra flush per commit; the 1 s `rfs-flush` task and `fsync` batch many operations per commit. Operations are chunked (8 data blocks per step, 6 freed per step) so a step's metadata footprint is bounded and even the minimum 32-block journal is enough.
*Rejected:* per-file `fsync` logs. `fsync` commits the whole volume today (correct, not minimal); recorded in BACKLOG.

**Format bump to version 2, in-place upgrade.** The journal sits at the end of the device (so no existing block moves) and the superblock is rewritten last, which makes the upgrade crash-safe. Inodes gained atime/ctime and a triple-indirect pointer in space that was reserved. Mount upgrades automatically when the tail is free; `rfstool upgrade` does it on the host.

**Large files: a triple-indirect block (about 4 TiB), not extents.** Extents would need an allocator that finds contiguous runs and a more complex fsck; the indirect tree is already implemented, tested, and sparse-friendly. The cost is metadata overhead on big files (1 pointer block per 4 MiB), acceptable for this OS. Extents remain a possible future format change.

**Timestamps in nanoseconds** (kernel wall clock) with *relatime* for atime so reads do not dirty inodes. Where there is no RTC the value is 0 ("unknown"), which `stat` passes through.

**Symlinks.** A symlink is an inode whose data block holds the target text. Resolution lives in the VFS (`vfs/mod.rs::walk`), not in filesystems, with a limit of 40 per call. Targets are relative to the directory containing the link. `..` in the caller's path is still collapsed lexically before the walk (a deliberate simplification, documented in BACKLOG); `..` inside targets is physical. Hard links to directories are rejected so the tree stays a tree and `fsck` can verify link counts.

**Unified buffer cache.** `BlockCache` is generic over a `PageStore`; in the kernel the store hands out pmm frames (`kernel/src/bufcache.rs::FrameStore`) instead of heap boxes. A file mapped from RFS maps the *cache's own frame* (the page cache asks the cache for a shared reference; the frame is pinned while mapped), so there is one copy of file data in RAM and `msync`/writeback go through one path. Freed blocks are discarded from the cache at commit. Cache capacity is RAM/8 (1 MiB..512 MiB) and caches register with a shrinker that the OOM path calls before killing anything (`try_lock` only: it never waits for a mutex another CPU holds). Not unified: tmpfs pages (they are the data) and raw disks.

**Persistent root.** Instead of making the disk the root filesystem (which needs a boot-time root-mount protocol and an installer story for `/bin`), directories under `/data/root` are mounted over `/` at boot (bind-style, `BindFs`). The toolchain and sources can live in `/usr`, `/opt`, `/src`, `/home`, `/var` (created by default) and survive reboots, while `/bin` and `/etc` still come from the initramfs and can be overridden by creating `/data/root/bin` etc. Revisit with M18 if the toolchain wants `/` writable.

**ABI v3 is a deliberate break:** `Stat` grew (so userland and the std copy of the ABI are rebuilt together) and syscalls 46-51 were added. The roadmap's M16 "ABI v3" item is now "ABI v4".

## Testing
- Host: `cargo test -p rfs -p blockcache`: unit tests per feature plus `tests_crash.rs` (thousands of simulated power losses with torn writes and dropped/reordered unflushed writes; mount, replay, `fsck`, and state-equals-a-prefix-of-the-workload checks).
- QEMU: selftests (symlink/hard-link/timestamp/fsync/statfs/rename/sparse-file/many-files in `stdtest` on tmpfs and RFS, persistent-root counter across two boots, `fsck` between boots) and `cargo xtask crash-test` (random SIGKILLs during a metadata-heavy workload, `fsck` after each).

## Consequences
- Ordinary operations commit at most once a second, so write throughput is bounded by commit cost only when `fsync` is used heavily.
- A crash can lose up to a second of writes (as before) but the volume is always consistent.
- Known limits: single-slot journal, volume-wide `fsync`, directories capped at 32768 entries with a linear on-disk scan (an in-memory index makes lookups fast), no `fsck --repair` (the journal makes it unnecessary for crashes; media damage still needs one).
