#!/bin/sh
# Check every selected folder before copying. Keep the checked-in pairs on a refusal.
set -eu
cd "$(dirname "$0")/.."
if [ "$#" -ne 1 ]; then
	echo "usage: scripts/build-builtin.sh <key> | --all" >&2
	exit 2
fi
mkdir -p target
work=$(mktemp -d target/builtin.XXXXXXXX)
trap 'rm -rf "$work"' EXIT
python3 scripts/stage_builtins.py contracts/built-in "$1" "$work/src"

rustup target add wasm32-unknown-unknown
if [ -z "${VERUS:-}" ]; then
	if [ -x target/contract-tools/tools/verus ]; then
		VERUS="$PWD/target/contract-tools/tools/verus"
	else
		scripts/verify.sh --install-verus "$work/verus"
		VERUS="$PWD/$work/verus/tools/verus"
	fi
	export VERUS
fi
mkdir "$work/out"
for src in "$work/src"/*; do
	out=$work/out/${src##*/}
	cargo run --locked -p contract-builder -- "$src" "$out"
	python3 - "$out/version.json" <<'PY'
import json, sys
with open(sys.argv[1]) as record:
    if not json.load(record)["proven"]:
        sys.exit("the builder could not prove every promise")
PY
done
for out in "$work/out"/*; do
	dir=contracts/built-in/${out##*/}
	chmod 644 "$out/contract.wasm" "$out/version.json"
	mv "$out/contract.wasm" "$dir/"
	mv "$out/version.json" "$dir/"
done
