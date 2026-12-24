#!/usr/bin/env python3
"""Prints the licences of everything that is compiled into a program: licenses.py <package> <target> [<feature flags>]"""
import json, pathlib, subprocess, sys

root, target, *features = sys.argv[1:]


def cargo(*args):
	return subprocess.check_output(["cargo", *args], text=True)


# The tree knows which features are on. Tools for the build and the tests are not in it.
tree = cargo("tree", "--locked", "-p", root, "--target", target, "-e", "normal", "--prefix", "none", "-f", "{p}", *features)
used = {tuple(line.split()[:2]) for line in tree.splitlines()}
texts = {}
found = cargo("metadata", "--format-version", "1", "--locked", "--filter-platform", target)
for package in json.loads(found)["packages"]:
	if package["source"] is None or (package["name"], "v" + package["version"]) not in used:
		continue
	folder = pathlib.Path(package["manifest_path"]).parent
	names = ("licen", "copying", "copyright", "notice", "unlicense")
	files = [file for file in folder.iterdir() if file.is_file() and file.name.lower().startswith(names)]
	for text in {file.read_text(errors="replace").strip() for file in files} or {"This package has no licence file."}:
		said = "%s %s (%s)" % (package["name"], package["version"], package["license"] or "see its licence file")
		texts.setdefault(text, []).append(said)

print("Chrono Guild is licensed under Apache-2.0. The program also contains the packages below.")
for text, names in sorted(texts.items(), key=lambda entry: (sorted(entry[1]), entry[0])):
	print("\n%s\n%s\n\n%s" % ("=" * 80, "\n".join(sorted(names)), text))
