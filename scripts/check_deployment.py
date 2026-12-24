#!/usr/bin/env python3
"""Checks a Guild that runs, through its public operations. docs/check-a-deployment.md has the steps.

restart  failed work starts again and gets done
runner   guild-runner does work, and goes on after a crash
viewer   someone who may only read in an organization sees that, and can only read
key      an agent does work with a key of its own, also through a proxy

It archives everything that it made, also after a failure. Tokens come from the environment, and it prints none.
"""
import argparse, contextlib, http.server, json, os, pathlib, signal, subprocess, sys, tempfile, threading, time
import urllib.error, urllib.request, uuid

ROOT = pathlib.Path(__file__).resolve().parent.parent
TARGET = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
# The folder of built programs to check, instead of those from `cargo build`.
PROGRAMS = os.environ.get("GUILD_PROGRAMS")
STAND_IN = ROOT / "crates/guild-service/tests/support/agent.py"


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


def runner(settings):
	program = next((path for path in settings.runner if path.exists()), None)
	ensure(program, "build it first with `cargo build --release -p guild-runner`")
	stand_in = settings.program == "stand-in"
	name = "claude" if stand_in else settings.program
	with Place(settings.person, settings.runtime) as place, tempfile.TemporaryDirectory() as folder:
		folder = pathlib.Path(folder).resolve()
		repository = folder / "repository"
		repository.mkdir()
		git(repository, "init", "--quiet", "--initial-branch", "main")
		git(repository, "commit", "--quiet", "--allow-empty", "--message", "Begin")
		words = lambda value: json.dumps(str(value))
		lines = [
			"url = " + words(settings.url),
			"runtime = " + words(place.runtime_id),
			# The runner gives only this command the variables that start with GUILD_.
			'token_command = ["printenv", "%s"]' % settings.runtime_token,
			'folder = "state"',
			"lease_seconds = 60",
			*(["[programs]", "claude = " + words(STAND_IN)] if stand_in else []),
			"[[agents]]",
			"workspace = " + words(place.id),
			'id = "checker"',
			'name = "Checker"',
			"owner = " + words(place.me),
			"program = " + words(name),
			'repository = "repository"',
			*(["model = " + words(settings.model)] if settings.model else []),
		]
		(folder / "guild-runner.toml").write_text("\n".join(lines) + "\n")
		log = open(folder / "log", "a")
		start = lambda: subprocess.Popen(
			[program, "--settings", folder / "guild-runner.toml"], stdin=subprocess.DEVNULL, stdout=log, stderr=log
		)
		process = start()
		try:
			agent = registered(place, process)
			say("the runner registered its agent")
			steps = [["write", "made.txt", "hello"], ["say", "I am at work"], ["tool", "finish", {"summary": "Made it"}]]
			plain = "Create the file made.txt that holds only the word hello. Then finish."
			item = place.give(agent, json.dumps(steps) if stand_in else plain)
			made(place, repository, item, place.wait(item, "completed", 60 if stand_in else 300))
			ensure(place.person.call("GET", "%s/runs/%s/log" % (place.path, place.runs(item)[0]["id"]))["items"], "its log is empty")
			say("an agent did the work on a branch of its own, and its log arrived")
			if stand_in:
				steps = {"first": [["write", "begun.txt", "x"], ["sleep", 600]], "again": steps}
				item = place.give(agent, json.dumps(steps))
				begun = time.monotonic()
				while not list(folder.glob("state/work/%s*/begun.txt" % item)):
					ensure(time.monotonic() - begun < 60, "the second work did not begin")
					time.sleep(0.2)
				process.kill()
				process.wait()
				process = start()
				made(place, repository, item, place.wait(item, "completed", 90))
				ensure(len(place.runs(item)) == 1, "the runner did not go on with the same run")
				say("the runner was killed in the middle and went on with the same run")
			process.send_signal(signal.SIGTERM)
			ensure(process.wait(30) == 0, "the runner did not stop well")
			say("it stopped when it was asked to")
		except BaseException:
			log.flush()
			print((folder / "log").read_text()[-4000:], file=sys.stderr)
			raise
		finally:
			process.kill()
			process.wait()


def registered(place, process):
	for _ in range(60):
		ensure(process.poll() is None, "the runner ended")
		agents = place.person.call("GET", place.path + "/agents")["items"]
		if agents:
			return agents[0]["id"]
		time.sleep(1)
	raise Failed("the runner registered no agent")


def made(place, repository, item, done):
	branch = (done["result"].get("output") or {}).get("branch")
	ensure(branch == "guild/" + item, "the result names the branch %s" % branch)
	ensure(git(repository, "show", branch + ":made.txt").strip() == "hello", "made.txt has other text")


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

	server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
	server.daemon_threads = True
	threading.Thread(target=server.serve_forever, daemon=True).start()
	return "http://127.0.0.1:%s" % server.server_port


def main():
	parts = {"restart": restart, "runner": runner, "viewer": viewer, "key": key}
	parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
	parser.add_argument("parts", nargs="+", choices=parts)
	parser.add_argument("--url", default=os.environ.get("GUILD_URL"), help="the address of Guild, or GUILD_URL")
	parser.add_argument("--mock", action="store_true", help="start a mock and check that")
	parser.add_argument("--organization", help="the organization for `viewer`, in which the person is an admin")
	parser.add_argument("--program", default="stand-in", choices=["stand-in", "claude", "codex"])
	parser.add_argument("--model", help="for a real program")
	parser.add_argument("--key-id", help="for `key`, the id of the agent key in NyxID")
	parser.add_argument("--proxy-url", help="for `key`, the address of Guild's service at NyxID's proxy")
	settings = parser.parse_args()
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
