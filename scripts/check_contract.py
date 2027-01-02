#!/usr/bin/env python3
"""Compares the contract in spec/ with the one of the newest tag, and fails if something was taken away.

Until the first final version has a tag, a draft with a higher number may do what spec/versioning.md calls breaking,
and CHANGELOG.md must name it there. After that, nothing may. What is new since a final version needs a higher minor
number. The tags have to be in this clone. `git fetch --tags` gets them.

It reads openapi.json, events/ and signing/vectors.json. It sees no change in what a text promises.
"""
import glob, json, math, re, subprocess, sys
from collections import namedtuple

VERSION = r"1\.(\d+)\.(\d+)(?:-draft\.(\d+))?"
CHANGES = "**What you must change**"

LEAST = ("minLength", "minItems", "minimum")
MOST = ("maxLength", "maxItems", "maxProperties", "maximum", "x-max-bytes")
SAME = ("format", "pattern")
# What a number can be at most, if the contract does not say it.
HIGHEST = {"uint32": 2**32 - 1}
# Of these, a new one needs a rule here before the contract can use it.
KNOWN = {*LEAST, *MOST, *SAME, "type", "enum", "const", "oneOf", "anyOf", "$ref", "items", "properties", "required"}
KNOWN |= {"additionalProperties", "propertyNames", "title", "description", "default", "$schema", "$id", "$defs"}
# On a list of values or kinds that gets no new one in v1. Every other list can grow.
COMPLETE = "x-complete"
KNOWN.add(COMPLETE)

ANYTHING = {}
# Beside a reference, these say nothing about the value. Everything else there narrows it.
WORDS = {"title", "description", "default"}
LISTS = {"const", "enum", "oneOf", "anyOf"}
# The comparison knows a schema by its `id`, so each narrowed one is made once and kept together with its reference.
NARROWED = {}
# The field that tells the kinds of an object apart.
TAGS = ("type", "kind", "event_type")

# `name` is what the changelog has to mention.
Break = namedtuple("Break", "place name what")


def git(*arguments):
	return subprocess.run(["git", *arguments], check=True, capture_output=True, text=True).stdout


class Contract:
	def __init__(self, names, read):
		self.api = json.loads(read("spec/openapi.json"))
		self.vectors = json.loads(read("spec/signing/vectors.json"))["cases"]
		events = [name for name in names if name.startswith("spec/events/") and name.endswith(".json")]
		self.events = {name[len("spec/events/") : -len(".json")]: json.loads(read(name)) for name in events}
		self.version = self.api["info"]["version"]
		self.operations = {
			operation["operationId"]: (method.upper() + " " + path, operation)
			for path, methods in self.api["paths"].items()
			for method, operation in methods.items()
		}


def listed_values(root, node):
	if len(LISTS & node.keys()) != 1:
		return []
	choices = forms(root, node)
	if any(kind != "value" for kind, _ in choices):
		return []
	return [value for _, value in choices]


def narrowed(root, node, target, limits):
	"""The schema behind a reference with the limits that stand beside it. A value has to be allowed by both."""
	if id(node) not in NARROWED:
		lists, both = sorted(LISTS & limits.keys()), sorted(limits.keys() & target.keys() - LISTS)
		if lists and LISTS & target.keys():
			allowed = set(listed_values(root, target))
			values = [value for value in listed_values(root, limits) if value in allowed]
			if not values:
				both = lists
			target = {key: value for key, value in target.items() if key not in LISTS}
			limits = {**{key: value for key, value in limits.items() if key not in LISTS}, "enum": values}
		if both:
			sys.exit("Teach scripts/check_contract.py what `%s` means on both sides of a reference: %s" % (both[0], json.dumps(node)[:200]))
		NARROWED[id(node)] = node, {**target, **limits}
	return NARROWED[id(node)][1]


def resolve(root, node, reached=None):
	"""The node behind a reference, and its name. It has no name if the reference narrows it."""
	name, node = None, ANYTHING if node is True else node
	while "$ref" in node:
		path = node["$ref"].split("/")[1:]
		if reached is not None and path[:2] == ["components", "schemas"]:
			reached.add(path[2])
		limits = {key: value for key, value in node.items() if key != "$ref" and key not in WORDS}
		target = root
		for step in path:
			target = target[step]
		name, node = (None, narrowed(root, node, target, limits)) if limits else (path[-1], target)
	return name, node


def forms(root, node, reached=None):
	"""Every form that a value can have: one of the listed values, a kind of object, or a type."""
	name, node = resolve(root, node, reached)
	found = []
	for choice in node.get("oneOf") or node.get("anyOf") or []:
		found += forms(root, choice, reached).items()
	for value in node.get("enum", [node["const"]] if "const" in node else []):
		found.append((("value", value), node))
	if not found:
		tags = [node.get("properties", {}).get(tag, {}).get("const") for tag in TAGS]
		kinds = [("kind", tag) for tag in tags if tag is not None]
		types = node.get("type", "anything")
		found = [(form, node) for form in kinds[:1] or [("type", t) for t in ([types] if isinstance(types, str) else types)]]
	if len(dict(found)) < len(found):
		sys.exit("%s: scripts/check_contract.py cannot tell two forms of it apart" % (name or json.dumps(node)[:200]))
	return dict(found)


class Comparison:
	def __init__(self, old, new):
		self.old, self.new = old, new
		self.breaks, self.seen, self.inside = {}, set(), []
		self.reached = set()
		for name, (address, operation) in old.operations.items():
			self.operation(name, address, operation)
		for name, event in old.events.items():
			if name in new.events:
				self.schema(name, name, event, new.events[name], event, new.events[name], sent=False)
			else:
				self.found("the event " + name, name, "is gone")
		# What these schemas reach themselves does not count, because then their order would decide.
		used = frozenset(self.reached)
		# Guild reads these two in a token. ConfirmedRequest also uses `else`, which this check does not handle.
		for name, before in old.api["components"]["schemas"].items():
			if name not in new.api["components"]["schemas"]:
				self.found(name, name, "is gone")
			elif name not in used and name not in ("ConfirmedAnswer", "ConfirmedRequest"):
				self.api_schema(name, name, before, new.api["components"]["schemas"][name], sent=False)
		for case in old.vectors:
			if case not in new.vectors:
				self.found("signing/vectors.json", case["name"], "`%s` has changed or is gone" % case["name"])

	def found(self, place, name, what):
		self.breaks[Break(place, name, what)] = None

	def operation(self, name, address, old):
		if name not in self.new.operations:
			now = [other for other, (at, _) in self.new.operations.items() if at == address]
			return self.found(name, name, "is called `%s` now" % now[0] if now else "is gone")
		moved, new = self.new.operations[name]
		if moved != address:
			self.found(name, name, "moved from `%s` to `%s`" % (address, moved))
		for key, called in (("x-core", "the core set"), ("x-people", "the set for people")):
			if old.get(key) and not new.get(key):
				self.found(name, name, "is not in %s any more" % called)
		if old.get("security") == [] != new.get("security"):
			self.found(name, name, "needs a token now")

		before, after = ({(p["in"], p["name"]): p for p in o.get("parameters", [])} for o in (old, new))
		for key in {**before, **after}:
			place, needed = "%s, %s `%s`" % (name, *key), after.get(key, {}).get("required")
			# Whether one in the path is there is part of the address.
			if key[0] == "path":
				pass
			elif key not in after:
				self.found(place, key[1], "is gone")
			elif needed and not before.get(key, {}).get("required"):
				self.found(place, key[1], "is required now")
			if key in before and key in after:
				self.api_schema(place, key[1], before[key]["schema"], after[key]["schema"], sent=True)

		before, after = old.get("requestBody"), new.get("requestBody")
		if after and after.get("required") and not (before and before.get("required")):
			self.found(name, name, "needs a body now")
		if before:
			self.content(name, "the body", before, after or {}, sent=True)
		for status, before in old["responses"].items():
			if status in new["responses"]:
				before, after = resolve(self.old.api, before, self.reached)[1], resolve(self.new.api, new["responses"][status])[1]
				self.content(name, "the answer " + status, before, after, sent=False)
				for header in before.get("headers", {}):
					if header not in after.get("headers", {}):
						self.found("%s, the answer %s, header `%s`" % (name, status, header), header, "is gone")
			# An error that no longer comes harms nobody.
			elif int(status) < 400:
				self.found(name, name, "does not answer %s any more" % status)
		if "x-stream-item" in old:
			self.api_schema(name + ", the stream", name, old["x-stream-item"], new.get("x-stream-item", {}), sent=False)

	def content(self, name, part, old, new, sent):
		for kind, before in old.get("content", {}).items():
			after = new.get("content", {}).get(kind)
			place = "%s, %s" % (name, part)
			if after is None:
				self.found(place, name, "is not `%s` any more" % kind)
			else:
				self.api_schema(place, name, before.get("schema", {}), after.get("schema", {}), sent)

	def api_schema(self, place, name, old, new, sent):
		self.schema(place, name, self.old.api, self.new.api, old, new, sent)

	def schema(self, place, name, old_root, new_root, old, new, sent):
		"""`sent` is whether callers write it. Otherwise they read it, and then it must not get wider either."""
		(old_name, old), (new_name, new) = resolve(old_root, old, self.reached), resolve(new_root, new)
		if old_name and old_name == new_name:
			place = name = old_name
		pair = (id(old), id(new), sent)
		if pair in self.inside or (place, *pair) in self.seen:
			return
		self.seen.add((place, *pair))
		self.inside.append(pair)
		before, after = forms(old_root, old, self.reached), forms(new_root, new)
		if old.get(COMPLETE) and not new.get(COMPLETE):
			self.found(place, name, "can grow now, and it was complete")
		for form, was in before.items():
			kind, value = form
			if form in after:
				if kind != "value":
					inner = place if kind == "type" or len(before) == 1 else "%s `%s`" % (place, value)
					self.form(inner, name, old_root, new_root, was, after[form], sent)
			elif kind == "type":
				self.found(place, name, "cannot be %s any more" % value)
			elif not (sent and ("type", was.get("type", "object")) in after):
				self.found(place, str(value), "`%s` is gone" % value)
		for kind, value in after.keys() - before.keys():
			if kind == "type" and not sent and ("type", "anything") not in before:
				self.found(place, name, "can also be %s now" % value)
			elif kind != "type" and (old.get(COMPLETE) or new.get(COMPLETE)):
				self.found(place, str(value), "`%s` is new, and this list is complete" % value)
		self.inside.pop()

	def form(self, place, name, old_root, new_root, old, new, sent):
		if unknown := new.keys() - KNOWN:
			sys.exit("%s: teach scripts/check_contract.py what `%s` means" % (place, min(unknown)))
		# Whoever reads a value is ready for all that fits the wider range.
		for key in LEAST if sent else ():
			if key in new and new[key] > old.get(key, 0 if key != "minimum" else -math.inf):
				self.found(place, name, "has a higher `%s` now, %s" % (key, new[key]))
		for key in MOST if sent else ():
			most = HIGHEST.get(old.get("format"), math.inf) if key == "maximum" else math.inf
			if key in new and new[key] < old.get(key, most):
				self.found(place, name, "has a lower `%s` now, %s" % (key, new[key]))
		for key in SAME:
			if old.get(key) != new.get(key) and not (sent and key not in new):
				self.found(place, name, "has another `%s` now" % key)
		for key in ("items", "additionalProperties", "propertyNames"):
			before, after = old.get(key, True), new.get(key, True)
			if isinstance(before, dict) and isinstance(after, dict):
				self.schema(place, name, old_root, new_root, before, after, sent)
			elif before is not False and after is not True and before != after:
				self.found(place, name, "allows less in `%s` now" % key)
		before, after = old.get("properties", {}), new.get("properties", {})
		had, needs = set(old.get("required", [])), set(new.get("required", []))
		for field in before:
			inner = "%s.%s" % (place, field)
			if field not in after:
				self.found(inner, field, "is gone")
				continue
			self.schema(inner, field, old_root, new_root, before[field], after[field], sent)
			if not sent and field in had - needs:
				self.found(inner, field, "can be absent now")
		if sent:
			for field in needs - had:
				self.found("%s.%s" % (place, field), field, "is required now")


def order(version):
	"""Sorts versions of v1. The drafts of a version come before it. None if it is something else."""
	number = re.fullmatch(VERSION, version)
	return number and (int(number[1]), int(number[2]), int(number[3]) if number[3] else math.inf)


def final(version):
	return order(version)[2] == math.inf


def tagged():
	"""The versions that have a tag, the newest one last."""
	versions = [tag[1:] for tag in git("tag", "--list", "v1.*").split() if order(tag[1:])]
	if not versions:
		sys.exit("No version has a tag in this clone. Get the tags with `git fetch --tags`.")
	return sorted(versions, key=order)


def must_change(changelog, version):
	"""What the changelog tells callers to change for this draft. None if it does not have the draft."""
	section = re.search(r"^## %s\n(.*?)(?=^## |\Z)" % re.escape(version), changelog, re.S | re.M)
	if not section:
		return None
	return section[1].partition(CHANGES)[2].partition("\n**")[0]


def main():
	versions = tagged()
	tag = "v" + versions[-1]
	old = Contract(git("ls-tree", "-r", "--name-only", tag, "spec").split(), lambda name: git("show", tag + ":" + name))
	read = lambda name: open(name, encoding="utf-8").read()
	new = Contract(glob.glob("spec/events/*.json"), read)
	if not order(new.version):
		sys.exit("%s is no version of v1." % new.version)
	# It meets everything in the branch, also what is new. So a rule that is missing here shows now and not later.
	Comparison(new, new)
	breaks = list(Comparison(old, new).breaks)
	size = "%d operations and %d events" % (len(old.operations), len(old.events))
	if not breaks:
		print("Everything in %s is still there: %s" % (tag, size))
		# Seen from the new contract, what is new looks as if the old one had taken it away.
		added = sorted({place for place, _, _ in Comparison(new, old).breaks})
		if added and final(old.version) and order(new.version)[0] == order(old.version)[0]:
			sys.exit("""This is not in %s: %s.
Raise CONTRACT_VERSION in guild-contract to 1.%d.0, so that the number says what a Guild can do."""
				% (tag, ", ".join(added), order(old.version)[0] + 1))
		return
	for place, _, what in breaks:
		print("%s: %s" % (place, what))
	print()
	keep = "%s has this, and a product can be built on it. Keep the old form and add the new one beside it." % tag
	if any(map(final, versions)):
		sys.exit(keep + "\nNo version of v1 may take it away. spec/versioning.md has the rules.")
	if final(new.version) or order(new.version) <= order(old.version):
		sys.exit(keep + """
If it has to go, raise CONTRACT_VERSION in guild-contract above %s, and say what to change in CHANGELOG.md,
under "## 1.0.0-draft.%d" and "%s". In the core set and the set for people, the new form comes
one draft before the old one goes. spec/versioning.md has the rules.""" % (old.version, order(old.version)[2] + 1, CHANGES))
	entry = must_change(read("CHANGELOG.md"), new.version)
	if entry is None:
		sys.exit("CHANGELOG.md needs the part \"## %s\" with \"%s\"." % (new.version, CHANGES))
	unnamed = sorted({name for _, name, _ in breaks if "`%s`" % name not in entry})
	if unnamed:
		sys.exit("Say in CHANGELOG.md what to change on the other side, under \"## %s\" and \"%s\". It does not name %s."
			% (new.version, CHANGES, ", ".join("`%s`" % name for name in unnamed)))
	print("%s breaks this, and CHANGELOG.md says what to change." % new.version)


if __name__ == "__main__":
	main()
