#!/bin/sh
# Builds the mock and the runner for this kind of machine, packs them for people without Rust, and checks what comes
# out of the archives: archives.sh <folder>. On Linux they are static, so they need nothing from the distribution.
# That build needs musl-gcc.
set -eu
cd "$(dirname "$0")/.."
out=${1:?name a folder for the archives}
case "$(uname -s) $(uname -m)" in
"Linux x86_64") machine=linux-x86_64 target=x86_64-unknown-linux-musl ;;
"Linux aarch64") machine=linux-arm64 target=aarch64-unknown-linux-musl ;;
"Darwin x86_64") machine=macos-x86_64 target=x86_64-apple-darwin ;;
"Darwin arm64") machine=macos-arm64 target=aarch64-apple-darwin ;;
*) echo "there is no archive for this machine" >&2; exit 2 ;;
esac
version=$(python3 -c 'import json; print(json.load(open("spec/openapi.json"))["info"]["version"])')
commit=${GITHUB_SHA:-$(git rev-parse HEAD)}

rustup target add $target
GUILD_COMMIT=$commit CARGO_PROFILE_RELEASE_STRIP=symbols \
	cargo build -q --release --locked --target $target -p guild-service -p guild-conformance -p guild-runner
programs=${CARGO_TARGET_DIR:-target}/$target/release

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$out" "$work/unpacked"
pack() { # <name of the archive> <package> <program>
	folder=$1-v$version-$machine
	mkdir "$work/$folder"
	cp "$programs/$3" LICENSE "$work/$folder/"
	python3 scripts/licenses.py "$2" $target >"$work/$folder/THIRD-PARTY-LICENSES.txt"
	cp "$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" "$work/$folder/RUST-LIBRARY-LICENSES.html"
	if [ "$(uname -s)" = Linux ]; then
		# An image with this one file and nothing else is older than every distribution.
		empty=$(tar -c -C "$work/$folder" "$3" | docker import - "$1-alone")
		docker run --rm --network none "$empty" "/$3" --version
		docker rmi "$empty" >/dev/null
	fi
	# Without the second entry that macOS adds for each file.
	COPYFILE_DISABLE=1 tar -czf "$out/$folder.tar.gz" -C "$work" "$folder"
	ls -lh "$out/$folder.tar.gz"
	tar -xzf "$out/$folder.tar.gz" -C "$work/unpacked" --strip-components 1 "$folder/$3"
}
pack guild-mock guild-service guild
pack guild-runner guild-runner guild-runner

unpacked=$work/unpacked
for program in guild guild-runner; do
	said=$("$unpacked/$program" --version)
	[ "$said" = "$program $version $commit" ] || { echo "$program says it is: $said" >&2; exit 1; }
done
GUILD_PROGRAMS=$unpacked python3 scripts/check_deployment.py --mock runner
cp "$programs/guild-conformance" "$unpacked/"
GUILD_PROGRAMS=$unpacked GUILD_EXPECTED="$version $commit" scripts/conformance.sh
