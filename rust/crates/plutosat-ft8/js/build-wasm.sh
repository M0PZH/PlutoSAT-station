#!/bin/sh
# Builds plutosat_ft8.wasm (no wasm-bindgen needed) into this directory.
#   rustup target add wasm32-unknown-unknown   (once)
set -e
cd "$(dirname "$0")/../../.."
cargo rustc --release --target wasm32-unknown-unknown -p plutosat-ft8 --lib --crate-type cdylib
cp target/wasm32-unknown-unknown/release/plutosat_ft8.wasm crates/plutosat-ft8/js/
ls -l crates/plutosat-ft8/js/plutosat_ft8.wasm
