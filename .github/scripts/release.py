"""Check the signed image and select only a successful staging deployment."""

import json
import re
import subprocess

REPOSITORY = "ChronoAIProject/chrono-guild"
IMAGE = "ghcr.io/" + REPOSITORY.lower()
DIGEST = r"sha256:[0-9a-f]{64}"
COMMIT = r"[0-9a-f]{40}"


class Refused(Exception):
    """Only fixed, public messages may cross the log boundary."""


def command(*args):
    try:
        return subprocess.run(args, capture_output=True, text=True, check=True, timeout=45).stdout
    except (OSError, subprocess.SubprocessError):
        raise Refused("Could not verify release metadata.") from None


def ancestor(before, after):
    if not all(re.fullmatch(COMMIT, sha) for sha in (before, after)):
        raise Refused("Expected two full commit IDs.")
    if command("git", "merge-base", before, after).strip() != before:
        raise Refused("Refusing an older or divergent commit.")


def verify(digest, sha):
    if not re.fullmatch(DIGEST, digest) or not re.fullmatch(COMMIT, sha):
        raise Refused("Expected a pinned Guild image and full commit.")
    try:
        command("gh", "attestation", "verify", f"oci://{IMAGE}@{digest}", "--repo", REPOSITORY,
                "--signer-workflow", REPOSITORY + "/.github/workflows/ci.yml",
                "--source-ref", "refs/heads/main", "--source-digest", sha, "--deny-self-hosted-runners")
    except Refused:
        raise Refused("Could not verify Guild provenance for the commit.") from None


def api(path):
    return json.loads(command("gh", "api", f"repos/{REPOSITORY}/{path}"))


def promoted(sha):
    ancestor(sha, command("git", "rev-parse", "refs/remotes/origin/main").strip())
    rules = api("environments/production")["protection_rules"]
    if not any(rule["type"] == "required_reviewers" and rule.get("reviewers") for rule in rules):
        raise Refused("Configure required reviewers for production before releasing.")
    runs = api("actions/workflows/ci.yml/runs?event=push&branch=main&status=success&head_sha=" + sha)
    for run in runs["workflow_runs"]:
        if (run["event"], run["head_branch"], run["head_sha"], run["conclusion"]) != ("push", "main", sha, "success"):
            continue
        # Job names bind the digest to this exact attempt, even after a rebuild of the same commit.
        jobs = api(f"actions/runs/{run['id']}/attempts/{run['run_attempt']}/jobs?per_page=100")
        for job in jobs["jobs"]:
            match = re.fullmatch(r"staging (" + DIGEST + ")", job["name"])
            if match and job["conclusion"] == "success" and job["head_sha"] == sha:
                return match[1]
    raise Refused("No successful staging deployment for this commit.")
