#!/bin/sh
# Runs one built test suite, given its name and its file. It prints the output in one piece, so that it
# cannot mix with another one's.
case $2 in /*) file=$2 ;; *) file=$PWD/$2 ;; esac
cd "$(dirname "$(ls crates/*/tests/"$1".rs)")/.."
failed=0
output=$(CARGO_MANIFEST_DIR=$PWD "$file" -q 2>&1) || failed=1
printf '\n== %s\n%s\n' "$1" "$output"
exit $failed
