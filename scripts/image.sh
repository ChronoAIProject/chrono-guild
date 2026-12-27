#!/bin/sh
# Builds the image and checks what a deployment relies on. Needs Docker.
set -eu
cd "$(dirname "$0")/.."
commit=${GITHUB_SHA:-$(git rev-parse HEAD)}
if [ "${1:-}" = --check ]; then
	image=${2:?supply the built image}
else
	image=${1:-chrono-guild:local}
	docker build -q --platform linux/amd64 --build-arg "GUILD_COMMIT=$commit" -t "$image" . >/dev/null
fi
fail() { echo "$1" >&2; exit 1; }

[ "$(docker image inspect -f '{{.Os}}/{{.Architecture}} {{.Config.User}}' "$image")" = "linux/amd64 65532:65532" ] ||
	fail "the image has another platform or user"
docker run --rm --platform linux/amd64 "$image" --help | grep -q "^  serve" || fail "there is no serve command"
if docker run --rm --platform linux/amd64 "$image" mock >/dev/null 2>&1; then fail "the image can start the mock"; fi
tmp=$(mktemp -d)
name=chrono-guild-image-check-$$
trap 'docker rm -f "$name" >/dev/null 2>&1 || true; docker compose -p "$name" down -v; rm -rf "$tmp"' EXIT
made=$(docker create --platform linux/amd64 "$image")
docker cp -q "$made:/guild" "$tmp/guild"
docker cp -q "$made:/licenses" "$tmp"
docker cp -q "$made:/board/licenses.md" "$tmp/licenses"
docker rm "$made" >/dev/null
if grep -aqE 'dev-(person|service)-' "$tmp/guild"; then fail "the program holds the development sign-in"; fi
while read -r file package; do
	grep -q "^$package" "$tmp/licenses/$file" || fail "the licence of $package is not in the image"
done <<'LIST'
program.txt mongodb
program.txt nyxid-client
licenses.md ## react
licenses.md ## tailwindcss
rust-library.html <h1>Copyright notices for The Rust Standard Library
LIST
if docker run --rm --platform linux/amd64 "$image" >/dev/null 2>&1; then fail "it started without settings"; fi

# It shares Valkey's network, because Valkey's certificate is for localhost. NyxID is not there.
# Guild ends when the database is silent for 5 seconds at its start, and a deployment starts it again.
scripts/dev-tls.sh
docker compose -p "$name" -f compose.yaml -f - up -d --wait <<'YAML'
services:
  mongodb:
    ports: !reset []
  valkey:
    ports: !reset []
YAML
valkey=$(docker compose -p "$name" ps -q valkey)
docker run -d --name "$name" --platform linux/amd64 --network "container:$valkey" --restart on-failure:5 \
	--read-only --cap-drop ALL --memory 512m \
	-e GUILD_MONGODB_URL='mongodb://mongodb:'"${GUILD_TEST_MONGODB_PORT:-28200}"'/image_check?directConnection=true' \
	-e GUILD_VALKEY_URL=rediss://localhost:"${GUILD_TEST_VALKEY_PORT:-28201}" -e GUILD_VALKEY_USER=guild -e GUILD_VALKEY_PASSWORD=development \
	-e GUILD_VALKEY_CA="$(docker exec "$valkey" cat /tls/ca.crt)" -e GUILD_ENVIRONMENT=image-check \
	-e GUILD_MASTER_KEYS="1:$(head -c 32 /dev/zero | base64)" \
	-e GUILD_NYXID_URL=https://nyxid.invalid -e GUILD_NYXID_SERVICE_ID=guild \
	-e GUILD_NYXID_ASSERTION_AUDIENCE=https://guild.invalid \
	-e GUILD_NYXID_CLIENTS=board -e GUILD_NYXID_PEOPLE_CLIENTS=board \
	-e GUILD_BOARD_URL=https://guild.invalid -e GUILD_BOARD_CLIENT_ID=board \
	-e GUILD_NYXID_CLIENT_ID=guild -e GUILD_NYXID_CLIENT_SECRET=none "$image" >/dev/null
get() {
	docker exec "$valkey" bash -c \
		'exec 3<>/dev/tcp/localhost/$0; printf "GET $1 HTTP/1.1\r\nHost: guild\r\nConnection: close\r\n\r\n" >&3; cat <&3' "$1" "$2"
}
# NyxID is not there, so it takes calls after a short wait and says that something is wrong.
for _ in $(seq 60); do
	get 8080 /readyz 2>/dev/null | grep -q '"degraded"' && ready=yes && break
	sleep 1
done
[ "${ready:-}" ] || { docker compose -p "$name" logs --tail 80 mongodb >&2; docker logs $name >&2; fail "it did not become ready"; }
starts=$(docker inspect -f '{{.RestartCount}}' $name)
[ "$starts" = 0 ] || { docker logs $name >&2; echo "it was started again $starts times" >&2; }
contract=$(python3 -c 'import json; print(json.load(open("spec/openapi.json"))["info"]["version"])')
get 8080 /readyz | grep -iF "x-guild-version: $contract $commit" || fail "unexpected contract or commit"
get 8080 /v1/me | grep -q "^HTTP/1.1 401" || fail "/v1/me did not require a token"
get 8080 /index.html | grep -q 'id="root"' || fail "the web board is not there"
get 8080 /auth/sign-in | grep -qi "^location: https://nyxid.invalid/oauth/authorize?" || fail "the web board has no sign-in"
get 8080 /healthz | grep -q "^HTTP/1.1 20" || fail "/healthz does not answer"
get 9090 /metrics | grep -q "^guild_valkey_up 1" || { get 9090 /metrics >&2; fail "/metrics does not answer"; }
get 8080 /metrics | grep -q "^HTTP/1.1 404" || fail "/metrics is on the public port"
echo "memory: $(docker stats --no-stream --format '{{.MemUsage}}' $name)"
docker stop -t 20 $name >/dev/null
[ "$(docker inspect -f '{{.State.ExitCode}}' $name)" = 0 ] || fail "it did not stop by itself"
echo "the image is as expected"
