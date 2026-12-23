#!/bin/sh
# Starts the mock and runs every conformance check against it.
set -eu
cd "$(dirname "$0")/.."
cargo build -q --locked -p guild-service -p guild-conformance
port=${GUILD_TEST_CONFORMANCE_PORT:-28289}
target=${CARGO_TARGET_DIR:-target}/debug
GUILD_LOG=warn "$target/guild" mock --listen 127.0.0.1:$port &
mock=$!
trap 'kill $mock 2>/dev/null || true' EXIT
for _ in 1 2 3 4 5 6 7 8 9 10; do
	curl -fsS http://127.0.0.1:$port/readyz >/dev/null 2>&1 && break
	sleep 0.5
done
# Another process on this port would be tested instead.
kill -0 $mock 2>/dev/null || { echo "the mock did not start" >&2; exit 1; }
"$target/guild-conformance" --url http://127.0.0.1:$port "$@"
