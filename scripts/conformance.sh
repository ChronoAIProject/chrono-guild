#!/bin/sh
# Starts the mock and runs every conformance check against it. With GUILD_PROGRAMS it builds nothing and takes the
# two programs from that folder, and with GUILD_EXPECTED the mock must be of that contract and commit.
set -eu
cd "$(dirname "$0")/.."
[ -n "${GUILD_PROGRAMS:-}" ] || cargo build -q --locked -p guild-service -p guild-conformance
port=${GUILD_TEST_CONFORMANCE_PORT:-28289}
programs=${GUILD_PROGRAMS:-${CARGO_TARGET_DIR:-target}/debug}
GUILD_LOG=warn "$programs/guild" mock --listen 127.0.0.1:$port &
mock=$!
trap 'kill $mock 2>/dev/null || true' EXIT
for _ in 1 2 3 4 5 6 7 8 9 10; do
	curl -fsS http://127.0.0.1:$port/readyz >/dev/null 2>&1 && break
	sleep 0.5
done
# Another process on this port would be tested instead.
kill -0 $mock 2>/dev/null || { echo "the mock did not start" >&2; exit 1; }
curl -fsSi http://127.0.0.1:$port/readyz | grep -iF "x-guild-version: ${GUILD_EXPECTED:-}" ||
	{ echo "the mock is not of the contract and commit ${GUILD_EXPECTED:-}" >&2; exit 1; }
"$programs/guild-conformance" --url http://127.0.0.1:$port "$@"
