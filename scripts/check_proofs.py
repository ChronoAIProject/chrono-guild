"""Reject skipped rules, even when Verus succeeds on everything it saw."""

import json
import re
import sys
from pathlib import Path

crate, report_path = sys.argv[1:]
# The builder runs this in a fresh directory containing only the logical crate.
contract = crate == "--contract"
root = Path(".") if contract or crate == "--kit" else Path("crates") / crate / "src"
crate_name = {"--contract": "contract_logic", "--kit": "workflow_kit"}.get(crate, crate.replace("-", "_"))
# Everything here gives a way around the proofs. A macro could hide a function from this check.
SKIP = (
    r"\b(assume\w*|admit|axiom|external\w*|verifier|verus_verify|unimplemented|todo|cfg|cfg_attr|include\w*|path"
    r"|macro_rules|unsafe|exec|uninterp)\b"
)
FUNCTION = r"\bfn\s+(\w+)"


def refuse(file, offset, reason):
    if contract and file == Path("contract.rs"):
        prefix = file.read_text()[:offset]
        line = prefix.count("\n") + 1
        column = len(prefix.rsplit("\n", 1)[-1]) + 1
        sys.exit(f"{file}:{line}:{column}:{reason}")
    sys.exit(f"{file}: {reason}")


def blank(found):
    # Keep offsets in the original file for diagnostics after removing proof blocks.
    return " " * len(found[0])


def end_of_block(text, start, file):
    depth = 0
    for at in range(start, len(text)):
        depth += {"{": 1, "}": -1}.get(text[at], 0)
        if depth == 0:
            return at + 1
    refuse(file, start, "a proof block has no end")


def without_blocks(text, opening, file):
    """The text without the blocks that only Verus sees, and what is in them."""
    blocks = []
    while found := re.search(opening, text):
        end = end_of_block(text, found.end() - 1, file)
        blocks.append((found.end(), text[found.end() : end - 1]))
        text = text[: found.start()] + " " * (end - found.start()) + text[end:]
        if skip := re.search(SKIP, blocks[-1][1]):
            refuse(file, found.end() + skip.start(), f"forbidden in a proof: {skip[0]}")
    return text, blocks


def source(file):
    text = file.read_text()
    if not contract or file != Path("contract.rs") or "/*" not in text:
        return re.sub(r"//.*", blank, text)
    # Rust block comments can nest and can contain quotes, braces and line comments.
    masked = list(text)
    depth = 0
    at = 0
    while at < len(text):
        if not depth and text.startswith("//", at):
            end = text.find("\n", at)
            if end < 0:
                end = len(text)
        elif text.startswith("/*", at):
            depth += 1
            end = at + 2
        elif depth and text.startswith("*/", at):
            depth -= 1
            end = at + 2
        elif depth:
            end = at + 1
        else:
            at += 1
            continue
        masked[at:end] = " " * (end - at)
        at = end
    if depth:
        refuse(file, at, "a block comment has no end")
    return "".join(masked)


def functions(file, module):
    """The names in this file as Verus reports them: those that the service runs, and the proofs."""
    text = source(file)
    if '"' in text:
        refuse(file, text.index('"'), "a text could hide a brace from this check")
    # Only the prelude, the contracts and the proofs may differ between Cargo and Verus.
    text = re.sub(re.escape("#[cfg(verus_only)]\nuse vstd::prelude::*;"), blank, text)
    if contract and file == Path("contract.rs"):
        text = re.sub(re.escape("#[verifier::spinoff_prover] "), blank, text)
    # Steps of a proof inside a function. They cannot change what the function does.
    text, steps = without_blocks(text, r"#\[cfg\(verus_only\)\]\s+proof! \{", file)
    text, blocks = without_blocks(text, r"#\[cfg\(verus_only\)\]\nverus! \{", file)
    proofs = []
    for offset, block in blocks + steps:
        proofs += re.findall(r"\bproof\s+fn\s+(\w+)", block)
        # Cargo never sees this block, so a function in it would be proved and not used.
        if len(re.findall(FUNCTION, block)) != len(re.findall(r"\b(?:spec|proof)\s+fn\s+\w+", block)):
            refuse(file, offset, "a function that runs belongs outside the proofs")
    rules = []
    before = 0
    for found in re.finditer(FUNCTION, text):
        # Without a promise, Verus would only check that nothing overflows.
        if not re.search(r"cfg_attr\(verus_only, verus_spec\(.*\bensures\b", text[before : found.start()], re.S):
            refuse(file, found.start(), f"{found[1]} promises nothing")
        rules.append(found[1])
        before = end_of_block(text, text.index("{", found.end()), file)
    # A type has to be marked, and a function can lend its body to the proofs. Anything else could be a way out.
    text = re.sub(re.escape("#[cfg_attr(verus_only, verus_verify)]"), blank, text)
    text = re.sub(r"#\[cfg_attr\(verus_only, verus_verify\(dual_spec\(\w+\)\)\)\]", blank, text)
    text = re.sub(re.escape("#[cfg_attr(verus_only, verus_spec("), blank, text)
    # Verus needs it for the promises about loops.
    if not module:
        text = text.replace("#![cfg_attr(verus_only, feature(proc_macro_hygiene))]", "")
    if skip := re.search(SKIP, text):
        refuse(file, skip.start(), f"forbidden in {crate}: {skip[0]}")
    prefix = "::".join([crate_name, *module])
    names = ({f"{prefix}::{name}" for name in rules}, {f"{prefix}::{name}" for name in proofs})
    for found in re.finditer(r"\bmod\s+(\w+)", text):
        name = found[1]
        if module or f"mod {name};" not in text:
            refuse(file, found.start(), f"give the module {name} a file of its own next to lib.rs")
        inner = functions(root / f"{name}.rs", [name])
        names = (names[0] | inner[0], names[1] | inner[1])
    return names


rules, proofs = functions(root / "lib.rs", [])
files = {file.name for file in root.rglob("*.rs")}
named = {f"{name.split('::')[1]}.rs" for name in rules | proofs if name.count("::") == 2}
if unmatched := files ^ (named | {"lib.rs"}):
    sys.exit(f"files outside the crate or without a rule: {sorted(unmatched)}")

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
