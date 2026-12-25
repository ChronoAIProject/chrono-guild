# Versioning

The API version is in the path, as `/v1`. The document version, now `1.0.0-draft.7`, is in `openapi.json`.

## What you can rely on

After `1.0.0`, the rules below hold for everything. Until then there are two promises.

**The core set and the set for people.** You can build against them now. The [core set](reference/core.md) is for products that run agents. The [set for people](reference/people.md) is for products that show Guild to people, who also use parts of core. For the operations, events, fields, errors and rules of both:

- A breaking change always raises the draft number, for example from `1.0.0-draft.7` to `1.0.0-draft.8`. The list under [Changes that need v2](#changes-that-need-v2) says what is breaking.
- It is listed in the [changelog](../CHANGELOG.md) with what to change on your side. It comes in two steps. First the new form works beside the old one, and only a later draft removes the old one.
- When a new draft breaks something in these two sets, a Guild service still serves the draft before it for at least 30 days from the day of the new tag, and the changelog names the day on which that ends. The only exception is a security fix.
- The previous tag is never moved or removed. Its contract, client, mock server and conformance checks keep working together, so you can stay on it until you are ready. The [kit](../docs/kit.md) is part of each tag.

**Everything else.** It can change in any draft. The changelog lists each change.

Each draft is a git tag, from `v1.0.0-draft.2`, the first one, to `v1.0.0-draft.7`. Depend on a tag and never on a branch.

### Which drafts are served

A Guild service of the newest draft serves every draft in this list. The 30 days for a draft begin with the tag of the first later draft that breaks something for its clients. A draft that breaks nothing begins no such time.

| Draft | Until when |
| --- | --- |
| `1.0.0-draft.7` | It is the newest |
| `1.0.0-draft.6`, `1.0.0-draft.5` | No day is set. Nothing of theirs has gone, and only security fixes refuse something new |
| `1.0.0-draft.4` | 31 January 2027 or later. Since draft.5, a skill may come without its `uri` |

## Releases of the service

Our own service has a version of its own, and the first will be `v0.1.0`. It says nothing about the contract. A release can go into production while the contract is a draft, and the promises above hold for it too. So a product follows a draft tag, also in production.

- `X-Guild-Version` in the answer of [`/readyz`](http.md#headers) begins with the draft that a service serves. It can be newer than yours.
- Read the changelog when a new draft comes. If it breaks something that you use, move to the new form before the day that it names.

## Changes that keep v1

- A new operation, event type, optional request field, response field or header
- A new value in a response or event enum, except the lists below that are complete
- A new error code for a case that already failed
- A higher size or rate limit
- A new signature version sent beside `v1`

Clients must therefore ignore unknown fields and event types, and must have a default for unknown enum values. Treat an unknown error code by its HTTP status. Treat an unknown work item status as open. Response and event schemas never forbid extra fields, and a test keeps it so. In Rust, `Received` keeps one unknown event from spoiling a batch, and a value that can grow reads as `Unknown`.

These lists are complete and get no new value in v1: workspace roles, priorities, review policies, and the kinds of owner, party, assignee and actor.

## Changes that need v2

- Removing or renaming anything
- Making an optional request field required
- Leaving out a field of an answer that was always there
- A narrower type, range or size
- A different meaning for an existing value
- A new way to start an agent
- A weaker delivery, ordering or fencing guarantee

If v2 comes, v1 keeps working for at least 6 months after v2 is available. Operations that will go away send `Deprecation` and `Sunset` headers.

## Events

`dataschema` names the exact schema. A change that keeps v1 updates the schema at the same address. A change that breaks it gets a new event type, and both are sent during the change.

## How this is enforced

The types live in `crates/guild-contract`. `scripts/check.sh` generates the files again and fails if one differs. CI runs it on every pull request.

CI also compares the contract with the newest draft tag, with [`scripts/check_drafts.py`](../scripts/check_drafts.py). It reads `openapi.json`, the event schemas and the signing vectors, for all operations and not only for the two sets.

- Additions pass. What is gone, renamed, narrower or newly required fails. So does an answer that can now be null or leave out a field that was always there, and a new value in a list that is complete.
- Such a change passes only in a draft with a higher number, and only if the changelog names it for that draft under "What you must change".
- From the first stable version on, it will fail in every case.

The program does not see whether a text promises something else, for example another default or another order. Before each new draft, we also run the last draft's conformance checks against the new Guild.
