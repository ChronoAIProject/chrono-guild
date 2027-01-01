#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
commit=${GITHUB_SHA:-$(git rev-parse HEAD)}
if [ "${1:-}" = --check ]; then
    image=${2:?supply the built image}
else
    image=${1:-chrono-guild-builder:local}
    docker build -f Dockerfile.builder --build-arg "GUILD_COMMIT=$commit" -t "$image" .
fi
case $(docker image inspect -f '{{.Os}}/{{.Architecture}} {{.Config.User}}' "$image") in
    "linux/arm64 56419:56419"|"linux/amd64 56419:56419") ;;
    *) echo "unexpected builder platform or user" >&2; exit 1 ;;
esac
docker run --rm --network none --read-only --cap-drop ALL --entrypoint sh "$image" -ec '
    for name in program.txt COPYRIGHT.html COPYRIGHT-library.html verus z3; do test -s "/licenses/$name"; done
    grep -q seccompiler /licenses/program.txt
'
mkdir -p target
python3 -u scripts/check_builder.py "$image" "$commit"
