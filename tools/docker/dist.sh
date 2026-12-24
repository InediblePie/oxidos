#!/bin/bash
# Collect the build's artifacts into DIST (default dist/) with a SHA256SUMS (ADR 0015).
# Run after `cargo xtask usb`, `installer`, `hwtest-installer` and the compiler builds.
set -euo pipefail
R=$(cd "$(dirname "$0")/../.." && pwd)
D=$(realpath -m "${1:-$R/dist}")
T=$R/target
rm -rf "$D"
mkdir -p "$D"/{images,boot,toolchain,firmware}
cp "$T/rustos-usb.img" "$T/rustos-installer.img" "$T/rustos-hwtest-installer.img" "$D/images/"
cp "$T/x86_64-unknown-none/release/kernel" "$D/boot/kernel"
cp "$T/initramfs.tar" "$D/boot/initramfs.tar"
cp "${RUSTOS_LIMINE_DIR:-$T/limine-uefi}/BOOTX64.EFI" "$D/boot/BOOTX64.EFI"
cp "$R/limine.conf" "$D/boot/limine.conf"
# rustc and cargo for rust_os (also inside the installer image under /usr/lib/rustos).
RUSTC=$(ls -t "$T"/rustc-build/x86_64-unknown-rustos/release/build/rustc-main/*/out/rustc_main | head -1)
cp "$RUSTC" "$D/toolchain/rustc"
cp "$T/cargo-build-rel/x86_64-unknown-rustos/release/cargo" "$D/toolchain/cargo"
cp "${RUSTOS_UNWIND_DIR:-$T/unwind}/lib/libunwind.a" "$D/toolchain/libunwind.a"
O=${RUSTOS_OVMF_DIR:-$T/ovmf}
cp "$O/OVMF_CODE.fd" "$O/OVMF_VARS.fd" "$O/License.txt" "$D/firmware/"
[ -d "$O/licenses" ] && cp -r "$O/licenses" "$D/firmware/licenses"
# The web browser (also inside the images as /bin/browser), if it was built.
if [ -f "$T/webkit/browser" ]; then mkdir -p "$D/apps" && cp "$T/webkit/browser" "$D/apps/"; fi
cp "$R/LICENSE" "$R/NOTICE" "$D/"
# The exact build environment, for comparing builds.
[ -f /usr/share/rustos-dpkg-versions.txt ] && cp /usr/share/rustos-dpkg-versions.txt "$D/build-dpkg-versions.txt"
rustc -vV > "$D/build-rustc-version.txt"
# Hash every file, then normalise metadata (the export keeps mode and mtime), SHA256SUMS included.
(cd "$D" && find . -type f ! -name SHA256SUMS -printf '%P\n' | LC_ALL=C sort | xargs -d '\n' sha256sum > SHA256SUMS)
chmod -R u=rwX,go=rX "$D"
find "$D" -exec touch -h -d "@${SOURCE_DATE_EPOCH:-1794182400}" {} +
echo "dist: $D"
cat "$D/SHA256SUMS"
