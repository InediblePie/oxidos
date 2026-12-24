#!/bin/bash
# The libraries WebCore needs, as static libraries in target/webkit/deps (docs/BROWSER.md):
# images, fonts, text shaping, XML, SQLite, TLS and HTTP, 2D drawing. Run in the build container
# after build-cxx.sh and build-icu.sh; `tools/webkit/prepare.sh` unpacks the sources.
#   build-deps.sh [NAME...]   only these (in the order given)
set -e
cd "$(dirname "$0")/../.."
R=$PWD
SRC=$R/target/webkit/deps-src
OUT=$R/target/webkit/deps
ICU=$R/target/webkit/icu-out
mkdir -p "$OUT/lib" "$OUT/include"
export CC=/usr/local/bin/clang

# cmake_lib NAME ARGS...: configure, build and install the unpacked source NAME with CMake.
cmake_lib() {
  local name=$1; shift
  cmake -S "$SRC/$name" -B "$SRC/build-$name" -G Ninja -DCMAKE_TOOLCHAIN_FILE="$R/tools/webkit/rustos.cmake" \
    -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$OUT" -DCMAKE_INSTALL_LIBDIR=lib -DBUILD_SHARED_LIBS=OFF \
    -DCMAKE_PREFIX_PATH="$OUT" -DCMAKE_FIND_ROOT_PATH="$OUT;$ICU" -DCMAKE_POLICY_VERSION_MINIMUM=3.5 "$@"
  ninja -C "$SRC/build-$name" -j"${JOBS:-7}"
  cmake --install "$SRC/build-$name" >/dev/null
}

zlib() { cmake_lib zlib -DZLIB_BUILD_SHARED=OFF -DZLIB_BUILD_TESTING=OFF; }
libpng() { cmake_lib libpng -DPNG_SHARED=OFF -DPNG_TESTS=OFF -DPNG_TOOLS=OFF; }
libjpeg-turbo() { cmake_lib libjpeg-turbo -DENABLE_SHARED=OFF -DWITH_SIMD=OFF -DWITH_TURBOJPEG=OFF -DWITH_TOOLS=OFF -DWITH_TESTS=OFF; }
libwebp() {
  cmake_lib libwebp -DWEBP_BUILD_ANIM_UTILS=OFF -DWEBP_BUILD_CWEBP=OFF -DWEBP_BUILD_DWEBP=OFF -DWEBP_BUILD_GIF2WEBP=OFF \
    -DWEBP_BUILD_IMG2WEBP=OFF -DWEBP_BUILD_VWEBP=OFF -DWEBP_BUILD_WEBPINFO=OFF -DWEBP_BUILD_WEBPMUX=OFF -DWEBP_BUILD_EXTRAS=OFF
}
# With Brotli, FreeType reads WOFF2, the format of most web fonts.
freetype() { cmake_lib freetype -DFT_DISABLE_HARFBUZZ=ON -DFT_DISABLE_BROTLI=OFF -DFT_REQUIRE_BROTLI=ON -DFT_DISABLE_BZIP2=ON -DFT_REQUIRE_ZLIB=ON -DFT_REQUIRE_PNG=ON; }
harfbuzz() { cmake_lib harfbuzz -DCMAKE_CXX_FLAGS="-isystem $ICU/include" -DHB_HAVE_FREETYPE=ON -DHB_HAVE_ICU=ON -DHB_BUILD_SUBSET=OFF -DICU_ROOT="$ICU"; }
# Without ICU: WebKit decodes text itself and hands libxml2 UTF-8 or UTF-16.
libxml2() { cmake_lib libxml2 -DLIBXML2_WITH_PYTHON=OFF -DLIBXML2_WITH_TESTS=OFF -DLIBXML2_WITH_PROGRAMS=OFF -DLIBXML2_WITH_ICONV=OFF -DLIBXML2_WITH_ICU=OFF -DLIBXML2_WITH_ZLIB=OFF; }
sqlite() {
  mkdir -p "$SRC/build-sqlite"
  "$R/tools/webkit/rustos-cc" -O2 -w -ffunction-sections -fdata-sections -DSQLITE_THREADSAFE=1 -DSQLITE_OMIT_LOAD_EXTENSION \
    -DSQLITE_ENABLE_FTS5 -DHAVE_USLEEP=1 -c "$SRC/sqlite/sqlite3.c" -o "$SRC/build-sqlite/sqlite3.o"
  rm -f "$OUT/lib/libsqlite3.a"
  llvm-ar rcs "$OUT/lib/libsqlite3.a" "$SRC/build-sqlite/sqlite3.o"
  cp "$SRC/sqlite/sqlite3.h" "$SRC/sqlite/sqlite3ext.h" "$OUT/include/"
}

# meson_lib NAME ARGS...: the same with Meson. Meson looks for what it depends on with pkg-config,
# and only in our prefix.
meson_lib() {
  local name=$1; shift
  local cross=$R/target/webkit/rustos.meson
  cat > "$cross" <<CROSS
[binaries]
c = '$R/tools/webkit/rustos-cc'
cpp = '$R/tools/webkit/rustos-c++'
ar = '/usr/local/bin/llvm-ar'
ranlib = '/usr/local/bin/llvm-ranlib'
strip = '/usr/local/bin/llvm-strip'
pkg-config = 'pkg-config'
[properties]
needs_exe_wrapper = true
pkg_config_libdir = '$OUT/lib/pkgconfig'
[built-in options]
c_args = ['-ffunction-sections', '-fdata-sections', '-isystem', '$ICU/include']
[host_machine]
system = 'rustos'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'
CROSS
  [ -f "$SRC/build-$name/build.ninja" ] || meson setup "$SRC/build-$name" "$SRC/$name" --cross-file "$cross" \
    --prefix "$OUT" --libdir lib --buildtype release --default-library static -Dprefer_static=true "$@"
  ninja -C "$SRC/build-$name" -j"${JOBS:-7}"
  # Fontconfig installs into /etc as well; collect that under the prefix.
  rm -rf "$SRC/destdir-$name"
  meson install -C "$SRC/build-$name" --no-rebuild --destdir "$SRC/destdir-$name" >/dev/null
  cp -a "$SRC/destdir-$name$OUT/." "$OUT/"
  if [ -d "$SRC/destdir-$name/etc" ]; then mkdir -p "$OUT/etc" && cp -a "$SRC/destdir-$name/etc/." "$OUT/etc/"; fi
}

openssl() {
  mkdir -p "$SRC/build-openssl"
  (cd "$SRC/build-openssl"
   [ -f Makefile ] || CC="$R/tools/webkit/rustos-cc" AR=llvm-ar RANLIB=llvm-ranlib "$SRC/openssl/Configure" linux-x86_64 \
     no-shared no-dso no-module no-async no-tests no-docs no-apps no-afalgeng no-ktls no-secure-memory no-ui-console \
     --prefix="$OUT" --libdir=lib --openssldir=/etc/ssl --with-rand-seed=devrandom -ffunction-sections -fdata-sections
   make -s -j"${JOBS:-7}" build_libs
   make -s install_dev)
}
brotli() { cmake_lib brotli -DBROTLI_DISABLE_TESTS=ON -DBROTLI_BUILD_TOOLS=OFF; }
nghttp2() { cmake_lib nghttp2 -DENABLE_LIB_ONLY=ON -DBUILD_STATIC_LIBS=ON -DENABLE_DOC=OFF; }
libpsl() { meson_lib libpsl -Druntime=no -Dbuiltin=true -Dtests=false; }
curl() {
  cmake_lib curl -DBUILD_CURL_EXE=OFF -DBUILD_STATIC_LIBS=ON -DBUILD_TESTING=OFF -DBUILD_LIBCURL_DOCS=OFF -DENABLE_CURL_MANUAL=OFF \
    -DHTTP_ONLY=ON -DCURL_USE_OPENSSL=ON -DUSE_NGHTTP2=ON -DCURL_BROTLI=ON -DCURL_ZLIB=ON -DCURL_ZSTD=OFF \
    -DCURL_USE_LIBPSL=OFF -DCURL_USE_LIBSSH2=OFF -DUSE_LIBIDN2=OFF -DENABLE_IPV6=OFF -DENABLE_UNIX_SOCKETS=OFF \
    -DCURL_CA_BUNDLE=/etc/ssl/certs/ca-certificates.crt -DCURL_CA_PATH=none
}
pixman() { meson_lib pixman -Dtests=disabled -Ddemos=disabled -Dgtk=disabled -Dlibpng=disabled -Dopenmp=disabled; }
fontconfig() {
  meson_lib fontconfig -Dxml-backend=libxml2 -Ddoc=disabled -Dnls=disabled -Dtests=disabled -Dtools=disabled \
    -Dcache-build=disabled -Ddefault-fonts-dirs=/usr/share/fonts -Dadditional-fonts-dirs=no \
    --sysconfdir=/etc --localstatedir=/var
}
cairo() {
  meson_lib cairo -Dtests=disabled -Dfreetype=enabled -Dfontconfig=enabled -Dpng=enabled -Dzlib=enabled -Dxlib=disabled \
    -Dxcb=disabled -Dtee=disabled -Dglib=disabled -Dspectre=disabled -Dsymbol-lookup=disabled
}

ALL=(zlib libpng libjpeg-turbo libwebp brotli freetype harfbuzz libxml2 sqlite
  openssl nghttp2 libpsl curl pixman fontconfig cairo)
[ $# -gt 0 ] && ALL=("$@")
for lib in "${ALL[@]}"; do
  echo "=== $lib"
  "$lib"
done
# The smoke test (`cargo xtask webkit-deps-test`).
"$R/tools/webkit/rustos-c++" -std=c++20 -O1 -I"$OUT/include" -I"$OUT/include/freetype2" -I"$OUT/include/harfbuzz" \
  -I"$OUT/include/libxml2" -I"$OUT/include/cairo" -isystem "$ICU/include" -DLIBXML_STATIC -DCURL_STATICLIB tools/webkit/tests/deps-test.cpp -o "$R/target/webkit/deps-test" \
  -L"$OUT/lib" -L"$ICU/lib" -lcairo -lpixman-1 -lfontconfig -lcurl -lssl -lcrypto -lnghttp2 -lbrotlidec -lbrotlicommon -lpsl \
  -lharfbuzz-icu -lharfbuzz -lfreetype -ljpeg -lwebp -lsharpyuv -lpng16 -lxml2 -lsqlite3 -lz -licui18n -licuuc -licudata
llvm-strip "$R/target/webkit/deps-test"
ls -l "$OUT/lib" "$R/target/webkit/deps-test"
