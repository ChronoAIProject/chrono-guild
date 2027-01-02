"""Run the commands in a real checkout with local stand-ins for the downloads and Rust tools."""

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
KIT = Path("crates/guild-contract-kit/proof-controls.json")
RULES = Path("crates/guild-rules/proof-controls.json")
GATE = """#!/usr/bin/env python3
import json, os, shutil, signal, sys
from pathlib import Path

if "READY" in os.environ:
    (Path(os.environ["READY"]) / str(os.getpgrp())).touch()
    signal.pause()
if "proof-controls" in sys.argv:
    root = Path(sys.argv[sys.argv.index("--root") + 1])
    config = root / sys.argv[sys.argv.index("--config") + 1]
    controls = json.loads(config.read_text())["proof_controls"]
    if root.name == "guild-contract-kit" and "SWAP" in os.environ:
        shutil.copyfile(os.environ["SWAP"], "crates/guild-contract-kit/proof-controls.json")
        print("gate saw", controls[0]["id"], file=sys.stderr)
    results = {"proof_controls": {"controls_verified": len(controls)}}
else:
    results = {"boundaries": {"offline_metadata_warnings": []}}
print(json.dumps({"status": "passed", "results": results}))
"""


class ProofGuide(unittest.TestCase):
    def test_ci_commands(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        for job, command in (("lint", "rules"), ("proofs", "prove")):
            with self.subTest(job=job):
                section = re.search(rf"^  {job}:\n(?:    .*\n|\n)*", workflow, re.M)
                self.assertIsNotNone(section)
                self.assertIn(f"      - run: scripts/{command}", section[0].splitlines())
            for path in ("AGENTS.md", "docs/proofs.md"):
                with self.subTest(path=path, job=job):
                    text = (ROOT / path).read_text()
                    self.assertRegex(text, rf"`{job}`[^.]*`scripts/{command}`")

    def test_programs(self):
        guide = (ROOT / "docs/proofs.md").read_text()
        programs = (
            "env sh python3 git curl uname cat chmod dirname mkdir mktemp mv rm tr shasum perl unzip "
            "rustup rustc rustdoc cargo rustfmt cargo-clippy clippy-driver verus rust_verify z3 "
            "openchrono cc ld ar spec contract-builder"
        )
        self.assertEqual([name for name in programs.split() if f"`{name}`" not in guide], [])

    def test_signal_guide(self):
        guide = (ROOT / "docs/proofs.md").read_text()
        for word in ("SIGHUP", "129", "SIGINT", "130", "SIGTERM", "143", "SIGKILL", "sessions"):
            with self.subTest(word=word):
                self.assertIn(word, guide)


class ProofCommands(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.bin = Path(folder.name).resolve()
        self.root = self.bin / "checkout"
        self.scripts = self.root / "scripts"
        self.scripts.mkdir(parents=True)
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_") and k != "CHECK_COMMIT"}
        self.env["PATH"] = f"{self.bin}:{self.env['PATH']}"
        for name in ("prove", "rules", "verify.sh", "check.sh"):
            shutil.copy(ROOT / "scripts" / name, self.scripts)
        installer = (ROOT / "scripts/openchrono.py").read_text()
        digest = hashlib.sha256(GATE.encode()).hexdigest()
        (self.scripts / "openchrono.py").write_text(re.sub(r"[a-f0-9]{64}", digest, installer))
        (self.bin / "gate").write_text(GATE)
        self.tool("uname", 'if [ "$1" = -s ]; then echo Linux; else echo x86_64; fi')
        self.tool("curl", 'for out do :; done; cp "$(dirname "$0")/gate" "$out"')
        self.tool("unzip", 'mkdir "$4/verus-x86-linux"; cp "$(dirname "$0")/rustup" "$4/verus-x86-linux/verus"')
        self.tool("shasum", "cat >/dev/null")
        self.tool("rustup", "exit 0")
        self.tool("rustc", """touch "$(dirname "$0")/started"
if [ -n "$SWAP" ]; then
    sed 's/"id": "opens"/"id": "other"/' "$SWAP" > crates/guild-contract-kit/proof-controls.json
fi""")
        self.tool("cargo", 'if [ -n "$CHECK_ENV" ]; then test -z "$GIT_DIR" && test "$GIT_NO_REPLACE_OBJECTS" = 1; fi')
        (self.scripts / "check_proofs.py").write_text(
            'import sys\nfrom pathlib import Path\nprint(Path(sys.argv[1]).read_text(), end="")\n'
        )
        for crate in ("guild-rules", "guild-contract-kit"):
            path = Path("crates") / crate
            shutil.copytree(ROOT / path, self.root / path)
            controls = json.loads((ROOT / path / KIT.name).read_text())["proof_controls"]
            names = ["state::mark_word"] if crate == "guild-contract-kit" else []
            for control in controls:
                module = Path(control["source"]).stem
                names.append(("" if module == "lib" else module + "::") + control["function"])
            (self.root / crate).write_text(
                f"Verus checked {len(names)} rules: {', '.join(names)}\nand 0 proofs about them: \n"
            )
        shutil.copy(ROOT / ".gitignore", self.root)
        self.head = self.repository(self.root)

    def tool(self, name, body):
        file = self.bin / name
        file.write_text("#!/bin/sh\n" + body + "\n")
        file.chmod(0o755)

    def repository(self, folder):
        def git(*args):
            return subprocess.check_output(["git", *args], cwd=folder, env=self.env, text=True).strip()

        git("init", "-q")
        git("add", ".")
        git("-c", "user.name=test", "-c", "user.email=test", "commit", "-qm", "fixture", "--allow-empty")
        return git("rev-parse", "HEAD")

    def command(self, name, **env):
        return subprocess.run([self.scripts / name], cwd=self.bin, text=True, capture_output=True,
                              env={**self.env, **env}, timeout=20)

    def test_unproved_includes_new_crate(self):
        for manifest in (ROOT / "crates").glob("*/Cargo.toml"):
            (self.root / manifest.parent.relative_to(ROOT)).mkdir(exist_ok=True)
            shutil.copy(manifest, self.root / manifest.relative_to(ROOT))
        extra = self.root / "crates/guild-extra"
        extra.mkdir()
        (extra / "Cargo.toml").write_text('[package]\nname = "guild-extra"\nversion = "0.1.0"\n')
        done = self.command("prove")
        self.assertEqual(done.returncode, 0, done.stderr)
        unproved = done.stdout.splitlines()[-1].removeprefix("unproved=").split(",")
        self.assertIn("guild-extra", unproved)
        self.assertEqual(unproved[-2:], ["compat", "guest"])
        self.assertFalse({"guild-rules", "guild-contract-kit"}.intersection(unproved))

    def test_gate_and_summary_use_original_list(self):
        done = self.command("prove", CHECK_COMMIT=self.head, SWAP=str(ROOT / KIT))
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("gate saw opens", done.stderr)
        self.assertIn("rejected=19:", done.stdout)
        self.assertIn(",opens,", done.stdout)
        self.assertIn("tree=clean", done.stdout)

    def test_executable_controls(self):
        config = json.loads((ROOT / KIT).read_text())
        controls = config["proof_controls"]
        controls.append(dict(controls[0], id="mark_word", source="src/state.rs", function="mark_word",
                             find="Mark::Pass => 2,\n", replace="Mark::Pass => 1,\n"))
        (self.root / KIT).write_text(json.dumps(config))
        state = self.root / KIT.parent / "src/state.rs"
        state.write_text(state.read_text().replace("Mark::Pass => 2,\n", "/* /* // */ } */ Mark::Pass => 2,\n"))
        done = self.command("prove")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertRegex(done.stdout, r"rejected=20:.*?,mark_word\n")

    def refuse(self, path=KIT, **changes):
        config = json.loads((ROOT / path).read_text())
        control = config["proof_controls"][0]
        control.update(changes)
        if "find" in changes:
            source = self.root / path.parent / control["source"]
            self.assertEqual(source.read_text().count(control["find"]), 1)
        (self.root / path).write_text(json.dumps(config))
        (self.bin / "started").unlink(missing_ok=True)
        done = self.command("prove")
        shutil.copyfile(ROOT / path, self.root / path)
        self.assertEqual(done.returncode, 1, done.stderr)
        self.assertIn(f"control {control['id']}:", done.stderr)
        self.assertFalse((self.bin / "started").exists())
        self.assertNotIn("status=passed", done.stdout)

    def test_control_settings(self):
        (self.root / KIT.parent / "src/link").symlink_to(ROOT / KIT.parent / "src")
        for key, value in (
            ("verus", "other"),
            ("extra_args", ["--crate-name", "guild_rules", "--edition", "2024"]),
            ("extra_args", ["--crate-name", "guild_contract_kit", "--edition", "2021"]),
            ("root", "src/kit.rs"),
            ("source", "src/../kit.rs"),
            ("source", "src/link/kit.rs"),
        ):
            with self.subTest(key=key, value=value):
                self.refuse(**{key: value})

    def test_promises_and_proofs(self):
        for module, find, replace in (
            ("validate", "requires orders.len() + new.len() <=", "requires orders.len() + new.len() <"),
            ("kit", "ensures ok == ready(g)", "ensures ok != ready(g)"),
            ("validate", "invariant i <= excluded.len()", "invariant i < excluded.len()"),
            ("validate", "decreases excluded.len() - i", "decreases i"),
            ("kit", "spec fn ready", "spec fn other"),
            ("kit", "proof fn gate_law", "proof fn other"),
            ("kit", "g.a != g.z", "g.a == g.z"),
            ("kit", "assert(backs(g, es))", "assert(false)"),
            ("validate", "assert(all[i - 1] == *o)", "assert(false)"),
        ):
            with self.subTest(find=find):
                source = f"src/{module}.rs"
                function = "opens" if module == "kit" else "identifies"
                self.refuse(source=source, function=function, find=find, replace=replace)
        for addition in ("#[cfg(verus_only)] proof! { assert(false); }",
                         "#[cfg_attr(verus_only, verus_spec(ensures false))]",
                         "#[cfg(verus_only)]\nverus! { proof fn other() {} }"):
            with self.subTest(addition=addition):
                self.refuse(replace="=> false,\n" + addition)

    def test_promise_stays_on_its_function(self):
        roles = (ROOT / RULES.parent / "src/roles.rs").read_text()
        start = roles.index("#[cfg_attr(verus_only, verus_spec(level =>")
        promise = roles[start:roles.index("))]", start) + 3]
        header = "pub fn level(role: Role) -> u8 {"
        for find, replace in (
            (promise, "/*" + promise + "*/"),
            (promise, "#[cfg(any())]\n" + promise),
            (header, "pub fn copy(role: Role) -> u8 { 0 }\n" + header),
            ("pub fn level(", "const Z: u8 = 0;\npub fn level("),
            ("level == rank(role)", "level != rank(role)"),
        ):
            with self.subTest(replace=replace):
                self.refuse(RULES, source="src/roles.rs", function="can_work", find=find, replace=replace)
        self.refuse(replace="=> x.0 != y.0, #[verus_spec(ensures false)]")

    def test_control_tokens_and_delimiters(self):
        for token in ("#", "//", "/*", "*/", '"', "fn", "macro_rules", "{", "}", "(", ")", "[", "]"):
            with self.subTest(token=token):
                self.refuse(replace="=> x.0 == y.0, " + token)
        for name in ("proof", "verus"):
            with self.subTest(name=name):
                self.refuse(source="src/state.rs", function="optional_order", find="if n == 0 { None }",
                            replace="if n == 0 " + name + "! { None }")

    def test_edit_cannot_change_a_promise_or_skip_a_proof(self):
        find = "(g.b.test.is_none() || !matches!(g.t, Mark::Pending))"
        for path, source, function, find, replace in (
            (RULES, "src/rates.rs", "find", "let from = match full_us {",
             "pub const MOST_US: u64 = 0; let from = match full_us {"),
            (KIT, "src/kit.rs", "settled", find, "use crate::kit::ready as complete;\n" + find),
            (RULES, "src/switches.rs", "register", "Reason::Owner) } else { to };\n",
             "Reason::Owner) } else { to }; return to;\n"),
        ):
            with self.subTest(function=function):
                self.refuse(path, source=source, function=function, find=find, replace=replace)
        for token in ("'", "?", "let", "static", "type", "mod", "struct", "enum", "union", "trait", "impl",
                      "extern", "break", "continue"):
            with self.subTest(token=token):
                self.refuse(replace="=> x.0 == y.0, " + token)

    def test_no_change_or_ambiguous_match(self):
        self.refuse(replace="=> x.0 != y.0,")
        path = self.root / KIT.parent / "src/kit.rs"
        path.write_text(path.read_text() + "\n// => x.0 != y.0,\n")
        self.refuse()

    def test_only_one_body(self):
        for source, find, replace in (
            ("lib", "pub mod roles;", "pub mod other;"),
            ("lib", "pub use meters::", "pub use other::"),
            ("lib", "may_claim(queued: bool", "may_claim(offered: bool"),
            ("lib", "queued && offered\n}\n", "offered\n}\n"),
            ("roles", "level >= rank(Role::Member) <==>", "level >= rank(Role::Viewer) <==>"),
        ):
            with self.subTest(find=find):
                self.refuse(RULES, source=f"src/{source}.rs", function="can_work" if source == "roles" else "may_claim",
                            find=find, replace=replace)
        kit = (ROOT / KIT.parent / "src/kit.rs").read_text()
        span = kit[kit.index("=> x.0 != y.0,"):kit.index("Rounds { used: 0, limit }") + len("Rounds")]
        self.refuse(find=span, replace=span.replace("!=", "=="))

    def test_comments_and_spaced_attributes(self):
        path = self.root / KIT.parent / "src/kit.rs"
        path.write_text(path.read_text().replace("=> x.0 != y.0,", """=> x.0 != y.0,
            // line comment
            /* outer /* } // */ still inside */
            # [ cfg_attr ( verus_only, verus_spec(ensures untouched) ) ]
            # [ verus_spec ( ensures bare_promise ) ]
            # [ cfg ( verus_only ) ] proof ! { assert(unchanged); }"""))
        for find in ("line comment", "still inside", "untouched", "bare_promise", "unchanged"):
            with self.subTest(find=find):
                self.refuse(find=find, replace="changed")

    def test_edit_cannot_hide_a_proof_across_its_boundary(self):
        path = self.root / KIT.parent / "src/kit.rs"
        path.write_text(path.read_text().replace("pub fn opens(g: Gate) -> bool {", """pub fn opens(g: Gate) -> bool {
            let _ = 8/123; #[cfg(verus_only)] proof! { assert(true); } // */
            ;"""))
        self.refuse(find="123;", replace="*123;")

    def test_edit_cannot_turn_a_macro_into_a_proof(self):
        path = self.root / KIT.parent / "src/kit.rs"
        path.write_text(path.read_text().replace("=> x.0 != y.0,", "=> check_proof! { x.0 != y.0 },"))
        self.refuse(find="check_", replace="")

    def test_expected_diagnostic(self):
        self.refuse(expect_output="precondition not satisfied")

    def test_duplicate_id(self):
        self.refuse(id="may_claim")

    def test_git_environment(self):
        other = self.bin / "other"
        other.mkdir()
        foreign = self.repository(other)
        for name in ("prove", "rules"):
            with self.subTest(name=name):
                done = self.command(name, GIT_DIR=str(other / ".git"), GIT_WORK_TREE=str(other),
                                    GIT_INDEX_FILE=str(other / ".git/index"), CHECK_COMMIT=self.head, CHECK_ENV="1")
                self.assertNotIn(foreign, done.stdout + done.stderr)
                self.assertEqual(done.returncode, 0, done.stderr)
                self.assertIn(f"commit={self.head} tree=clean", done.stdout)

    def test_parent_repository_is_not_the_checkout(self):
        shutil.rmtree(self.root / ".git")
        self.repository(self.bin)
        for name in ("prove", "rules"):
            with self.subTest(name=name):
                done = self.command(name)
                self.assertEqual(done.returncode, 1, done.stderr)
                self.assertNotIn("status=passed", done.stdout)

    def test_ignored_signals(self):
        for sig in ("HUP", "INT", "TERM"):
            with self.subTest(sig=sig):
                self.tool("rustc", f'kill -{sig} "$PROVER"')
                done = subprocess.run(["sh", "-c", f'trap "" {sig}; export PROVER=$$; exec scripts/prove'],
                                      cwd=self.root, env=self.env, capture_output=True, text=True, timeout=20)
                self.assertEqual(done.returncode, 0, done.stderr)
                self.assertIn("check=prove status=passed", done.stdout)

    def test_verify_term(self):
        self.tool("curl", 'kill -TERM "$PPID"')
        for shell in ("/bin/sh", shutil.which("dash")):
            if shell:
                with self.subTest(shell=shell):
                    done = subprocess.run([shell, "scripts/verify.sh"], cwd=self.root, env=self.env, timeout=10)
                    self.assertEqual(list((self.root / "target").iterdir()), [])
                    self.assertEqual(done.returncode, 1)

    def test_aborted_signal_test(self):
        with self.assertRaises(AssertionError):
            self.interrupt("rules", signal.SIGKILL, False)
        group = int(next((self.bin / "ready").iterdir()).name)
        until = time.monotonic() + 2
        while time.monotonic() < until:
            try:
                os.killpg(group, 0)
            except ProcessLookupError:
                return
            except PermissionError:
                pass
            time.sleep(0.02)
        os.killpg(group, signal.SIGKILL)
        self.fail("the stand-in survived a failed signal test")

    def test_signals(self):
        verify = self.scripts / "verify.sh"
        for name, shell in (("rules", None), ("prove", "/bin/sh"), ("prove", shutil.which("dash"))):
            if name == "prove":
                if not shell:
                    continue
                verify.write_text(re.sub(r"^#!.*", f"#!{shell}", verify.read_text()))
            for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
                for group in (False, True):
                    with self.subTest(name=name, shell=shell, sig=sig, group=group):
                        self.interrupt(name, sig, group)

    def test_two_signals(self):
        for _ in range(5):
            self.interrupt("rules", signal.SIGTERM, False, then=signal.SIGHUP)

    def interrupt(self, name, sig, group, then=None):
        ready = self.bin / "ready"
        if ready.exists():
            shutil.rmtree(ready)
        ready.mkdir()
        target = self.root / "target"
        if target.exists():
            shutil.rmtree(target)
        with subprocess.Popen([self.scripts / name], cwd=self.root, start_new_session=True,
                              env={**self.env, "READY": str(ready)}, stdout=subprocess.PIPE, text=True) as child:
            try:
                until = time.monotonic() + 10
                while not any(ready.iterdir()) and child.poll() is None and time.monotonic() < until:
                    time.sleep(0.02)
                self.assertTrue(any(ready.iterdir()))
                (os.killpg if group else os.kill)(child.pid, sig)
                if then:
                    os.kill(child.pid, then)
                self.assertIn(child.wait(timeout=5), [128 + s for s in (sig, then) if s])
                self.assertEqual([p.name for p in target.iterdir()], [])
                self.assertNotIn("status=passed", child.communicate(timeout=5)[0])
            finally:
                for pgid in [child.pid, *(int(p.name) for p in ready.iterdir())]:
                    try:
                        os.killpg(pgid, signal.SIGKILL)
                    except (ProcessLookupError, PermissionError):
                        pass

    def test_fixed_name_through_symlink(self):
        for name in ("prove", "rules"):
            with self.subTest(name=name):
                link = self.bin / f"other-{name}"
                link.symlink_to(self.scripts / name)
                done = self.command(link)
                self.assertEqual(done.returncode, 0, done.stderr)
                self.assertIn(f"check={name} status=passed", done.stdout)
