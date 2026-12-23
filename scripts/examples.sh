#!/bin/sh
# Starts a mock and both example products, shares Ann's agents and says what to open. It stops with Ctrl-C.
set -eu
cd "$(dirname "$0")/.."
cargo build -q --locked -p guild-service -p guild-examples
port=${GUILD_EXAMPLES_PORT:-28290}
guild=http://127.0.0.1:$port
target=${CARGO_TARGET_DIR:-target}/debug
folder=$(mktemp -d)
# The mock believes every token of this form.
ann=dev-person-ann
trap 'kill $(jobs -p) 2>/dev/null || true; rm -rf "$folder"' EXIT
trap 'exit 0' INT TERM

GUILD_LOG=warn "$target/guild" mock --listen "127.0.0.1:$port" &
mock=$!

# ready <address>
ready() {
	for _ in $(seq 50); do
		curl -fs "$1" >/dev/null 2>&1 && return
		sleep 0.2
	done
	echo "nothing answers at $1" >&2
	exit 1
}

# ask <method> <address> <body>, as Ann
ask() {
	curl -fsS -X "$1" "$2" -d "$3" -H 'Content-Type: application/json' \
		-H "Authorization: Bearer $ann" -H "Idempotency-Key: $(uuidgen)"
}
# The first id in an answer that starts with these letters
id() { grep -o "\"$1_[0-9a-z]*\"" | head -1 | tr -d '"'; }

ready "$guild/readyz"
workspace=$(ask POST "$guild/v1/workspaces" \
	'{"owner":{"type":"person","id":"ann"},"name":"Website launch","key_prefix":"WL"}' | id wsp)
# Another process on this port would have answered instead.
kill -0 $mock 2>/dev/null || { echo "the mock did not start" >&2; exit 1; }

# product <name> <port>
product() {
	runtime=$(ask POST "$guild/v1/runtimes" \
		"{\"name\":\"$1\",\"principal\":\"svc-$1\",\"delivery\":{\"type\":\"stream\"}}" | id rtm)
	ask PUT "$guild/v1/workspaces/$workspace/runtimes/$runtime" \
		'{"scopes":["agents_manage","work_perform","work_create"]}' >/dev/null
	GUILD_TOKEN=dev-service-svc-$1 "$target/$1" --guild "$guild" --runtime "$runtime" \
		--listen "127.0.0.1:$2" --folder "$folder/$1" &
}
product assistant $((port + 1))
product hosted $((port + 2))
ready "http://127.0.0.1:$((port + 1))/ready"
ready "http://127.0.0.1:$((port + 2))/ready"
ask POST "http://127.0.0.1:$((port + 2))/shares" "{\"workspace_id\":\"$workspace\"}" >/dev/null

cat <<END

Open http://127.0.0.1:$((port + 1))
  Access token  $ann
  Workspace id  $workspace

Share the assistant, and ask it for something. Ctrl-C stops everything.
END
wait
