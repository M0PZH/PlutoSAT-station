#!/bin/sh
# Host reference build of the RADE wrapper (same sources and config.h as the
# WebAssembly module, generic C: the x86 SIMD paths of opus are off) and its
# round-trip test: build-native.sh [OUT_DIR] -> OUT_DIR/rade_native_test.
# Needs ../fetch-sources.sh to have run. Include order as in build.rs: rade_c
# has its own kiss_fft.h, so opus files must not see rade_c/src first.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
tp="$here/../third_party"
out=${1:-"$here/../target-native"}
mkdir -p "$out/obj"
opus_inc="-I$tp/opus/dnn -I$tp/opus/celt -I$tp/opus/silk -I$tp/opus/include -I$tp/opus"
cflags="-O2 -g -std=gnu11 -ffp-contract=off -U__SSE2__ -U__AVX__ -DHAVE_CONFIG_H -w -I$here/include"
objs=""
for s in $(grep -v '^#' "$here/sources.txt"); do
    o="$out/obj/$(echo "$s" | tr / _).o"
    case "$s" in
        opus/*) inc="$opus_inc" ;;
        *) inc="-I$here -I$tp/rade_c/src $opus_inc" ;;
    esac
    if [ ! -f "$o" ] || [ "$tp/$s" -nt "$o" ]; then
        ${CC:-gcc} $cflags $inc -c -o "$o" "$tp/$s" &
    fi
    objs="$objs $o"
done
wait
${CC:-gcc} $cflags -I"$here" -I"$tp/rade_c/src" $opus_inc -o "$out/rade_native_test" \
    "$here/rade_native_test.c" "$here/rade_wasm.c" "$here/rade_v2_stub.c" $objs -lm
echo "$out/rade_native_test"
