"""Exercise each reviewed transition proof with one mistake in a scratch copy."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

FIXTURE = Path("contracts/builder/tests/reviewed")
KIT = Path("crates/guild-contract-kit")
MISTAKES = [
    ("outline", 'phase: Phase::Checking(g), rounds: z',
     'phase: Phase::Reviewing(g), rounds: z', "reacts"),
    ("plan_accepted", "What::Reviewed { approved: true, .. } =>\n\t\t\tsingle(Phase::Building",
     "What::Reviewed { approved: false, .. } =>\n\t\t\tsingle(Phase::Building", "challenge_answer"),
    ("all_required", "_ => vote(z, k)", "_ => merge(z, k)", "reacts"),
    ("repairs", "if !all_passed(x) { return repair(z, q, dependencies(g.b)); }",
     "if !all_passed(x) { return repair(z, q, dependencies(Batch { second: None, ..g.b })); }", "check_response"),
    ("on_red", "if let What::Failed = e.what { return drain_or_ask(z, x); }\n\tif !settled(x) {\n\t\tlet phase",
     "if let What::Failed = e.what { return repair(z, q, dependencies(g.b)); }\n\tif !settled(x) {\n\t\tlet phase", "check_response"),
    ("confirmed", "if last { return single(Phase::Trying(q)",
     "if last && z.used > 0 && q.0 > 12 { return single(Phase::Trying(q), z, Order::Review { step: Step(15), role: Role(8), of: OrderNo(q.0 - 12) }); }\n\tif last { return single(Phase::Trying(q)", "check_response"),
    ("frontier", "orders.push(o);", "if let Phase::Planning = &phase { } else { orders.push(o); }", "one"),
    ("progress", "single(Phase::Planning, r, Order::Work", "single(Phase::Planning, z, Order::Work", "challenge_answer"),
]


def proof_errors(text):
    return [d for d in map(json.loads, text.splitlines())
            if d.get("level") == "error" and not d["message"].startswith("aborting due to")]


def history(root, name):
    file = root / "claims.rs"
    lines = (KIT / "tests/proofs/claims.rs").read_text().splitlines()
    if name:
        claim = "claim_" + ("" if name in ("outline", "frontier") else "reviewed_") + name
        index, = [i for i, line in enumerate(lines) if line.strip().startswith(claim + "(reviewed_model()")]
        rejected = lines[index + 1]
        assert rejected.strip().startswith("!" + claim + "(reviewed_model()")
        lines[index] = rejected.replace("!", "", 1)
    file.write_text("\n".join(lines) + "\n")
    result = subprocess.run([os.environ["PINNED_VERUS"], "--crate-type", "lib", "--crate-name", "contract_logic",
                             "--edition", "2024", "--no-cheating", "--output-json", "--error-format=json", "lib.rs"],
                            cwd=root, capture_output=True, text=True)
    if name:
        errors = proof_errors(result.stderr)
        assert result.returncode == 1 and len(errors) == 1, result.stderr
        error, = errors
        assert error["message"] == "postcondition not satisfied", error
        assert any(s["file_name"] == "claims.rs" and s["line_start"] == index + 1
                   for s in error["spans"]), error
        print(f"{name} rejected only at {claim} (line {index + 1})", flush=True)
    else:
        assert result.returncode == 0, result.stderr
        print("restored history predicates verified", flush=True)


def check(builder, root, name, expected):
    out = root / name
    diagnostics = root / (name + ".jsonl")
    env = dict(os.environ, VERUS=str(root / "verus"), DIAGNOSTICS=str(diagnostics))
    result = subprocess.run([builder, root / "src", out], env=env, capture_output=True, text=True)
    errors = proof_errors(diagnostics.read_text())
    record = json.loads((out / "version.json").read_text())
    if expected:
        assert result.returncode == 1 and record["state"] == "refused", result.stderr
        assert not (out / "contract.wasm").exists() and "build" not in record
        assert len(errors) == 1, [e["message"] for e in errors]
        problem, = record["problems"]
        line = (root / "src/contract.rs").read_text().splitlines()[problem["line"] - 1]
        assert problem["file"] == "contract.rs" and "postcondition not satisfied" in problem["text"], problem
        assert "ensures " + expected + "(" in line, (problem, line)
        print(f"{name} rejected only at {expected} (line {problem['line']}), no module", flush=True)
    else:
        assert result.returncode == 0 and record["proven"] and len(record["promises"]) == 8, record["problems"]
        assert (out / "contract.wasm").is_file()
        print(f"{name} proven, eight promises", flush=True)


if __name__ == "__main__":
    subprocess.run(["cargo", "build", "--locked", "-p", "contract-builder"], check=True)
    builder = Path(os.environ.get("CARGO_TARGET_DIR", "target")) / "debug/contract-builder"
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        os.environ["PINNED_VERUS"] = str(Path(os.environ["VERUS"]).resolve())
        wrapper = root / "verus"
        wrapper.write_text("""#!/bin/sh
if [ "$1" = "--version" ]; then exec "$PINNED_VERUS" "$@"; fi
"$PINNED_VERUS" "$@" 2>"$DIAGNOSTICS"
status=$?
cat "$DIAGNOSTICS" >&2
exit "$status"
""")
        wrapper.chmod(0o700)
        shutil.copytree(KIT / "src", root / "kit")
        with (root / "kit/lib.rs").open("a") as lib:
            lib.write("\npub mod claims;\n")
        shutil.copytree(FIXTURE, root / "src")
        program = root / "src/contract.rs"
        good = program.read_text()
        for name, before, after, expected in MISTAKES:
            assert good.count(before) == 1, name
            program.write_text(good.replace(before, after))
            check(builder, root, name, expected)
            history(root / "kit", name)
            program.write_text(good)
            check(builder, root, name + "-restored", None)
        history(root / "kit", None)
