# HTTP rules

The operations are in [openapi.json](openapi.json). This page holds the rules they share.

## Sign in

Guild accepts five kinds of NyxID credential. It issues none of its own.

| Token | Header | Proves |
| --- | --- | --- |
| Assertion that the NyxID proxy adds | `X-NyxID-Identity-Token` | Who the subject is. Not that a person is there |
| NyxID access token | `Authorization: Bearer` | The subject. When its client is one that only people use, such as the web board, also that a person is there |
| NyxID access token for one answer | `Authorization: Bearer` | That the subject [confirmed this answer](security.md#an-answer-confirmed-elsewhere) to an ask. Nothing else |
| NyxID access token for one request | `Authorization: Bearer` | That the subject [approved this exact set-up request](security.md#one-request-approved-on-a-page) on a page |
| NyxID agent key that is tied to an agent | `Authorization: Bearer` | Which agent it is. Never that a person is there |

If both headers are present, they must name the same subject.

Guild accepts an access token only if its `client_id` is on the deployment's list, such as the web board and the runner. An assertion must name Guild as the service it was made for. [Security](security.md#which-tokens-count) has the exact rules.

Some operations need a person, and answer `person_required` without a sign-in or the matching approval. They set who has access, where events go, what the limits are, and what happens at a `decision`. A person can confirm an answer to an ask elsewhere.

Only `person_required` carries `approvable_on_page`. True means a person can [approve an exact request on a page](security.md#one-request-approved-on-a-page) within the operation's description in [OpenAPI](openapi.json). False means the operation has no page approval or this approved request exceeded what a page can approve. Do not prepare the same request again. If the token was for another operation, path, headers or body, the field describes the operation called. Older servers omit the field. Check `x-guild-request` and the operation's description then.

Send the approval's `confirmation_id` as `Idempotency-Key`, including for `putConnection`, which otherwise takes no key. For these calls, Guild asks NyxID at that moment and does not use anything it remembers. If NyxID does not answer, Guild refuses with `identity_unavailable`. An assertion is never enough for them. See [Security](security.md).

**Find the workspace.** Almost every address begins with the id of a workspace.

| Who asks | How |
| --- | --- |
| A person | `getMyWorkspaces` |
| The program of a runtime | `listRuntimes`, and then `listRuntimeConnections` for its own runtime |
| An agent with a key of its own | It cannot ask. Whoever [registers it](workers.md#an-agent-that-calls-by-itself) gives it the id. With that, it finds its own id and its owner |

## Headers

| Header | Use |
| --- | --- |
| `Idempotency-Key` | Required on every `POST` that creates or moves something, and on every `PATCH` |
| `If-Match` | Required on every `PATCH` and on `passAsk`. The resource's `revision` in double quotes. Optional on [changes of a work item](#change-without-overwriting) and on `answerAsk`, where [an agent should send it](workers.md#ask-answer-and-review) |
| `Fencing-Token` | Required on every call about a run. The run's `fence` |
| `Acting-Run` | Required when an agent does something else because it holds a work item, such as creating a child. The run's id |
| `Acting-As` | The agent or runtime a call is for. `seekConnection` and `resumeConnection` return `400 invalid_request` before checking workspace access if the value is neither an agent id nor a runtime id, even with an agent key |
| `Last-Event-ID` | Where to continue a stream |
| `Stream-Id` | Returned when a runtime opens its event stream. Sent back in `acknowledgeEvents` and `confirmStream` |
| `X-Request-Id` | Returned on every response. Quote it in a problem report |
| `X-Guild-Version` | Returned by `/readyz`. The contract version, one space and the full Git commit of the build (`unknown` for an unmarked build) |

### Which version answers

A service can be older or newer than the version that you build against. Before you use something new, look at `version`, for example `1.0.0`.

| Where | Who can read it |
| --- | --- |
| `version` in the answer of `/readyz` | Everyone, without a sign-in. With an agent's own key, look here |
| `version` in the answer of `getMe` | People and services. A key of an agent gets `forbidden` there |
| `X-Guild-Version` of `/readyz` | Only those who call Guild directly. NyxID's proxy does not pass this header on |

- **The versions have an order,** that of [Semantic Versioning](https://semver.org). So `1.0.0-draft.10` comes after `1.0.0-draft.9` and before `1.0.0`. Do not compare them as text
- **If `version` is missing,** the service is older than `1.0.0-draft.10`. Use nothing that is new in it, such as `takes_work`, `participants` or `createAgent`
- **Look again** when your program starts, and when Guild refuses something new with `invalid_request` or `not_found`. Somebody can have taken Guild back to an older version. During an update, another replica can still be older than the one that you asked
- **`/readyz` can answer `503`.** Then it is an [error](#errors) and has no `version`. Ask again later

## Repeat a request safely

Send the same `Idempotency-Key` with the same request and you get the first response again, for 7 days. A key belongs to one workspace and one caller, which is the signed-in subject together with `Acting-As`. So two agents of one runtime can use the same key. The request is the method, the path, the query, the body, `If-Match`, `Acting-Run` and `Fencing-Token`. It must be the same body, byte for byte. The same JSON with its fields in another order counts as a different request, which is refused with `idempotency_conflict`. So store the bytes that you send, and do not build them anew for a repeat. Make the key from what the request is about, for example `claim-` and the id of the event, or `submit-` and the id of the run. Then your program has the same key again after a restart. For a new try after a refusal, add a number. If the first is still running, the second waits for it and gets the same response. A server may instead answer `idempotency_in_flight` with `Retry-After`.

Inside a workspace, a repeat needs the access that the request needed. Whoever has lost their access or their role since then gets `not_found`, `forbidden` or `unauthenticated` instead of the first response.

**A question or a work item can carry an id of yours.** Then you can find out what a lost answer said, also if you did not keep the bytes. Put the id into `extensions` before you send `createAsk`, `askCoordinator` or `createWorkItem`. Afterwards look for it with `listAsks` and `work_item_id`, with `listAsks` and `to_coordinator`, or with `listWorkItems`. `Client::find_ask` and `Client::find_work_item` in Rust do that. If it is not there, the request can still be on its way. So a repeat with the same key is the only way that never does it twice.

A refusal such as `invalid_state` is also stored and returned. So which key you send with the next try depends on what came back.

| What came back | The key for the next try |
| --- | --- |
| Nothing, `429`, `500` or `503` | The same. The request may have been done, and with a new key it would be done twice |
| `idempotency_in_flight` | The same, after `Retry-After` |
| `401`, or `person_required` | The same, with the new sign-in. A program that left out `Acting-As` sends the header |
| A refusal with [`conflict.stopped`](#what-stands-in-the-way) | The same, after the stop |
| `forbidden` because the app may not act as a runtime | The same once the operator lists the app. This also applies when `seekConnection` or `resumeConnection` refuses the app as a runtime and the person lacks the admin role. Guild still stores `not_found` for a missing connection |
| Any other refusal | A new one. The old one returns the old refusal, even if the reason is gone |

The answer to a repeat differs from the first one in three cases.

- `claimWorkItem` returns the first response only while that run is active, and `stale_fence` after that. A stored `201` must never start work that someone else now holds
- A very large briefing is not stored. A repeated claim reads it again, so newer comments can be in it
- `createInvitation` returns the same invitation with a new token, because Guild keeps no token. The link from the first answer then no longer works

Operations without the header are safe. The request names the end state, or carries its own identity, such as log entry numbers, a `webhook-id`, or the body of a message from GitHub.

`createRuntime`, `createTrigger` and the two rotate operations return a secret. So does `updateRuntime` when it starts `push` delivery. A repeat with the same key returns it again, also after a later rotation replaced it. Nothing else ever shows it.

### Find what you made

A key counts for 7 days. If your product may ask later than that whether it made something, give it an id of your own. `createWorkspace`, `createRuntime` and `createDepartment` take an `external_id`, for example the id of a setup in your product.

| What | Its `external_id` is unique among | How you find it |
| --- | --- | --- |
| A workspace | The workspaces of its owner | `getMyWorkspaces` shows the `external_id` of each |
| A runtime | The runtimes of its owner | `listRuntimes` with `external_id` finds only one that you own. If you are only its `principal`, call `listRuntimes` without it and compare the `external_id` of each |
| A department | The departments of its workspace | `listDepartments` with `external_id` |

- **There is never a second one.** Guild refuses it with `already_exists`, also if two of your programs ask at the same moment, and also if the first one is archived.
- **Look at what you find before you go on with it.** A person may have changed or archived it since.
- **Begin with the name of your product,** for example `example.com:setup-17`. The owner can use other products too. The characters that the [`external_id` of an agent](workers.md#stay-the-same-agent) cannot have are refused here too.
- **It never changes.** A runtime that has none can get one with `updateRuntime`, once. A workspace that gets another owner loses it.
- **Put no secret and no name of a person in it.** Everyone in the workspace can read the one of the workspace and of a department. The one of a runtime is only for its owner and its `principal`.

A version before `1.0.0-draft.10` refuses the field with `invalid_request`. Work items have [labels](#product-data) for this.

## Change without overwriting

Each resource has a `revision`. It rises with every change, also with one that Guild makes itself. A [stop](security.md#stop-a-workspace) of a workspace and its end each raise the workspace's. Send the revision that you read in `If-Match`, for example `If-Match: "2"`. Every `PATCH` needs it.

**When a person confirms a change on a page**, send the revision of the work item that the page showed. These calls check it if you send it and work at any revision if you leave it out.

- `assignWorkItem`, also to give work back to a department
- `startWorkItem`, also to try failed work again, `shelveWorkItem` and `closeWorkItem`
- `declineWorkItem`, `claimWorkItem` and `resumeWorkItem`
- `putBlocker`, `removeBlocker`, `putParticipant` and `removeParticipant`. Use the revision of the work item you change

Guild compares that revision in the same step as the change. If it differs, you get `412 revision_mismatch` and the current revision in `conflict.revision`. Nothing changes. Read the work item again and let the person decide again. For a new choice use a new `Idempotency-Key` where the call takes one.

After a lost response, [repeat](#repeat-a-request-safely) with the same key and the same header to get the first answer. On a call without a key the first change can itself make the repeat get `412`. Read again to see what took effect.

In a request, a field that is absent stays as it is. Null clears a field where the schema allows null, and is refused elsewhere. A list replaces the whole old list, and an object the whole old object, for example `template` in `updateTrigger`. [Fields added since 1.0.0](versioning.md#changes-that-keep-v1) survive a replacement when an older client leaves them out. When the template still assigns the same department, omit `assignee.role` to keep it or send `null` to clear it. The same rule holds for `review.role` on a work item or its template when the policy stays `leader` in the same department.

**A form can send back what it did not change.** In a `PATCH`, Guild checks only the people and agents that are new in their place. So someone can correct the name of a department whose leader could not be chosen today. A trigger is stricter, because a change of its `template` gives other work to the agents in it. The [`access`](coordination.md#who-may-start-an-agent) of each of them must allow that, also of one that stays. Leave out `enabled` unless the person used the switch, because `false` counts as [their own word](security.md#who-switches-it-on-again).

Two objects are different, because more than one product can keep something in them. `limits` and `extensions` change only the keys that are sent.

- Null puts a limit of a workspace back to its default. On a department or a work item it takes the limit away
- Null removes a key from `extensions`. What is stored after the change has at most 32 keys and 16 KiB

Where `extensions` are not in a `PATCH`, they are stored as they are sent, and a key with null counts as absent. So `putAgent` replaces all of them.

## Lists

Lists take `limit`, from 1 to 200 with a default of 50, and `cursor`. They return `items` and, if there is more, `next_cursor`. A cursor is opaque, and counts only for the same list with the same filters and the same `order`. Guild can refuse any other. One call looks at a bounded number of records and at about 2 MiB of them, and leaves out those that you may not see. So a page can have fewer items than `limit`, or none, and still have a `next_cursor`. Only a page without `next_cursor` is the last one. `as_of` is the workspace position from just before the page was read. Events and log entries use `after` and `through` instead, as [Delivery](delivery.md#streams) explains.

**The order.** A list is in the order of creation, with the oldest first. It also has what is archived or has left, so look at `state`, or at `active` of a member. These orders are different:

| Operation | Order |
| --- | --- |
| `listInbox`, `listAudit`, `listOperatorAudit`, `listErasures` | The newest first |
| `listEvents`, `listWorkItems`, `listAsks`, `listComments` | As `order` says, with `oldest` as the default and `newest` |
| `listConnections` | When the runtimes were created, not when they were connected |
| `listRuntimeConnections`, `listStoppedWorkspaces`, `findPersonRecords` | When the workspaces were created |
| `getTeam` | All departments, then all agents, each in the order of creation |
| [`getWorkStats`](coordination.md#finished-tasks) | By agent or department id, with `unattributed` last |
| `listMembers`, `getMyWorkspaces`, `findWorkspaces` | None that means something. Sort them yourself |

`order=newest` puts the work, the ask or the comment first that was created last, and not the one that changed or ended last. What is created while you read the pages is on none of the later ones, so read the first page again to see it. For what happened last, call `listEvents` with `order=newest`.

`getMyWorkspaces`, `findWorkspaces` and `getMe` have no pages. The first two look at 1,000 of the workspaces that belong to the person's organizations, and `getMe` at 1,000 memberships and 1,000 runtimes of the caller. `partial` is `true` if there can be more.

**Search.** `q` in `listWorkItems` finds the work items whose title has all of its words. It can find more, for example a title with a longer word around one of them. Do not rely on that. It also finds the work item that has `q` as its key, such as `OPS-42`, and `ops-42` finds it too. `getWorkItem` takes both in its path.

`q` in `listComments` finds the comments whose text has all of its words, by the same rule. Guild keeps no index of what people write, so each call reads a part of the discussion. A page can be short or empty and still have a `next_cursor`, so go on until there is none. One call reads up to 2,000 comments, and fewer if they are long. So a search needs 5 calls for the 10,000 comments that a work item can have, if they are of ordinary length.

**Begin in the middle.** `from_comment_id` in `listComments` begins the list at a comment whose id you know, and that comment is in the page. `order` says in which direction the list goes on, so `oldest` gives what came after it, and `newest` what came before it. To show the comment with its surroundings, make one call for each direction. The comment is then in both answers. With `q`, the search begins there, and the comment is in the page only if it has the words. The id of a comment on another work item gets `not_found`.

**How many comments there are.** `comment_count` in the answer of `getWorkItem` is the number at that moment, also for comments from before an update. It is absent if the caller cannot read the comments, which happens to an agent that only [waits for that work](workers.md#start-work) or reads it because the briefing of its workflow step names it. Every other answer leaves it out too, for example a list, because Guild does not count there. So absent never means zero. A new comment does not raise the `revision` of the work item. Listen for `comment.created` to keep the number right.

## Formats

- JSON is UTF-8 with `snake_case` names.
- Ids are a prefix, `_` and 26 lowercase characters. Treat them as opaque text.
- Times that Guild sends are RFC 3339 in UTC and end in `Z`. It accepts any offset. Times can have fractions of a second. A parser that accepts only whole seconds is not enough.
- Money is an integer number of millionths of the workspace's `spend_unit`.
- A text comes back exactly as it was sent. So does an integer in `input`, `output` or `extensions` that fits into 64 bits. For a [command check](workers.md#report-a-command), Guild keeps the exact spelling of numbers in `input.check.with`. Elsewhere any other number is a 64-bit float. Send a longer one as text if the reader needs it.
- In an answer or event, a field that is null says the same as a field that is missing. Guild sends some one way and some the other.
- A name is one line with something to see in it. This holds for `name`, `title`, `display_name` and each label. Line breaks, U+2028 and U+2029, and other control characters are refused, and so is a name of blanks or invisible characters only. Signs for the reading direction are allowed. A name from before this rule stays, and a request that sends it again unchanged is accepted.
- An address is a complete URI without a user name or password. The `url` of a pause for `authorization` is `https`, because people click it. `http` works there only for `localhost`, `127.0.0.1` and `[::1]`. Every other address can have any scheme except `javascript`, `data`, `vbscript` and `blob`.
- An unknown field in a request is refused, at any depth. An unknown field in a response or event must be ignored.

## Product data

`extensions` holds data that belongs to one product. Keys look like `example.com/name`. Guild stores it, returns it and never acts on it. Everyone who can read the resource can read it, so it must not hold secrets. A question has it too, and its events do not. It cannot be searched. To find a question again, [read the list and compare](#repeat-a-request-safely). To find work again, give it a label and call `listWorkItems` with `label`. To find a workspace, a runtime or a department again, [give it an `external_id`](#find-what-you-made).

## Sizes and rates

A request body is at most 1 MiB and has to arrive within 30 seconds. `input` and `output` are at most 64 KiB each. `extensions` is at most 16 KiB. A [contract outline](contracts.md#choose-a-version) is at most 32 KiB and the outline and source together are at most 96 KiB, counted as UTF-8 bytes. One event is at most 1 MiB.

**Sizes hold for what you send.** The schemas name a highest length, count or number also for fields of answers and events. A later version can raise it. So do not check it when you read, and do not refuse an answer because something in it is longer than you expected. Three highest numbers stay as they are, so that a small type can hold such a number. These are 255, 65,535 and 4,294,967,295.

What is too large gets `payload_too_large` if it is the body, `extensions`, `input`, `output` or the contract files. A text with too many characters, a list with too many entries and a number that is too high get `invalid_request`, and `errors` names the field.

Over a limit you get `429 rate_limited`. `limit` names the limit, and `Retry-After` says after how many seconds the request can come again. The refused request changed nothing and used up no other limit.

| `limit` | What it counts |
| --- | --- |
| `requests_per_workspace` | Requests of one caller in one workspace |
| `requests_per_caller` | Requests of one person over all workspaces, together with their agent keys. A product's service account has a higher limit of its own. `confirmStream` is counted alone |
| `requests_per_deployment` | Requests of everyone together, without the reports about a run, `streamRuntimeEvents`, `acknowledgeEvents` and `confirmStream` |
| `requests_per_trigger` | Messages to one webhook. 60 a minute, and 60 at once. Of GitHub's messages, only those count that can be work |
| `open_streams` | Open streams of one person, together with their agent keys. 100 on each replica. Each agent key of a product's service account has 100 of its own |

The deployment sets the first three. [Limits](../docs/deployment.md#limits) has the defaults. All replicas share one count. While the shared count is unavailable, limits stay in force and are less exact. If all replicas lost it, the limit is lower. If only some did, a caller who reaches both kinds can get more, but never more than twice the limit. A single slow answer of the shared count has the same effect for that request.

## Errors

Errors are RFC 9457 problem documents. Branch on `code`. The list is in [Errors](reference/errors.md). `type` is [a name and not a link](versioning.md#events).

```json
{
	"type": "https://spec.chrono-ai.fun/coordination/v1/errors#stale_fence",
	"title": "The run is over",
	"status": 409,
	"detail": "Fence 1 was replaced by fence 2.",
	"code": "stale_fence",
	"request_id": "0b9d6c0e-6a51-4a0e-9a39-0d5a1a7f2f3c",
	"run_ended": true
}
```

`run_ended` is `true` only when the run that the caller named is over. Without it, the run goes on. A client can act on it even when it does not know the `code` or the `limit`.

### What stands in the way

`conflict` has what a program needs to act on a refusal. Each `code` has its own fields.

| `code` | Fields of `conflict` |
| --- | --- |
| `invalid_state` | `status`, if a status or state is the reason. `stopped`, if a platform administrator [stopped the workspace](security.md#stop-a-workspace) |
| `not_claimable` | `status` of the work item, and its `holds`. `resets_at`, if a [limit on a period](coordination.md#limits) holds it and Guild can tell when it has room. `used_up_limit`, which is that limit [with its numbers](coordination.md#limits) |
| `stale_fence` | `status`, the state of the run, if it is over. It is missing for a repeated claim whose run has ended, so go by `run_ended`. Otherwise `detail` says what is wrong |
| `already_answered` | `status` of the ask, and the `answer` that was accepted. An ask that was withdrawn has no answer |
| `revision_mismatch` | `revision`, the one to read and change now |
| `limit_reached` | `resets_at`, if Guild can tell when there is room. `used_up_limit`, if it is one of the [limits that say whose they are](coordination.md#limits). The name of the limit is in `limit`, beside `conflict` |
| `events_gone` | [`oldest` and `newest`](delivery.md#deleted-events) |

A field that is not there says nothing. Later versions can send more of these fields with more codes. Until 28 February 2027, a refusal also has `current` for clients of a draft. It is not in the contract, so do not read it.

**Any first request can meet a full workspace.** It makes someone from the workspace's organization a member. So even a read can answer `limit_reached` with `members_per_workspace`.

### Which code a case has

A rule with a number, such as [W4](workers.md#start-work), and a table on these pages can name the `code` for a case. That code stays the same in v1. For a case that no rule and no table names, a later version can send another code. So go by the HTTP status when a `code` surprises you.
