#!/bin/sh
# Builds the mock for this kind of machine, checks it and packs it for people without Rust: mock-archive.sh <folder>
# On Linux the program is static, so it needs nothing from the distribution. That build needs musl-gcc.
set -eu
cd "$(dirname "$0")/.."
out=${1:?name a folder for the archive}
case "$(uname -s) $(uname -m)" in
"Linux x86_64") machine=linux-x86_64 target=x86_64-unknown-linux-musl ;;
"Linux aarch64") machine=linux-arm64 target=aarch64-unknown-linux-musl ;;
"Darwin arm64") machine=macos-arm64 target=aarch64-apple-darwin ;;
*) echo "there is no archive for this machine" >&2; exit 2 ;;
esac
version=$(python3 -c 'import json; print(json.load(open("spec/openapi.json"))["info"]["version"])')
commit=${GITHUB_SHA:-$(git rev-parse HEAD)}

rustup target add $target
GUILD_COMMIT=$commit CARGO_PROFILE_RELEASE_STRIP=symbols \
	cargo build -q --release --locked --target $target -p guild-service -p guild-conformance
programs=${CARGO_TARGET_DIR:-target}/$target/release
GUILD_PROGRAMS=$programs GUILD_EXPECTED="$version $commit" scripts/conformance.sh

folder=guild-mock-v$version-$machine
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$out" "$work/$folder"
cp "$programs/guild" LICENSE "$work/$folder/"
python3 scripts/licenses.py guild-service $target >"$work/$folder/THIRD-PARTY-LICENSES.txt"
if [ "$(uname -s)" = Linux ]; then
	# An image with this one file and nothing else is older than every distribution.
	empty=$(tar -c -C "$work/$folder" guild | docker import - guild-mock-alone)
	docker run --rm --network none "$empty" /guild --version
	docker rmi "$empty" >/dev/null
fi
# Without the second entry that macOS adds for each file.
COPYFILE_DISABLE=1 tar -czf "$out/$folder.tar.gz" -C "$work" "$folder"
ls -lh "$out/$folder.tar.gz"
