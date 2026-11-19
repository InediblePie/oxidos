# ADR 0002: Storage stack (M10)

Status: accepted; the `/data` mount point and the tmpfs root are superseded by ADR 0012 (the RFS volume is the root filesystem).

## Context
M10 needs persistent storage: a block device driver, a cache, a filesystem we control, tools to build and check images on the host, and a user/permission model.

## Decisions
- **Layering** (each piece independently testable):
  `pci` -> `virtio_blk` (kernel hardware code) -> `blockcache::BlockCache` (pure crate) -> `rfs::Rfs` (pure crate) -> `vfs::rfsfs` (kernel adapter) -> VFS mounts it at `/data`.
  `crates/blockcache` defines the `BlockDevice` trait; the cache implements it too, so the filesystem is generic over "device or cache" and runs unchanged on a `RamDisk` in host tests and on a file in `rfstool`.
- **virtio-blk, modern PCI transport only** (virtio 1.0; capability parsing, MMIO BARs mapped through `vmm::ensure_mapped`). QEMU is started with `disable-legacy=on`. One request in flight, **polled** completion with `yield_now` in the wait loop. Interrupt-driven completion and multiple outstanding requests are in the backlog.
- **RFS is our own format** (`docs/FS.md`): a classic bitmap/inode/indirect-block design, no journal. Simplicity and host-testability were chosen over crash safety; `fsck` exists to prove the invariants and catch bugs. The root filesystem stays a tmpfs filled from the initramfs; the disk is mounted at `/data`.
- **One blocking mutex per volume.** All RFS operations serialise; fine for a single-CPU kernel. The cache and filesystem code lives behind it, so neither needs internal locking.
- **Permissions**: one uid and one gid per process (no supplementary groups), Unix mode bits, owner/group/other classes, root bypasses read/write. Checks live in the VFS (`check_access`, shared logic in `abi::perm`) rather than in each filesystem, so tmpfs, devfs and RFS behave identically. `Cred` is passed explicitly to every VFS path function; kernel-internal callers pass `Cred::ROOT`.
- **ABI v2**: `Stat` gained `uid`, `gid`, `nlink` (a one-time layout break, see `docs/ABI.md`); new calls for `sync`, `getuid/getgid/setuid/setgid`, `chmod`, `chown`.
- **Kernel stacks 32 -> 96 KiB, heap 8 -> 16 MiB**: the filesystem code keeps several 4 KiB block buffers on the stack, and there are no guard pages yet (docs/BACKLOG.md), so overflow would be silent.

## Consequences
- A crash can leave an inconsistent volume (detected, not repaired). Data may be up to a second old (the flush task period).
- `rename` across filesystems is refused (`XDev`); `cp` + `rm` is the way (the utilities do that).
- Names on RFS are limited to 250 bytes.
- Disk-backed pages are not used for `mmap`/exec: `spawn` reads the whole executable into memory.
