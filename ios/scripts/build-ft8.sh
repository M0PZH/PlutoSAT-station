#!/bin/sh
# The FT8 crate has no dependencies. Compile it directly to avoid resolving the
# Linux daemon's Cargo workspace dependencies in an otherwise offline iOS build.
set -eu
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"
for build_arch in $ARCHS; do
case "${PLATFORM_NAME}:${build_arch}" in
  iphoneos:arm64) rust_target=aarch64-apple-ios ;;
  iphonesimulator:arm64) rust_target=aarch64-apple-ios-sim ;;
  iphonesimulator:x86_64) rust_target=x86_64-apple-ios ;;
  *) echo "Unsupported iOS platform/architecture" >&2; exit 1 ;;
esac
output_dir="$PROJECT_DIR/build/ft8/$PLATFORM_NAME/$build_arch"
mkdir -p "$output_dir"
source_dir="$PROJECT_DIR/../rust/crates/plutosat-ft8/src"
archive="$output_dir/libplutosat_ft8.a"
if [ ! -f "$archive" ] || [ -n "$(find "$source_dir" -name '*.rs' -newer "$archive" -print -quit)" ]; then
  rustc --edition 2021 --crate-name plutosat_ft8 --crate-type staticlib \
    --target "$rust_target" -C opt-level=3 -C panic=abort \
    "$source_dir/lib.rs" -o "$archive"
fi
done
