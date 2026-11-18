#!/bin/sh
# Downloads the pinned third-party sources the RADE WebAssembly build needs
# into third_party/ (gitignored), checking each download's SHA-256:
#
#   rade_c  https://github.com/freedv/rade_c   BSD-2-Clause  (RADE V1/V2 C port, model weights as C)
#   opus    https://github.com/xiph/opus       BSD-3-Clause  (FARGAN vocoder, LPCNet feature extractor)
#   opus_data (media.xiph.org)                 BSD-3-Clause  (FARGAN / PitchDNN weights as C)
#
# The pins match rade_c's own build (cmake/BuildOpus.cmake: OPUS_URL, and
# opus's autogen.sh: the model hash). rade_c's src/opus-nnet.{c,h}.diff is
# applied to opus, as rade_c's build does, and csrc/opus-vec-wasm.diff (wasm
# SIMD for opus's int8 matrix products). Re-running is a no-op while
# third_party/.complete matches the pins. Needs curl, tar, unzip, patch,
# sha256sum.
#
# Usage: fetch-sources.sh [DOWNLOAD_CACHE_DIR]
# (without one, the ~270 MB of downloads are deleted once unpacked)
set -eu

RADE_C_COMMIT=be66f3927eaf872a2fa2ebb4fa08f937d8bd2bce
RADE_C_SHA256=79009a509dbd72303089ae1a7e77b82d5802d9c102e0064af028f919c592c8ab
OPUS_COMMIT=940d4e5af64351ca8ba8390df3f555484c567fbb
OPUS_SHA256=20e37f9079ac2b80e3235cd8ce2547829e147bf44a2f5dd28a888fa3e9c24341
OPUS_DATA_SHA256=4ed9445b96698bad25d852e912b41495ddfa30c8dbc8a55f9cde5826ed793453

here=$(cd "$(dirname "$0")" && pwd)
tp="$here/third_party"
stamp="$RADE_C_COMMIT $OPUS_COMMIT $OPUS_DATA_SHA256 $(sha256sum "$here/csrc/opus-vec-wasm.diff" | cut -c1-16)"
[ -f "$tp/.complete" ] && [ "$(cat "$tp/.complete")" = "$stamp" ] && exit 0
cache=${1:-"$tp/downloads"}
keep=${1:+yes}
mkdir -p "$tp" "$cache"

fetch() { # url file sha256
    if [ ! -f "$cache/$2" ] || [ "$(sha256sum "$cache/$2" | cut -d' ' -f1)" != "$3" ]; then
        echo "downloading $1" >&2
        curl -fsSL -o "$cache/$2.part" "$1"
        mv "$cache/$2.part" "$cache/$2"
    fi
    got=$(sha256sum "$cache/$2" | cut -d' ' -f1)
    if [ "$got" != "$3" ]; then
        echo "checksum mismatch for $2: $got (want $3)" >&2
        exit 1
    fi
}

fetch "https://github.com/freedv/rade_c/archive/$RADE_C_COMMIT.tar.gz" "rade_c-$RADE_C_COMMIT.tar.gz" "$RADE_C_SHA256"
fetch "https://github.com/xiph/opus/archive/$OPUS_COMMIT.zip" "opus-$OPUS_COMMIT.zip" "$OPUS_SHA256"
fetch "https://media.xiph.org/opus/models/opus_data-$OPUS_DATA_SHA256.tar.gz" "opus_data-$OPUS_DATA_SHA256.tar.gz" "$OPUS_DATA_SHA256"

rm -rf "$tp/rade_c" "$tp/opus"
# rade_c: the library sources, licence and a few speech samples for the tests
tar -xzf "$cache/rade_c-$RADE_C_COMMIT.tar.gz" -C "$tp" \
    "rade_c-$RADE_C_COMMIT/src" "rade_c-$RADE_C_COMMIT/LICENSE" "rade_c-$RADE_C_COMMIT/README.md" \
    "rade_c-$RADE_C_COMMIT/wav/brian_g8sez.wav" "rade_c-$RADE_C_COMMIT/wav/peter.wav" \
    "rade_c-$RADE_C_COMMIT/wav/all.wav"
mv "$tp/rade_c-$RADE_C_COMMIT" "$tp/rade_c"
# the V2 weights are not used (V1 only) and are 63 MB of C source
rm -f "$tp/rade_c/src/rade_enc_v2_data.c" "$tp/rade_c/src/rade_dec_v2_data.c"

(cd "$tp" && unzip -q "$cache/opus-$OPUS_COMMIT.zip" && mv "opus-$OPUS_COMMIT" opus)
# opus_data: only the generated C weight tables (not the .pth checkpoints)
tar -xzf "$cache/opus_data-$OPUS_DATA_SHA256.tar.gz" -C "$tp/opus" --wildcards 'dnn/*.c' 'dnn/*.h'
(cd "$tp/opus" && patch -s dnn/nnet.h < "$tp/rade_c/src/opus-nnet.h.diff" && patch -s dnn/nnet.c < "$tp/rade_c/src/opus-nnet.c.diff" \
    && patch -s -p1 < "$here/csrc/opus-vec-wasm.diff")

# only the weight tables this build uses (the others are ~85 MB of C)
for f in lace nolace bbwenet lossgen dred_rdovae_enc dred_rdovae_dec dred_rdovae_stats plc; do
    rm -f "$tp/opus/dnn/${f}_data.c"
done
rm -rf "$tp/opus/doc" "$tp/opus/tests" "$tp/opus/training" "$tp/opus/dnn/torch"
echo "$stamp" > "$tp/.complete"
[ -n "$keep" ] || rm -rf "$tp/downloads"
du -sh "$tp/rade_c" "$tp/opus" >&2
