#!/bin/bash
# ICU for the WebKit port, as static libraries in target/webkit/icu-out (docs/BROWSER.md).
# Run in the build container. No host tools are needed: the sources are compiled directly and the
# prebuilt little-endian data file of the release is linked in as the `icudtNN_dat` symbol.
set -e
cd "$(dirname "$0")/../.."
R=$PWD
SRC=$R/target/webkit/icu/source
OUT=$R/target/webkit/icu-out
[ -d "$SRC" ] || { echo "unpack icu into target/webkit/icu first" >&2; exit 1; }
rm -rf "$OUT"; mkdir -p "$OUT/lib" "$OUT/include/unicode" "$OUT/obj/common" "$OUT/obj/i18n"
CXX=$R/tools/webkit/rustos-c++ CC=$R/tools/webkit/rustos-cc
DEFS="-DU_STATIC_IMPLEMENTATION -DU_ENABLE_DYLOAD=0 -DU_HAVE_STD_ATOMICS=1 -DU_HAVE_PLUGINS=0
  -DU_CHARSET_IS_UTF8=1"
compile() { # dir define
  ls "$SRC/$1"/*.cpp "$SRC/$1"/*.c 2>/dev/null | xargs -P "${JOBS:-7}" -I{} sh -c '
    s={}; o='"$OUT/obj/$1"'/$(basename "$s").o
    case $s in *.c) cc="'"$CC"' -std=c11";; *) cc="'"$CXX"' -std=c++17 -fno-exceptions";; esac
    $cc -O2 -w -ffunction-sections -fdata-sections '"$(echo $DEFS) $2"' -I'"$SRC/common"' -I'"$SRC/i18n"' -c "$s" -o "$o"'
}
compile common -DU_COMMON_IMPLEMENTATION
compile i18n -DU_I18N_IMPLEMENTATION
DAT=$(ls "$SRC"/data/in/icudt*l.dat)
NAME=$(basename "$DAT" .dat); NAME=${NAME%l}
printf '.section .rodata.%s,"a"\n.globl %s_dat\n.p2align 4\n%s_dat:\n.incbin "%s"\n' "$NAME" "$NAME" "$NAME" "$DAT" > "$OUT/obj/data.S"
$CC -c "$OUT/obj/data.S" -o "$OUT/obj/data.o"
llvm-ar rcs "$OUT/lib/libicuuc.a" "$OUT"/obj/common/*.o
llvm-ar rcs "$OUT/lib/libicui18n.a" "$OUT"/obj/i18n/*.o
llvm-ar rcs "$OUT/lib/libicudata.a" "$OUT/obj/data.o"
cp "$SRC"/common/unicode/*.h "$SRC"/i18n/unicode/*.h "$OUT/include/unicode/"
echo "ICU in $OUT"
