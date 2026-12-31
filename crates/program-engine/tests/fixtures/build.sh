#!/bin/sh
# Rebuild the standalone guest with the repository toolchain and compare every byte.
set -eu
cd "$(dirname "$0")"
out=../../../../target/program-engine-fixture
mkdir -p "$out"
rustc --crate-type cdylib --edition=2024 --target wasm32-unknown-unknown \
    -C opt-level=s -C panic=abort -C overflow-checks=yes \
    -C strip=symbols -C codegen-units=1 \
    -C link-arg=--max-memory=16777216 -C link-arg=-zstack-size=524288 \
    --remap-path-prefix=.=src adapter.rs -o "$out/fold.wasm"
cmp fold.wasm "$out/fold.wasm"
