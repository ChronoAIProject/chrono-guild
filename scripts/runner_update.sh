#!/bin/sh
# Updates a published runner to the one of this checkout while it works, and goes back. For Linux and macOS.
# It needs MongoDB and Valkey, as the other tests of the service do.
set -eu
cd "$(dirname "$0")/.."
# Any published version will do. The newest one is what people update from, so change it after a release.
tag=v1.0.0-draft.7
case "$(uname -s)-$(uname -m)" in
Linux-x86_64) name=linux-x86_64 sum=8a95865efcdea2093f5a917d5335b32c1e368d413d87b0e78a8d3b71cb85f161 ;;
Linux-aarch64) name=linux-arm64 sum=58ba52427300ca70971be041733aca8823eb8cfed01570ed28be637735c1742e ;;
Darwin-arm64) name=macos-arm64 sum=c92232ce0020fc995c51d4259f11169fcde50e006c755fd8c7a79fe5927283bf ;;
*) echo "there is no published runner for this machine in this script" >&2 && exit 1 ;;
esac
folder=$(mktemp -d)
trap 'rm -rf "$folder"' EXIT
name=guild-runner-$tag-$name
curl -fsSL --retry 5 --retry-all-errors -o "$folder/runner.tar.gz" \
	"https://github.com/ChronoAIProject/chrono-guild/releases/download/$tag/$name.tar.gz"
echo "$sum  $folder/runner.tar.gz" | shasum -a 256 -c -
tar -xzf "$folder/runner.tar.gz" -C "$folder"
old=$folder/$name/guild-runner
"$old" --version
cargo build -q --locked --workspace --all-features --bins
new=${CARGO_TARGET_DIR:-$PWD/target}/debug/guild-runner
"$new" --version
for order in "$old $new" "$new $old"; do
	GUILD_TEST_RUNNER_FIRST=${order% *} GUILD_TEST_RUNNER_THEN=${order#* } \
		cargo test --locked -p guild-service --all-features --test runner an_update_keeps
done
