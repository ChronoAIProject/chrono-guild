# Release a version

One tag names the contract, the service, the mock, the runner and the Rust client. This page lists what a version needs, in order. Rows with **final** are only for a version without `-draft` in its number.

A tag can never be moved or removed. If something is wrong with it, release the next number.

## Before the pull request

| # | Do | Check |
| --- | --- | --- |
| 1 | Compare the contract with the one of the newest tag | `git fetch --tags && python3 scripts/check_contract.py`. It names what is gone, what is narrower and what is new |
| 2 | **final** Change only texts since the last draft | `git diff <last draft> -- spec/openapi.json spec/events spec/signing` shows the number and descriptions, and nothing else |
| 3 | **final** Look at every mark once more, because it can only get weaker afterwards. A list with `x-complete` gets no new value in v1. An operation with `x-core` or `x-people` belongs to a set that others build on | [Changes that keep v1](../spec/versioning.md#changes-that-keep-v1) names the same lists as `grep -B3 x-complete spec/openapi.json` finds |
| 4 | Let someone who did not write it read what changed since the newest tag | Each finding is repaired, or the pull request says why it stays |
| 5 | **final** Read every operation, field, value and error once, with only `spec/` beside it. After `1.0.0` a rule can only become wider, so look for what is required, complete, fixed as a number or named wrongly | Each finding is repaired, or someone decided that it stays |
| 6 | Try the way back that the changelog promises, with the published programs of the older version. The newer one runs every check of the kit on MongoDB. The older one reads all of it and runs its own checks. Then the newer one runs again | No check fails. Whatever the older one cannot show is there again at the end |
| 7 | Run the kit of the last version against the new Guild | No check fails, or the changelog names the break |
| 8 | Update a published runner and go back | `scripts/runner_update.sh` ends with 0. CI runs it too |

## In the pull request

| # | Do | Check |
| --- | --- | --- |
| 9 | Set `CONTRACT_VERSION` in `crates/guild-contract/src/lib.rs`, and run `scripts/check.sh --write lint` | `openapi.json` has the number. So do `X-Guild-Version` and `--version` of each program, which `scripts/archives.sh` checks |
| 10 | Write the part of the changelog. It begins with the day of the tag, in the form "This draft is of 28 December 2026" or "This version is of ...". If the tag comes on another day, change it here, in the status page and in `spec/README.md` first. It says how far one can go back, and what a client must change | From the day on, the docs check wants the number on every page that names the newest version, and the right numbers of operations and events in the status page |
| 11 | Name the release in the kit's page, the runner's page, the status page and the first lines of [the specification](../spec/README.md). [Versioning](../spec/versioning.md) points to `openapi.json` for the document version | `python3 scripts/check_docs.py` |
| 12 | Write into [the served drafts](../spec/versioning.md#which-drafts-are-served) until when each one is served. After a break it is at least 30 days from the new tag | A person reads it |
| 13 | **final** Say in the changelog that a client of the last draft only changes its tag, and until when the drafts are served | A person reads it |
| 14 | **final** Take the word draft out of `README.md`, `spec/README.md` and the status page. The first lines of the README say what Guild is, that it is finished, and how to start | The docs check refuses the word there |
| 15 | **final** In [Versioning](../spec/versioning.md), let the promises for the time before `1.0.0` go. The parts "What you can rely on", "Which drafts are served" and "How this is enforced" have some | A person reads it |

## Before the tag

| # | Do | Check |
| --- | --- | --- |
| 16 | Land the pull request, with more than documentation in the push, and tag its last commit. CI builds no image for a push that changes only documentation, and then the tag cannot name one | The CI run of this commit on `main` is green, and `ghcr.io/chronoaiproject/chrono-guild:main-<12 hex digits>` exists |
| 17 | Build the downloads without publishing them: `gh workflow run downloads.yml --ref main` | The four jobs `build` are green, and the others are skipped. Only here does the kit run in release builds, which are fast enough to show what CI does not |
| 18 | **final** Know whether the tag asks for production: `gh variable list` | Without `GUILD_PRODUCTION` set to `on`, the Release workflow skips its job. With it, the job waits for an approval. [Deployment](deployment.md#deploying-from-github-actions) has the steps from there |

A draft never starts the Release workflow, whatever the variable says.

## The tag

19. Tag the commit of `main` that passed, with a short text about what is new.

```sh
git tag -a v<version> <commit> -F <file with the text>
git push origin v<version>
```

The Downloads workflow refuses a tag that is not the version of its commit. It publishes nothing before all four builds are green. If one fails because of the machine and not because of Guild, run it again for the same tag with `gh run rerun <id> --failed`.

## After the tag

| # | Do | Check |
| --- | --- | --- |
| 20 | Look at the release | It has `guild-mock` and `guild-runner` for `linux-x86_64`, `linux-arm64`, `macos-x86_64` and `macos-arm64`, and `SHA256SUMS`. A draft is a prerelease. A final version is the latest release |
| 21 | Download as a stranger would, with the lines of [the kit](kit.md#get-the-mock-without-rust) and of [the runner](runner.md#get-the-runner), and without signing in to GitHub | The checksums fit, both programs start and say the version and the commit. `gh attestation verify` succeeds for each file |
| 22 | Look at the image | `ghcr.io/chronoaiproject/chrono-guild:<version>` has the digest of `main-<12 hex digits>` |
| 23 | Use the client in an empty project, with the line of [the kit](kit.md#use-the-client) | It compiles and talks to the mock |
| 24 | Tell each product what to change | They know the day until which their version is served |
| 25 | In the next pull request, let `scripts/runner_update.sh` take the new runner, with the checksums of all four runner archives from `SHA256SUMS` | The script ends with 0 |
