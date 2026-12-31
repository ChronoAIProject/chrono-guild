#!/bin/sh
# Check the committed files before and after rebuilding them.
set -eu
cd "$(dirname "$0")"
shasum -a 256 -c SHA256SUMS
quickjs/build.sh

python3 check_iterators.py

if [ "$(uname -s)-$(uname -m)" = Linux-x86_64 ]; then
    typescript/build.sh
fi
shasum -a 256 -c SHA256SUMS
