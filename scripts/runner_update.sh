#!/bin/sh
# Updates a published runner to the one of this checkout while it works, and goes back. For Linux and macOS.
# It needs MongoDB and Valkey, as the other tests of the service do.
set -eu
cd "$(dirname "$0")/.."
# Any published version will do. The newest one is what people update from, so change it after a release.
tag=v1.0.0-draft.10
case "$(uname -s)-$(uname -m)" in
Linux-x86_64) name=linux-x86_64 sum=4e29a78427cf65c3d280cb147eaaae20540868b58b89f6f692fde19f67d225dc ;;
Linux-aarch64) name=linux-arm64 sum=7fb9fdd97dd8f68c0e8f57ecb2116c9329a93bc3fb60697fdfdb44eaabf95fa5 ;;
Darwin-arm64) name=macos-arm64 sum=6eb07eb2bed51e13b6de000eb2922003027454bd6ba256b2d77eb48fb927084b ;;
Darwin-x86_64) name=macos-x86_64 sum=97ee11ee59f7a758f81a7947a3680716259de65c4d94f1292bb7b8bfbb21c89e ;;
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
