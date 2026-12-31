#!/bin/sh
# Run from a checkout with the pinned Rust toolchain and wasm32-unknown-unknown installed.
set -eu
cd "$(dirname "$0")"
out=../../../../target/contract-fixture
mkdir -p "$out"
compile() {
    rustc --edition=2024 --target wasm32-unknown-unknown -C opt-level=s -C panic=abort \
        -C overflow-checks=yes -C strip=symbols -C codegen-units=1 --remap-path-prefix=.=src "$@"
}
compile --crate-type rlib --crate-name kit ../../../guild-contract-kit/src/lib.rs -o "$out/libkit.rlib"
compile --crate-type cdylib --extern kit="$out/libkit.rlib" -C link-arg=--max-memory=16777216 \
    -C link-arg=-zstack-size=524288 guest.rs -o "$out/guest.wasm"
cmp guest.wasm "$out/guest.wasm"
shasum -a 256 -c guest.sha256
