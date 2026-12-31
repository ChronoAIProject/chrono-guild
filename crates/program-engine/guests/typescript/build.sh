#!/bin/sh
# Use the workspace toolchain and its wasm32-unknown-unknown standard library.
set -eu
cd "$(dirname "$0")"
# Rust host code generation affects the order of Wasm functions.
if ! rustc -vV | grep -qx "host: x86_64-unknown-linux-gnu"; then
    echo "Rebuild strip.wasm on x86_64-unknown-linux-gnu with the repository toolchain." >&2
    exit 1
fi
root=$(cd ../../../.. && pwd)
out="$root/target/program-engine-strip"
export CARGO_TARGET_DIR="$out"
export CARGO_ENCODED_RUSTFLAGS="$(printf '%s\037%s\037%s\037%s' \
    "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}/registry/src=registry" \
    "--remap-path-prefix=$root=src" \
    "-Clink-arg=--max-memory=67108864" "-Clink-arg=-zstack-size=1048576")"
cargo build --release --locked --target wasm32-unknown-unknown
cp "$out/wasm32-unknown-unknown/release/strip.wasm" ../strip.wasm
python3 ../meter.py ../strip.wasm ../strip.wasm
chmod 644 ../strip.wasm
