#!/bin/sh
# The CI rust job runs this script. --write formats and regenerates spec/ first.
set -eu
cd "$(dirname "$0")/.."
if [ "${1:-}" = "--write" ]; then
	cargo fmt --all
	cargo run -q -p guild-contract --features spec --bin spec
fi
scripts/dev-tls.sh
docker compose up -d --wait
cargo fmt --all --check
cargo clippy -q --workspace --all-targets --all-features --locked -- -D warnings
cargo test -q --workspace --all-features --locked
cargo run -q --locked -p guild-contract --features spec --bin spec -- --check
echo "all checks passed"
