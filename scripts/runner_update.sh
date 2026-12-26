#!/bin/sh
# Updates a published runner to the one of this checkout while it works, and goes back. For Linux and macOS.
# It needs MongoDB and Valkey, as the other tests of the service do.
set -eu
cd "$(dirname "$0")/.."
# Any published version will do. The newest one is what people update from, so change it after a release.
tag=v1.0.0-draft.8
case "$(uname -s)-$(uname -m)" in
Linux-x86_64) name=linux-x86_64 sum=32bf51b9c3b839f320e395a9215f5471232092da28707b6b063efb8ba3c78df4 ;;
Linux-aarch64) name=linux-arm64 sum=799c9b34a08d6f0a5d9be5e607a58e40914ed1056a42dac407ab734d52cb0b68 ;;
Darwin-arm64) name=macos-arm64 sum=f8565d45e45369a5c60fb2b4160c02921316c1a3861ab06a48af1c1a56b8731c ;;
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
