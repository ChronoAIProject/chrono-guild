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
built=$(cargo test --workspace --all-features --locked --no-run 2>&1) || { echo "$built" >&2; exit 1; }
# The suites wait more than they compute, so two run at a time. Each prints its output when it is done.
echo "$built" | sed -n 's|^ *Executable tests/\(.*\)\.rs (\(.*\))$|\1 \2|p' | xargs -P 2 -n 2 scripts/suite.sh
cargo test -q --workspace --all-features --locked --lib --bins
cargo test -q --workspace --all-features --locked --doc
cargo run -q --locked -p guild-contract --features spec --bin spec -- --check
echo "all checks passed"
