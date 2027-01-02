# Versioning

The API version is in the path, as `/v1`. The document version is `info.version` in [openapi.json](openapi.json). On a branch it can be ahead of the [latest release](README.md).

## What you can rely on

Everything that [v1 fixes](#what-v1-fixes) stays as it is, for every operation, event and field. A later version of v1 only adds to it. [Changes that keep v1](#changes-that-keep-v1) says what that can be, and what your client does with it. Something that breaks gets a new path, `/v2`.

Each version is a git tag. Depend on a tag and never on a branch. A tag is never moved or removed, and its contract, client, mock server and conformance checks keep working together. So you can stay on it until you want something newer.

Two lists say where to begin. The [core set](reference/core.md) is the least that a product needs to run agents. The [set for people](reference/people.md) is for products that show Guild to people. The promise for them is the same as for the rest.

### Which drafts are served

The versions before `1.0.0` were drafts. Every Guild from `1.0.0` on serves these until the day in the table.

| Draft | Until when |
| --- | --- |
| `1.0.0-draft.4` to `1.0.0-draft.10` | 28 February 2027 |

A client moves to the final version by changing the tag that it depends on. The [changelog](../CHANGELOG.md) says for each draft whether there is more to do.

## One version number

The contract, the service, the mock, the runner and the Rust client have one number, and one git tag names all of them. The first final version is `v1.0.0`. From then on:

| Number | When it rises | Example |
| --- | --- | --- |
| The last one | Something was corrected. The contract offers what it offered before | `1.0.1` |
| The middle one | Something is new. Everything from before still works | `1.1.0` |
| The first one | Something breaks. The path changes to `/v2` as well | `2.0.0` |

- A service says [which version it serves](http.md#which-version-answers), also through a proxy. It can be newer than yours. If you use something from `1.1.0`, look there whether the service has it.
- Each version has the mock and the runner to download, and the image `ghcr.io/chronoaiproject/chrono-guild` under the same number.
- The crates in this repository keep numbers below 1. They follow the contract, but a field that is new in v1 can make you change a line of Rust when you take a newer tag.

## What v1 fixes

| Fixed | Where |
| --- | --- |
| Operations, fields, values and sizes | [openapi.json](openapi.json) and the schemas in [events/](events/) |
| Signatures | [signing/vectors.json](signing/vectors.json) |
| Rules | [HTTP rules](http.md), [Delivery](delivery.md), [Coordination](coordination.md), [Worker protocol](workers.md) and [Security](security.md) |

A number in the rules is a promise if a client has to act on it, such as the length of a lease, or if it says how soon a right is gone. These numbers are not promises, and any version can change them:

- How long Guild waits before it sends a batch again, and before it offers work again after a failure
- How often a run's progress becomes an event
- How fast an event arrives. [How fast](delivery.md#how-fast) names a target

Also not fixed are the words of `title` and `detail` in an error, the order of fields, the other pages of this folder with their guides for single products, the web board, `docs/`, and the Rust types and functions of the crates.

## Changes that keep v1

- A new operation, event type, optional request field, response field or header
- A new value in a list that can grow. That includes a new kind of ask, also one that an agent should answer, because a runtime that does not know it [passes it on](workers.md#ask-answer-and-review)
- A new error code for a case that already failed, unless a rule or table [names the code](http.md#which-code-a-case-has)
- A higher size or rate limit
- Another default. The changelog names it. If you need one fixed value, send it and do not rely on the default
- A new signature version sent beside `v1`

A `PUT` sends the whole resource. If a later version adds a field to it, a `PUT` without the field leaves the stored value as it is. So a client from before does not erase what a newer one has set. The same holds for an object that a `PATCH` replaces as a whole, such as `template` in `updateTrigger`. `putAgent` has no such field yet. All that it has in `1.0.0` is there from the start of v1, so a call without a field takes back what an earlier call said. Without `takes_work`, for example, the agent takes work, and without `access` only its owner can start it.

### What a client does with something new

Clients must ignore unknown fields and event types, and must have a default for a value that they do not know. Response and event schemas never forbid extra fields, and a test keeps it so. In Rust, `Received` keeps one unknown event from spoiling a batch, and a value that can grow reads as `Unknown`.

| Unknown | What to do |
| --- | --- |
| Error code | Go by the HTTP status |
| Work item status | Go by `closed_at`. If it has a time, the work [is over](coordination.md#what-is-finished). An event, `getWorkTree` and the briefing have `closed` for this. Otherwise, treat it as open and offer no step that depends on the status |
| State of an ask | Not `open`. Do not answer it, and show that it is over |
| State of a run | Not `active`. The run is over |
| State of an agent, workspace, department, project or runtime | Not `active`. Give it no new work, and show it |
| `access` of an agent, or `visibility` of a runtime | Offer it only to its owner. `may_start` says who can start an agent |
| State of an agent's key | Not `works`. Show it |
| Hold | The work item is not on offer. Show that something holds it |
| Wait in `waiting_for` | Show that the work item is paused, and offer no way to end that |
| Obstacle in `may_start` | Go by `allowed` |
| Name in `limit` | Go by the `code` and by `run_ended`. Show the `detail` |
| Option of a decision | Leave it out of what you offer, and keep the others |
| Kind of actor | Show that something else did it. It can come with an id or without |
| `reason` in `switched_off` | Show that it is switched off. Offer to switch it on, and show the refusal if one comes |
| `reason` of a key that is `refused`, or of a message that was `left_out` | Show that it is refused or left out, and nothing about why |
| Type of a trigger's `source` | Show the trigger, and do not offer to change its source |
| `outcome` of a firing | Show that the trigger fired, with the work item if there is one |
| `delivery_state` of a connection | Not `healthy`. Show it |
| `reason` of an inbox entry | Show the entry with what it names, such as the work item |
| `pass_reason` of an ask | Show that the ask moved, and nothing about why |
| `by` in the `confirmation` of an answer | Show that the person confirmed it, and nothing about how |
| Kind of participant | Show that something else takes part in the conversation, and offer no way to remove it |
| `role` of an assignee | The work is for this role in the department, or below it. Show the department, and send the `role` along when you give the same assignee again |
| `role` of a review | Somebody with this role reviews. Show who has the review from the open ask |
| `questions_to_people` of a workspace | Go by `to` in each ask. It always names who has the question |
| Kind of step, or status of a step, in a contract | Show it with its name, and offer no action for it |
| Kind of evidence in a contract run | Show that there is evidence of another kind. Never count it as passed |
| Type of a contract's input, or a rule for a role | Show the contract, and do not offer to start or approve it |
| Kind of leader | Show that the department has a leader of another kind. Never treat it as a department without one |
| Type of an expected value | Show its name and description. Pass on what the agent gives |
| Kind of ask | If it is put to your agent, [pass it on](workers.md#ask-answer-and-review) and do not start the agent. On a page, show that a question is open, and offer no answer |
| Review policy | Show that another kind of review applies. Never treat it as `none`, and do not offer a step that depends on it |

Whether a list can grow is in its description in `openapi.json`. These are complete in v1, and have `x-complete` set to true there: workspace roles, priorities, and the kinds of owner, agent owner, party and assignee.

Until `1.0.0-draft.7`, the kinds of actor and of leader and the review policies were complete too. The clients of those drafts cannot read a new one. So Guild sends none before the last day of these drafts.

## Changes that need v2

- Removing or renaming anything
- Making an optional request field required
- Leaving out a field of an answer that was always there
- A narrower type, or a narrower range or size of something that a caller sends
- A different meaning for an existing value
- A new way to start an agent. `work_item.offered`, `ask.created` and the events of [a conversation](workers.md#continue-a-conversation) stay the only ones. A comment never starts an agent, and only [a session that is open already](workers.md#comments-and-artifacts) may answer one
- A weaker delivery, ordering or fencing guarantee
- Refusing someone what their role or scope allowed, unless a page here announces it. One is what [a `viewer`](security.md#who-manages-a-workspace) and [the scope `workspace_read`](workers.md#connect) read, and one is [who pays for an agent](security.md#who-a-workspace-belongs-to)

If v2 comes, v1 keeps working for at least 6 months after v2 is available. Operations that will go away send `Deprecation` and `Sunset` headers.

**One exception.** If a rule itself is a security fault, we change it at once, with a notice in the changelog and as small as possible.

## Events

`dataschema` is a name and not a link, and so is the `type` of an error. They look like addresses, but nothing has to be served there. Compare them as text. They never change in v1, whatever happens to the domain in them. The schemas are in [events/](events/), one file for each event type.

A change that keeps v1 changes the schema under the same name. A change that breaks it gets a new event type, and both are sent during the change.

## How this is enforced

The types live in `crates/guild-contract`. `scripts/check.sh` generates the files again and fails if one differs. CI runs it on every pull request.

CI also compares the contract with the newest tag, with [`scripts/check_contract.py`](../scripts/check_contract.py). It reads `openapi.json`, the event schemas and the signing vectors. CI treats schemas that no operation or event refers to as answers. This covers named schemas for values inside free JSON. For `ConfirmedAnswer` and `ConfirmedRequest` inside confirmation tokens, CI checks only that the schema names remain.

- Additions pass. What is gone, renamed, narrower or newly required fails. So does an answer that can now be null or leave out a field that was always there, and a new value in a list that is complete.
- Nothing can allow such a change, also not for what a later version adds. What `1.1.0` brings stays in `1.2.0`.
- Something new passes only with a higher middle number.
- When a schema and its `$ref` target both list values, only values on both lists count.

The program does not see whether a text promises something else, for example another default or another order. Before each new version, we also run the conformance checks of the last one against the new Guild.
