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

Workspace viewers can read contracts and versions. Members and agents who can create work can also create contracts and publish versions. Send `built_in` alone or send `outline` and `source` together. The outline takes at most 32 KiB and the two files together take at most 96 KiB. Their SHA-256 hash identifies the exact pair. Hash the original UTF-8 bytes of the outline first and the Rust source second. Prefix each file with its own byte count as an unsigned 8-byte big-endian integer. Keep whitespace and line endings. Use lowercase hexadecimal.

In the outline, each `decide` step names its `release` option exactly as it appears in `options`. Only work steps can declare `gives`, with at most 30 outputs.

A version starts as `submitted`. A build can leave it `built` or `refused`. Read `problems` for the file, line, column and explanation. A version has `proven` set to true only if it has at least one promise and every promise has a proof of the library statement for that version. An author's own statement keeps its sentence and has `proven` set to false, even if the proof checks. See [how the builder checks a promise](../docs/contract-builder.md#make-a-promise). Up to two examples show how the steps fit together when all goes well or someone asks for changes once.

## Approve a version

A workspace admin signs in as a person to approve a version, revoke approval or move a run. An approval on a page cannot stand in for that sign-in.

- `approveContract` approves the version with the given hash. Assign each role to a person, agent or department and each check to an agent. Errors point to `/roles/<name>` or `/checks/<name>`.
- `revokeContractApproval` removes approval for that version. A successful reply has no body.

The subject of `contract.changed` is the contract id. Its data gives the revision, which fields changed, the newest version number and the approved version number if one exists.

## Run the work

`startContract` creates a work item for a run of an approved version. Supply the inputs in `needs`. Contract numbers must be whole numbers from −9,007,199,254,740,991 to 9,007,199,254,740,991. An error in one input points to `/needs/<name>`. The caller needs permission to create work. An agent can send `Acting-Run` for work it holds.

The run item carries `contract`. Each step is a child work item with `step` pointing back to the run item. When a question has `closed` set to true, the answer must equal one of its choices. A question without that field still accepts free text.

Anyone who can read the run item can make these calls.

| Call | What it shows |
| --- | --- |
| `getContractRun` | The version, run state, step counts and latest history entry number and hash |
| `getContractGraph` | The steps, how they depend on each other, who does them, what they wait for and the evidence for each result |
| `listContractHistory` | A page of entries. Each contains the hash of the previous entry. After erasure the body is absent and its hash remains |
| `verifyContractRun` | Whether each entry follows the chain, differs or has an erased body |

`moveContractRun` moves a run to the version named by `to_version`. Only a workspace admin signed in as a person can move it.

Send an [idempotency key](http.md#repeat-a-request-safely) to create a contract, publish a version, start a run or move one. Approval and revocation name the state you want and need no key.
