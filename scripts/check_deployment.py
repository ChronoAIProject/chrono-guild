#!/usr/bin/env python3
"""Checks a Guild that runs, through its public operations. docs/check-a-deployment.md has the steps.

restart  failed work starts again and gets done
runner   guild-runner does work, and goes on after a crash
viewer   someone who may only read in an organization sees that, and can only read
key      an agent does work with a key of its own, also through a proxy
outage   work pauses while Guild has lost MongoDB, goes on by itself, and is stored once

It archives everything that it made, also after a failure. Tokens come from the environment, and it prints none.
"""
import argparse, contextlib, http.server, json, os, pathlib, signal, socketserver, subprocess, sys, tempfile, threading, time
import urllib.error, urllib.request, uuid

ROOT = pathlib.Path(__file__).resolve().parent.parent
TARGET = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
# The folder of built programs to check, instead of those from `cargo build`.
PROGRAMS = os.environ.get("GUILD_PROGRAMS")
STAND_IN = ROOT / "crates/guild-service/tests/support/agent.py"
# Of the runner, in seconds.
LEASE = 60
# How long the operator may take to cut a connection or to join it again.
PATIENCE = 900


class Failed(Exception):
	pass


def ensure(true, what):
	if not true:
		raise Failed(what)


def say(text):
	print("  " + text, flush=True)


class Refused(Failed):
	def __init__(self, what, status, problem):
		super().__init__("%s: %s %s" % (what, status, problem.get("detail") or problem.get("title") or ""))
		self.status, self.code = status, problem.get("code")


class Caller:
	def __init__(self, url, token, agent=None):
		self.url, self.token, self.agent = url.rstrip("/"), token, agent

	def acting_as(self, agent):
		return Caller(self.url, self.token, agent)

	def call(self, method, path, body=None, **headers):
		headers = {name.replace("_", "-"): value for name, value in headers.items()}
		headers.update({"Authorization": "Bearer " + self.token, "Idempotency-Key": str(uuid.uuid4())})
		# Some proxies refuse the name that Python sends.
		headers["User-Agent"] = "guild-check"
		if self.agent:
			headers["Acting-As"] = self.agent
		if body is not None:
			headers["Content-Type"] = "application/json"
		data = None if body is None else json.dumps(body).encode()
		for _ in range(6):
			request = urllib.request.Request(self.url + path, data, headers, method=method)
			try:
				with urllib.request.urlopen(request, timeout=30) as answer:
					text = answer.read()
					return json.loads(text) if text else None
			except urllib.error.HTTPError as error:
				text = error.read()
				# The same key makes it safe to send the same request again.
				if error.code in (429, 503):
					time.sleep(min(float(error.headers.get("Retry-After") or 1), 20))
					continue
				try:
					problem = json.loads(text)
				except ValueError:
					problem = {"title": "with an answer that is not from Guild"}
				raise Refused("%s %s" % (method, path), error.code, problem) from None
			except urllib.error.URLError as error:
				raise Failed("%s cannot be reached: %s" % (self.url, error.reason)) from None
		raise Failed("%s %s was refused six times with 429 or 503" % (method, path))

	def answers(self, path):
		"""Asks once. A refusal of the caller is an answer that ends the check."""
		request = urllib.request.Request(self.url + path)
		request.headers = {"Authorization": "Bearer " + self.token, "User-agent": "guild-check"}
		try:
			with urllib.request.urlopen(request, timeout=5):
				return True
		except urllib.error.HTTPError as error:
			if error.code in (401, 403, 404):
				raise Failed("GET %s: %s" % (path, error.code)) from None
			return False
		except OSError:
			return False

	@contextlib.contextmanager
	def stream(self, path):
		headers = {"Authorization": "Bearer " + self.token, "User-Agent": "guild-check", "Accept": "text/event-stream"}
		try:
			with urllib.request.urlopen(urllib.request.Request(self.url + path, headers=headers), timeout=30) as answer:
				yield answer
		except urllib.error.HTTPError as error:
			raise Failed("GET %s: %s" % (path, error.code)) from None
		except OSError as error:
			raise Failed("GET %s: no event arrived (%s)" % (path, error)) from None

	def refused(self, code, method, path, body=None, **headers):
		try:
			self.call(method, path, body, **headers)
		except Refused as error:
			ensure(error.code == code, "%s, instead of `%s`" % (error, code))
			return
		raise Failed("%s %s was allowed" % (method, path))


class Place:
	"""A workspace with one runtime and one agent. Everything is archived at the end."""

	def __init__(self, person, runtime, owner=None):
		self.person, self.runtime, self.owner = person, runtime, owner
		self.made, self.connection = [], None

	def __enter__(self):
		me = self.person.call("GET", "/v1/me")["subject"]
		owner = self.owner or {"type": "person", "id": me}
		wanted = {"owner": owner, "name": "Deployment check", "key_prefix": "C" + uuid.uuid4().hex[:8].upper()}
		self.id = self.person.call("POST", "/v1/workspaces", wanted)["id"]
		self.path = "/v1/workspaces/" + self.id
		self.made.append(self.path)
		say("workspace " + self.id)
		if self.runtime:
			try:
				self.connect(me)
			except BaseException:
				self.__exit__()
				raise
		return self

	def connect(self, me):
		principal = self.runtime.call("GET", "/v1/me")["subject"]
		wanted = {"name": "Deployment check", "principal": principal, "delivery": {"type": "stream"}}
		self.runtime_id = self.person.call("POST", "/v1/runtimes", wanted)["runtime"]["id"]
		self.made.append("/v1/runtimes/" + self.runtime_id)
		self.me, self.connection = me, self.path + "/runtimes/" + self.runtime_id
		self.person.call("PUT", self.connection, {"scopes": ["agents_manage", "work_perform"]})
		self.made.append(self.connection)

	def __exit__(self, *_):
		left = []
		for path in reversed(self.made):
			try:
				if path == self.connection:
					self.person.call("DELETE", path)
					continue
				revision = '"%s"' % self.person.call("GET", path)["revision"]
				self.person.call("PATCH", path, {"state": "archived"}, If_Match=revision)
			except Failed as error:
				left.append("%s (%s)" % (path, error))
		ensure(not left, "please archive this by hand: " + ", ".join(left))

	def item(self, item):
		return self.person.call("GET", "%s/work-items/%s" % (self.path, item))

	def runs(self, item):
		runs = self.person.call("GET", "%s/work-items/%s/runs" % (self.path, item))["items"]
		return sorted(runs, key=lambda run: int(run["fence"]))

	def give(self, agent, goal):
		wanted = {"title": "Deployment check", "goal": goal, "assignee": {"type": "agent", "id": agent}}
		return self.person.call("POST", self.path + "/work-items", wanted)["id"]

	def wait(self, item, status, seconds):
		begun = time.monotonic()
		while True:
			now = self.item(item)
			if now["status"] == status:
				return now
			ensure(now["status"] not in ("completed", "failed", "canceled"), "the work ended as `%s`" % now["status"])
			ensure(time.monotonic() - begun < seconds, "after %s s the work is `%s`" % (seconds, now["status"]))
			time.sleep(1)


def restart(settings):
	with Place(settings.person, settings.runtime) as place:
		wanted = {"name": "Checker", "owner": {"type": "person", "id": place.me}}
		agent = settings.runtime.call("PUT", place.connection + "/agents/checker", wanted)["id"]
		worker = settings.runtime.acting_as(agent)
		item = place.give(agent, "Fail once, and then get done")
		path = "%s/work-items/%s" % (place.path, item)

		first = worker.call("POST", path + "/claim", {})["run"]
		failure = {"code": "deployment_check", "message": "This failure is part of the check"}
		run = "%s/runs/%s" % (place.path, first["id"])
		body = {"failure": failure, "retryable": False}
		worker.call("POST", run + "/fail", body, Fencing_Token=str(first["fence"]))
		failed = place.item(item)
		ensure(failed["status"] == "failed" and failed.get("failure"), "the work is `%s`" % failed["status"])
		say("an agent failed the work for good")

		again = settings.person.call("POST", path + "/start")
		ensure((again["id"], again["status"]) == (item, "queued"), "after the start it is `%s`" % again["status"])
		ensure(not again.get("failure"), "the work still has its failure")
		second = worker.call("POST", path + "/claim", {})["run"]
		ensure(int(second["fence"]) > int(first["fence"]), "the second run has no higher fence")
		say("a person started it again, and the agent claimed it at once")

		late = {"result": {"summary": "Too late"}}
		worker.refused("stale_fence", "POST", run + "/submit", late, Fencing_Token=str(first["fence"]))
		run = "%s/runs/%s" % (place.path, second["id"])
		worker.call("POST", run + "/submit", {"result": {"summary": "Done"}}, Fencing_Token=str(second["fence"]))
		ensure(place.item(item)["status"] == "completed", "the result did not complete the work")
		runs = place.runs(item)
		ensure([bool(run.get("failure")) for run in runs] == [True, False], "the history has other runs: %s" % runs)
		settings.person.refused("invalid_state", "POST", path + "/start")
		say("it is done, the failure is still on the first run, and done work does not start again")


def key(settings):
	ensure(settings.key and settings.key_id, "set GUILD_CHECK_AGENT_KEY, and name the id of the key with --key-id")
	with Place(settings.person, settings.runtime) as place:
		wanted = {"owner": {"type": "person", "id": place.me}}
		agent, other = (
			settings.runtime.call("PUT", place.connection + "/agents/" + name, {"name": name, **wanted})["id"]
			for name in ("checker", "other")
		)
		place.person.call("PUT", "%s/agents/%s/keys/%s" % (place.path, agent, settings.key_id))
		whole_item(place, agent, other, Caller(settings.url, settings.key))
		say("the agent did a whole work item with its key, at the address of Guild")
		if not settings.proxy_url:
			say("the way through a proxy was NOT checked. Name its address with --proxy-url")
			return
		whole_item(place, agent, other, Caller(settings.proxy_url, settings.key))
		say("it did another one through the proxy")
		if not settings.proxy_token:
			say("the event stream of a runtime was NOT checked there. Set GUILD_CHECK_PROXY_TOKEN for it")
			return
		with Caller(settings.proxy_url, settings.proxy_token).stream("/v1/runtimes/%s/events/stream" % place.runtime_id) as events:
			ensure(events.headers.get("Stream-Id"), "the proxy dropped the header `Stream-Id` of the answer")
			told(events, place.give(agent, "Tell the runtime"))
		say("a runtime gets its events through the proxy")


def whole_item(place, agent, other, worker):
	"""Each header that Guild needs from a worker is in a call that cannot succeed without it."""
	with worker.stream(place.path + "/events/stream") as events:
		item = place.give(agent, "Do it with a key")
		told(events, item)
	path = "%s/work-items/%s" % (place.path, item)
	run = worker.call("POST", path + "/claim", {})["run"]
	ensure(run["holder"] == {"type": "agent", "id": agent}, "the work is held by %s" % run["holder"])
	fence = {"Fencing_Token": str(run["fence"])}
	run = "%s/runs/%s" % (place.path, run["id"])
	worker.call("POST", run + "/heartbeat", {}, **fence)
	worker.call("POST", path + "/comments", {"text": "At work"}, Acting_Run=run.rsplit("/", 1)[1])
	try:
		worker.acting_as(other).refused("forbidden", "GET", path)
	except Failed as error:
		raise Failed("the key may act as another agent, or `Acting-As` was dropped: %s" % error) from None
	worker.call("POST", run + "/submit", {"result": {"summary": "Done"}}, **fence)
	ensure(place.item(item)["status"] == "completed", "the result did not complete the work")


def told(events, item):
	begun = time.monotonic()
	for line in events:
		if line.startswith(b"data:") and item.encode() in line:
			return
		ensure(time.monotonic() - begun < 30, "no event about the work arrived in 30 s")
	raise Failed("the stream ended before an event about the work arrived")


def git(folder, *words):
	who = ["-c", "user.name=check", "-c", "user.email=check@localhost"]
	done = subprocess.run(["git", "-C", folder, *who, *words], capture_output=True, text=True)
	ensure(done.returncode == 0, "git %s: %s" % (words[0], done.stderr))
	return done.stdout.strip()


class Machine:
	"""guild-runner on this machine with one agent and a repository, all in a folder that goes away."""

	def __init__(self, settings, place, stand_in, **more):
		self.program = next((path for path in settings.runner if path.exists()), None)
		ensure(self.program, "build it first with `cargo build --release -p guild-runner`")
		self.place, self.temporary = place, tempfile.TemporaryDirectory()
		self.folder = pathlib.Path(self.temporary.name).resolve()
		self.repository = self.folder / "repository"
		self.repository.mkdir()
		git(self.repository, "init", "--quiet", "--initial-branch", "main")
		git(self.repository, "commit", "--quiet", "--allow-empty", "--message", "Begin")
		words = lambda value: json.dumps(str(value))
		lines = [
			"url = " + words(settings.url),
			"runtime = " + words(place.runtime_id),
			# The runner gives only this command the variables that start with GUILD_.
			'token_command = ["printenv", "%s"]' % settings.runtime_token,
			'folder = "state"',
			"lease_seconds = %d" % LEASE,
			*(["[programs]", "claude = " + words(STAND_IN)] if stand_in else []),
			"[[agents]]",
			"workspace = " + words(place.id),
			'id = "checker"',
			'name = "Checker"',
			"owner = " + words(place.me),
			"program = " + words("claude" if stand_in else settings.program),
			'repository = "repository"',
			*("%s = %s" % (name, json.dumps(value)) for name, value in more.items() if value),
		]
		(self.folder / "guild-runner.toml").write_text("\n".join(lines) + "\n")
		self.words = [self.program, "--settings", self.folder / "guild-runner.toml"]

	def check(self):
		checked = subprocess.run([*self.words, "--check"], stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
		ensure(checked.returncode == 0, "`guild-runner --check` failed: " + checked.stderr[-2000:])
		ensure("`checker` works in %s." % self.place.id in checked.stdout, "`guild-runner --check` says: " + checked.stdout)
		say("`guild-runner --check` found the settings right")

	def start(self):
		self.process = subprocess.Popen(self.words, stdin=subprocess.DEVNULL, stdout=self.log, stderr=self.log)

	def __enter__(self):
		self.check()
		self.log = open(self.folder / "log", "a")
		self.start()
		return self

	def __exit__(self, failed, *_):
		# It ends its agents when it stops, and leaves them when it is killed.
		self.process.terminate()
		try:
			self.process.wait(30)
		except subprocess.TimeoutExpired:
			self.process.kill()
			self.process.wait()
		self.log.close()
		if failed:
			print((self.folder / "log").read_text()[-4000:], file=sys.stderr)
		self.temporary.cleanup()

	def agent(self):
		for _ in range(60):
			ensure(self.process.poll() is None, "the runner ended")
			agents = self.place.person.call("GET", self.place.path + "/agents")["items"]
			if agents:
				say("the runner registered its agent")
				return agents[0]["id"]
			time.sleep(1)
		raise Failed("the runner registered no agent")

	def until(self, what, seconds, true):
		begun = time.monotonic()
		while not true():
			ensure(self.process.poll() is None, "the runner ended")
			ensure(time.monotonic() - begun < seconds, "%s: not in %s s" % (what, seconds))
			time.sleep(0.2)

	def keeps_session(self, run):
		return json.loads((self.folder / "state/runs" / (run + ".json")).read_text())["session"]

	def has_made(self, item):
		shown = ["git", "-C", self.repository, "show", "guild/%s:made.txt" % item]
		return subprocess.run(shown, capture_output=True, text=True).stdout.strip() == "hello"

	def made(self, item, done):
		branch = (done["result"].get("output") or {}).get("branch")
		ensure(branch == "guild/" + item, "the result names the branch %s" % branch)
		ensure(self.has_made(item), "made.txt has other text")

	def stop(self):
		self.process.send_signal(signal.SIGTERM)
		ensure(self.process.wait(30) == 0, "the runner did not stop well")


def runner(settings):
	stand_in = settings.program == "stand-in"
	with Place(settings.person, settings.runtime) as place, Machine(settings, place, stand_in, model=settings.model) as machine:
		agent = machine.agent()
		steps = [["write", "made.txt", "hello"], ["say", "I am at work"], ["tool", "finish", {"summary": "Made it"}]]
		plain = "Create the file made.txt that holds only the word hello. Then finish."
		item = place.give(agent, json.dumps(steps) if stand_in else plain)
		machine.made(item, place.wait(item, "completed", 60 if stand_in else 300))
		ensure(place.person.call("GET", "%s/runs/%s/log" % (place.path, place.runs(item)[0]["id"]))["items"], "its log is empty")
		say("an agent did the work on a branch of its own, and its log arrived")
		if stand_in:
			steps = {"first": [["write", "begun.txt", "x"], ["sleep", 600]], "again": steps}
			item = place.give(agent, json.dumps(steps))
			machine.until("the second work began", 60, lambda: list(machine.folder.glob("state/work/%s*/begun.txt" % item)))
			# Without a session on its disk, the next runner rightly tells a new agent to begin with `first`.
			run = place.runs(item)[0]["id"]
			machine.until("its session was on the disk", 60, lambda: machine.keeps_session(run))
			machine.process.kill()
			machine.process.wait()
			machine.start()
			machine.made(item, place.wait(item, "completed", 90))
			ensure(len(place.runs(item)) == 1, "the runner did not go on with the same run")
			say("the runner was killed in the middle and went on with the same run")
		machine.stop()
		say("it stopped when it was asked to")


class Database:
	"""The connection of all replicas to MongoDB, which the operator cuts and joins."""

	def __init__(self, settings, place):
		self.settings, self.place, self.cut = settings, place, False

	def __enter__(self):
		return self

	def __exit__(self, *_):
		# Whatever went wrong, the installation must not stay without its database.
		if self.cut:
			self.connect()

	def do(self, command, plain):
		if not command:
			return say(plain)
		done = subprocess.run(command, shell=True, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=300)
		ensure(done.returncode == 0, "`%s` ended with %s: %s" % (command, done.returncode, done.stderr.strip()[-500:]))

	def answers(self):
		return self.place.person.answers(self.place.path)

	def disconnect(self):
		"""Returns a time from which on Guild stored nothing."""
		self.cut = True
		self.do(self.settings.disconnect, "NOW: cut the connection between every replica of Guild and MongoDB")
		begun = time.monotonic()
		while True:
			ensure(time.monotonic() - begun < PATIENCE, "Guild still reached MongoDB after %d minutes" % (PATIENCE / 60))
			if not self.answers():
				gone = time.monotonic()
				if not self.answers():
					return gone
			time.sleep(1)

	def stay_away(self, until):
		while time.monotonic() < until:
			ensure(not self.answers(), "Guild reached MongoDB again before the lease ended. Were all replicas cut off?")
			time.sleep(1)

	def connect(self):
		self.do(self.settings.reconnect, "NOW: let every replica of Guild reach MongoDB again")
		begun = time.monotonic()
		while not self.answers():
			ensure(time.monotonic() - begun < PATIENCE, "Guild did not reach MongoDB after %d minutes" % (PATIENCE / 60))
			time.sleep(1)
		self.cut = False


def outage(settings):
	with Place(settings.person, settings.runtime) as place, Machine(settings, place, True, at_once=2) as machine:
		agent, beats = machine.agent(), machine.folder / "beats"
		at_work = lambda: beats.stat().st_size if beats.exists() else 0

		def work(name, *more):
			ready, go = (str(machine.folder / name) + end for end in ("-ready", "-go"))
			steps = [["write", "made.txt", "hello"], *more, ["write", ready, "x"], ["wait_for_file", go]]
			item = place.give(agent, json.dumps([*steps, ["tool", "finish", {"summary": "Made it"}]]))
			machine.until("the agent began", 60, pathlib.Path(ready).exists)
			return item, pathlib.Path(go)

		(early, end_early), (late, end_late) = work("early"), work("late", ["beat", str(beats)])
		before = {item: place.runs(item) for item in (early, late)}
		say("an agent is at work on two work items, with leases of %d s" % LEASE)
		with Database(settings, place) as database:
			gone = database.disconnect()
			say("Guild has lost MongoDB. Leave it like that for now")
			end_early.touch()
			machine.until("the agent ends its first work", 25, lambda: machine.has_made(early))
			database.stay_away(gone + LEASE + 3)
			seen = at_work()
			database.stay_away(time.monotonic() + 3)
			ensure(at_work() == seen, "the agent works on without a lease")
			say("its first work is done, and the second one stands still because the lease ended")
			database.connect()
			say("Guild has MongoDB again, after %d s" % (time.monotonic() - gone))
		machine.until("the second work goes on", 60, lambda: at_work() > seen)
		say("the second work goes on by itself")
		end_late.touch()
		for item in (early, late):
			done = place.wait(item, "completed", 90)
			same = [[(run["id"], run["fence"]) for run in runs] for runs in (before[item], place.runs(item))]
			ensure(same[0] == same[1], "Guild took the work away, and it needed another run")
			machine.made(item, done)
			told = place.person.call("GET", "%s/events?limit=200&work_item_id=%s" % (place.path, item))["items"]
			ends = [event for event in told if (event["data"].get("work_item") or {}).get("status") == "completed"]
			ensure(len(ends) == 1, "the events say so: %s" % [event["type"] for event in ends])
		say("both results are stored once, each on the run from before")
		machine.stop()


def viewer(settings):
	ensure(settings.organization, "name the organization with --organization")
	viewer = settings.viewer
	with Place(settings.person, None, {"type": "organization", "id": settings.organization}) as place:
		seen = lambda: [one for one in viewer.call("GET", "/v1/me/workspaces")["workspaces"] if one["id"] == place.id]
		found = seen()
		ensure(found, "the viewer does not find the workspace. Are they in the organization?")
		ensure(found[0]["role"] == "viewer", "their role is `%s`, not `viewer`" % found[0]["role"])
		ensure(not found[0]["entered"], "they are in the workspace already")
		say("the viewer finds the workspace, with the role `viewer`, and was never in it")
		if sys.stdin.isatty():
			say("Now sign in on the board as the viewer. The entry \"Deployment check\" says \"Viewer\" and \"Open to you\".")
			say("Do not open it yet. Press Enter when you have looked.")
			input()
		viewer.call("GET", place.path)
		viewer.refused("forbidden", "POST", place.path + "/work-items", {"title": "No", "goal": "No"})
		ensure(seen()[0]["entered"], "they are still not in the workspace")
		say("they can read and not write, and are in the workspace now")
		if sys.stdin.isatty():
			say("Load the board again. The entry still says \"Viewer\", and \"Open to you\" is gone. Then press Enter.")
			input()


def mock():
	"""A mock on this machine, whose stand-in for NyxID believes what it is told."""
	url = "http://127.0.0.1:%s" % os.environ.get("GUILD_TEST_CHECK_PORT", "28288")
	process = subprocess.Popen([pathlib.Path(PROGRAMS or TARGET / "debug", "guild"), "mock", "--listen", url[7:]], env={**os.environ, "GUILD_LOG": "warn"})
	for _ in range(50):
		try:
			urllib.request.urlopen(url + "/readyz", timeout=5)
			break
		except OSError:
			time.sleep(0.2)
	# Another process on this port would be checked instead.
	ensure(process.poll() is None, "the mock did not start")
	for subject, role in (("ann", "admin"), ("vic", "viewer")):
		body = json.dumps({"organization_id": "north", "subject": subject, "role": role}).encode()
		headers = {"Content-Type": "application/json"}
		urllib.request.urlopen(urllib.request.Request(url + "/mock/organization-memberships", body, headers, method="PUT"))
	os.environ["GUILD_CHECK_PERSON_TOKEN"] = "dev-person-ann"
	os.environ["GUILD_CHECK_RUNTIME_TOKEN"] = "dev-service-svc"
	os.environ["GUILD_CHECK_VIEWER_TOKEN"] = "dev-person-vic"
	os.environ["GUILD_CHECK_AGENT_KEY"] = "dev-agent-key-checker.ann"
	os.environ["GUILD_CHECK_PROXY_TOKEN"] = "dev-svc"
	return url, process


def proxy(guild):
	"""Stands in for NyxID's proxy, which replaces the caller's sign-in with an identity of its own."""
	forwarded = ("accept", "acting-as", "acting-run", "content-type", "fencing-token", "idempotency-key", "if-match", "last-event-id")

	class Handler(http.server.BaseHTTPRequestHandler):
		def pass_on(self):
			headers = {name: self.headers[name] for name in forwarded if self.headers[name]}
			headers["X-NyxID-Identity-Token"] = self.headers["Authorization"][len("Bearer "):]
			body = self.rfile.read(int(self.headers.get("Content-Length") or 0)) or None
			request = urllib.request.Request(guild + self.path, body, headers, method=self.command)
			try:
				answer = urllib.request.urlopen(request, timeout=60)
			except urllib.error.HTTPError as error:
				answer = error
			with answer:
				self.send_response(answer.status)
				for name in ("Content-Type", "Retry-After", "Stream-Id"):
					if answer.headers[name]:
						self.send_header(name, answer.headers[name])
				self.end_headers()
				with contextlib.suppress(OSError):
					while part := answer.read1():
						self.wfile.write(part)

		do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = pass_on
		log_message = lambda *_: None

	# The class for HTTP looks its own name up first, which can take half a minute on a Mac.
	server = socketserver.ThreadingTCPServer(("127.0.0.1", 0), Handler)
	server.daemon_threads = True
	threading.Thread(target=server.serve_forever, daemon=True).start()
	return "http://127.0.0.1:%s" % server.server_address[1]


def main():
	parts = {"restart": restart, "runner": runner, "viewer": viewer, "key": key, "outage": outage}
	parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
	parser.add_argument("parts", nargs="+", choices=parts)
	parser.add_argument("--url", default=os.environ.get("GUILD_URL"), help="the address of Guild, or GUILD_URL")
	parser.add_argument("--mock", action="store_true", help="start a mock and check that")
	parser.add_argument("--organization", help="the organization for `viewer`, in which the person is an admin")
	parser.add_argument("--program", default="stand-in", choices=["stand-in", "claude", "codex"])
	parser.add_argument("--model", help="for a real program")
	parser.add_argument("--key-id", help="for `key`, the id of the agent key in NyxID")
	parser.add_argument("--proxy-url", help="for `key`, the address of Guild's service at NyxID's proxy")
	parser.add_argument("--disconnect", help="for `outage`, a command that cuts Guild off from MongoDB, instead of doing it by hand")
	parser.add_argument("--reconnect", help="for `outage`, the command that undoes it")
	settings = parser.parse_args()
	if settings.mock and "outage" in settings.parts:
		parser.error("a mock has no MongoDB, so there is nothing to cut")
	process = None
	try:
		if settings.mock:
			settings.url, process = mock()
			settings.organization, settings.key_id = "north", "checker"
			settings.proxy_url = proxy(settings.url)
		if not settings.url:
			parser.error("name the address with --url")
		token = os.environ.get
		person = token("GUILD_CHECK_PERSON_TOKEN") or parser.error("GUILD_CHECK_PERSON_TOKEN is missing")
		settings.runtime_token = "GUILD_CHECK_%s_TOKEN" % ("RUNTIME" if token("GUILD_CHECK_RUNTIME_TOKEN") else "PERSON")
		settings.person = Caller(settings.url, person)
		settings.runtime = Caller(settings.url, token(settings.runtime_token))
		if "viewer" in settings.parts:
			viewers = token("GUILD_CHECK_VIEWER_TOKEN") or parser.error("GUILD_CHECK_VIEWER_TOKEN is missing")
			settings.viewer = Caller(settings.url, viewers)
		settings.key, settings.proxy_token = token("GUILD_CHECK_AGENT_KEY"), token("GUILD_CHECK_PROXY_TOKEN")
		folders = [TARGET / kind for kind in (["debug"] if settings.mock else ["release", "debug"])]
		settings.runner = [pathlib.Path(folder, "guild-runner") for folder in ([PROGRAMS] if PROGRAMS else folders)]
		bad = 0
		for part in settings.parts:
			print(part, flush=True)
			try:
				parts[part](settings)
				print("  ok", flush=True)
			except (Failed, subprocess.TimeoutExpired) as error:
				bad += 1
				print("  FAILED: %s" % error, flush=True)
		return 1 if bad else 0
	finally:
		if process:
			process.kill()


if __name__ == "__main__":
	sys.exit(main())
