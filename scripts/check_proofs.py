"""Reject skipped rules, even when Verus succeeds on everything it saw."""

import json
import re
import sys
from pathlib import Path

crate, report_path = sys.argv[1:]
# The builder runs this in a fresh directory containing only the logical crate.
contract = crate == "--contract"
root = Path(".") if contract else Path("crates") / crate / "src"
crate_name = "contract_logic" if contract else crate.replace("-", "_")
# Everything here gives a way around the proofs. A macro could hide a function from this check.
SKIP = (
    r"\b(assume\w*|admit|axiom|external\w*|verifier|verus_verify|unimplemented|todo|cfg|cfg_attr|include\w*|path"
    r"|macro_rules|unsafe|exec|uninterp)\b"
)
FUNCTION = r"\bfn\s+(\w+)"


def end_of_block(text, start):
    depth = 0
    for at in range(start, len(text)):
        depth += {"{": 1, "}": -1}.get(text[at], 0)
        if depth == 0:
            return at + 1
    sys.exit("a proof block has no end")


def without_blocks(text, opening, file):
    """The text without the blocks that only Verus sees, and what is in them."""
    blocks = []
    while found := re.search(opening, text):
        end = end_of_block(text, found.end() - 1)
        blocks.append(text[found.end() : end - 1])
        text = text[: found.start()] + text[end:]
        if skip := re.search(SKIP, blocks[-1]):
            sys.exit(f"{file}: forbidden in a proof: {skip[0]}")
    return text, blocks


def functions(file, module):
    """The names in this file as Verus reports them: those that the service runs, and the proofs."""
    text = re.sub(r"//.*", "", file.read_text())
    if '"' in text:
        sys.exit(f"{file}: a text could hide a brace from this check")
    # Only the prelude, the contracts and the proofs may differ between Cargo and Verus.
    text = text.replace("#[cfg(verus_only)]\nuse vstd::prelude::*;", "")
    # Steps of a proof inside a function. They cannot change what the function does.
    text, steps = without_blocks(text, r"#\[cfg\(verus_only\)\]\s+proof! \{", file)
    text, blocks = without_blocks(text, r"#\[cfg\(verus_only\)\]\nverus! \{", file)
    proofs = []
    for block in blocks + steps:
        proofs += re.findall(r"\bproof\s+fn\s+(\w+)", block)
        # Cargo never sees this block, so a function in it would be proved and not used.
        if len(re.findall(FUNCTION, block)) != len(re.findall(r"\b(?:spec|proof)\s+fn\s+\w+", block)):
            sys.exit(f"{file}: a function that runs belongs outside the proofs")
    rules = []
    before = 0
    for found in re.finditer(FUNCTION, text):
        # Without a promise, Verus would only check that nothing overflows.
        if not re.search(r"cfg_attr\(verus_only, verus_spec\(.*\bensures\b", text[before : found.start()], re.S):
            sys.exit(f"{file}: {found[1]} promises nothing")
        rules.append(found[1])
        before = end_of_block(text, text.index("{", found.end()))
    # A type has to be marked, and a function can lend its body to the proofs. Anything else could be a way out.
    text = text.replace("#[cfg_attr(verus_only, verus_verify)]", "")
    text = re.sub(r"#\[cfg_attr\(verus_only, verus_verify\(dual_spec\(\w+\)\)\)\]", "", text)
    text = text.replace("#[cfg_attr(verus_only, verus_spec(", "")
    # Verus needs it for the promises about loops.
    if not module:
        text = text.replace("#![cfg_attr(verus_only, feature(proc_macro_hygiene))]", "")
    if skip := re.search(SKIP, text):
        sys.exit(f"{file}: forbidden in {crate}: {skip[0]}")
    prefix = "::".join([crate_name, *module])
    names = ({f"{prefix}::{name}" for name in rules}, {f"{prefix}::{name}" for name in proofs})
    for name in re.findall(r"\bmod\s+(\w+)", text):
        if module or f"mod {name};" not in text:
            sys.exit(f"{file}: give the module {name} a file of its own next to lib.rs")
        inner = functions(root / f"{name}.rs", [name])
        names = (names[0] | inner[0], names[1] | inner[1])
    return names


rules, proofs = functions(root / "lib.rs", [])
files = {file.name for file in root.rglob("*.rs")}
named = {f"{name.split('::')[1]}.rs" for name in rules | proofs if name.count("::") == 2}
if files != named | {"lib.rs"}:
    sys.exit(f"not every file is part of the crate or has a rule: {sorted(files)}")

report = json.loads(Path(report_path).read_text())
result = report["verification-results"]
if (
    result["success"] is not True
    or type(result["errors"]) is not int
    or result["errors"] != 0
    or result["is-verifying-entire-crate"] is not True
    or type(result["verified"]) is not int
    or not isinstance(report["func-details"], dict)
    or not rules
):
    sys.exit(f"Verus must check the whole {crate} crate")
if missing := (rules | proofs) - set(report["func-details"]):
    sys.exit(f"Verus did not check {sorted(missing)}")
if result["verified"] < len(rules | proofs):
    sys.exit(f"Verus proved only {result['verified']} of {len(rules | proofs)}")
short = lambda names: ", ".join(sorted(name.removeprefix(f"{crate_name}::") for name in names))
print(f"Verus checked {len(rules)} rules: {short(rules)}")
print(f"and {len(proofs)} proofs about them: {short(proofs)}")
