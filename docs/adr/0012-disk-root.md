# ADR 0012: the disk is the root filesystem; the installer is a live system

Status: accepted (M18g). Supersedes the `/data` mount and the "persistent root" bind mounts of
ADR 0002 / ADR 0005 (M15), and the `/install` payload of the installer.

## Context
Until now `/` was a tmpfs unpacked from the initramfs at every boot, the RFS volume was mounted at
`/data`, and the kernel bound every directory of `/data/root` over `/` (`/home`, `/root`, `/usr`,
...). So everything appeared twice (`/usr` and `/data/root/usr`, `/root` and `/data/root/root`),
`/bin`, `/lib` and `/etc` were not on the disk at all (an edit of `/etc/passwd` was gone after a
reboot), and the whole system had to fit the kernel heap: tmpfs kept file data in `Vec`s on the
fixed 32 MiB heap. The hardware-test installer, whose initramfs carried a second complete system
(`/install/esp/boot/initramfs.tar`, 24 MiB) for the target disk, panicked at boot on real
hardware ("memory allocation of 24679424 bytes failed"), and the normal installer carried no
toolchain.

## Decisions
- **The root partition is `/`.** GPT type `gpt::TYPE_RUSTOS_ROOT` (a new GUID; partition name
  `rustos-root`) holds an RFS volume with the whole tree, as on Unix:

  ```text
  /bin /lib            programs, shared libraries          /etc       configuration
  /boot                BOOTX64.EFI limine.conf kernel initramfs.tar (what the ESP is made from)
  /usr/lib/rustos      the toolchain, /usr/bin/{rustc,cargo} links
  /home /root          homes (root's is /root)             /var/log /var/tmp   logs, scratch on disk
  /opt /src            free for the user                   /dev /sys /tmp      mount points
  ```

  The kernel picks the partition on the disk it was booted from (Limine's boot partition GUID),
  else the first disk with one; a plain RFS image on a virtio disk counts too (the emulator's
  development and test disks). `/dev`, `/sys` and a fresh tmpfs at `/tmp` are mounted on top; the
  kernel creates a missing mount point. There is no `/data` any more.
- **RAM is the fallback, not the default.** Without a usable root (none found, no `/bin/init` on
  it, or the `root=ram` kernel flag) the root is a tmpfs filled from the initramfs, which the ESP
  keeps carrying for that (rescue, and machines without a supported disk); a root volume that was
  found anyway is mounted at `/mnt`. Booting from a disk the kernel never unpacks the initramfs.
- **The old layout is not migrated.** A disk with the old `rustos-data` type is reported in the
  log ("reinstall it") and offered raw, so `install` can overwrite it. Keeping a converter for a
  layout that only existed on development machines was not worth it.
- **tmpfs is page frames, not heap.** A tmpfs file is a sparse map of PMM frames (zeroed, owned
  by the file, shared with `mmap` through `Inode::cache_page`), so tmpfs is bounded by RAM, not
  by the heap, and a full machine answers `NoSpc` instead of panicking the kernel. Leak checks
  count tmpfs data next to the block cache (`bufcache::free_or_held`); `/sys/mem` shows
  `tmpfs_kib`.
- **`Stat.volume` (ABI v9, `st_dev`).** Every node reports its filesystem id, so programs can
  stay on one filesystem while walking a tree (`install`, later `du -x`, `find -xdev`). std has
  `MetadataExt::dev()`, rlibc `st_dev`.
- **An installer stick is a rust_os system disk.** `cargo xtask installer` writes the same kind
  of image as `cargo xtask usb` (ESP + root partition with the full system): it boots into its own
  root like an installed machine. `install DISK` copies the *system* of the running machine
  (`/bin /lib /etc /boot /usr`, staying on the root filesystem, the toolchain optional) to a fresh
  root volume and creates the empty skeleton; users' files (`/home`, `/root`, `/var`) are not
  copied. The ESP is built from `/boot`. Everything to be copied is measured first
  (`rfs::mkfs_capacity`), and install stops before it writes anything if it would not fit.
  `install --image FILE --kernel K` (the self-hosting image test) uses the same path with a kernel
  built on the machine.
- **The toolchain is on installer sticks by default** (`RUSTOS_TOOLCHAIN=0` leaves it out;
  building a stick with it needs rustc and cargo for rust_os, and xtask says how to get them or
  how to opt out). `install --no-toolchain` leaves it off one installation. Test and development
  disks leave it out unless `RUSTOS_TOOLCHAIN=1` (it makes them much bigger and slower to build).
- **One staged tree for every image** (`xtask/src/rootimg.rs`): the initramfs tree (`bin`, `lib`,
  `etc`) + `/boot` + the skeleton + optionally the toolchain + test files in `/root`
  (`RUSTOS_DISK_BINS`, `RUSTOS_DISK_TREES`). Test disks are made fresh from it; the persistent
  development disk (`target/root.img`, used by `run`/`start`) is refreshed from it on every run by
  `rfstool sync` (`/bin`, `/lib`, `/boot` replaced, `rootfs/` files overwritten, the rest kept),
  so the userland on it always matches the kernel being booted.

## Consequences
- The selftests run on the real boot path (root on the disk); stdtest uses `/var/tmp` for its
  on-disk checks, and the kernel's boot counter is `/var/boots`.
- System files are persistent and editable. There is no package manager: updating a machine
  means reinstalling (or, for the development disk, `cargo xtask run`).
- Test fixtures no longer have to fit the kernel heap when they are on a root disk; they still do
  for a RAM-root boot (bounded by RAM now, not the heap).
- Not done: mounting other volumes by hand (`mount` is kernel-internal), several root
  candidates chosen on the command line (`root=` other than `ram`), a read-only rescue mode.
