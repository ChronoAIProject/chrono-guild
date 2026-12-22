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
        elif re.fullmatch(r"[a-z]+(_[a-z]+)+", name) and name not in WORDS and not name.startswith("guild_"):
            yield f"unknown name {name}"
    if "\u2014" in text:
        yield "contains a long dash"
    if re.search(r"^(<{7}|>{7}) ", text, re.M):
        yield "contains an unresolved merge"


pages = [p for folder in ("spec", "docs") for p in sorted((ROOT / folder).rglob("*.md"))] + [ROOT / "README.md", ROOT / "CHANGELOG.md"]
failures = [f"{page.relative_to(ROOT)}: {problem}" for page in pages for problem in problems(page)]
print("\n".join(failures) or f"{len(pages)} pages checked")
sys.exit(bool(failures))
