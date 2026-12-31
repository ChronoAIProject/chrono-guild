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

In the outline, a `decide` step that allows work to continue names its `release` option exactly as it appears in `options`. Omit it when every answer stops the run. A role cannot exclude itself. Only work steps can declare `gives`, with at most 30 outputs.

A version starts as `submitted`. A build can leave it `built` or `refused`. Read `problems` for the file, line, column and explanation. The builder always proves the outline and lists it first. A version has `proven` set to true only when every promise has a proof of the library statement for that version. An author's own statement keeps its sentence and has `proven` set to false, even if the proof checks. See [how the builder checks a promise](../docs/contract-builder.md#make-a-promise). Up to two examples show how the steps fit together when all goes well or someone asks for changes once.

## Approve a version

A workspace admin signs in as a person to approve a version, revoke approval or move a run. An approval on a page cannot stand in for that sign-in.

- `approveContract` approves the version with the given hash. Assign each role to a person, agent or department and each check to an agent. Errors point to `/roles/<name>` or `/checks/<name>`.
- `revokeContractApproval` removes approval for that version. A successful reply has no body.

The subject of `contract.changed` is the contract id. Its data gives the revision, which fields changed, the newest version number and the approved version number if one exists.

## Run the work

`startContract` creates a work item for a run of an approved version. Supply the inputs in `needs`. Contract numbers must be whole numbers from −9,007,199,254,740,991 to 9,007,199,254,740,991. An error in one input points to `/needs/<name>`. The caller needs permission to create work. The run is a root of its own: `originator_subject`, `creator_ref` and `follows_id` have the same rules as in `createWorkItem`, and `Acting-Run` is refused.

A decision names the latest successful work result. While it is open, checks and reviews can continue but work cannot. Only the `release` choice lets work continue. Any other answer stops the run. A successful end adopts the latest successful work in answer order. The evidence of a check gives the full id of the commit that the command ended on. A check that was ordered for a commit passes only if both are the same.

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

The following history uses the [outline](../contracts/builder/tests/small/outline.json) and
[program](../contracts/builder/tests/small/contract.rs) of the small example, including their final line feeds.
The draft input is present and hidden. Work order 1 returns no output fields.
Reviewer 2 approves that result and the last turn adopts it. The bytes and fuel come from the
[engine run](../crates/contract-builder/src/tests.rs). The assignments and times illustrate how to record it.

```json
[
  {
    "number": 1,
    "prev": "0000000000000000000000000000000000000000000000000000000000000000",
    "contract": "63d69bf8f85a421ff0a9421e059ae2d5a8284d1144ac5b28fe4e5fdb0f2b2fbb",
    "kind": "started",
    "at": "2026-12-31T12:00:00.123Z",
    "body": {
      "approval": {
        "approved_at": "2026-12-31T11:59:00Z",
        "approved_by": "mem_01kd2yq6v8w3x5z7a9b1c2d3e4",
        "checks": {},
        "hash": "63d69bf8f85a421ff0a9421e059ae2d5a8284d1144ac5b28fe4e5fdb0f2b2fbb",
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
        "fuel": 250000000,
        "input": 65536,
        "memory": 16777216,
        "output": 65536,
        "program": 1048576
      },
      "module_sha256": "9ac3c1257d578ea22e3496c24b1eab98d8decdf16b508d98cb057964d91e88e7",
      "needs": "AQAAAAAAAAABAAAAAAAAAAMAAAAAAAAA",
      "version": 1
    },
    "body_sha256": "7b7ee520fad5347bf8433f220cac7fcfbf6cd0ac2965acbadcdbf6967096189c",
    "hash": "49e029c8378f1a140b46d784b8abc2cbde72057863d6d639c5252b41995680e8"
  },
  {
    "number": 2,
    "prev": "49e029c8378f1a140b46d784b8abc2cbde72057863d6d639c5252b41995680e8",
    "contract": "63d69bf8f85a421ff0a9421e059ae2d5a8284d1144ac5b28fe4e5fdb0f2b2fbb",
    "kind": "turn",
    "at": "2026-12-31T12:00:01.123Z",
    "body": {
      "fuel": 21231,
      "orders": "AQAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAABAAAAAAAAAAAAAAAAAAAA",
      "state": "AQAAAAAAAAADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAA=="
    },
    "body_sha256": "c3f648468d053361635ba79acd894b1365d8795b6ea9c98f6ba95b7b7762abd8",
    "hash": "af2b9ab81fdc7715dd18b93e24b6b3dfced041841d381ad50fab5ad6c51a805f"
  },
  {
    "number": 3,
    "prev": "af2b9ab81fdc7715dd18b93e24b6b3dfced041841d381ad50fab5ad6c51a805f",
    "contract": "63d69bf8f85a421ff0a9421e059ae2d5a8284d1144ac5b28fe4e5fdb0f2b2fbb",
    "kind": "event",
    "at": "2026-12-31T12:00:02.123Z",
    "body": {
      "event": "AQAAAAAAAAABAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
      "order": 1
    },
    "body_sha256": "c726d1cf6e913c18387875ebcc0682f73a70d3e59e6d1146b1f698c3b805b2d8",
    "hash": "0cf34e65f78043d4476b3b89912ef713c2b1d0d02c8c2aa33f905cf30f7342f1"
  },
  {
    "number": 4,
    "prev": "0cf34e65f78043d4476b3b89912ef713c2b1d0d02c8c2aa33f905cf30f7342f1",
    "contract": "63d69bf8f85a421ff0a9421e059ae2d5a8284d1144ac5b28fe4e5fdb0f2b2fbb",
    "kind": "turn",
    "at": "2026-12-31T12:00:03.123Z",
    "body": {
      "fuel": 30824,
      "orders": "AQAAAAAAAAABAAAAAAAAAAIAAAAAAAAAAgAAAAAAAAACAAAAAAAAAAEAAAAAAAAA",
      "state": "AQAAAAAAAAAKAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAACAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
    },
    "body_sha256": "3eda38dde02c4eac766248716d08e54be7c04b07d1e49b0f5128891dd3bd14ef",
    "hash": "0847b7a8144e2ad3db87246548e3d0d9fb7056c252966727040033e9b038749d"
  },
  {
    "number": 5,
    "prev": "0847b7a8144e2ad3db87246548e3d0d9fb7056c252966727040033e9b038749d",
    "contract": "63d69bf8f85a421ff0a9421e059ae2d5a8284d1144ac5b28fe4e5fdb0f2b2fbb",
    "kind": "event",
    "at": "2026-12-31T12:00:04.123Z",
    "body": {
      "event": "AQAAAAAAAAACAAAAAAAAAAIAAAAAAAAAAgAAAAAAAAABAAAAAAAAAAEAAAAAAAAAAgAAAAAAAAA=",
      "order": 2
    },
    "body_sha256": "2271f2cc0cd407e4ec88d3a6afd97d75347546a649664dc889f6f115f5806011",
    "hash": "acb311adfe27aeaa89fb006a93a3abbedcd2a6216ddd388be30dd3fc12f5ba6b"
  },
  {
    "number": 6,
    "prev": "acb311adfe27aeaa89fb006a93a3abbedcd2a6216ddd388be30dd3fc12f5ba6b",
    "contract": "63d69bf8f85a421ff0a9421e059ae2d5a8284d1144ac5b28fe4e5fdb0f2b2fbb",
    "kind": "turn",
    "at": "2026-12-31T12:00:05.123Z",
    "body": {
      "fuel": 27366,
      "orders": "AQAAAAAAAAABAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAEAAAAAAAAA",
      "state": "AQAAAAAAAAADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAADAAAAAAAAAA=="
    },
    "body_sha256": "1e30478edd185b0b4d5d1c1d16c2dd275f42b8e6311295cc32b58a7423b14614",
    "hash": "be19be3b720993700fb83bd23fd0b25edf70876ab7ea65581940f8ba473712df"
  },
  {
    "number": 7,
    "prev": "be19be3b720993700fb83bd23fd0b25edf70876ab7ea65581940f8ba473712df",
    "contract": "63d69bf8f85a421ff0a9421e059ae2d5a8284d1144ac5b28fe4e5fdb0f2b2fbb",
    "kind": "ended",
    "at": "2026-12-31T12:00:06.123Z",
    "body": {
      "outcome": "done",
      "result_of": 1
    },
    "body_sha256": "affc60ae1a2feec901f2544c4512e2915e0db031c83a49b5a6693c82db459a3d",
    "hash": "872a80f78415d1d1a8a33e959b33de7a34e1bae62a0244fad0859d4e7b350729"
  }
]
```

| Kind | Fields of the body |
| --- | --- |
| `started` | `version`, `module_sha256`, `approval` as in `getContractVersion`, `needs`, `engine`, `limits` and `format` |
| `event` | `order`, the number of the order that it answers, and `event` |
| `turn` | `state`, `orders` and `fuel` |
| `moved` | `from_version`, `to_version`, `by`, and for the new version `module_sha256`, `approval`, `engine`, `limits` and `format` |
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

Verification runs the module again with the stored inputs, states and events, and compares every byte. It compares the fuel only if `metering` is the same. An entry is `erased` if a body that it needs is gone.

Send an [idempotency key](http.md#repeat-a-request-safely) to create a contract, publish a version, start a run or move one. Approval and revocation name the state you want and need no key.
