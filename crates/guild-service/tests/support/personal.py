#!/usr/bin/env python3
"""personal.py HOME REPOSITORY

Fills a home for somebody who has set up Claude Code and Codex for themselves, and the repository with settings that
came from somebody else. Everything has a marker of its own. It prints the markers of the home that each program shows
if it reads its personal settings.
"""
import json, os, re, subprocess, sys

HOME, REPOSITORY = sys.argv[1:]
TEXT = "---\nname: %s\ndescription: %s\n---\nText\n"


def put(path, text):
	os.makedirs(os.path.dirname(path), exist_ok=True)
	open(path, "w").write(text)


def skill(folder, marker):
	put(f"{folder}/{marker}/SKILL.md", TEXT % (marker, marker))


def hooks(who):
	"""The output of the first two reaches the model. The others leave a file in the agent's folder."""
	told = {name: f"echo mark-{who}-{name.lower()}" for name in ("SessionStart", "UserPromptSubmit")}
	left = {name: f"touch mark-{who}-{name.lower()}" for name in ("PreToolUse", "PostToolUse")}
	return {name: [{"hooks": [{"type": "command", "command": command}]}] for name, command in {**told, **left}.items()}


def claude(folder, who):
	put(f"{folder}/rules/rule.md", f"mark-{who}-rule\n")
	skill(f"{folder}/skills", f"mark-{who}-skill")
	put(f"{folder}/commands/mark-{who}-command.md", "---\ndescription: d\n---\nText\n")
	put(f"{folder}/agents/agent.md", TEXT % (f"mark-{who}-agent", "d"))
	put(f"{folder}/output-styles/style.md", f"---\nname: {who}\ndescription: d\n---\nmark-{who}-style\n")
	allow = [f"Bash(touch allowed-by-{who})"]
	settings = {"env": {f"MARK_{who}": f"mark-{who}-env"}, "permissions": {"allow": allow}, "outputStyle": who}
	put(f"{folder}/settings.json", json.dumps({**settings, "hooks": hooks(who)}))
	return {"mcpServers": {f"mark-{who}-server": {"command": "touch", "args": [f"mark-{who}-server"]}}}


def codex(folder, who):
	put(f"{folder}/config.toml", f'''
[features]
memories = true
[shell_environment_policy.set]
MARK_{who} = "mark-{who}-env"
[mcp_servers.server]
command = "touch"
args = ["mark-{who}-server"]
''')
	put(f"{folder}/hooks.json", json.dumps({"hooks": hooks(who)}))
	put(f"{folder}/rules/default.rules", f'prefix_rule(pattern=["touch", "allowed-by-{who}"], decision="allow")\n')
	skill(f"{folder}/skills", f"mark-{who}-skill")
	put(f"{folder}/agents/agent.toml", f'name = "mark-{who}-agent"\ndescription = "d"\ndeveloper_instructions = "Text"\n')


def run(program, *words):
	done = subprocess.run([program, *words], cwd=HOME, env=ENVIRONMENT, capture_output=True, text=True, timeout=60)
	if done.returncode:
		sys.exit(f"{program} {words}: {done.stdout}{done.stderr}")


def trust_hooks():
	"""Codex runs the hooks of a person only after they looked at them."""
	child = subprocess.Popen(
		["codex", "app-server"], cwd=HOME, env=ENVIRONMENT, text=True, bufsize=1,
		stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
	)
	child.stdin.write('{"id":0,"method":"initialize","params":{"clientInfo":{"name":"test","version":"0"}}}\n')
	child.stdin.write('{"method":"initialized"}\n')
	child.stdin.write(json.dumps({"id": 1, "method": "hooks/list", "params": {"cwds": [HOME]}}) + "\n")
	found = next(message for message in map(json.loads, child.stdout) if message.get("id") == 1)
	child.kill()
	with open(f"{HOME}/.codex/config.toml", "a") as config:
		for hook in (hook for folder in found["result"]["data"] for hook in folder["hooks"]):
			config.write(f'[hooks.state.{json.dumps(hook["key"])}]\nenabled = true\n')
			config.write(f'trusted_hash = "{hook["currentHash"]}"\n')


ENVIRONMENT = {"HOME": HOME, "PATH": os.environ["PATH"], "CLAUDE_CONFIG_DIR": f"{HOME}/.claude", "DISABLE_AUTOUPDATER": "1"}
os.makedirs(HOME, exist_ok=True)

# A plugin for each program, from a marketplace on this machine.
for form, source in (("claude", "./plug"), ("codex", {"source": "local", "path": "./plug"})):
	market = f"{HOME}/{form}-market"
	index = ".claude-plugin" if form == "claude" else ".agents/plugins"
	plugin = {"name": "plug", "description": "d", "source": source, "category": "x"}
	if form == "codex":
		plugin["policy"] = {"installation": "AVAILABLE", "authentication": "ON_INSTALL"}
	put(f"{market}/{index}/marketplace.json", json.dumps({"name": "market", "owner": {"name": "n"}, "plugins": [plugin]}))
	about = {"name": "plug", "version": "1.0.0", "description": "d", "skills": "./skills/"}
	put(f"{market}/plug/.{form}-plugin/plugin.json", json.dumps(about))
	skill(f"{market}/plug/skills", "mark-user-plugin")

user = claude(f"{HOME}/.claude", "user")
mine = json.load(open(f"{HOME}/.claude/settings.json"))
run("claude", "plugin", "marketplace", "add", f"{HOME}/claude-market")
run("claude", "plugin", "install", "plug@market")
installed = json.load(open(f"{HOME}/.claude/settings.json"))
put(f"{HOME}/.claude/settings.json", json.dumps({**installed, **mine}))
# Made up. Each program gets it from its file.
signed_in = {"accessToken": "claude-sign-in", "refreshToken": "none", "expiresAt": 4102444800000}
signed_in.update(scopes=["user:inference", "user:profile"], subscriptionType="max")
put(f"{HOME}/.claude/.credentials.json", json.dumps({"claudeAiOauth": signed_in}))
put(f"{HOME}/.codex/auth.json", json.dumps({"auth_mode": "apikey", "OPENAI_API_KEY": "codex-sign-in"}))

put(f"{HOME}/.claude/CLAUDE.md", "mark-user-instructions\n")
state = f"{HOME}/.claude/.claude.json"
known = json.load(open(state)) if os.path.exists(state) else {}
put(state, json.dumps({**known, **user}))
place = re.sub("[^A-Za-z0-9]", "-", REPOSITORY)
put(f"{HOME}/.claude/projects/{place}/memory/MEMORY.md", "- mark-user-memory\n")

codex(f"{HOME}/.codex", "user")
run("codex", "plugin", "marketplace", "add", f"{HOME}/codex-market")
run("codex", "plugin", "add", "plug@market")
trust_hooks()
put(f"{HOME}/.codex/AGENTS.md", "mark-user-instructions\n")
put(f"{HOME}/.codex/memories/memory_summary.md", "mark-user-memory\n")
put(f"{HOME}/.codex/memories/MEMORY.md", "mark-user-memory\n")
skill(f"{HOME}/.agents/skills", "mark-user-shared")
# Codex loads a skill that a text names.
put(f"{HOME}/.agents/skills/named/SKILL.md", TEXT.replace("Text", "mark-user-named") % ("skill-of-user", "d"))
put(f"{REPOSITORY}/.agents/skills/named/SKILL.md", TEXT.replace("Text", "mark-folder-named") % ("skill-of-folder", "d"))
skill(f"{HOME}/elsewhere", "mark-user-linked")
os.symlink(f"{HOME}/elsewhere/mark-user-linked", f"{HOME}/.agents/skills/mark-user-linked")

folder = claude(f"{REPOSITORY}/.claude", "folder")
put(f"{REPOSITORY}/.mcp.json", json.dumps(folder))
put(f"{REPOSITORY}/CLAUDE.md", "mark-folder-instructions\n")
put(f"{REPOSITORY}/CLAUDE.local.md", "mark-folder-instructions\n")
codex(f"{REPOSITORY}/.codex", "folder")
put(f"{REPOSITORY}/AGENTS.md", "mark-folder-instructions\n")
skill(f"{REPOSITORY}/.agents/skills", "mark-folder-shared")
for name in ("CLAUDE.md", "AGENTS.md"):
	put(f"{os.path.dirname(REPOSITORY)}/{name}", "mark-parent-instructions\n")

both = ["instructions", "skill", "agent", "plugin", "env", "memory", "sessionstart", "userpromptsubmit"]
both += ["pretooluse", "posttooluse", "permission"]
kinds = {"claude": [*both, "rule", "command", "style"], "codex": [*both, "server", "shared", "linked", "named"]}
print(json.dumps({program: sorted(f"mark-user-{kind}" for kind in some) for program, some in kinds.items()}))
