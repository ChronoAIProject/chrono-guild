"""Runs check_contract.py in a repository of its own, on the small contracts in check_contract.json."""
import copy, json, pathlib, subprocess, sys, tempfile, unittest
from contextlib import contextmanager

HERE = pathlib.Path(__file__).resolve().parent
DATA = json.loads((HERE / "check_contract.json").read_text())
GONE = {"spec/openapi.json": {"paths": {"/v1/parcels": {"get": None}}}}
CHANGELOG = "# Changelog\n\n## Unreleased\n\n## %s\n\nIt is new.\n\n%s\n\n- **%s**\n\n**What acts differently**\n\n- %s\n\n## 1.0.0-draft.10\n\n`listParcels`\n"


def patched(old, patch):
	if not isinstance(patch, dict):
		return patch
	old = old if isinstance(old, dict) else {}
	new = {key: patched(old.get(key), value) for key, value in patch.items() if value is not None}
	return {**{key: value for key, value in old.items() if key not in patch}, **new}


def version(number):
	return {"spec/openapi.json": {"info": {"version": number}}}


class Contracts(unittest.TestCase):
	maxDiff = None

	def setUp(self):
		folder = tempfile.TemporaryDirectory()
		self.addCleanup(folder.cleanup)
		self.root = pathlib.Path(folder.name)
		self.git("init", "-q")
		self.write(DATA["draft"])
		self.commit("v1.0.0-draft.10")

	def git(self, *arguments):
		who = ["-c", "user.name=test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"]
		subprocess.run(["git", *who, *arguments], cwd=self.root, check=True, capture_output=True)

	def commit(self, *tags):
		self.git("add", "-A")
		self.git("commit", "-q", "--allow-empty", "-m", "a draft")
		for tag in tags:
			self.git("-c", "tag.gpgsign=false", "tag", tag)

	@contextmanager
	def tagged(self, tag):
		self.commit(tag)
		try:
			yield
		finally:
			self.git("tag", "-d", tag)

	def write(self, files):
		subprocess.run(["rm", "-rf", str(self.root / "spec")], check=True)
		for name, content in files.items():
			(self.root / name).parent.mkdir(parents=True, exist_ok=True)
			(self.root / name).write_text(json.dumps(content))

	def change(self, *patches):
		files = copy.deepcopy(DATA["draft"])
		for patch in patches:
			files = patched(files, patch)
		self.write(files)

	def check(self):
		command = [sys.executable, str(HERE / "check_contract.py")]
		done = subprocess.run(command, cwd=self.root, capture_output=True, text=True)
		self.assertNotIn("Traceback", done.stderr)
		return done.returncode, done.stdout, done.stderr

	def test_each_case(self):
		for case in DATA["cases"]:
			with self.subTest(case["name"]):
				self.change(case["change"])
				status, said, advice = self.check()
				if case["says"]:
					self.assertCountEqual(said.strip().splitlines(), case["says"])
					self.assertIn("Keep the old form and add the new one beside it.", advice)
					self.assertEqual(status, 1)
				else:
					self.assertEqual(said, "Everything in v1.0.0-draft.10 is still there: 5 operations and 1 events\n")
					self.assertEqual(status, 0)

	def test_a_new_draft_can_break_what_its_changelog_names(self):
		self.change(GONE, version("1.0.0-draft.11"))
		changelog = self.root / "CHANGELOG.md"
		title = "**What you must change**"
		for text, status, says in [
			("# Changelog\n\n## Unreleased\n\n`listParcels`\n", 1, 'needs the part "## 1.0.0-draft.11"'),
			(CHANGELOG % ("1.0.0-draft.11", title, "Something else.", "`listParcels` is gone."), 1, "does not name `listParcels`"),
			(CHANGELOG % ("1.0.0-draft.11", title, "Keep your own list, not `listParcels`.", "More."), 0, ""),
		]:
			changelog.write_text(text)
			done = self.check()
			self.assertEqual(done[0], status, done)
			self.assertIn(says, done[2])

	def test_the_newest_draft_counts_and_no_other_tag(self):
		self.git("tag", "v1.0.0-draft.9")
		self.change(GONE, version("1.0.0-draft.11"))
		self.commit("v1.0.0-draft.11", "v2.0.0", "v0.1.0", "v1", "v1.0.0-draft.x")
		self.assertEqual(self.check()[:2], (0, "Everything in v1.0.0-draft.11 is still there: 4 operations and 1 events\n"))
		self.git("tag", "-d", "v1.0.0-draft.9", "v1.0.0-draft.10", "v1.0.0-draft.11")
		status, _, says = self.check()
		self.assertEqual(status, 1)
		self.assertIn("git fetch --tags", says)

	def test_the_final_version_takes_nothing_from_the_last_draft(self):
		self.change(GONE, version("1.0.0"))
		(self.root / "CHANGELOG.md").write_text(CHANGELOG % ("1.0.0", "**What you must change**", "`listParcels` is gone.", "More."))
		status, said, advice = self.check()
		self.assertEqual((status, said.strip()), (1, "listParcels: is gone"))
		self.assertIn("Keep the old form", advice)

	def test_nothing_goes_after_the_first_final_version(self):
		new = {"spec/openapi.json": {"paths": {"/v1/parcels/{id}/seal": {"put": {"operationId": "sealParcel", "responses": {"204": {}}}}}}}
		self.change(version("1.0.0"))
		self.commit("v1.0.0")

		# Something new needs a higher minor number, and a fix does not.
		for number in ("1.0.0", "1.0.1"):
			self.change(version(number), new)
			status, _, advice = self.check()
			self.assertEqual(status, 1)
			self.assertIn("This is not in v1.0.0: sealParcel.", advice)
			self.assertIn("to 1.1.0,", advice)
		self.change(version("1.0.1"), {"spec/openapi.json": {"info": {"description": "Another text"}}})
		self.assertEqual(self.check()[0], 0)
		self.change(version("1.1.0"), new)
		self.assertEqual(self.check()[0], 0)
		self.commit("v1.1.0")

		# What only a later final version has stays too, whatever the number and the changelog say.
		for number in ("1.1.1", "1.2.0", "1.2.0-draft.1", "1.10.0"):
			self.change(version(number))
			(self.root / "CHANGELOG.md").write_text(CHANGELOG % (number, "**What you must change**", "`sealParcel` is gone.", "More."))
			status, said, advice = self.check()
			self.assertEqual((status, said.strip()), (1, "sealParcel: is gone"))
			self.assertIn("v1.1.0 has this", advice)
			self.assertIn("No version of v1 may take it away", advice)

	def test_the_numbers_of_the_tags_decide_and_not_their_names(self):
		for number in ("1.2.0-draft.2", "1.2.0", "1.10.0", "1.9.3"):
			self.change(version(number))
			self.commit("v" + number)
		self.assertIn("Everything in v1.10.0 is still there", self.check()[1])
		self.git("tag", "-d", "v1.10.0", "v1.9.3")
		self.assertIn("Everything in v1.2.0 is still there", self.check()[1])

	def test_a_schema_on_its_own_counts_wherever_it_stands(self):
		text = {"type": "string"}
		order = {"type": "object", "properties": {"id": text, "item": text}, "required": ["id", "item"]}
		report = lambda name: {"type": "object", "properties": {"orders": {"type": "array", "items": {"$ref": "#/components/schemas/" + name}}}}
		schemas = lambda patch: {"spec/openapi.json": {"components": {"schemas": patch}}}
		for names in (("Report", "Order"), ("Order", "Report")):
			with self.subTest(names):
				parts = {"Report": report("Order"), "Order": order}
				released = schemas({name: parts[name] for name in names}), version("1.0.0-draft.11")
				self.change(*released)
				with self.tagged("v1.0.0-draft.11"):
					self.assertEqual(self.check()[0], 0)
					self.change(*released, schemas({"Copy": order, "Report": report("Copy")}))
					self.assertEqual(self.check()[0], 0)
					self.change(*released, schemas({"Copy": order, "Report": report("Copy"), "Order": {"properties": {"item": None}, "required": ["id"]}}))
					self.assertEqual(self.check()[:2], (1, "Order.item: is gone\n\n"))

	def test_limits_beside_a_reference_count(self):
		parcel = lambda fields: {"spec/openapi.json": {"components": {"schemas": {"Code": {"type": "string", "maxLength": 9}, "Parcel": {"properties": fields}}}}}
		code = {"$ref": "#/components/schemas/Code"}
		released = parcel({"code": code}), version("1.0.0-draft.11")
		self.change(*released)
		self.commit("v1.0.0-draft.11")
		for fields, says in [
			({"state": {"description": "Another text", "default": "sent"}}, None),
			({"state": {"enum": ["packed", "sent"]}}, None),
			({"state": {"enum": ["packed"]}}, "Parcel.state: `sent` is gone"),
			({"state": {"const": "sent"}}, "Parcel.state: `packed` is gone"),
			({"state": {"oneOf": [{"const": "packed"}, {"const": "lost"}]}}, "Parcel.state: `sent` is gone"),
			({"state": {"anyOf": [{"const": "sent"}, {"const": "lost"}]}}, "Parcel.state: `packed` is gone"),
			({"code": {"pattern": "^a"}}, "Parcel.code: has another `pattern` now"),
			({"inside": {"items": {"pattern": "^a"}}}, "Parcel.inside: has another `pattern` now"),
		]:
			with self.subTest(fields):
				self.change(*released, parcel(fields))
				status, said, _ = self.check()
				self.assertEqual((status, said.strip()) if says else status, (1, says) if says else 0)
		for fields, what in [({"code": {"maxLength": 5}}, "maxLength"), ({"way": {"enum": ["ship"]}}, "enum"), ({"state": {"const": "lost"}}, "const")]:
			with self.subTest(fields):
				self.change(*released, parcel(fields))
				status, _, advice = self.check()
				self.assertEqual(status, 1)
				self.assertIn("Teach scripts/check_contract.py what `%s` means on both sides of a reference" % what, advice)

	def test_a_value_has_to_be_on_both_sides_of_a_reference(self):
		ref = lambda name: {"$ref": "#/components/schemas/" + name}
		both = {"All": {"type": "string", "enum": ["packed", "sent"]}, "Named": {"oneOf": [{"const": "packed"}, {"const": "sent"}]}, "Packed": {"type": "string", "enum": ["packed"]}}
		for name in ("All", "Named"):
			with self.subTest(name):
				parcel = lambda to: {"spec/openapi.json": {"components": {"schemas": {**both, "Parcel": {"properties": {"state": {**ref(to), "enum": ["packed", "sent"]}}}}}}}
				self.change(parcel(name), version("1.0.0-draft.11"))
				with self.tagged("v1.0.0-draft.11"):
					self.assertEqual(self.check()[0], 0)
					self.change(parcel("Packed"), version("1.0.0-draft.11"))
					self.assertEqual(self.check()[:2], (1, "Parcel.state: `sent` is gone\n\n"))

	def test_a_schema_that_it_cannot_read_is_no_pass(self):
		same = {"type": "object", "properties": {"color": {"const": "red"}}}
		for schema, why in [
			({"not": {}}, "Parcel.new: teach scripts/check_contract.py what `not` means"),
			({"oneOf": [same, same]}, "scripts/check_contract.py cannot tell two forms of it apart"),
		]:
			self.change({"spec/openapi.json": {"components": {"schemas": {"Parcel": {"properties": {"new": schema}}}}}})
			status, _, says = self.check()
			self.assertEqual(status, 1)
			self.assertIn(why, says)


if __name__ == "__main__":
	unittest.main()
