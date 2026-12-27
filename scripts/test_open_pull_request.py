"""Runs the script open-pull-request from docs/runner.md in repositories of its own, with a `gh` that calls nobody."""
import json, os, pathlib, re, subprocess, tempfile, unittest

PAGE = pathlib.Path(__file__).resolve().parent.parent / "docs/runner.md"
# Lists what `known` says through the filter of the script, and writes down each call.
GH = """#!/bin/sh
echo "$*" >> "$HOME/calls"
[ "$2" = list ] || { echo https://example.com/new; exit; }
while [ "$1" != --jq ]; do shift; done
jq -r "$2" "$HOME/known"
"""


class OpenPullRequest(unittest.TestCase):
	def setUp(self):
		folder = tempfile.TemporaryDirectory()
		self.addCleanup(folder.cleanup)
		self.root = pathlib.Path(folder.name).resolve()
		mine = {"HOME": str(self.root), "PATH": f"{self.root}:{os.environ['PATH']}", "GIT_CONFIG_NOSYSTEM": "1"}
		self.env = {**{name: value for name, value in os.environ.items() if name[:4] != "GIT_" and name != "EMAIL"}, **mine}
		script = re.search(r"^```sh\n(#!/bin/sh\n# Usage: open-pull-request .*?)^```$", PAGE.read_text(), re.M | re.S)[1]
		script, found = re.subn(r"^repository=.*$", f"repository='{self.root}/website'", script, flags=re.M)
		self.assertEqual(found, 1)
		for name, text in {"gh": GH, "open-pull-request": script}.items():
			(self.root / name).write_text(text)
			(self.root / name).chmod(0o755)
		(self.root / "known").write_text("[]")
		self.git("init -q --bare origin")
		self.git("init -q website")
		self.git(f"-C website remote add origin {self.root}/origin")
		self.git("config --global user.name test")
		self.git("config --global user.email test@example.com")
		self.git("-C website commit -q --allow-empty -m first")
		(self.root / "website/.git/info/exclude").write_text("/pull-request.md\n")
		self.folder = self.add("wrk_one")

	def git(self, arguments):
		return subprocess.run(["git", *arguments.split()], cwd=self.root, env=self.env, check=True, capture_output=True, text=True).stdout

	def add(self, item):
		"""A folder as the runner makes it, with a change and a text."""
		folder = self.root / f"work/{item}.0123456789abcdef"
		self.git(f"-C website worktree add -q -b guild/{item} {folder}")
		(folder / "change").write_text("new")
		(folder / "pull-request.md").write_text("text")
		return folder

	def open(self, folder, text="pull-request.md"):
		return subprocess.run(["open-pull-request", "fix: a title", text], cwd=folder, env=self.env, capture_output=True, text=True)

	def pushed(self):
		return self.git("-C origin for-each-ref --format=%(refname)").split()

	def test_pushes_the_branch_of_the_work_item_and_opens_one_draft(self):
		done = self.open(self.folder)
		self.assertEqual(done.stdout, "https://example.com/new\n", done.stderr)
		# One from a fork is not ours.
		theirs, ours = ({"url": f"https://example.com/{fork}", "isCrossRepository": fork} for fork in (True, False))
		(self.root / "known").write_text(json.dumps([theirs, ours]))
		(self.folder / "later").write_text("new")
		done = self.open(self.folder)
		self.assertEqual(done.stdout, "https://example.com/False\n", done.stderr)
		self.assertEqual(self.pushed(), ["refs/heads/guild/wrk_one"])
		self.assertEqual(self.git("-C origin ls-tree --name-only guild/wrk_one").split(), ["change", "later"])
		calls = [call for call in (self.root / "calls").read_text().splitlines() if "pr list" not in call]
		self.assertEqual(len(calls), 1, calls)
		self.assertIn("pr create --draft --repo example/website --head guild/wrk_one --base main ", calls[0])

	def test_refuses_everything_else(self):
		other = self.add("wrk_two")
		self.git(f"-C {other} switch -q -c guild/wrk_three")
		alone = self.add("wrk_four")
		self.git(f"-C {alone} switch -q --detach")
		own = self.root / "work/wrk_five.0123456789abcdef"
		self.git(f"init -q -b guild/wrk_five {own}")
		(self.folder / "inside").mkdir()
		(self.folder / "link").symlink_to(self.root / "known")
		(self.root / "website/.git/info/exclude").write_text("/pull-request.md\n/link\n")
		for folder, text, why in (
			(other, "pull-request.md", "has to be guild/wrk_two"),
			(alone, "pull-request.md", "has to be guild/wrk_four"),
			(self.root / "website", "pull-request.md", "has to be guild/website"),
			(self.root, "pull-request.md", "top folder"),
			(own, "pull-request.md", "top folder"),
			(self.folder / "inside", "pull-request.md", "top folder"),
			(self.folder, "../../known", "in this folder"),
			(self.folder, "link", "that Git ignores"),
			(self.folder, "change", "that Git ignores"),
		):
			with self.subTest(why, folder=folder.name, text=text):
				done = self.open(folder, text)
				self.assertEqual(done.returncode, 1)
				self.assertIn(why, done.stderr)
		self.git("config --global --unset user.email")
		self.assertNotEqual(self.open(self.folder).returncode, 0)
		self.assertEqual(self.pushed(), [])


if __name__ == "__main__":
	unittest.main()
