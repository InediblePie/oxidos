# rust_os: the reproducible build (ADR 0015, docs/BUILD-INPUTS.md). Run from the repository root:
#
#   tools/docker/build.sh                 # = the two commands below, with timings in target/docker/
#   docker buildx build -f tools/docker/Dockerfile --target dist --output type=local,dest=dist .
#   docker buildx build -f tools/docker/Dockerfile --target dev --load -t rustos-build .
#
# The web browser (WebKit, docs/BROWSER.md) is part of the build; `--build-arg BROWSER=0` leaves it
# out. Its stages (webkit-*) use their own Ubuntu base image for clang 21.
#
# `dist` exports every artifact plus dist/SHA256SUMS; `dev` is the container tools/docker/run.sh
# runs xtask in (QEMU tests run on the host, with KVM: see docs/BUILD.md).
#
# Rules: every input is pinned (the base image by digest, Debian packages through the dated
# snapshot.debian.org archive, everything else in tools/sources.toml, verified at fetch time); the
# only stages with network access are `base` and `webkit-base` (apt, signed
# archive), `rust` (seed fetch), `fetch` and `webkit-fetch`; everything else runs with --network=none. Cache mounts only hold ccache objects and
# fetch downloads, both content-verified, so a build without them gives the same bytes.
# No `# syntax=` line on purpose: BuildKit's built-in Dockerfile frontend is used, so no unpinned
# frontend image is pulled.

ARG BROWSER=1
ARG UBUNTU_IMAGE=ubuntu:26.04@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd
ARG DEBIAN_IMAGE=debian:trixie-20261104-slim@sha256:a72b4433de1cf7d6bae0c4cee74d0547f58601a643b3375f070c51600d63b6b2

# ---- base: Debian 13 + build tools, from the archive snapshot the image itself was made from ----
FROM ${DEBIAN_IMAGE} AS base
ARG DEBIAN_SNAPSHOT=20261104T212339Z
ENV LANG=C.UTF-8 LC_ALL=C.UTF-8 TZ=UTC DEBIAN_FRONTEND=noninteractive \
    SOURCE_DATE_EPOCH=1794182400
COPY tools/docker/apt-packages.txt /tmp/apt-packages.txt
# http is fine: apt verifies the archive signature (debian-archive-keyring in the image) and every
# package hash. Snapshot Release files are old, hence Check-Valid-Until=false.
RUN rm -f /etc/apt/sources.list.d/debian.sources /etc/apt/sources.list \
 && printf '%s\n' \
      "deb [signed-by=/usr/share/keyrings/debian-archive-keyring.pgp] http://snapshot.debian.org/archive/debian/${DEBIAN_SNAPSHOT} trixie main" \
      "deb [signed-by=/usr/share/keyrings/debian-archive-keyring.pgp] http://snapshot.debian.org/archive/debian/${DEBIAN_SNAPSHOT} trixie-updates main" \
      "deb [signed-by=/usr/share/keyrings/debian-archive-keyring.pgp] http://snapshot.debian.org/archive/debian-security/${DEBIAN_SNAPSHOT} trixie-security main" \
      > /etc/apt/sources.list.d/snapshot.list \
 && printf 'Acquire::Check-Valid-Until "false";\nAcquire::Retries "5";\nAPT::Install-Recommends "false";\n' > /etc/apt/apt.conf.d/90rustos \
 && apt-get update \
 && apt-get install -y $(grep -v '^#' /tmp/apt-packages.txt) \
 && rm -rf /var/lib/apt/lists/* /var/cache/apt/*.bin \
 && dpkg-query -W -f '${Package}=${Version}\n' | sort > /usr/share/rustos-dpkg-versions.txt
WORKDIR /build/rust_os

# ---- rust: the stage0 Rust 1.100.0 toolchain (the bootstrap seed), from a local mirror -----------
FROM base AS rust
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
COPY tools/sources.toml tools/docker/fetch-seed.sh /tmp/seed/
# Pinned files only, verified by sha256 against tools/sources.toml before rustup sees them;
# rustup then installs from the file:// mirror (and checks the components against the manifest).
RUN sh /tmp/seed/fetch-seed.sh /tmp/seed/sources.toml /tmp/mirror \
      rustup-init rust-channel-manifest rust-channel-manifest-sha256 rust-rustc rust-cargo \
      rust-std-host rust-std-none rust-src rust-llvm-tools rust-rustfmt rust-clippy \
 && install -m 0755 /tmp/mirror/rustup/archive/1.29.3/x86_64-unknown-linux-gnu/rustup-init /tmp/rustup-init \
 && RUSTUP_DIST_SERVER=file:///tmp/mirror /tmp/rustup-init -y -q --no-modify-path --profile minimal --default-toolchain none \
 && RUSTUP_DIST_SERVER=file:///tmp/mirror rustup toolchain install 1.100.0 --no-self-update --profile minimal \
      -c rust-src -c llvm-tools -c rustfmt -c clippy -t x86_64-unknown-none \
 && rustup default 1.100.0 \
 && rustup set auto-self-update disable \
 && rm -rf /tmp/mirror /tmp/rustup-init /tmp/seed \
 && rustc -vV

# ---- fetch: every other pinned source, verified by the Rust helper (`cargo xtask fetch`) --------
FROM rust AS fetch
COPY . /build/rust_os
# The download cache is a cache mount: everything in it is re-hashed (or its git pins re-checked)
# before use, and copied out into the layer for the next stages.
RUN --mount=type=cache,id=rustos-sources,target=/cache/sources \
    cargo build -q --locked --offline -p xtask \
 && RUSTOS_SOURCES=/cache/sources cargo xtask fetch rustc-src limine edk2 iwlwifi-8265 iwlwifi-license dejavu-fonts cacert \
 && mkdir -p /sources \
 && cp /cache/sources/rustc-1.100.0-src.tar.xz /cache/sources/limine-9.6.7.tar.xz \
      /cache/sources/iwlwifi-8265-36.ucode /cache/sources/LICENCE.iwlwifi_firmware \
      /cache/sources/dejavu-fonts-ttf-2.37.tar.bz2 /cache/sources/cacert-*.pem /sources/ \
 && cp -a /cache/sources/edk2 /sources/edk2 \
 && rm -rf /build/rust_os/target

# ---- llvm-src: src/llvm-project of the rustc tarball = rustc's LLVM (tools/llvm/src.sh layout) --
FROM base AS llvm-src
COPY --from=fetch /sources/rustc-1.100.0-src.tar.xz /tmp/
RUN --network=none mkdir -p target/llvm/src \
 && tar xf /tmp/rustc-1.100.0-src.tar.xz -C target/llvm/src --strip-components=3 --wildcards '*/src/llvm-project/*' \
 && sha256sum /tmp/rustc-1.100.0-src.tar.xz | cut -d' ' -f1 > target/llvm/src/.rustos-source \
 && rm /tmp/rustc-1.100.0-src.tar.xz

# ---- host-llvm: clang, lld, llvm binutils and tblgen for the host, from that source -------------
FROM base AS host-llvm
COPY --from=llvm-src /build/rust_os/target/llvm/src target/llvm/src
COPY tools/llvm/build-host.sh tools/llvm/
ARG CCACHE=1
# JOBS: parallel compile jobs for the LLVM builds (empty = ninja default, nproc + 2).
ARG JOBS=
ENV JOBS=${JOBS}
RUN --network=none --mount=type=cache,id=rustos-ccache,target=/ccache \
    export CCACHE_DIR=/ccache CCACHE_BASEDIR=/build/rust_os CCACHE_NOHASHDIR=1; \
    [ "$CCACHE" = 1 ] && export CMAKE_LAUNCHER=ccache || export CCACHE_DISABLE=1; \
    tools/llvm/build-host.sh target/llvm/src target/llvm/host \
 && find target/llvm/host -mindepth 1 -maxdepth 1 ! -name bin ! -name lib -exec rm -rf {} + \
 && find target/llvm/host/lib -mindepth 1 -maxdepth 1 ! -name clang -exec rm -rf {} +
ENV PATH=/build/rust_os/target/llvm/host/bin:$PATH

# ---- cxxrt: libunwind (std's unwinder) and libc++/libc++abi for rust_os, against rlibc's headers -
FROM host-llvm AS cxxrt
COPY tools/cxxrt/build.sh tools/cxxrt/
COPY programs/runtime/rlibc/include programs/runtime/rlibc/include
RUN --network=none \
    tools/cxxrt/build.sh target/llvm/src target/unwind-build target/unwind libunwind \
 && tools/cxxrt/build.sh target/llvm/src target/llvm/b-cxxrt target/llvm/cxxrt all \
 && rm -rf target/unwind-build target/llvm/b-cxxrt

# ---- llvm-cross: the LLVM libraries for rust_os (rustc's codegen backend) ------------------------
FROM cxxrt AS llvm-cross
COPY tools/llvm/build.sh tools/llvm/rustos.cmake tools/llvm/
ARG CCACHE=1
RUN --network=none --mount=type=cache,id=rustos-ccache,target=/ccache \
    export CCACHE_DIR=/ccache CCACHE_BASEDIR=/build/rust_os CCACHE_NOHASHDIR=1; \
    [ "$CCACHE" = 1 ] && export CMAKE_LAUNCHER=ccache || export CCACHE_DISABLE=1; \
    tools/llvm/build.sh target/llvm/src target/llvm/cross target/llvm/host/bin target/llvm/cxxrt \
 && find target/llvm/cross -name '*.o' -delete \
 && rm -rf target/llvm/cross/CMakeFiles target/llvm/cross/tools target/llvm/cross/utils

# ---- limine: BOOTX64.EFI from the source release -------------------------------------------------
FROM host-llvm AS limine
COPY --from=fetch /sources/limine-9.6.7.tar.xz /sources/
COPY tools/limine/build.sh tools/limine/
RUN --network=none LIMINE_TARBALL=/sources/limine-9.6.7.tar.xz tools/limine/build.sh target/limine-uefi

# ---- ovmf: the UEFI firmware for QEMU from edk2 ---------------------------------------------------
FROM base AS ovmf
COPY --from=fetch /sources/edk2 /sources/edk2
COPY tools/edk2/build.sh tools/edk2/
RUN --network=none EDK2_SRC=/sources/edk2 tools/edk2/build.sh target/ovmf \
 && rm -rf target/edk2-build

# ---- compilers: the prebuilt pieces together, then rustc + cargo for rust_os ----------------------
FROM rust AS compilers
ENV PATH=/build/rust_os/target/llvm/host/bin:$PATH \
    RUSTC_WRAPPER=/build/rust_os/tools/repro/rustc-wrapper RUSTOS_REMAP_ROOT=/build/rust_os \
    RUSTOS_REMAP_SYSROOT=/opt/rustup/toolchains/1.100.0-x86_64-unknown-linux-gnu \
    RUSTOS_LICENSES_STRICT=1 CARGO_NET_OFFLINE=true
COPY --from=host-llvm /build/rust_os/target/llvm/host target/llvm/host
COPY --from=llvm-src /build/rust_os/target/llvm/src target/llvm/src
COPY --from=cxxrt /build/rust_os/target/unwind target/unwind
COPY --from=cxxrt /build/rust_os/target/llvm/cxxrt target/llvm/cxxrt
COPY --from=llvm-cross /build/rust_os/target/llvm/cross target/llvm/cross
COPY --from=limine /build/rust_os/target/limine-uefi target/limine-uefi
COPY --from=ovmf /build/rust_os/target/ovmf target/ovmf
COPY --from=fetch /sources/rustc-1.100.0-src.tar.xz /sources/iwlwifi-8265-36.ucode /sources/LICENCE.iwlwifi_firmware \
     /sources/dejavu-fonts-ttf-2.37.tar.bz2 /sources/cacert-*.pem target/sources/
COPY . /build/rust_os
RUN --network=none cargo xtask notice --check
# rustc and cargo for rust_os (they need rld, libc.a and ld-rustos.so, which `cargo xtask toolchain`
# builds first; the staged toolchain is rebuilt with the compilers by the image commands below).
RUN --network=none cargo build -q --locked -p rld \
 && cargo xtask toolchain \
 && tools/rustc/build.sh \
 && tools/rustc/build-cargo.sh

# ---- rlibc: libc.a and crt1.o, which the browser links against ------------------------------------
FROM compilers AS rlibc
RUN --network=none cargo xtask std-build >/dev/null

# ---- webkit-base: Ubuntu 26.04 with clang 21 (the LLVM 23 libc++ needs it; Debian 13 has clang 19)
# and the generators WebKit needs. Also the image tools/webkit/run.sh uses.
FROM ${UBUNTU_IMAGE} AS webkit-base
ARG UBUNTU_SNAPSHOT=20261201T000000Z
ENV LANG=C.UTF-8 LC_ALL=C.UTF-8 TZ=UTC DEBIAN_FRONTEND=noninteractive SOURCE_DATE_EPOCH=1794182400
# The snapshot server redirects to HTTPS and the base image has no CA certificates, so those come
# first from the signed main archive; apt verifies signatures and hashes either way.
RUN apt-get update -q && apt-get install -y -q --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/*
RUN rm -f /etc/apt/sources.list /etc/apt/sources.list.d/* \
 && for s in resolute resolute-updates resolute-security; do \
      echo "deb [signed-by=/usr/share/keyrings/ubuntu-archive-keyring.gpg] https://snapshot.ubuntu.com/ubuntu/${UBUNTU_SNAPSHOT} $s main universe"; \
    done > /etc/apt/sources.list.d/snapshot.list \
 && printf 'Acquire::Check-Valid-Until "false";\nAcquire::Retries "5";\nAPT::Install-Recommends "false";\n' > /etc/apt/apt.conf.d/90rustos \
 && apt-get update \
 && apt-get install -y clang-21 lld-21 llvm-21 cmake ninja-build make ruby gperf perl python3 unifdef bison flex file patch xz-utils meson pkgconf nasm ccache \
 && rm -rf /var/lib/apt/lists/* /var/cache/apt/*.bin \
 && for t in clang clang++ ld.lld llvm-ar llvm-ranlib llvm-objcopy llvm-strip llvm-nm llvm-readelf; do ln -sf /usr/lib/llvm-21/bin/$t /usr/local/bin/$t; done \
 && dpkg-query -W -f '${Package}=${Version}\n' | sort > /usr/share/rustos-webkit-versions.txt
WORKDIR /build/rust_os

# ---- webkit-fetch: the browser's pinned sources, then unpacked and patched ------------------------
FROM fetch AS webkit-fetch
RUN --mount=type=cache,id=rustos-sources,target=/cache/sources \
    mkdir -p /sources/browser \
 && for n in webkit icu zlib libpng libjpeg-turbo libwebp brotli freetype harfbuzz libxml2 sqlite \
             openssl curl nghttp2 libpsl pixman cairo fontconfig ffmpeg; do \
      p=$(RUSTOS_SOURCES=/cache/sources cargo -q xtask fetch "$n") && cp -a "$p" /sources/browser/ || exit 1; \
    done
RUN --network=none RUSTOS_SOURCES=/sources/browser CARGO_NET_OFFLINE=true tools/webkit/prepare.sh \
 && rm -rf /sources/browser target/debug

# ---- webkit: libc++, ICU, the libraries and the browser (docs/BROWSER.md) -------------------------
FROM webkit-base AS webkit
ARG CCACHE=1
ARG JOBS=
ENV JOBS=${JOBS}
COPY --from=llvm-src /build/rust_os/target/llvm/src target/llvm/src
COPY --from=webkit-fetch /build/rust_os/target/webkit target/webkit
COPY tools/webkit tools/webkit
COPY tools/cxxrt/build.sh tools/cxxrt/
COPY programs/runtime/rlibc/include programs/runtime/rlibc/include
RUN --network=none tools/webkit/build-cxx.sh
RUN --network=none tools/webkit/build-icu.sh
# Only now what is linked, so that a change to the C library leaves the two steps above cached.
COPY --from=rlibc /build/rust_os/target/user-dyn/lib/libc.a /build/rust_os/target/user-dyn/lib/crt1.o target/user-dyn/lib/
RUN --network=none tools/webkit/build-deps.sh
RUN --network=none tools/webkit/build-ffmpeg.sh
RUN --network=none --mount=type=cache,id=rustos-ccache-webkit,target=/ccache \
    export CCACHE_DIR=/ccache CCACHE_BASEDIR=/build/rust_os CCACHE_NOHASHDIR=1 CCACHE_MAXSIZE=20G \
      CCACHE_COMPILERTYPE=clang CCACHE_COMPILERCHECK='%compiler% --version' \
      CCACHE_EXTRAFILES=/build/rust_os/tools/webkit/rustos-cc; \
    [ "$CCACHE" = 1 ] && export CMAKE_C_COMPILER_LAUNCHER=ccache CMAKE_CXX_COMPILER_LAUNCHER=ccache; \
    tools/webkit/build-webkit.sh browser \
 && llvm-strip -o target/webkit/browser target/webkit/webkit-build/bin/browser \
 && rm -rf target/webkit/webkit-build
# What the images need of all this: the program and the license texts of what is linked into it.
RUN --network=none mkdir -p /webkit \
 && cp target/webkit/browser /webkit/ \
 && cd target/webkit \
 && find src/Source icu deps-src -xtype f \( -iname 'license*' -o -iname 'licence*' -o -iname 'copying*' \
      -o -iname 'copyright*' -o -iname 'notice*' -o -iname 'unlicense*' -o -iname 'authors*' \) \
      -exec cp -L --parents -t /webkit {} +

# ---- webkit-out-{0,1}: the above, or nothing with BROWSER=0 ----------------------------------------
FROM base AS webkit-out-0
RUN mkdir /webkit
FROM webkit AS webkit-out-1
FROM webkit-out-${BROWSER} AS webkit-out

# ---- os: the OS, its images and dist/ -------------------------------------------------------------
FROM compilers AS os
COPY --from=webkit-out /webkit target/webkit
# The OS: hardware-test stick, installer stick and USB system image (both with the toolchain). The test
# stick goes first: it builds the kernel with test features into the same target directory, and
# dist.sh takes dist/boot/{kernel,initramfs.tar} from the last (production) build.
RUN --network=none cargo xtask hwtest-installer && cargo xtask installer && RUSTOS_TOOLCHAIN=1 cargo xtask usb
RUN --network=none tools/docker/dist.sh /dist

# ---- dist: just the artifacts (docker build --output) ---------------------------------------------
FROM scratch AS dist
COPY --from=os /dist /

# ---- dev: the build environment for tools/docker/run.sh (repository mounted at /build/rust_os) -----
# The prebuilt pieces move to /opt/rustos (the repository's own target/ is used for everything else),
# including rustc and cargo for rust_os with their std stamps (valid while std-port/crates/abi are
# unchanged; xtask refuses them otherwise). QEMU is here for `run.sh test` with /dev/kvm passed in.
FROM os AS dev
RUN --network=none mkdir -p /opt/rustos/compilers \
 && mv target/llvm /opt/rustos/llvm && mv target/unwind /opt/rustos/unwind \
 && mv target/limine-uefi /opt/rustos/limine && mv target/ovmf /opt/rustos/ovmf \
 && mv target/webkit /opt/rustos/webkit \
 && B=$(ls -t target/rustc-build/x86_64-unknown-rustos/release/build/rustc-main/*/out/rustc_main | head -1) \
 && cp "$B" /opt/rustos/compilers/rustc && cp "$B.std-stamp" /opt/rustos/compilers/rustc.std-stamp \
 && cp target/cargo-build-rel/x86_64-unknown-rustos/release/cargo target/cargo-build-rel/x86_64-unknown-rustos/release/cargo.std-stamp /opt/rustos/compilers/ \
 && cp /dist/SHA256SUMS /opt/rustos/dist-SHA256SUMS \
 && cd / && rm -rf /build/rust_os /dist && mkdir -p /build/rust_os \
 && chmod -R a+rwX /opt/cargo /opt/rustup
COPY tools/docker/apt-packages-dev.txt /tmp/
RUN apt-get update && apt-get install -y $(grep -v '^#' /tmp/apt-packages-dev.txt) && rm -rf /var/lib/apt/lists/*
ENV PATH=/opt/rustos/llvm/host/bin:/opt/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    RUSTOS_UNWIND_DIR=/opt/rustos/unwind RUSTOS_LIMINE_DIR=/opt/rustos/limine RUSTOS_OVMF_DIR=/opt/rustos/ovmf \
    RUSTOS_LLVM_SRC=/opt/rustos/llvm/src RUSTOS_LLVM_DIR=/opt/rustos/llvm RUSTOS_WEBKIT_DIR=/opt/rustos/webkit \
    RUSTC_MAIN=/opt/rustos/compilers/rustc CARGO_MAIN=/opt/rustos/compilers/cargo \
    RUSTOS_LICENSES_STRICT=0 CARGO_NET_OFFLINE=true
WORKDIR /build/rust_os
