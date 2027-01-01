"""Exercise each reviewed transition proof with one mistake in a scratch copy."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

BASIC = Path("contracts/builder/tests/reviewed-basic")
BUILT_IN = Path("contracts/built-in/chrono-harness-engineering-v2")
KIT = Path("crates/guild-contract-kit")
JUDGE = "return single(Phase::Judging(q), z, Order::Review { step: Step(18), role: Role(9), of: q });"
SHARED = [
    ("outline", 'phase: Phase::Checking(g), rounds: z',
     'phase: Phase::Reviewing(g), rounds: z', "reacts"),
    ("frontier", "orders.push(o);", "if let Phase::Planning = &phase { } else { orders.push(o); }", "one"),
]


def checks(extended):
    args = "delegated, z" if extended else "z"
    proof = "check_group_response" if extended else "check_response"
    offset = 13 if extended else 12
    return [
        ("repairs", f"return repair({args}, q, dependencies(g.b)); }}\n\tif last",
         f"return repair({args}, q, dependencies(Batch {{ second: None, ..g.b }})); }}\n\tif last", proof),
        ("on_red", f"return drain_or_ask({args}, x); }}\n\tif !settled(x) {{\n\t\tlet phase",
         f"return repair({args}, q, dependencies(g.b)); }}\n\tif !settled(x) {{\n\t\tlet phase", proof),
        ("confirmed", "if last { return single(Phase::Trying(q)",
         f"if last && z.used > 0 && q.0 > {offset} {{ return single(Phase::Trying(q), z, Order::Review "
         f"{{ step: Step(15), role: Role(8), of: OrderNo(q.0 - {offset}) }}); }}\n\tif last {{ return single(Phase::Trying(q)", proof),
    ]


DECISIONS = SHARED + checks(True) + [
    ("stale", JUDGE, "if q.0 > 13 { " + JUDGE.replace("of: q", "of: OrderNo(q.0 - 13)") + " } " + JUDGE, "risk_response"),
    ("disabled", "if delegated {\n\t\t\t" + JUDGE, "if true {\n\t\t\t" + JUDGE, "risk_response"),
    ("data_failed", "if let Mark::Pass = x.z {",
     "if delegated && e.order.0 != g.b.first.0 { if let What::Checked { passed: false, .. } = e.what { " + JUDGE + " } }\n\tif let Mark::Pass = x.z {", "risk_response"),
    ("data_unavailable", "if let Mark::Pass = x.z {",
     "if delegated && e.order.0 != g.b.first.0 { if let What::Failed = e.what { " + JUDGE + " } }\n\tif let Mark::Pass = x.z {", "risk_response"),
    ("missing_sibling", "if !settled(x) {\n\t\treturn Turn { state: State { phase: Phase::RiskChecks",
     "if !settled(x) { if delegated { if let Mark::Pass = x.z { " + JUDGE + " } }\n\t\treturn Turn { state: State { phase: Phase::RiskChecks", "risk_response"),
    ("after_stop", "What::Decided { choice: 2, .. } =>\n\t\t\tsingle(Phase::Building",
     "What::Decided { choice: 1, .. } =>\n\t\t\tsingle(Phase::Building", "decision_answer"),
    ("free_plan", "choice: 3, .. } => match try_round(z) {\n\t\t\tSome(r) => single(Phase::Planning, r,",
     "choice: 3, .. } => match try_round(z) {\n\t\t\tSome(r) => single(Phase::Planning, z,", "decision_answer"),
]
MISTAKES = SHARED + checks(False) + [
    ("plan_accepted", "What::Reviewed { approved: true, .. } =>\n\t\t\tsingle(Phase::Building",
     "What::Reviewed { approved: false, .. } =>\n\t\t\tsingle(Phase::Building", "challenge_answer"),
    ("all_required", "_ => vote(z, k)", "_ => merge(z, k)", "reacts"),
    ("progress", "single(Phase::Planning, r, Order::Work", "single(Phase::Planning, z, Order::Work", "challenge_answer"),
]


def proof_errors(text):
    return [d for d in map(json.loads, text.splitlines())
            if d.get("level") == "error" and not d["message"].startswith("aborting due to")]


def history(root, name, decisions=False):
    file = root / "claims.rs"
    lines = (KIT / "tests/proofs/claims.rs").read_text().splitlines()
    if decisions and name not in {case[0] for case in MISTAKES}:
        index, = [i for i, line in enumerate(lines) if line.strip().startswith("!claim_reviewed_")
                  and f"(decision_rules(), decisions(), cases.{name}," in line]
        claim = lines[index].strip()[1:].split("(")[0]
        lines[index] = lines[index].replace("!", "", 1)
    elif name:
        claim = "claim_" + ("" if name in ("outline", "frontier") else "reviewed_") + name
        index, = [i for i, line in enumerate(lines) if line.strip().startswith(claim + "(reviewed_model()")]
        rejected = lines[index + 1]
        assert rejected.strip().startswith("!" + claim + "(reviewed_model()")
        if decisions:
            rejected = rejected.replace("reviewed_model()", "decision_rules()").replace("reviewed_profile()", "decisions()")
            if name == "outline":
                claim = "claim_reviewed_outline"
                rejected = rejected.replace("claim_outline", claim).replace("decisions().base", "decisions()")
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
        assert len(errors) == 1, [(e["message"], [s["line_start"] for s in e["spans"]]) for e in errors]
        problem, = record["problems"]
        line = (root / "src/contract.rs").read_text().splitlines()[problem["line"] - 1]
        assert problem["file"] == "contract.rs" and "postcondition not satisfied" in problem["text"], problem
        assert "ensures " + expected + "(" in line, (problem, line)
        print(f"{name} rejected only at {expected} (line {problem['line']}), no module", flush=True)
    else:
        assert result.returncode == 0 and record["proven"] and len(record["promises"]) == 8, record["problems"]
        assert all(p["proven"] for p in record["promises"])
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
        (root / "src").mkdir()
        for fixture, mistakes in [(BUILT_IN, DECISIONS), (BASIC, MISTAKES)]:
            print(f"Checking {fixture}", flush=True)
            for source in ("outline.json", "contract.rs"):
                shutil.copyfile(fixture / source, root / "src" / source)
            program = root / "src/contract.rs"
            good = program.read_text()
            for name, before, after, expected in mistakes:
                assert good.count(before) == 1, name
                program.write_text(good.replace(before, after))
                label = f"{fixture.name}-{name}"
                check(builder, root, label, expected)
                history(root / "kit", name, fixture == BUILT_IN)
                program.write_text(good)
                check(builder, root, label + "-restored", None)
        history(root / "kit", None)
