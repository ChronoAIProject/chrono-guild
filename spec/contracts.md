# Contracts

A contract describes how work moves from one step to the next. Its outline names the inputs, roles, limits, steps and states. A builder turns the program into a module and records which promises it proves. The server never builds the program.

**Availability.** With `GUILD_CONTRACTS` off, all 15 calls return `404 not_found`. They save nothing and send no event. With it on, callers can create, publish, read and approve contracts and revoke approval. The six [run calls](#run-the-work) still return `404 not_found`. The built-in catalog is empty in this build.

## Choose a version

For an example of a built-in contract, see [Write a text](../docs/contracts/write-a-text.md)
(`write-a-text`). It takes a draft through review and a person's approval.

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

In the outline, a `decide` step that allows work to continue names its `release` option exactly as it appears in `options`. Omit it when every answer stops the run. Such a decision requires a role marked `person` and a person to answer it. A role cannot exclude itself. Only work steps can declare `gives`, with at most 30 outputs. At most one output per step can have type `commit`. A check uses that commit to identify the result.

For submitted and built-in versions, `hash` is the lowercase hexadecimal SHA-256 digest of the original UTF-8 bytes of the outline JSON followed by the Rust source, with each file prefixed by its own byte count as an unsigned 8-byte big-endian integer and no normalization of either file.

A version from files starts as `submitted`. This server never builds it. A built-in version already has a build record, promises and examples and starts as `built`. A build can leave a version `built` or `refused`. Read `problems` for the file, line, column and explanation. The builder always proves the outline and lists it first. A version has `proven` set to true only when every promise has a proof of the library statement for that version. An author's own statement keeps its sentence and has `proven` set to false, even if the proof checks. See [how the builder checks a promise](../docs/contract-builder.md#make-a-promise). Up to two examples show how the steps fit together when all goes well or someone asks for changes once.

[Erasing a publisher’s text](security.md#erase-a-person) leaves the version number and hash. Its state becomes `refused` without `problems`. Its files, approval, build, promises and examples are removed. Guild keeps the first answer to a [repeated request](http.md#repeat-a-request-safely) for up to 7 days. Erasure deletes the person’s own saved answers. [Answers to other callers](security.md#what-ends-later) can still contain the text until they expire.

The name and built-in key describe how the contract started. Publishing a version keeps both. The `q` filter matches all the words in the contract name, ignoring case and allowing part of a word.

Every version has a valid outline. If Guild cannot read the outline, it returns `invalid_request` with field errors and creates no version. A state's `name` is what people see and cannot be blank. If the state uses a library block with a different name, give that block's name in `phase` (up to 100 characters). For example, a state called `Writing` can use the `Building` block. Omit `phase` to look up the block by `name`. Each library block can belong to only one state.

When the builder reports `build.logic_sha256`, it covers exactly the files the prover checked, including the library, generated tables and wrappers, and the author's file. A change to a wrapper can change this hash even if both source files stay the same.

## Approve a version

A workspace admin signs in as a person to approve a version, revoke approval or move a run. An approval on a page cannot stand in for that sign-in.

- `approveContract` approves the version with the given hash. Assign each role to a person, agent or department and each check to an agent. Errors point to `/roles/<name>` or `/checks/<name>`.
- `revokeContractApproval` removes approval for that version. A successful reply has no body.

Only a `built` version can have approval. Approving another version replaces the current approval. Publishing a version leaves it in place. Revoking a different version leaves it in place too.

A role with `person` set to true needs a named member. For each role in `never`, the two workers must differ. With `apart` set to `owners`, their owners must differ too. A person counts as their own owner. An agent owned by a personal workspace counts as an agent of the person who owns that workspace. Each approval request, even a repeat, checks the current workers and owners. An unknown `apart` rule prevents approval. A department can choose its worker later.

Workspace members and connections with `workspace_read` see `contract.changed`. The subject of `contract.changed` is the contract id. Its data gives the revision, which fields changed, the newest version number and the approved version number if one exists.

## Run the work

`startContract` creates a work item for a run of an approved version. Supply the inputs in `needs`. Contract numbers must be whole numbers from −9,007,199,254,740,991 to 9,007,199,254,740,991. An error in one input points to `/needs/<name>`. The caller needs permission to create work. The run is a root of its own: `originator_subject`, `creator_ref` and `follows_id` have the same rules as in `createWorkItem`, and `Acting-Run` is refused.

A decision stands alone. Finish all open orders before issuing it and wait for its answer before issuing anything else. A vote names the latest successful work result. A decision without a release may also name a failed order if no successful work followed it. Only the `release` choice lets work continue. Any other answer stops the run. A successful end adopts the latest successful work in answer order. Decision evidence includes the `choice` and the time of the answer (`at`). An example shows the outcome `chosen` and omits decision evidence.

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

- `steps.ordered` counts every order that Guild carried out, including End. A turn that Guild refuses is in the history and does not raise this count. While the run is open, `steps.open` counts the steps without an answer. End is never open, and nothing is open after the run has ended. `steps.limit` is the step limit in the outline.
- Wherever `head` is a number, it is the run's `head.number`.
- On a step item and a graph node, `number` counts orders from 1 in the order the contract gives them. The same step can run more than once. `step` identifies its number in the outline and `version` identifies the contract version that gave the order. Older replies can omit both fields.

The run has an `ended_at` time exactly when its state is no longer `running`.

| State | Meaning |
| --- | --- |
| `running` | The run is still open, also while its workspace is stopped. The history then records `stopped` and, when work resumes, `continued` |
| `done` | The contract ends with a result |
| `stopped` | The program stops without a result or the person assigned to a decision leaves |
| `failed` | A fault ends the run. For example, the contract fails to answer within its limits, gives an order outside its outline or needs more work items than a limit allows, or whoever started the run loses the right to give work |
| `canceled` | Someone closes the run item |

### Read the graph

A node's `id` is its order number as text. The start has number 0, id `"0"` and wave 0. Each turn that gives one or more orders starts a new `wave`, counting from 1 without gaps. Nodes come in order by wave, then by number. Start and end have no `step`. A node omits `version` when it matches the graph's contract version.

Each pair of nodes has at most one edge. Use the first rule that fits.

1. `result` goes from an order to a check, review, decision or end about its result.
2. `after` goes from each order a work step builds on to that step.
3. `order` goes from each order answered since the preceding wave to each new order. In the first wave it comes from the start.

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

The following history uses the [outline](../contracts/builder/tests/small/outline.json) and
[program](../contracts/builder/tests/small/contract.rs) of the small example, including their final line feeds.
The draft input is present and hidden. Work order 1 returns no output fields.
Reviewer 2 approves that result and the last turn adopts it. Each call has a budget of
25,000,000 fuel units. The bytes and fuel come from the
[engine run](../crates/contract-builder/src/tests.rs). The assignments and times illustrate how to record it.

```json
[
  {
    "number": 1,
    "prev": "0000000000000000000000000000000000000000000000000000000000000000",
    "contract": "e51dcb6d6cb808797f022ee85d25f04f509480207708b984daca5c3c1561cddb",
    "kind": "started",
    "at": "2026-12-31T12:00:00.123Z",
    "body": {
      "approval": {
        "approved_at": "2026-12-31T11:59:00Z",
        "approved_by": "mem_01kd2yq6v8w3x5z7a9b1c2d3e4",
        "checks": {},
        "hash": "e51dcb6d6cb808797f022ee85d25f04f509480207708b984daca5c3c1561cddb",
        "revision": 1,
        "roles": {
          "reader": {
            "id": "mem_01kd2yq6v8w3x5z7a9b1c2d3e5",
            "type": "member"
          },
          "writer": {
            "id": "mem_01kd2yq6v8w3x5z7a9b1c2d3e4",
            "type": "member"
          }
        }
      },
      "engine": {
        "abi": "wasm32-le64-v1",
        "metering": "wasmi-2.0.6-default-eager",
        "profile": "contract-v1",
        "release": "0.1.0",
        "runtime": "wasmi v2.0.6 [deterministic,extra-checks,memory64,portable-dispatch,simd,stable,std,validate]\nwasmi_collections v2.0.6 [std]\nwasmi_core v2.0.6 [deterministic,memory64,simd,std]\nwasmi_ir v2.0.6 [memory64,simd,std]\nwasmparser v0.228.0 [features,simd,std,validate]\n"
      },
      "format": 1,
      "limits": {
        "answer": 65536,
        "depth": 1024,
        "fuel": 25000000,
        "input": 65536,
        "memory": 16777216,
        "output": 65536,
        "program": 1048576
      },
      "module_sha256": "9ac3c1257d578ea22e3496c24b1eab98d8decdf16b508d98cb057964d91e88e7",
      "needs": "AQAAAAAAAAABAAAAAAAAAAMAAAAAAAAA",
      "version": 1
    },
    "body_sha256": "be4c0496d145a1d3f1f8e8e74fc10f2cf37bd91bc65f7828f5ceff3b8ab70a2a",
    "hash": "bde6ff71ebece4f6c89e3975ac1e071f9ca0fb92ccae6521641c47cf140d2ada"
  },
  {
    "number": 2,
    "prev": "bde6ff71ebece4f6c89e3975ac1e071f9ca0fb92ccae6521641c47cf140d2ada",
    "contract": "e51dcb6d6cb808797f022ee85d25f04f509480207708b984daca5c3c1561cddb",
    "kind": "turn",
    "at": "2026-12-31T12:00:01.123Z",
    "body": {
      "fuel": 21231,
      "orders": "AQAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAABAAAAAAAAAAAAAAAAAAAA",
      "state": "AQAAAAAAAAADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAA=="
    },
    "body_sha256": "c3f648468d053361635ba79acd894b1365d8795b6ea9c98f6ba95b7b7762abd8",
    "hash": "f4e41a986650a1429647b3a1939b0bcd9789a887482a60d25d6cf6aa44329cf1"
  },
  {
    "number": 3,
    "prev": "f4e41a986650a1429647b3a1939b0bcd9789a887482a60d25d6cf6aa44329cf1",
    "contract": "e51dcb6d6cb808797f022ee85d25f04f509480207708b984daca5c3c1561cddb",
    "kind": "event",
    "at": "2026-12-31T12:00:02.123Z",
    "body": {
      "event": "AQAAAAAAAAABAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
      "order": 1
    },
    "body_sha256": "c726d1cf6e913c18387875ebcc0682f73a70d3e59e6d1146b1f698c3b805b2d8",
    "hash": "6f1639a01594227cf3ed304d83159826764f7c792137385afa14c98a432adcf3"
  },
  {
    "number": 4,
    "prev": "6f1639a01594227cf3ed304d83159826764f7c792137385afa14c98a432adcf3",
    "contract": "e51dcb6d6cb808797f022ee85d25f04f509480207708b984daca5c3c1561cddb",
    "kind": "turn",
    "at": "2026-12-31T12:00:03.123Z",
    "body": {
      "fuel": 30824,
      "orders": "AQAAAAAAAAABAAAAAAAAAAIAAAAAAAAAAgAAAAAAAAACAAAAAAAAAAEAAAAAAAAA",
      "state": "AQAAAAAAAAAKAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAACAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
    },
    "body_sha256": "3eda38dde02c4eac766248716d08e54be7c04b07d1e49b0f5128891dd3bd14ef",
    "hash": "8cc245f781dd862ce0159112b6ec44d2ba0097ee704be619912f907c4b5bd494"
  },
  {
    "number": 5,
    "prev": "8cc245f781dd862ce0159112b6ec44d2ba0097ee704be619912f907c4b5bd494",
    "contract": "e51dcb6d6cb808797f022ee85d25f04f509480207708b984daca5c3c1561cddb",
    "kind": "event",
    "at": "2026-12-31T12:00:04.123Z",
    "body": {
      "event": "AQAAAAAAAAACAAAAAAAAAAIAAAAAAAAAAgAAAAAAAAABAAAAAAAAAAEAAAAAAAAAAgAAAAAAAAA=",
      "order": 2
    },
    "body_sha256": "2271f2cc0cd407e4ec88d3a6afd97d75347546a649664dc889f6f115f5806011",
    "hash": "6feccc95a894c24843a12a2ca7fec90528a9b980c49b6c7e1d326d2e472817c3"
  },
  {
    "number": 6,
    "prev": "6feccc95a894c24843a12a2ca7fec90528a9b980c49b6c7e1d326d2e472817c3",
    "contract": "e51dcb6d6cb808797f022ee85d25f04f509480207708b984daca5c3c1561cddb",
    "kind": "turn",
    "at": "2026-12-31T12:00:05.123Z",
    "body": {
      "fuel": 27366,
      "orders": "AQAAAAAAAAABAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAEAAAAAAAAA",
      "state": "AQAAAAAAAAADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAADAAAAAAAAAA=="
    },
    "body_sha256": "1e30478edd185b0b4d5d1c1d16c2dd275f42b8e6311295cc32b58a7423b14614",
    "hash": "2efd8e554ff2d27b5994dccdaf12975ce7ccbeae8353e0c5551e69538733e50a"
  },
  {
    "number": 7,
    "prev": "2efd8e554ff2d27b5994dccdaf12975ce7ccbeae8353e0c5551e69538733e50a",
    "contract": "e51dcb6d6cb808797f022ee85d25f04f509480207708b984daca5c3c1561cddb",
    "kind": "ended",
    "at": "2026-12-31T12:00:06.123Z",
    "body": {
      "outcome": "done",
      "result_of": 1
    },
    "body_sha256": "affc60ae1a2feec901f2544c4512e2915e0db031c83a49b5a6693c82db459a3d",
    "hash": "4dea50733f456f7917d53a2e66004c70e3f26caa2047124b695a08dc5d2261e0"
  }
]
```

| Kind | Fields of the body |
| --- | --- |
| `started` | `version`, `module_sha256`, `approval` as in `getContractVersion`, `needs`, `engine`, `limits` and `format` |
| `event` | `order`, the number of the order that it answers, and `event` |
| `turn` | `state`, `orders` and `fuel` |
| `moved` | `from_version`, `to_version`, `by`, and for the new version `state`, `module_sha256`, `approval`, `engine`, `limits` and `format` |
| `stopped`, `continued` | `reason`, and `by` if somebody caused it |
| `ended` | `outcome`, `reason`, `by` if somebody caused it, and `result_of`, the number of the order whose result the run adopts |

Store `needs`, `event`, `state` and `orders` as padded base64 of complete
[format 1 frames](../docs/decisions/0015-contract-kit.md#format-1). Each word is an
unsigned 64-bit little-endian integer. This byte order applies inside frames only.

- `needs` is the start input. `event` is the version word and one event.
- `state` is the version word, count of state words and those words.
- `orders` is the version word, count of orders and those orders.
- Reject an unknown version, an incomplete frame or trailing bytes in any field.
  To reproduce a turn append the orders frame without its first eight bytes to the
  complete state frame. To reproduce a next input append the state and event frames
  without their first eight bytes to the complete needs frame. Each reconstructed
  frame must fit in 65,536 bytes.

`format` is the version of that data. `engine` holds `release`, `runtime`, `metering`, `profile` and `abi` as text, and `limits` the limits of the engine under its own names. A field without a value is left out. A later version of Guild can add fields to a body, and the hash covers them.

In `started` and `moved`, `module_sha256` is the SHA-256 digest of the module in lowercase hexadecimal.

Verification runs the module again with the stored inputs, states and events, and compares every byte. It compares the fuel only if `metering` is the same. An entry is `erased` if a body that it needs is gone.

Send an [idempotency key](http.md#repeat-a-request-safely) to create a contract, publish a version, start a run or move one. Approval and revocation name the state you want and need no key.
