# RFS: the on-disk filesystem

RFS is a small Unix-style filesystem (superblock, inode and block bitmaps, an inode table, direct/indirect block pointers, directories as files of fixed-size entries, a metadata journal). It is implemented once, as the pure-logic crate `crates/rfs`, and used by the kernel (through `kernel/src/vfs/rfsfs.rs`) and by the host tool `tools/rfstool`. All integers are little-endian; the block size is 4096 bytes.

```
block 0            superblock
1 ..               inode bitmap   (ceil(inodes / 32768) blocks)
.. ..              block bitmap   (ceil(blocks / 32768) blocks)
.. ..              inode table    (inodes / 32 blocks, 128-byte inodes)
data_start ..      data blocks (file contents, directory contents, indirect blocks, symlink targets)
journal_start ..   journal (the last `journal_blocks` blocks of the device; version 2)
```

## Superblock (block 0)
| offset | size | field |
|---|---|---|
| 0 | 8 | magic `"RUSTOSFS"` |
| 8 | 4 | version (2; version 1 volumes are upgraded at mount, see below) |
| 12 | 4 | block size (4096) |
| 16 | 8 | block count |
| 24 | 4 | inode count (multiple of 32; inode 0 is reserved, so usable inodes are `1..count`) |
| 28..56 | 4 each | `ibitmap_start`, `ibitmap_blocks`, `bbitmap_start`, `bbitmap_blocks`, `itable_start`, `itable_blocks`, `data_start` |
| 56 | 4 | free block count (advisory; `fsck` recomputes it) |
| 60 | 4 | free inode count (advisory) |
| 64 | 4 | root inode number (1) |
| 68 | 4 | `journal_start` (version 2; 0 in version 1) |
| 72 | 4 | `journal_blocks` (1/16 of the device, at least 32, at most 4096 blocks) |

The layout offsets are *derived* from block and inode counts; `mount` recomputes them and rejects a superblock that disagrees, so a corrupt header cannot send the driver into the wrong place.

## Bitmaps
One bit per inode number / absolute block number (bit set = in use). Inode 0, every metadata block and the padding bits past the end of the device are permanently set. Allocation searches forward from a rolling hint and wraps.

## Inode (128 bytes)
| offset | size | field |
|---|---|---|
| 0 | 2 | mode: type in the high nibble (`0x8` file, `0x4` directory, `0xA` symlink), permission bits (`0o7777`) in the low 12 |
| 2 | 2 | `nlink`: number of directory entries pointing at the inode |
| 4 | 4 | `uid` |
| 8 | 4 | `gid` |
| 16 | 8 | size in bytes (for a symlink: length of the target) |
| 24 | 8 | mtime, nanoseconds since the Unix epoch (0 = unknown) |
| 32 | 12 x 4 | direct block numbers |
| 80 | 4 | single-indirect block |
| 84 | 4 | double-indirect block |
| 88 | 4 | triple-indirect block (version 2) |
| 96 | 8 | atime (ns) |
| 104 | 8 | ctime (ns) |

A free inode is all zeroes (type bits 0). Block number 0 means "no block": files may be sparse, holes read as zeroes. Maximum file size is `(12 + 1024 + 1024^2 + 1024^3) * 4096` bytes (about 4 TiB). Growing a file past its old end zeroes the stale tail of the last block, so truncate-then-extend never resurrects old bytes. Symlink targets (up to 4095 bytes, `rfs::SYMLINK_MAX`) are stored in the file's data block, like file contents. Timestamps come from the kernel's wall clock (`rtc.rs` + uptime); `atime` follows *relatime* (updated only if older than `mtime`/`ctime` or a day old), so reads rarely dirty the inode.

## Directories
A directory is a file whose contents are an array of 256-byte entries (16 per block):

| offset | size | field |
|---|---|---|
| 0 | 4 | inode number (0 = free slot) |
| 4 | 1 | name length |
| 5 | 1 | kind (1 file, 2 directory) |
| 6 | 250 | name bytes (no NUL, no `/`) |

Entry kinds: 1 file, 2 directory, 3 symlink. Names are at most 250 bytes (`rfs::NAME_MAX`; the syscall ABI allows 255, longer names get `NameTooLong`). There are no `.`/`..` entries: the VFS resolves the caller's own `..` lexically and the `..` inside a symlink target against the physical path walked so far. Freed slots are reused; a directory never shrinks. Lookup is a linear scan.

Every inode's `nlink` equals its number of directory entries (directories have exactly one; hard links to directories are not allowed, hard links to files and symlinks are). `Rfs::rename` is one atomic transaction: replacing an existing target file, moving between directories and fixing link counts all become durable together or not at all. A directory cache (name to entry slot, built on first use) keeps lookups in big directories fast; a directory holds at most 32768 entries.

## Unlink, open files and orphans
`unlink` removes the entry and decrements `nlink` but, at zero, leaves the inode allocated; the caller then calls `reap`, which frees the blocks and the inode. The kernel adapter counts open inode handles per volume: a file unlinked while still open is only reaped when the last handle is dropped. If the machine stops before that, the inode stays allocated with `nlink == 0`; `Rfs::mount` callers run `reap_orphans()` (the kernel does at every mount) and `fsck` reports such inodes as warnings.

## Consistency and durability
**Metadata is journaled; file data is written in place (ordered mode).** Every mutating operation (`create`, `unlink`, `rename`, `write` of up to 8 blocks per step, `truncate`, ...) runs inside the *running transaction*: an in-memory overlay of the metadata blocks (superblock counters, bitmaps, inode table, directory blocks, indirect blocks) it has changed. If an operation fails halfway (for instance `NoSpc`) it is rolled back, so operations are atomic. A block freed inside the running transaction cannot be reused until that transaction commits.

`commit` (run by `fsync`/`sync`, by the 1 s `rfs-flush` task, and automatically when the overlay is nearly full) does:
1. flush the device (data blocks written earlier, and the previous checkpoint, are now durable: this is the "ordered" part);
2. write the journal: one descriptor block (`"RFSJDESC"`, sequence number, count, target block numbers), the block images, and a commit block (`"RFSJCOMT"`, sequence number, count, checksum over descriptor and images);
3. flush again: the transaction is durable;
4. write the images to their home locations (through the block cache, so they stay cached and are made durable by the next commit's first flush).

The journal holds one transaction at a time (a transaction is checkpointed before the next starts). **Replay at mount:** if the descriptor and commit block agree and the checksum matches, copy the images to their home locations (idempotent, so a crash during replay is harmless); a torn transaction fails the checksum and is ignored, which is right because its home writes never started. Orphans (unlinked but still open at the crash) are reaped after replay. A crash therefore loses at most the last uncommitted second of changes and never leaves metadata inconsistent. The largest transaction is `min(journal_blocks - 3, 1018)` blocks (32-block journals, the minimum, still work: operations are chunked so one step cannot overflow).

What the journal does *not* give: data written after the last commit may be lost, and data of a file being overwritten in place may be new while the metadata is old (ordered mode guarantees only that data referenced by committed metadata was durable first). `fsync` on a file currently commits the whole volume (there is no per-file log).

Device barriers: `BlockDevice::flush` maps to virtio-blk `FLUSH` (when negotiated), NVMe `Flush`, AHCI `FLUSH CACHE EXT` and USB mass storage `SYNCHRONIZE CACHE (10)`.

**Upgrade from version 1:** at mount a version 1 volume that has `journal_blocks` free blocks at its end is upgraded in place (journal area reserved, free counters recomputed, then the superblock is rewritten last, so a crash during the upgrade leaves a valid version 1 volume). `rfstool upgrade <image>` does the same on the host; `rfstool info` shows geometry and journal state. A version 1 volume whose tail is in use cannot be upgraded (re-create it).

**Free space:** `statfs` is exact (the counters in the superblock are part of every transaction and `fsck` verifies them).

## fsck
`Rfs::fsck` (read-only) walks the tree from the root and checks: every referenced inode is allocated and of the kind the entry says; `nlink` equals the number of entries; no block is owned twice, out of range, or in the metadata area; the block and inode bitmaps match exactly what the tree uses (leaks and missing marks are errors); directory names are valid and unique; unreachable allocated inodes (errors, or warnings if `nlink == 0`); symlink lengths; data blocks beyond the end of the file; the free block/inode counters (errors in version 2). Mounting replays the journal first, so `fsck` of a crashed image is meaningful after a normal mount.

## Tools
`cargo run -p rfstool -- <cmd>` (or via `cargo xtask`):

```
rfstool mkfs <image> <size-MiB> [--inodes N] [--populate DIR]   create (and fill from a host directory; owner root)
rfstool fsck <image>                                           check, exit status 1 on errors
rfstool ls   <image> [path]    /    rfstool cat <image> <path>
rfstool sync <image> <DIR> [--replace PATH]...                 merge a host tree in (files replaced; --replace deletes PATH first)
rfstool upgrade <image>    /    rfstool info <image>
```

The RFS volume is the root filesystem (ADR 0012): the `rustos-root` GPT partition of an installed disk or stick, or a whole-disk image on the emulator's virtio disk. `cargo xtask run|start` use `target/root.img` (2 GiB sparse, created on first use and then kept; every run refreshes the system on it with `rfstool sync`: `/bin`, `/lib`, `/boot` replaced, the `rootfs/` files overwritten, everything else kept; delete it to start over). `cargo xtask fsck [image]` checks it from the host. `cargo xtask test` builds a fresh root image, boots the self-tests twice from it (the kernel increments `/var/boots` each time), runs `fsck` and reads the counter back after each boot. `rfstool ... --part` works on the `rustos-root` partition of a GPT image.

## Crash tests
- Host: `crates/rfs/src/tests_crash.rs` runs random operation sequences on a `CrashDisk` (in `crates/blockcache`) that loses power at a random write, with torn writes and an unflushed-write cache that may drop or reorder what was not flushed; afterwards the volume is mounted (replay), `fsck` must be clean, and the contents must equal one of the states the workload went through, never one older than the last successful flush.
- QEMU: `cargo xtask crash-test [--rounds N]` boots with `stdtest fsstress` (creates, links, renames, symlinks, truncates and deletes under `/var/tmp/stress`) and SIGKILLs QEMU after a random 0.3-5.3 s; a copy of the image is checked with `rfstool fsck` (host-side replay) while the original is booted again so the kernel's replay is exercised too.

## Root filesystem
Since ADR 0012 the volume is mounted at `/` and holds the whole system (`/bin /lib /etc /boot /usr /home /root /var /opt /src`, mount points `/dev /sys /tmp`); `/tmp` is a tmpfs on top. The old `/data` mount and the `/data/root` bind mounts ("persistent root", M15) are gone; a disk with the old `rustos-data` partition type is reported and left alone (reinstall it). From the host: `rfstool ls image /etc`.
