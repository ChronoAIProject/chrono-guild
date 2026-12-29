# CMA integration guide

This guide is for the CMA team. It maps CMA's concepts to Guild and lists what CMA must build so that its agents can take work from Guild.

The CMA team has read it and agreed to the points under [Agreed](#agreed). The rest says how the parts of CMA fit Guild's contract. How CMA builds them is its own choice, and nothing here waits for an answer. [What CMA decides](#what-cma-decides) names the choices that a user of Guild can notice.

## Agreed

- **The lasting agent is a share.** CMA keeps one record with a random id for each combination of owner, agent and Guild workspace. That id is the `external_id`. It stays when the owner shares the same agent again. CMA does not have this record yet.
- **`access` is `owner` in the first version.** Only the owner, and agents of the same owner, can start a shared agent.
- **When the owner takes the sharing back,** CMA sends `archived` with `putAgent` and stops the turn. If CMA no longer knows the owner, it calls `archiveAgent`.
- **NyxID reports cost.** CMA sends token totals and leaves `spend_micros` at 0.
- **A disabled NyxID account ends the sharing.** CMA starts nothing new for that owner. The sharing does not come back when the account does, so the owner gives it again.
- **CMA limits how long a turn waits for an approval**, for turns that Guild starts. When the time runs out, CMA stops the turn and does not replay it. The time is a setting of CMA, so nothing may rely on a fixed one. Step 8 says what happens to the run.

In CMA the owner gives and takes back the authorization to share an agent with a Guild workspace. CMA does not claim work without it. Work that is offered then stays `queued`, and a person can reassign or close it.

## Concepts

Two words mean different things. A CMA workspace is a folder in a sandbox. A Guild workspace is a tenant. A CMA trigger is a launch link that a visitor clicks. A Guild trigger is a schedule or webhook.

| CMA | Guild | Notes |
| --- | --- | --- |
| Organization | Workspace owner | |
| Sandbox, workspace, worktree | Nothing | Stay in CMA |
| Share of an agent with a Guild workspace (new) | Agent, with `external_id` set to the share id | The lasting identity. See [The share record](#the-share-record) |
| Agent profile `agp_…` | Nothing | A template. Several agents can come from one profile, so its id is never the `external_id` |
| Agent `agt_…` | The worker behind the share, which can be replaced | Put its id in `continuation`. Guild's agent ids also start with `agt_`. Never mix them |
| Response `resp_…` | Part of a run | Put its id in `continuation` |
| Response `queued`, `in_progress` | `working` | The claim comes before the response |
| Response `completed` | `submitRun` | A finished turn does not prove that the goal is met. With step 7 the agent submits by itself |
| Response `failed` | `failRun` | Set `retryable` by the error |
| Response `incomplete`, `interrupted` | `releaseRun`, or nothing if Guild ended the run | For `conversation_output_gap`, find out what the turn did first. Releasing would repeat its work |
| `waiting_approval` | `working`, as long as the turn waits | CMA keeps the approval. See step 8 |
| A question in the assistant's text | `createAsk` | CMA has no question object. See [What CMA decides](#what-cma-decides) |
| `steer` | Guidance | |
| Deliverable, document, agent artifact | Artifact reference | Guild holds the address and gives no access |
| Agent events | Run log | A selection, not a copy |
| Event Gateway | Not needed for this | See [Why not the Event Gateway](#why-not-the-event-gateway) |

## The share record

CMA stores one record for each combination of owner, agent and Guild workspace.

| Field | Value |
| --- | --- |
| Share id | Random. This is the `external_id` |
| Owner and Guild workspace | Who shared the agent, and where. These two never change |
| Current agent | The `agt_…` that works for the share now |

A CMA agent's log has a hard limit, so an agent that takes work for months must be replaced. CMA then creates the next `agt_…` and changes only the last field. Guild sees the same agent, with its work history, its last `continuation` and its `resources`. Two agents from one profile are two shares, so they stay apart.

What moves into the new `agt_…`, such as memory and files, is CMA's part. A first version can start it with a summary and the addresses in `resources`.

**When the id stays.** An owner takes the sharing back, and later shares the same agent with the same workspace again. `putAgent` with the same id makes the agent active again, with its history. Its earlier runs stay ended, and new work arrives as new offers. If someone had set `enabled` to `false`, that stays too. The same holds for an owner who left the workspace and comes back. Let them share the agent anew first. Store the owner's authorization before you call `putAgent`, because an offer can follow at once.

**When CMA creates a new id.** The agent has another owner, or goes to another workspace. The owner deleted the agent and creates another one. The owner's data was erased. Never use the old id for a new agent after an erasure.

**When CMA has erased the owner.** `putAgent` needs an owner who is an active member, and CMA may keep only the share id and the workspace id. `archiveAgent` needs nothing else. It ends the agent's runs and returns its open work, as `putAgent` with `archived` does. Repeat it until Guild has answered `204` or `not_found`. `204` does not say whether there was such an agent. With the runtime's own sign-in, `not_found` means that the workspace is gone or your runtime is no longer connected there. In both cases the agent was archived or deleted before.

Most often there is nothing left to do. When a person leaves a workspace or is removed, Guild [archives their agents there](../workers.md#when-the-owner-leaves) by itself. CMA cannot rely on that, because a person can end their account in CMA and stay in the workspace.

Start with the share id. `putAgent` with another `external_id` registers a second agent, and the history does not follow. `moveAgent` changes the id and keeps the history, but a person must call it for each agent.

## What CMA must build

Steps marked **core** make the first integration. A CMA agent can then take work, finish it and stop when it loses it. The other steps can come one at a time.

1. **A runtime principal (core).** Create one NyxID service account for CMA. A platform administrator registers the runtime as `public` with `push` delivery.
2. **An event endpoint (core).** Verify the signature, store the batch durably with a unique index on the event `id`, and answer `202`. Decode the secret from base64 after `whsec_`. The Event Gateway uses the text of its secret as the key, so its code gives a wrong result here. Test with [vectors.json](../signing/vectors.json).
3. **Agent registration (core).** At start-up, call `listRuntimeConnections` and send every shared agent with `putAgent`. Use the share id as `external_id`. Call it again when the agent's name, skills or resources change. Name the owner by NyxID subject id, and leave `access` at `owner`. Put the address of its memory in `resources`. Send its `model` only if the owner allows it. Send `archived` when the owner takes the sharing back or deletes the agent. This ends its active runs, so stop their turns too. Refuse new work in CMA first, then stop the turn as in step 6, then send `archived`, and repeat that until Guild has answered. Send `paused` when it cannot take work.
4. **Claim, then start (core).** On `work_item.offered`, claim first. Then admit a command in process with the run id as its idempotency key. This must run as the agent's owner, with the owner's new authorization for the share. When the response ends, submit its final answer or fail the run.
5. **A heartbeat for each run (core)**, from a CMA worker and not from the sandbox. A paused sandbox can take up to 540 seconds to revive. Heartbeats must cover that time. Send `continuation` with them, so that a new CMA agent can go on if this one is lost.
6. **Stop on a lost run (core).** On any signal that rule W8 in [Workers](../workers.md) lists, send the `cancel` control to the active turn, or cancel the queued input. `POST /responses/{id}/cancel` always answers `422`. A control that is `completed` was delivered. Wait for the turn to end before the worktree is used again.
7. **Tools for the agent.** Add submit, hand off, create a child, ask, answer and comment to the runtime MCP server. CMA's server adds `Acting-As`, the fence on calls about the run, and `Acting-Run` on the others. The container never gets Guild credentials.
8. **Approvals.** While a turn waits for an approval, keep the run and keep sending heartbeats. Guild [never ends such a run because of its length](#how-long-a-run-may-wait), so CMA ends the wait itself with its own limit. When the turn ends without an answer, call `releaseRun`, or `pauseRun` with `authorization` and a link to the agent. After a pause, call `resumeWorkItem` with the `run_id` that paused once the person has answered, and claim again. The new turn then asks for the approval again. A person may be asked twice, but no action runs twice. Never leave a turn open across a pause. CMA runs the tool as soon as someone approves, and by then the work can belong to someone else. See [Long approvals](#long-approvals) for a later improvement.
9. **Guidance.** Claim with `accepts_guidance`. On `guidance.sent` for the run, read it with `listGuidance` and send the text with the `steer` control. Call `takeGuidance` when the control is `completed`.
10. **Asks.** On `ask.created` for a CMA agent, send the ask as a message and return the result with `answerAsk`. If the agent cannot answer, call [`passAsk`](../workers.md#when-an-agent-cannot-answer), so that a person gets the ask at once.
11. **Usage (core).** Send token totals for the run. CMA has no prices, so leave `spend_micros` at 0. NyxID will report the cost. See [Cost](#cost).
12. **Secret removal (core)** from log entries, results and failures.

CMA needs no change to its public API for this. Everything can run inside the agent manager, beside its command worker.

### Set up with approval on a page

Where the deployment allows it, CMA can prepare the exact request for a platform administrator to register the public runtime. Follow [approval on a page](nyxid.md#approval-on-a-page). The server of CMA sends the approved bytes and stores the returned signing secret directly. A workspace admin can approve a connection or department in the same way. Each request needs its own approval. The runtime's service account keeps its ordinary role.

## How long a run may wait

Guild has no longest time for a run. A run that waits with heartbeats stays active, and [Workers](../workers.md#how-long-a-run-may-wait) lists everything that ends it. For CMA this matters most:

- **The agent is blocked meanwhile.** `max_concurrent_runs` is 1 unless CMA sets more, so the agent can start nothing else.
- **A spend limit can end the run during the wait.** CMA's heartbeats carry `usage`. If the whole tree has used up `max_spend_micros_per_root`, the next one ends the run, also when other work spent it. Read `state` in every answer, and stop the turn unless it is `active`.

Any limit on the wait fits Guild, as long as heartbeats go on until the turn has ended. Choose it by how long the agent may be blocked. When it runs out, `pauseRun` with `authorization` frees the agent and shows the person what is missing. `releaseRun` puts the work back in the queue, so the same wait can begin again. Each release counts as an attempt, and after `max_attempts` a person decides.

## Long approvals

This is a way to wait longer than a turn can stay open. The first version does not need it. The approval belongs to the stored call, not to the turn.

1. When the wait gets long, store the exact call, with the tool and its arguments, beside the approval. Interrupt the turn and pause the run.
2. When the person approves, call `resumeWorkItem` and claim again. The claim proves that the work is still yours. If Guild refuses it, the call never runs.
3. CMA runs the stored call once, and starts the new turn with its result. The model does not repeat the call, so nobody is asked twice.

Record the call as started before you send it. If the outcome is unknown, do not repeat it, and tell the new turn so.

## Cost

CMA reports tokens and no spend. For the cost there is `reportSpend`, with which [a trusted service tells Guild what a run cost](../security.md#who-reports-what-work-cost), also after its end. It works for CMA's connection once an admin of the workspace names that service as its `spend_reporter`. Until then no cost reaches a CMA run and spend limits do not act on it. Limits on the number of runs do, and NyxID's own credit limits still hold.

The service must know which run a model call belongs to. So CMA would name the workspace and the run with its model calls, in `X-Guild-Workspace-Id` and `X-Guild-Run-Id`. CMA would set both itself and drop any value that comes from inside the sandbox. A call that belongs to no run, such as one for a title, would carry neither. CMA has not built this, and the first integration does not need it.

## Before others can start an agent

`access` can also be `department` or `workspace`. Then a coworker directs an agent that runs with its owner's credentials and connections. CMA does not offer this in its first version. Whoever offers it needs three rules. The first two are our advice, and the third one is fixed.

- **Consent.** The owner agrees for each agent, and sees which connections others would direct. Sharing an agent does not open it to others by itself.
- **Approvals.** The owner of the credentials approves a sensitive action, never the coworker who gave the work. The owner is told who asked.
- **Cost.** The owner of the agent pays, whoever gave the work. An organization pays for an agent that it owns. NyxID charges, and Guild charges nobody. If there are no credits, the work waits and says so, and nobody else pays. Tell the owner this before they open the agent to others.

If the owner later narrows `access`, Guild takes away the work that the new value does not allow, in the same transaction. Active runs end with `restart`.

## Things to watch

- A CMA agent's log has a hard limit of 10,000 entries and 64 MiB for its whole life. An agent that takes work for months will reach it, so the CMA agent must be replaced while the share and the Guild agent stay.
- Guild times can have fractions of a second. CMA's parser accepts whole seconds only. Use a full RFC 3339 parser for Guild data.
- CMA has one agent for each worktree, and a share has one current agent. Keep `max_concurrent_runs` at 1 until its memory can take two writers.
- CMA rate limits, such as 120 inputs a minute, do not apply to work that starts in process. If CMA prefers to call its own API, they do.

## Why not the Event Gateway

The gateway accepts signed CloudEvents and could start an agent. It does not fit as the main path.

- It takes one event for each request. Guild sends ordered batches.
- It uses its secret in another form than Standard Webhooks.
- Every target needs its own channel and agent key.
- It cannot claim, send heartbeats or stop a turn. CMA would still need steps 4 to 6.

It remains a good way to turn chat messages into Guild webhooks, and events of GitHub other than [issues](../coordination.md#issues-at-github).

## What CMA decides

These are choices of CMA, and it can make or change each of them at any time. Guild needs no answer, because its side stays the same.

| CMA's choice | What holds in Guild |
| --- | --- |
| Whether it offers agents that an organization owns | Guild takes such an agent with `owner` set to `workspace`. The first version has only agents of a person |
| Who can open a deliverable or a document | Guild passes the address on and gives no access. The reader opens it with their own NyxID identity, or cannot |
| Whether its agents get a tool that asks somebody | `createAsk` is there for it. Without the tool, a question ends the turn and arrives as the result. A reviewer can send it back with the answer |
| Whether it sends the two headers under [Cost](#cost) | Without them, no cost reaches CMA's runs and spend limits do not act on them. Limits on runs do |
| Whether its Event Gateway signs [inbound webhooks](../coordination.md#inbound-webhooks) of Guild | Guild accepts a webhook from every sender that signs as the trigger asks |
