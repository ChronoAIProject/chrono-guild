#!/bin/sh
# Check the committed files before and after rebuilding them.
set -eu
cd "$(dirname "$0")"
shasum -a 256 -c SHA256SUMS
quickjs/build.sh

# Check every upstream call, including the one removed by the patch.
python3 - <<'PY'
from pathlib import Path
import re
import tarfile

def calls(source):
    for number, line in enumerate(source.splitlines(), 1):
        if "JS_IteratorClose" not in line or line.startswith("static int JS_IteratorClose("):
            continue
        if line.count("JS_IteratorClose") != 1:
            raise SystemExit(f"Review multiple iterator closes on line {number}")
        yield number, line.strip()

work = Path("../../../target/guests")
with tarfile.open(work / "quickjs.tar.xz") as archive:
    name, = (n for n in archive.getnames() if n.endswith("/quickjs.c"))
    upstream = archive.extractfile(name).read().decode()

rows = re.findall(r"^\| (\d+) \| (Yes|No|No \(removed\)) \|", Path("README.md").read_text(), re.M)
lines = [number for number, _ in calls(upstream)]
if lines != [int(n) for n, _ in rows]:
    raise SystemExit(f"Review JS_IteratorClose calls in README.md for upstream lines {lines}")

patched = list(calls((work / name).read_text()))
expected = [pending for _, pending in rows if pending != "No (removed)"]
if len(patched) != len(expected):
    raise SystemExit(f"Expected {len(expected)} patched iterator closes, found {len(patched)}")
for (number, line), pending in zip(patched, expected):
    if pending == "Yes":
        valid = line.startswith("JS_IteratorClose(") and line.endswith(", TRUE);")
    else:
        valid = line.startswith("if (JS_IteratorClose(") and ", FALSE)" in line
    if not valid:
        raise SystemExit(f"Check JS_IteratorClose at patched quickjs.c:{number} against README.md")
PY

if [ "$(uname -s)-$(uname -m)" = Linux-x86_64 ]; then
    typescript/build.sh
fi
shasum -a 256 -c SHA256SUMS
