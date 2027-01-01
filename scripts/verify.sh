#!/bin/sh
# Verus supplies its own vstd and Z3.
set -eu
cd "$(dirname "$0")/.."

version=0.2026.12.20.7c69201
case "$(uname -s)-$(uname -m)" in
	Linux-x86_64) platform=x86-linux; sum=eadaef1792343e7bb8c220d63411d228d898085f5a66bca79e15754cf443b365 ;;
	Linux-aarch64) platform=arm64-linux; sum=56a7e8e065e86b8fb0532f5543c7290061f8c86b0788d15df8b6a8b1f22bb8aa ;;
	Darwin-x86_64) platform=x86-macos; sum=0b9bceedafd35b5965216d9f4fa5e488e4e2fa2c9048e2c5293add2d9e68843a ;;
	Darwin-arm64) platform=arm64-macos; sum=2b4d17369c8e8e19d20455cda8ac057685c0f0735483ea964f99f4c7ba56627c ;;
	*) echo "Verus needs Linux or macOS on x86_64 or arm64" >&2; exit 1 ;;
esac

# Let rustup install the toolchain from rust-toolchain.toml on a fresh runner.
rustc --version
mkdir -p target
work=$(mktemp -d "${PROOF_REPORTS:-$PWD/target}/verus.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM
url=https://github.com/verus-lang/verus/releases/download/release/$version
curl --proto '=https' -fsSL --retry 3 "$url/verus-$version-$platform.zip" -o "$work/verus.zip" || exit 1
printf '%s  %s\n' "$sum" "$work/verus.zip" | shasum -a 256 -c -
unzip -q "$work/verus.zip" -d "$work"

if [ "${1:-}" = "--install-verus" ]; then
    # Use a new directory. The builder needs the whole release alongside the executable.
    mkdir "$2"
    mv "$work/verus-$platform" "$2/tools"
    echo "Verus $version installed in $2/tools"
    exit 0
fi

contracts=false
controls=false
for option in "$@"; do
	case "$option" in
		--contracts) contracts=true ;;
		--controls) controls=true ;;
		*) echo "unknown option: $option" >&2; exit 1 ;;
	esac
done
reports=$work
if "$controls"; then
	python3 scripts/openchrono.py "$work"
	reports=${PROOF_REPORTS:-$work}
	export VERUS="$work/verus-$platform/verus"
fi

verify_crate() {
	crate=$1
	echo "$crate"
	"$work/verus-$platform/verus" --crate-type lib --crate-name "$(echo "$crate" | tr - _)" --edition 2024 \
		--no-cheating --no-external-by-default --output-json "crates/$crate/src/lib.rs" >"$work/$crate.json"
	python3 scripts/check_proofs.py "$crate" "$work/$crate.json" >"$reports/$crate.inventory"
	cat "$reports/$crate.inventory"
	if "$controls"; then
		"$work/openchrono" gates proof-controls --root "${PROOF_REPORTS:-crates}/$crate" \
			--config proof-controls.json >"$reports/$crate.controls"
		cat "$reports/$crate.controls"
	fi
}

verify_crate guild-rules &
rules=$!
verify_crate guild-contract-kit &
kit=$!
# Always wait for both before removing the shared tools.
failed=0
wait "$rules" || failed=1
wait "$kit" || failed=1
[ "$failed" = 0 ] || exit 1

rustup target add wasm32-unknown-unknown
cargo build --locked -p guild-contract-kit --target wasm32-unknown-unknown

# Use the very same verifier and checksum for the generated logical crate.
if "$contracts"; then
    VERUS="$work/verus-$platform/verus" cargo test --locked -p contract-builder -p guild-contract-kit -- \
        --include-ignored --test-threads 2 --nocapture
fi
