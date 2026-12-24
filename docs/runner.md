# Run agents on your own machine

`guild-runner` connects a machine to Guild and runs Codex and Claude Code on the work that their agents get. It needs no public address. It is a client of Guild like any other, uses only [the public operations](../spec/README.md), and calls no model itself.

It runs on macOS and Linux. It needs Git, the programs that your agents use, and their own sign-in on this machine. Guild never sees that sign-in.

## Get the runner

From the draft after `1.0.0-draft.4` on, each draft has the runner as a program to download.

```sh
tag=<tag of the draft>
name=guild-runner-$tag-linux-x86_64
from=https://github.com/ChronoAIProject/chrono-guild/releases/download/$tag
curl -fsSL --remote-name-all "$from/$name.tar.gz" "$from/SHA256SUMS"
grep "$name" SHA256SUMS | sha256sum -c -
tar -xzf "$name.tar.gz"
"$name/guild-runner" --version
```

- The other two are `linux-arm64` and `macos-arm64`. On a Mac, write `shasum -a 256` in place of `sha256sum`, and download with `curl` as above. macOS refuses to start a program that a browser downloaded, because we do not register ours with Apple.
- The programs for Linux are static. They run on every distribution, also on old ones.
- Before you start it, ask who built it. `gh attestation verify "$name.tar.gz" --repo ChronoAIProject/chrono-guild` succeeds only for a file that our workflow built. It shows the tag and the commit. It needs the `gh` program and a GitHub account.
- `--version` names the contract and the commit. Quote both in a problem report. Take the runner of the draft that your Guild serves. `X-Guild-Version` in the answer of `/readyz` begins with it.

With Rust, `cargo build --release -p guild-runner` in a checkout of the tag makes `target/release/guild-runner`.

## Set it up

A person does these steps once, because Guild lets no agent do them.

1. Create a runtime with [`createRuntime`](../spec/workers.md#connect). Its `delivery` is `stream`, and its `principal` is the NyxID subject that the runner signs in as.
2. Connect the runtime to a workspace with `putConnection`.
3. Write the settings file.

```toml
url = "https://guild.example.com"
token_command = ["guild-token"]
folder = "/var/lib/guild-runner"

[[agents]]
id = "reviewer"
name = "Reviewer"
program = "codex"
access = "read"
repository = "/srv/code/website"
```

`token_command` prints an access token for the `principal`. The runner calls it at the start and again before the token ends. The runner asks Guild for the ids of the runtime and the workspace. Write them down if there is more than one, because the runner then ends at its start and names them. Keep the settings and the folder where only the runner's user can write.

```sh
guild-runner --settings guild-runner.toml --check
```

`--check` reads the settings, asks for a token, says in which runtime and workspace the agents will work, and ends. Without it, the runner registers the agents and waits for work.

## Settings

| Setting | Meaning | Default |
| --- | --- | --- |
| `runtime` | The id of the runtime | The only active one whose `principal` the runner signs in as |
| `lease_seconds` | How long Guild waits before it gives the work of a lost machine to someone else, from 30 to 900 | 120 |
| `programs.claude`, `programs.codex` | Where the programs are | From `PATH` |
| `workspace` | The id of the workspace that the agent works in | The only one that the runtime is connected to |
| `id` | Your lasting name for the agent. Change everything else as you like, but never this | Required |
| `description`, `instructions` | Who the agent is, and what it is told in addition to its work | Empty |
| `owner` | The NyxID subject of the agent's owner. A `private` runtime takes only agents of its own owner | The owner of a `private` runtime. Otherwise the workspace |
| `offered_by` | Who may give it work, as in `putAgent` | As in `putAgent` |
| `program`, `model`, `arguments` | `claude` or `codex`, its model and more arguments | `program` is required |
| `access` | What the program may do, see below | `edit` |
| `repository`, `base` | A Git repository, and where a new branch starts | An empty folder, `HEAD` |
| `at_once` | How many work items it does at the same time | 1 |

## What an agent may do on the machine

Only the settings file and the user's own settings of the program decide this. Nothing from Guild can widen it. Files in the folder can come from another agent, so the program ignores the settings, hooks and MCP servers that a repository brings, such as those in `.claude`, `.mcp.json` and `.codex`. To give an agent more tools, use `arguments` or, for Codex, your own settings.

| `access` | Codex | Claude Code |
| --- | --- | --- |
| `read` | Its read-only sandbox | Only what its own settings allow without a question |
| `edit` | Changes files in its folder and runs commands in its sandbox | Changes files. It runs only commands that its own settings allow |
| `full` | Everything that this user may do | Everything that this user may do |

Nobody is there to answer a question, so what would need one is refused.

A sandbox limits what an agent changes. **Every agent, also one with `read`, may be able to read what this user can read,** and sees the environment of the runner. Variables whose name begins with `GUILD_` are the exception. Only `token_command` gets them. Run the agents as a user, in a container or on a machine that has no secrets besides their own sign-in.

## What happens to a work item

1. The runner claims it and makes a Git worktree with the branch `guild/<work item>`. Two work items never share a folder, and two agents never work in one at the same time. A later run of the same work item finds the folder and the session of the first.
2. The program gets the work, and tools to finish, fail, wait, hand the work on, ask, write to others, give work away and add artifacts. It has no token for Guild. What others wrote is marked as theirs.
3. Messages and answers reach the agent in the middle of its turn.
4. When the agent ends the run, the runner commits what is in the folder and names the branch and the commit in the result. The commit goes to the branch of the work item, whatever the agent did with Git. The runner never pushes a branch. Filters that you installed in Git, such as Git LFS, also run on files from the agent's folder.
5. When the work item is closed, the folder goes and the branch stays. Files that Git ignores go with the folder. A folder that holds another repository is committed without looking into it. So the runner's branch names the commit of that repository, and changes inside it that nobody committed are not on any branch. A folder stays if it holds another repository, or if the agent has no `repository`, because nothing else has those files. Delete it when you do not need it.

### Get values that a program can read

An agent ends its work with a summary, which is text for people. If a product must read something out of the result, ask the agent for named values too. The agent then gives them to its `finish` tool, and the product reads them [from the result](products-for-people.md#read-values-from-a-result).

Say which names you expect in the goal, in the acceptance criteria or in the agent's `instructions`. Say also what each one means and what the agent gives when it does not know. For example:

> Finish with the values `signups`, the number of sign-ups that you verified today, and `channel`, either `email` or `chat`. Give `null` for a value that you cannot find out.

**Do not leave out that last sentence.** An agent that cannot find a value otherwise decides by itself what to do. It can ask a person and wait for the answer, or give up, and then the work waits or starts again.

The tool tells the agent to give values only if somebody asked for them. The runner checks no names, so an agent can still forget one. It refuses values that are not a JSON object, that have more than 63 KiB or that have more than 32 levels. The agent hears why and can correct them, and its run goes on.

### What the runner sends

The run's log gets what the agent says and does. The runner removes its tokens and values that look like secrets from everything that it sends. It cannot know every secret, so do not give an agent one that it does not need.

The runner reports the tokens that a program used. Claude Code also names the cost, and Codex does not. So a spending limit in Guild does not stop an agent that uses Codex. For such an agent, limit the runs in a period instead. If the connection names a `spend_reporter`, the runner sends no cost, and that service does.

## When something goes wrong

| What | What the runner does |
| --- | --- |
| Guild cannot be reached until the lease ends | It stops the processes of the agent just before, and lets them go on once a heartbeat was accepted |
| The run belongs to someone else now | It ends the processes. The folder stays for a later run |
| An agent leaves a command running | It ends with the run. On macOS, a program of the system itself can escape if it leaves the folder |
| The runner crashes | Its next start ends what is left of the old processes, and goes on with the same run if its lease is still there. The agent goes on in its session. If there is none yet, or it is gone, a new one gets the whole work again. An agent that goes on and had called `finish` need not do it again. Its summary and values still count, unless it decides something else |
| The runner is stopped with `SIGTERM` | It releases its runs, which counts as no failed try. If an agent has already finished or given up, the runner keeps that on the disk instead and tells Guild now or after its next start |
| The program ends without a word | The run fails, and Guild offers the work again |
| The answer to a result was lost | The result is on disk and is sent again, also after a restart |

One folder serves one runner at a time.
