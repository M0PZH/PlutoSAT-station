#!/bin/sh
# Builds plutosat_rade.wasm (RADE V1 + FARGAN, no wasm-bindgen) into this
# directory. Needs the C sources (../fetch-sources.sh, run here if missing),
# clang (clang-18 or RADE_CC) with the wasm32 target, llvm-ar, and
#   rustup target add wasm32-unknown-unknown   (once)
set -e
here=$(cd "$(dirname "$0")" && pwd)
sh "$here/../fetch-sources.sh"
cd "$here/../../.."
cargo rustc --release --target wasm32-unknown-unknown -p plutosat-rade --lib --crate-type cdylib
cp target/wasm32-unknown-unknown/release/plutosat_rade.wasm crates/plutosat-rade/js/
ls -l crates/plutosat-rade/js/plutosat_rade.wasm
