# Build container for the WebKit port (docs/BROWSER.md): the host compiler generation (clang 21,
# which the LLVM 23 libc++ supports) plus the generators WebKit needs (Ruby, Perl, gperf). The
# base image is pinned by digest and the packages by the Ubuntu archive snapshot.
#   tools/webkit/run.sh --image     # builds `rustos-webkit`
ARG UBUNTU_IMAGE=ubuntu:26.04@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd
FROM ${UBUNTU_IMAGE}
ARG UBUNTU_SNAPSHOT=20261201T000000Z
ENV LANG=C.UTF-8 LC_ALL=C.UTF-8 TZ=UTC DEBIAN_FRONTEND=noninteractive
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
 && apt-get install -y clang-21 lld-21 llvm-21 cmake ninja-build make ruby gperf perl python3 unifdef bison flex file patch xz-utils meson pkgconf nasm \
 && rm -rf /var/lib/apt/lists/* /var/cache/apt/*.bin \
 && for t in clang clang++ ld.lld llvm-ar llvm-ranlib llvm-objcopy llvm-strip llvm-nm llvm-readelf; do ln -sf /usr/lib/llvm-21/bin/$t /usr/local/bin/$t; done \
 && dpkg-query -W -f '${Package}=${Version}\n' | sort > /usr/share/rustos-webkit-versions.txt
WORKDIR /build/rust_os
