"""Reject skipped rules, even when Verus succeeds on everything it saw."""

import json
import re
import sys
from pathlib import Path

source = Path("crates/guild-rules/src/lib.rs").read_text()
source = re.sub(r"//.*", "", source)
# Only the prelude and contracts may differ between Cargo and Verus.
source = source.replace("#[cfg(verus_only)]\nuse vstd::prelude::*;", "")
source = source.replace("#[cfg_attr(verus_only, verus_spec(", "")
# --no-cheating rejects assumptions and trusted bodies. Also forbid opting out
# of verification altogether, including an unannotated Rust function.
skip = re.search(
    r"\b(assume\w*|admit|axiom|external\w*|verifier|verus_verify|unimplemented|todo|cfg|cfg_attr|include|mod)\b",
    source,
)
if skip:
    sys.exit(f"forbidden in guild-rules: {skip[0]}")

report = json.loads(Path(sys.argv[1]).read_text())
result = report["verification-results"]
rules = re.findall(r"\bfn\s+(\w+)", source)
checked = {name for name in report["func-details"] if name.startswith("guild_rules::")}
expected = {f"guild_rules::{name}" for name in rules}
if not result["success"] or not result["is-verifying-entire-crate"] or not rules:
    sys.exit("Verus must check the whole rules crate")
if checked != expected or result["verified"] != len(rules):
    sys.exit(f"expected proofs for {sorted(expected)}, got {sorted(checked)}")
print(f"Verus checked {len(rules)} rules: {', '.join(rules)}")
