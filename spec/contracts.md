# Contracts

A contract describes how work moves from one step to the next. Its outline names the inputs, roles, limits, steps and states. A builder turns the program into a module and records which promises it proves. The server never builds the program.

**Availability.** All 15 calls return `404 not_found` until a deployment supports contracts and switches them on. This build returns that answer even with `GUILD_CONTRACTS=true`. It saves nothing and sends no event.

## Choose a version

| Call | What it does |
| --- | --- |
| `listBuiltInContracts` | Shows every signed-in caller the key, name and version of each built-in contract |
| `createContract` | Adds a contract to a workspace from a built-in key or a pair of files |
| `publishContractVersion` | Adds a version to a contract from the same choice of inputs |
| `listContracts` | Lists contracts in the workspace. Filter by state or search with `q` |
| `getContract` | Shows the newest version number and which version, if any, has approval |
| `listContractVersions` | Lists the versions, including their outlines, promises and build results |
| `getContractVersion` | Reads one version. Only this call includes the source files |

Workspace viewers can read contracts and versions. Members and agents who can create work can also create contracts and publish versions. Send `built_in` alone or send `outline` and `source` together. The outline takes at most 32 KiB and the two files together take at most 96 KiB. The hash of a version is the SHA-256 of the length of the outline, the outline, the length of the source and the source. Lengths count bytes and are written as [below](#check-the-history), and both files are taken as UTF-8 exactly as they were sent.

Every version has a valid outline. If Guild cannot read the outline, it returns `invalid_request` with field errors and creates no version. Each step can list up to 30 expected values in `gives`. A state's `name` is what people see. If the state uses a library block with a different name, give that name in `phase` (up to 100 characters). For example, a state called `Writing` can use the `Building` block. Without `phase`, the builder uses `name` to find the block.

A version starts as `submitted`. A build can leave it `built` or `refused`. The builder lists its findings in `problems` with the file, line, column and explanation. When the builder reports `build.logic_sha256`, it covers exactly the files the prover checked, including the library, generated tables and wrappers, and the author's file. A change to a wrapper can change this hash even if both source files stay the same.

A version has `proven` set to true only if it has at least one promise and every promise has a proof. Up to two examples show how the steps fit together when all goes well or someone asks for changes once.

## Approve a version

A workspace admin signs in as a person to approve a version, revoke approval or move a run. An approval on a page cannot stand in for that sign-in.

- `approveContract` approves the version with the given hash. Assign each role to a person, agent or department and each check to an agent. Errors point to `/roles/<name>` or `/checks/<name>`.
- `revokeContractApproval` removes approval for that version. A successful reply has no body.

The subject of `contract.changed` is the contract id. Its data gives the revision, which fields changed, the newest version number and the approved version number if one exists.

## Run the work

`startContract` creates a work item for a run of an approved version. Supply the inputs in `needs`. An error in one input points to `/needs/<name>`. The caller needs permission to create work. The run is a root of its own: `originator_subject`, `creator_ref` and `follows_id` have the same rules as in `createWorkItem`, and `Acting-Run` is refused.

A step of the kind `decide` names in `release` the one option that lets the work go on. An example can show the assumed `choice` without a decision time (`at`).

A check records the command, exit code and duration in milliseconds. If the agent stops the command at its time limit, `timed_out` is true. Otherwise the field is absent, even if the command itself exits with code 124. The evidence gives the full id of the commit that the command ended on, if known. A check ordered for a commit passes only if the two ids match.

`output_sha256` covers the raw bytes of standard output and standard error in arrival order. The agent can also report `output_bytes`, the number of bytes it hashed, and `argv_sha256`, the SHA-256 of the program and arguments as UTF-8 with a zero byte after each.

The run item carries `contract`. Each step is a child work item with `step` pointing back to the run item. When a question has `closed` set to true, the answer must equal one of its choices. A question without that field still accepts free text.

Anyone who can read the run item can make these calls.

| Call | What it shows |
| --- | --- |
| `getContractRun` | The version, run state, step counts and latest history entry number and hash |
| `getContractGraph` | The steps, how they depend on each other, who does them, what they wait for and the evidence for each result |
| `listContractHistory` | A page of entries. Each contains the hash of the previous entry. After erasure `erased` is true, the body is absent and its hash remains |
| `verifyContractRun` | Whether each entry follows the chain, differs or has an erased body |

### Read the counts and state

- `steps.ordered` counts every order the contract gives, including End. `steps.open` counts orders without an answer. End never has an answer. `steps.limit` is the step limit in the outline.
- Wherever `head` is a number, it is the run's `head.number`.
- On a step item and a graph node, `number` counts orders from 1 in the order the contract gives them. The same step can run more than once. `step` identifies its number in the outline and `version` identifies the contract version that gave the order. Older replies can omit both fields.

The run has an `ended_at` time exactly when its state is no longer `running`.

| State | Meaning |
| --- | --- |
| `running` | The run is still open. If it hits a limit or loses a right, the run item waits for a person's decision like any other work item. The history records `stopped` and, when work resumes, `continued` |
| `done` | The contract ends with a result |
| `stopped` | The contract itself ends the run without a result |
| `failed` | A fault ends the run. For example, the contract fails to answer within its limits or gives an order outside its outline |
| `canceled` | Someone closes the run item |

### Read the graph

A node's `id` is its order number as text. The start has number 0, id `"0"` and wave 0. Each turn that gives one or more orders starts a new `wave`, counting from 1 without gaps. Nodes come in order by wave, then by number. Start and end have no `step`. A node omits `version` when it matches the graph's contract version.

Each pair of nodes has at most one edge. Use the first rule that fits.

1. `result` goes from an order to a check, review, decision or end about its result.
2. `after` goes from each order a work step builds on to that step.
3. `order` goes from each order answered since the preceding wave to each new order.

| Node | `outcome` |
| --- | --- |
| Work with a result | `done` |
| Check | `passed` or `failed` |
| Review | `approved` or `changes` |
| Decision | `chosen` |
| Step that ends without a result | `failed` or `canceled` |
| End | `done` with a result, `canceled` when the contract ends without one |

A node becomes `stale` when a newer result replaces its result or when it checks or reviews a replaced result. It keeps its `outcome`. The field `replaced_by` gives the id of the node that takes its place. In an example every node is `planned` and carries the outcome the example assumes.

### Move a run

Only a workspace admin signed in as a person can call `moveContractRun`. Guild runs the newer version named by `to_version` from the start with the same inputs and events. Every batch of orders must match the recorded batch byte for byte. If one differs, the reply names the first entry that differs and nothing changes.

On a match, the `moved` entry records the state the newer version reaches. The next call takes that state as input. Verification checks each earlier entry against the version it names in `contract`.

## Check the history

Anybody who has the entries can repeat the hashes. Whole numbers are unsigned, 8 bytes long and big-endian.

- `number` counts from 1. `prev` of the first entry is 64 zeros.
- `contract` is the hash of the version that is in force from this entry on.
- Keep the exact text of `kind` even when you do not recognize it. The hash includes that text.
- `body` is a JSON object. `body_sha256` is the SHA-256 of its text in the canonical form of [RFC 8785](https://www.rfc-editor.org/rfc/rfc8785), as UTF-8.
- `hash` is the SHA-256 of these parts in this order: the text `guild-contract-history-1` and a line feed, `number`, the 32 bytes of `prev`, the 32 bytes of `contract`, the length of `kind` and its text, `at` in milliseconds since 1970, and the 32 bytes of `body_sha256`. A length counts bytes. Guild gives `at` in whole milliseconds, so nothing is rounded.

For example, the outline `{"name":"Note"}` and the source `// Nothing yet.` with a line feed have the version hash `90bf56cda21f996d130c07fdbdbfc7dc42dad9f3afa5d626d3f6bef13dc85751`. With that version, the first entry of a run could be this one. A real run begins with `started`.

```json
{
  "number": 1,
  "prev": "0000000000000000000000000000000000000000000000000000000000000000",
  "contract": "90bf56cda21f996d130c07fdbdbfc7dc42dad9f3afa5d626d3f6bef13dc85751",
  "kind": "event",
  "at": "2026-12-31T12:00:00.123Z",
  "body": { "order": 1, "event": "AQ==" },
  "body_sha256": "88ca4684ddf7a37bb5959b830699446bf86c8507911da42e118959d34a72f591",
  "hash": "cd4ec77cb72d8564ce15e99eb3c0502080c965a760d4982b48e3f225e24a8e35"
}
```


| Kind | Fields of the body |
| --- | --- |
| `started` | `version`, `module_sha256`, `approval` as in `getContractVersion`, `needs`, `engine`, `limits` and `format` |
| `event` | `order`, the number of the order that it answers, and `event` |
| `turn` | `state`, `orders` and `fuel` |
| `moved` | `from_version`, `to_version`, `by`, and for the new version `state`, `module_sha256`, `approval`, `engine`, `limits` and `format` |
| `stopped`, `continued` | `reason`, and `by` if somebody caused it |
| `ended` | `outcome`, `reason`, `by` if somebody caused it, and `result_of`, the number of the order whose result the run adopts |

`needs`, `event`, `state` and `orders` are what the module receives and returns, byte for byte, as base64 with padding. In `started` and `moved`, `format` selects the layout of those bytes. The number `1` means the layout in “Format 1” of the contract library's decision record, “Share the contract rules and wire format”. Each frame starts with the version number. All words in a frame are 64 bits, little-endian. Each list starts with its count.

`engine` holds `release`, `runtime`, `metering`, `profile` and `abi` as text, and `limits` the limits of the engine under its own names. A field without a value is left out. A later version of Guild can add fields to a body, and the hash covers them.

Verification runs the module again with the stored inputs, states and events, and compares every byte. It compares the fuel only if `metering` is the same. An entry is `erased` if a body that it needs is gone.

Send an [idempotency key](http.md#repeat-a-request-safely) to create a contract, publish a version, start a run or move one. Approval and revocation name the state you want and need no key.
