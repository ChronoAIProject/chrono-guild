"""Checks that every Markdown page links to real places, names real operations, events and snake_case contract words, and has no long dash."""

import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
API = json.loads((ROOT / "spec/openapi.json").read_text())
OPERATIONS = {op["operationId"] for path in API["paths"].values() for op in path.values()}
EVENTS = {path.stem for path in (ROOT / "spec/events").glob("*.json")}
GROUPS = {name.split(".")[0] for name in EVENTS}
WORDS = set(re.findall(r'"([A-Za-z_]+)"', json.dumps(API)))
CODE = "".join(path.read_text() for path in (ROOT / "crates").glob("*/src/**/*.rs"))
METRICS = set(re.findall(r'"(guild_\w+)"', CODE))
# Names the pages may use that the contract does not define.
FOREIGN = set((ROOT / "scripts/foreign_names.txt").read_text().split())


def anchors(page: Path) -> set[str]:
    headings = re.findall(r"^#+ (.+)$", page.read_text(), re.M)
    return {re.sub(r"[^\w\- ]", "", h.lower()).replace(" ", "-") for h in headings}


def problems(page: Path):
    text = page.read_text()
    for target in re.findall(r"\]\(([^)\s]+)\)", text):
        if re.match(r"[a-z]+:", target):
            continue
        path, _, anchor = target.partition("#")
        found = (page.parent / path).resolve() if path else page
        if not found.exists():
            yield f"link to missing {target}"
        elif anchor and anchor not in anchors(found):
            yield f"link to missing heading {target}"
    prose = re.sub(r"```(?!mermaid).*?```", "", text, flags=re.S)
    for name in set(re.findall(r"`([^`\n]+)`", prose)) - FOREIGN:
        if re.fullmatch(r"[a-z]+[A-Z]\w+", name) and name not in OPERATIONS:
            yield f"unknown operation {name}"
        elif re.fullmatch(r"[a-z_]+\.[a-z_]+", name) and name.split(".")[0] in GROUPS and name not in EVENTS:
            yield f"unknown event {name}"
        elif re.fullmatch(r"[a-z]+(_[a-z]+)+", name) and name not in WORDS | METRICS:
            yield f"unknown name {name}"
    if "\u2014" in text:
        yield "contains a long dash"
    if re.search(r"^(<{7}|>{7}) ", text, re.M):
        yield "contains an unresolved merge"


pages = [p for folder in ("spec", "docs") for p in sorted((ROOT / folder).rglob("*.md"))] + [ROOT / name for name in ("README.md", "CHANGELOG.md", "AGENTS.md")]
failures = [f"{page.relative_to(ROOT)}: {problem}" for page in pages for problem in problems(page)]
RULES = (ROOT / "docs/alerts.yaml").read_text()
for name in sorted(set(re.findall(r"\bguild_\w+", RULES))):
    if re.sub(r"_(bucket|count|sum)$", "", name) not in METRICS:
        failures.append(f"docs/alerts.yaml: unknown metric {name}")
ALERTS = set(re.findall(r"- alert: (\w+)", RULES))
for name in sorted(ALERTS ^ set(re.findall(r"^\| `(Guild\w+)` \|", (ROOT / "docs/operations.md").read_text(), re.M))):
    failures.append(f"{name} is in only one of docs/alerts.yaml and docs/operations.md")
for part in (ROOT / "CHANGELOG.md").read_text().split("\n## ")[1:]:
    head = part.split("\n")[0]
    if head != "1.0.0-draft.2" and "\n**You can go back** " not in part and "\n**You cannot go back" not in part:
        failures.append(f"CHANGELOG.md: {head} does not say how far one can go back")
print("\n".join(failures) or f"{len(pages)} pages checked")
sys.exit(bool(failures))
