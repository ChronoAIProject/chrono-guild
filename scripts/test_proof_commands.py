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
GATE = """#!/usr/bin/env python3
import json, os, shutil, signal, sys
from pathlib import Path

if "READY" in os.environ:
    Path(os.environ["READY"]).touch()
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
        for path in ("AGENTS.md", "docs/proofs.md"):
            text = (ROOT / path).read_text()
            for job, command in (("lint", "rules"), ("proofs", "prove")):
                with self.subTest(path=path, job=job):
                    self.assertRegex(text, rf"`{job}`[^.]*`scripts/{command}`")

    def test_programs(self):
        guide = (ROOT / "docs/proofs.md").read_text()
        programs = (
            "env sh python3 git curl uname cat chmod dirname mkdir mktemp mv rm tr shasum perl unzip "
            "rustup rustc rustdoc cargo rustfmt cargo-clippy clippy-driver verus rust_verify z3 "
            "openchrono cc ld ar spec contract-builder"
        )
        self.assertEqual([name for name in programs.split() if f"`{name}`" not in guide], [])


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
            names = []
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

    def refuse(self, **changes):
        config = json.loads((ROOT / KIT).read_text())
        control = config["proof_controls"][0]
        control.update(changes)
        (self.root / KIT).write_text(json.dumps(config))
        done = self.command("prove")
        self.assertEqual(done.returncode, 1, done.stderr)
        self.assertIn(control["id"], done.stderr)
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
            ("validate", "assert(all[i - 1] == *o)", "assert(false)"),
        ):
            with self.subTest(find=find):
                source = f"src/{module}.rs"
                self.assertEqual((ROOT / KIT.parent / source).read_text().count(find), 1)
                function = "opens" if module == "kit" else "identifies"
                self.refuse(source=source, function=function, find=find, replace=replace)
        for addition in ("#[cfg(verus_only)] proof! { assert(false); }",
                         "#[cfg_attr(verus_only, verus_spec(ensures false))]",
                         "#[cfg(verus_only)]\nverus! { proof fn other() {} }"):
            with self.subTest(addition=addition):
                self.refuse(replace="=> false,\n" + addition)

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

    def test_signals(self):
        verify = self.scripts / "verify.sh"
        for name, shell in (("rules", None), ("prove", "/bin/sh"), ("prove", shutil.which("dash"))):
            if name == "prove":
                if not shell:
                    continue
                verify.write_text(re.sub(r"^#!.*", f"#!{shell}", verify.read_text()))
            for sig in (signal.SIGTERM, signal.SIGHUP):
                for group in (False, True):
                    with self.subTest(name=name, shell=shell, sig=sig, group=group):
                        self.interrupt(name, sig, group)

    def interrupt(self, name, sig, group):
        ready = self.bin / "ready"
        ready.unlink(missing_ok=True)
        target = self.root / "target"
        if target.exists():
            shutil.rmtree(target)
        with subprocess.Popen([self.scripts / name], cwd=self.root, start_new_session=True,
                              env={**self.env, "READY": str(ready)}, stdout=subprocess.PIPE, text=True) as child:
            try:
                until = time.monotonic() + 10
                while not ready.exists() and child.poll() is None and time.monotonic() < until:
                    time.sleep(0.02)
                self.assertTrue(ready.exists())
                (os.killpg if group else os.kill)(child.pid, sig)
                self.assertNotEqual(child.wait(timeout=5), 0)
                self.assertEqual([p.name for p in target.iterdir()], [])
                self.assertNotIn("status=passed", child.communicate(timeout=5)[0])
            finally:
                try:
                    os.killpg(child.pid, signal.SIGKILL)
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
