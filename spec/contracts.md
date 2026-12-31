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

Workspace viewers can read contracts and versions. Members and agents who can create work can also create contracts and publish versions. Send `built_in` alone or send `outline` and `source` together. The outline takes at most 32 KiB and the two files together take at most 96 KiB. Their SHA-256 hash identifies the exact pair.

A version starts as `submitted`. A build can leave it `built` or `refused`. Read `problems` for the file, line, column and explanation. A version has `proven` set to true only if it has at least one promise and every promise has a proof. Up to two examples show how the steps fit together when all goes well or someone asks for changes once.

## Approve a version

A workspace admin signs in as a person to approve a version, revoke approval or move a run. An approval on a page cannot stand in for that sign-in.

- `approveContract` approves the version with the given hash. Assign each role to a person, agent or department and each check to an agent. Errors point to `/roles/<name>` or `/checks/<name>`.
- `revokeContractApproval` removes approval for that version. A successful reply has no body.

The subject of `contract.changed` is the contract id. Its data gives the revision, which fields changed, the newest version number and the approved version number if one exists.

## Run the work

`startContract` creates a work item for a run of an approved version. Supply the inputs in `needs`. An error in one input points to `/needs/<name>`. The caller needs permission to create work. The run is a root of its own: `originator_subject`, `creator_ref` and `follows_id` have the same rules as in `createWorkItem`, and `Acting-Run` is refused.

A step of the kind `decide` names in `release` the one option that lets the work go on. Every other answer does not. The evidence of a check gives the full id of the commit that the command ended on. A check that was ordered for a commit passes only if both are the same.

The run item carries `contract`. Each step is a child work item with `step` pointing back to the run item. When a question has `closed` set to true, the answer must equal one of its choices. A question without that field still accepts free text.

Anyone who can read the run item can make these calls.

| Call | What it shows |
| --- | --- |
| `getContractRun` | The version, run state, step counts and latest history entry number and hash |
| `getContractGraph` | The steps, how they depend on each other, who does them, what they wait for and the evidence for each result |
| `listContractHistory` | A page of entries. Each contains the hash of the previous entry. After erasure `erased` is true, the body is absent and its hash remains |
| `verifyContractRun` | Whether each entry follows the chain, differs or has an erased body |

`moveContractRun` moves a run to the version named by `to_version`. Only a workspace admin signed in as a person can move it.

## Check the history

Anybody who has the entries can repeat the hashes. Whole numbers are unsigned, 8 bytes long and big-endian.

- `number` counts from 1. `prev` of the first entry is 64 zeros.
- `contract` is the hash of the version that is in force from this entry on.
- `body` is a JSON object. `body_sha256` is the SHA-256 of its text in the canonical form of [RFC 8785](https://www.rfc-editor.org/rfc/rfc8785), as UTF-8.
- `hash` is the SHA-256 of these parts in this order: the text `guild-contract-history-1` and a line feed, `number`, the 32 bytes of `prev`, the 32 bytes of `contract`, the length of `kind` and its text, `at` in milliseconds since 1970, and the 32 bytes of `body_sha256`.

| Kind | What the body holds |
| --- | --- |
| `started` | The version and its module hash, the approval with every role and check, the inputs, the identity and the limits of the engine, and the version of the data format |
| `event` | The number of the order that it answers, and the event as the module receives it |
| `turn` | The new state and the orders as the module returned them, and the fuel that it used |
| `moved` | The version before and after, the module hash and the approval that count from now on, and who moved it |
| `stopped`, `continued`, `ended` | The reason, who caused it, and for the end the outcome and the result that the run adopts |

What the module receives and returns is stored byte for byte, as base64. Verification runs the module again with the stored inputs, states and events, and compares every byte. It compares the fuel only for the same engine. An entry is `erased` if a body that it needs is gone.

Send an [idempotency key](http.md#repeat-a-request-safely) to create a contract, publish a version, start a run or move one. Approval and revocation name the state you want and need no key.
