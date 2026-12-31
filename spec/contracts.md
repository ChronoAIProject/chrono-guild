# Contracts

A contract describes how work moves from one step to the next. Its outline names the inputs, roles, limits, steps and states. A builder turns the program into a module and records which promises it proves. The server never builds the program.

**Availability.** With `GUILD_CONTRACTS` off, all 15 calls return `404 not_found`. They save nothing and send no event. With it on, callers can create, publish, read and approve contracts and revoke approval. The six [run calls](#run-the-work) still return `404 not_found`. The built-in catalog is empty in this build.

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

Workspace viewers can read contracts and versions. A runtime or its agent needs `workspace_read` to read them. Members and agents who can create work can also create contracts and publish versions. A runtime can do this only for an agent. Send `built_in` alone or send `outline` and `source` together. The outline takes at most 32 KiB and the two files together take at most 96 KiB.

For submitted and built-in versions, `hash` is the lowercase hexadecimal SHA-256 digest of the original UTF-8 bytes of the outline JSON followed by the Rust source, with each file prefixed by its own byte count as an unsigned 8-byte big-endian integer and no normalization of either file.

A version from files starts as `submitted`. This server never builds it. A built-in version already has a build record, promises and examples and starts as `built`. A build can leave a version `built` or `refused`. Read `problems` for the file, line, column and explanation. A version has `proven` set to true only if it has at least one promise and every promise has a proof. Up to two examples show how the steps fit together when all goes well or someone asks for changes once.

[Erasing a publisher’s text](security.md#erase-a-person) leaves the version number and hash. Its state becomes `refused` without `problems`. Its files, approval, build, promises and examples are removed. Guild keeps the first answer to a [repeated request](http.md#repeat-a-request-safely) for up to 7 days. Erasure deletes the person’s own saved answers. [Answers to other callers](security.md#what-ends-later) can still contain the text until they expire.

The name and built-in key describe how the contract started. Publishing a version keeps both. The `q` filter matches all the words in the contract name, ignoring case and allowing part of a word.

## Approve a version

A workspace admin signs in as a person to approve a version, revoke approval or move a run. An approval on a page cannot stand in for that sign-in.

- `approveContract` approves the version with the given hash. Assign each role to a person, agent or department and each check to an agent. Errors point to `/roles/<name>` or `/checks/<name>`.
- `revokeContractApproval` removes approval for that version. A successful reply has no body.

Only a `built` version can have approval. Approving another version replaces the current approval. Publishing a version leaves it in place. Revoking a different version leaves it in place too.

A role with `person` set to true needs a named member. For each role in `never`, the two workers must differ. With `apart` set to `owners`, their owners must differ too. A person counts as their own owner. An agent owned by a personal workspace counts as an agent of the person who owns that workspace. Each approval request, even a repeat, checks the current workers and owners. An unknown `apart` rule prevents approval. A department can choose its worker later.

Workspace members and connections with `workspace_read` see `contract.changed`. The subject of `contract.changed` is the contract id. Its data gives the revision, which fields changed, the newest version number and the approved version number if one exists.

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
| `moved` | `from_version`, `to_version`, `by`, and for the new version `module_sha256`, `approval`, `engine`, `limits` and `format` |
| `stopped`, `continued` | `reason`, and `by` if somebody caused it |
| `ended` | `outcome`, `reason`, `by` if somebody caused it, and `result_of`, the number of the order whose result the run adopts |

`needs`, `event`, `state` and `orders` are what the module receives and returns, byte for byte, as base64 with padding. `format` is the version of that data. `engine` holds `release`, `runtime`, `metering`, `profile` and `abi` as text, and `limits` the limits of the engine under its own names. A field without a value is left out. A later version of Guild can add fields to a body, and the hash covers them.

In `started` and `moved`, `module_sha256` is the SHA-256 digest of the module in lowercase hexadecimal.

Verification runs the module again with the stored inputs, states and events, and compares every byte. It compares the fuel only if `metering` is the same. An entry is `erased` if a body that it needs is gone.

Send an [idempotency key](http.md#repeat-a-request-safely) to create a contract, publish a version, start a run or move one. Approval and revocation name the state you want and need no key.
