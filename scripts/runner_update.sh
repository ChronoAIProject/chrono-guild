#!/bin/sh
# Updates a published runner to the one of this checkout while it works, and goes back. For Linux and macOS.
# It needs MongoDB and Valkey, as the other tests of the service do.
set -eu
cd "$(dirname "$0")/.."
# Any published version will do. The newest one is what people update from, so change it after a release.
tag=v1.0.0-draft.9
case "$(uname -s)-$(uname -m)" in
Linux-x86_64) name=linux-x86_64 sum=fd237b3db1e756a3c29f34eb7455756d2bc1cf09823cb5a0482dfa43a47733f7 ;;
Linux-aarch64) name=linux-arm64 sum=9703e7e97a673dc416a39bf1a9f3a6d5dea5247155dc13a899dd79dae3bc35bb ;;
Darwin-arm64) name=macos-arm64 sum=f07426ec0ca83dfd16591082a18a9ec8ca399ffb2ba244e300b9e521243d458f ;;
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
