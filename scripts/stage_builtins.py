"""Check the original built-ins, then stage only their two inputs for the builder."""

import re
import shutil
import stat
import sys
from pathlib import Path

SOURCES = {"outline.json", "contract.rs"}
OUTPUTS = {"contract.wasm", "version.json"}


def check_key(key):
    if key.startswith("-"):
        sys.exit(f"built-in key {key!r} cannot start with '-'")
    if not re.fullmatch(r"[a-z0-9_-]{1,64}", key):
        sys.exit("expected a built-in key of 1 to 64 lowercase letters, digits, underscores or hyphens")


def stage(root, key, dest):
    if key != "--all":
        check_key(key)
    if not stat.S_ISDIR(root.lstat().st_mode):
        sys.exit("expected a regular built-in directory")
    folders = []
    for folder in sorted(root.iterdir()):
        # A folder named like an option is an error even when building another key.
        if key != "--all" and folder.name != key and not folder.name.startswith("-"):
            continue
        mode = folder.lstat().st_mode
        if stat.S_ISREG(mode):
            continue
        check_key(folder.name)
        if not stat.S_ISDIR(mode):
            sys.exit(f"expected a directory without links for {folder.name}")
        missing = SOURCES.copy()
        for path in folder.iterdir():
            info = path.lstat()
            if path.name not in SOURCES | OUTPUTS or not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                sys.exit(f"expected only regular source and build files without links in {folder.name}")
            missing.discard(path.name)
        if missing:
            sys.exit(f"missing {sorted(missing)[0]} in {folder.name}")
        folders.append(folder)
    if not folders:
        sys.exit(f"no built-in contract found for {key}")

    for folder in folders:
        target = dest / folder.name
        target.mkdir(parents=True)
        for name in SOURCES:
            shutil.copyfile(folder / name, target / name)


if __name__ == "__main__":
    stage(Path(sys.argv[1]), sys.argv[2], Path(sys.argv[3]))
