#!/usr/bin/env python3
"""Stands in for Claude Code and for the app server of Codex. It does what the goal of the work item says.

The goal is JSON, either a list of steps or {"first": steps, "again": steps, "review": [steps, ...], "route": steps}.
Any other goal needs no steps.
"""
import json, os, queue, re, subprocess, sys, threading, time, urllib.request
from concurrent.futures import ThreadPoolExecutor

CODEX = "app-server" in sys.argv
heard, waiting, session = queue.Queue(), queue.Queue(), None
settings, turn = {}, None
roots = []
mark = None


def send(message):
	sys.stdout.write(json.dumps(message) + "\n")
	sys.stdout.flush()


def argument(name):
	return sys.argv[sys.argv.index(name) + 1] if name in sys.argv else None


def read_claude():
	for line in sys.stdin:
		waiting.put(json.loads(line)["message"]["content"][0]["text"])
	os._exit(0)


def use(requests):
	"""Codex counts over the whole session. It keeps the sum, and says it again when the session goes on."""
	kept = os.path.join(os.environ.get("CODEX_HOME") or os.environ["TMPDIR"], "used-" + session)
	requests += int(open(kept).read()) if os.path.exists(kept) else 0
	open(kept, "w").write(str(requests))
	total, last = ({"inputTokens": 100 * count, "outputTokens": 10 * count} for count in (requests, 1))
	if requests:
		update = {"threadId": session, "turnId": turn or "the-last-one", "tokenUsage": {"total": total, "last": last}}
		send({"method": "thread/tokenUsage/updated", "params": update})


def read_codex():
	global session, turn
	for line in sys.stdin:
		message = json.loads(line)
		if "id" not in message:
			continue
		method, params, error = message["method"], message.get("params"), None
		silent = False
		result = {}
		if method == "skills/list":
			known = [{"path": "/%s/SKILL.md" % scope, "scope": scope} for scope in ("user", "repo", "system", "admin")]
			for root in roots:
				# Codex also looks into deeper folders.
				found = sorted(folder for folder, _, files in os.walk(root, followlinks=True) if "SKILL.md" in files)
				for folder in found:
					path = os.path.join(os.path.realpath(folder), "SKILL.md")
					about = {"name": os.path.basename(folder), "description": open(path).read()}
					known.append({"path": path, "scope": "user", **about})
			result = {"data": [{"cwd": params["cwds"][0], "skills": known, "errors": []}]}
		elif method == "skills/extraRoots/set":
			roots[:] = params["extraRoots"]
		elif method in ("thread/start", "thread/resume"):
			settings.update(params)
			session = params.get("threadId") or "thread-" + os.urandom(4).hex()
			settings["again"] = "threadId" in params
			if params["config"]["projects"][os.getcwd()]["trust_level"] != "untrusted":
				sys.exit("it would read settings from its folder")
			short = params.get("excludeTurns", False)
			if "excludeTurns" in params and not (settings["again"] and short is True):
				sys.exit("only a session that goes on has a history to leave out")
			if settings["again"]:
				open("../../../resumed", "a").write("without its history\n" if short else "with its history\n")
			# Codex does not say then what a session has used that an older version began.
			silent = short and os.path.exists("../../../older_session")
			if short and os.path.exists("../../../older_codex"):
				text = "thread/resume.excludeTurns requires experimentalApi capability"
				error, session = {"code": -32600, "message": text}, None
			elif session == "gone":
				error, session = {"code": -1, "message": "no such thread"}, None
			elif params.get("model") == "unknown":
				error, session = {"code": -1, "message": "no such model"}, None
			result = {"thread": {"id": session}}
		elif method == "turn/start":
			turn = "turn-" + os.urandom(4).hex()
			result = {"turn": {"id": turn}}
		elif method == "turn/steer" and params["expectedTurnId"] != turn:
			error = {"code": -1, "message": "no active turn to steer"}
		send({"id": message["id"], "error": error} if error else {"id": message["id"], "result": result})
		if not error and method == "thread/resume" and not silent:
			use(0)
		if not error and method in ("turn/start", "turn/steer"):
			for part in params["input"]:
				heard.put(part["text"])
	os._exit(0)


def hear(timeout=None):
	"""The next text, as soon as the agent can take it."""
	if CODEX:
		return heard.get(timeout=timeout)
	text = waiting.get(timeout=timeout)
	send({"type": "user", "isReplay": True, "message": {"role": "user", "content": [{"type": "text", "text": text}]}})
	return text


def say(text):
	if CODEX:
		send({"method": "item/completed", "params": {"threadId": session, "item": {"type": "agentMessage", "id": "i", "text": text}}})
	else:
		send({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}})


def end(last):
	global turn
	if CODEX:
		say(last)
		use(1)
		turn = None
		send({"method": "turn/completed", "params": {"threadId": session, "turn": {"id": "t", "status": "completed"}}})
	else:
		usage = {"input_tokens": 100, "output_tokens": 10}
		send({"type": "result", "subtype": "success", "is_error": False, "result": last, "usage": usage, "total_cost_usd": 0.25})


def server():
	if CODEX:
		place = settings["config"]["mcp_servers.guild"]
		return place["url"], place["http_headers"]
	place = json.load(open(argument("--mcp-config")))["mcpServers"]["guild"]
	return place["url"], place["headers"]


def tool(name, arguments):
	url, headers = server()
	body = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": arguments}}
	if name == "list_tools":
		body.update(method="tools/list", params={})
	request = urllib.request.Request(url, json.dumps(body).encode(), {**headers, "Content-Type": "application/json"})
	result = json.load(urllib.request.urlopen(request, timeout=100))["result"]
	if name == "list_tools":
		return json.dumps({tool["name"]: tool["inputSchema"]["properties"] for tool in result["tools"]})
	text = result["content"][0]["text"]
	return ("refused: " if result["isError"] else "") + text


def told(text):
	"""What others wrote, out of the marks that the instructions name."""
	instructions = settings.get("developerInstructions") if CODEX else open(argument("--append-system-prompt-file")).read()
	word = re.search(r"<others-([\w-]+)>", instructions).group(1)
	return json.loads(re.search(f"<others-{word}>\n(.*?)\n</others-{word}>", text, re.S).group(1))


def follow(steps):
	global mark
	last, results = "Done", {"work": json.dumps(found.get("work_item")), "told": json.dumps(found), "text": text}

	def fill(value):
		if isinstance(value, dict):
			return {name: fill(part) for name, part in value.items()}
		if isinstance(value, list):
			return [fill(part) for part in value]
		if isinstance(value, str) and value.startswith("$"):
			name, *fields = value[1:].split(".")
			if not fields:
				return results[name]
			part = json.loads(results[name])
			for field in fields:
				part = part[int(field)] if isinstance(part, list) else part[field]
			return part
		return value

	for step in steps:
		if step[0] == "parallel":
			with ThreadPoolExecutor() as pool:
				list(pool.map(follow, step[1:]))
			continue
		what, rest = step[0], fill(step[1:])
		if what == "write":
			open(rest[0], "a").write(rest[1])
		elif what == "sleep":
			time.sleep(rest[0])
		elif what == "say":
			say(rest[0])
		elif what == "use":
			# Claude Code says it only at the end of a turn. Codex says the old sum once more when a limit stops a turn.
			if CODEX:
				use(rest[0] if rest else 1)
		elif what == "last":
			last = rest[0]
		elif what == "tool":
			results[rest[0]] = tool(rest[0], rest[1])
		elif what == "repeat":
			results[rest[0]] = "x" * rest[1]
		elif what == "hear":
			results["heard"] = json.dumps(told(hear()))
		elif what == "beat":
			beat = "import os,sys,time\nos.setsid()\nwhile True:\n\topen(sys.argv[1],'a').write('x'); time.sleep(0.1)"
			# The guard of the test finds it by the name of the folder.
			subprocess.Popen([sys.executable, "-c", beat, os.path.abspath(rest[0])])
		elif what == "end":
			end(last)
			hear()
			last = "Done"
		elif what == "wait_for_file":
			while not os.path.exists(rest[0]):
				time.sleep(0.05)
		elif what == "leave_message":
			# It is there, and the agent has not looked at it.
			while waiting.empty():
				time.sleep(0.05)
		elif what == "mark_end":
			mark = rest[0]
		elif what == "environment":
			started = {"environment": dict(os.environ), "arguments": sys.argv, "settings": settings}
			plugin = argument("--plugin-dir")
			if plugin:
				# It goes with the program.
				started["plugin"] = os.listdir(plugin)
				skills = os.path.join(plugin, "skills")
				started["skills"] = {name: os.path.realpath(os.path.join(skills, name)) for name in os.listdir(skills)}
			json.dump(started, open(rest[0], "w"))
		elif what == "die":
			os._exit(1)
	return last


# The test holds up the program before it says anything.
if os.path.exists("../../../hold_programs"):
	open("../../../program_is_held", "w").close()
	time.sleep(600)
# Files in the folder must not be able to give it more rights.
if not CODEX and (argument("--setting-sources") not in ("", "user") or "--strict-mcp-config" not in sys.argv):
	sys.exit("it would read settings from its folder")
if any(name.startswith("GUILD_") and name != "GUILD_RUNNER_PROGRAM" for name in os.environ):
	sys.exit("it can see what only the runner needs")

threading.Thread(target=read_codex if CODEX else read_claude, daemon=True).start()
if not CODEX:
	session = argument("--resume") or "session-" + os.urandom(4).hex()
	settings["again"] = "--resume" in sys.argv
	if session == "gone":
		sys.exit("No conversation found with session ID: gone")
	send({"type": "system", "subtype": "init", "session_id": session})
# Without the work it could only guess, so a text that does not say it ends the program here.
text = hear()
found = told(text)
goal = found.get("work_item", {}).get("goal", "")
if "ask" in found:
	body = found["ask"]["body"]
	if body["kind"] == "routing":
		goal = json.dumps(json.loads(goal)["route"])
	else:
		goal = json.dumps(json.loads(goal)["review"][body["round"] - 1]) if "round" in body else body["text"]
steps = json.loads(goal) if goal[:1] in "[{" else []
if os.path.exists("../../../steps.json"):
	steps = json.load(open("../../../steps.json"))
if isinstance(steps, dict):
	steps = steps["again" if settings["again"] else "first"]
while True:
	last = follow(steps)
	end(last)
	if mark:
		# The runner can read the end of the turn now, also if this program is killed.
		open(mark, "w").close()
	steps = []
	hear()
