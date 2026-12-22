# CMA integration guide

This guide is for the CMA team. It maps CMA's concepts to Guild and lists what CMA must build so that its agents can take work from Guild.

It is a proposal, and the CMA team has not reviewed it. Points marked **Q** need the team's agreement and are listed under [Open questions](#open-questions).

## Concepts

Two words mean different things. A CMA workspace is a folder in a sandbox. A Guild workspace is a tenant. A CMA trigger is a launch link that a visitor clicks. A Guild trigger is a schedule or webhook.

| CMA | Guild | Notes |
| --- | --- | --- |
| Organization | Workspace owner | |
| Sandbox, workspace, worktree | Nothing | Stay in CMA |
| Agent profile `agp_…` | Agent, with `external_id` set to the profile id | The lasting identity. One profile for each Guild agent. **Q3** |
| Agent `agt_…` | The worker behind it, which can be replaced | Put its id in `continuation`. Guild's agent ids also start with `agt_`. Never mix them |
| Response `resp_…` | Part of a run | Put its id in `continuation` |
| Response `queued`, `in_progress` | `working` | The claim comes before the response |
| Response `completed` | `submitRun` | A finished turn does not prove that the goal is met. With step 7 the agent submits by itself |
| Response `failed` | `failRun` | Set `retryable` by the error |
| Response `incomplete`, `interrupted` | `releaseRun`, or nothing if Guild ended the run | For `conversation_output_gap`, find out what the turn did first. Releasing would repeat its work |
| `waiting_approval` | `pauseRun` with `authorization` | CMA keeps the approval |
| A question in the assistant's text | `createAsk` | CMA has no question object. **Q5** |
| `steer` | Guidance | |
| Deliverable, document, agent artifact | Artifact reference | **Q4** |
| Agent events | Run log | A selection, not a copy |
| Event Gateway | Not needed for this | See [Why not the Event Gateway](#why-not-the-event-gateway) |

## What CMA must build

Steps marked **core** make the first integration. A CMA agent can then take work, finish it and stop when it loses it. The other steps can come one at a time.

1. **A runtime principal (core).** Create one NyxID service account for CMA. A platform administrator registers the runtime as `public` with `push` delivery.
2. **An event endpoint (core).** Verify the signature, store the batch durably with a unique index on the event `id`, and answer `202`. Decode the secret from base64 after `whsec_`. The Event Gateway uses the text of its secret as the key, so its code gives a wrong result here. Test with [vectors.json](../signing/vectors.json).
3. **Agent registration (core).** At start-up, call `listRuntimeConnections` and send every shared agent with `putAgent`. Register the lasting profile, not each CMA agent that is created from it. Call it again when the profile changes and the owner has shared it with a Guild workspace. Name the owner by NyxID subject id. Put the address of its memory in `resources`. Send `archived` on deletion. Send `paused` when it cannot take work.
4. **Claim, then start (core).** On `work_item.offered`, claim first. Then admit a command in process with the run id as its idempotency key. This must run as the agent's owner. **Q1** When the response ends, submit its final answer or fail the run.
5. **A heartbeat for each run (core)**, from a CMA worker and not from the sandbox. A paused sandbox can take up to 540 seconds to revive. Heartbeats must cover that time. Send `continuation` with them, so that a new CMA agent can go on if this one is lost.
6. **Stop on a lost run (core).** On any signal that rule W8 in [Workers](../workers.md) lists, send the `cancel` control to the active turn, or cancel the queued input. `POST /responses/{id}/cancel` always answers `422`. A control that is `completed` was delivered. Wait for the turn to end before the worktree is used again.
7. **Tools for the agent.** Add submit, hand off, create a child, ask, answer and comment to the runtime MCP server. CMA's server adds `Acting-As`, the fence on calls about the run, and `Acting-Run` on the others. The container never gets Guild credentials.
8. **Pauses.** While a turn waits for an approval, keep the run and keep sending heartbeats. This is right for most approvals. If the wait is long, interrupt the turn first, then call `pauseRun` with `authorization` and a link to the agent. When the approval is resolved, call `resumeWorkItem` with the `run_id` that paused, claim again and start a new turn. Never leave a turn open across a pause. CMA runs the tool as soon as someone approves, and by then the work can belong to someone else.
9. **Guidance.** Claim with `accepts_guidance`. On `guidance.sent` for the run, read it with `listGuidance` and send the text with the `steer` control. Call `takeGuidance` when the control is `completed`.
10. **Asks.** On `ask.created` for a CMA agent, send the ask as a message and return the result with `answerAsk`.
11. **Usage (core).** Send token totals for the run. CMA has no prices, so leave `spend_micros` at 0 until **Q6** is answered.
12. **Secret removal (core)** from log entries, results and failures.

CMA needs no change to its public API for this. Everything can run inside the agent manager, beside its command worker.

## Things to watch

- A CMA agent's log has a hard limit of 10,000 entries and 64 MiB for its whole life. An agent that takes work for months will reach it, so the CMA agent must be replaced while the Guild agent stays. **Q3**
- Guild times can have fractions of a second. CMA's parser accepts whole seconds only. Use a full RFC 3339 parser for Guild data.
- CMA has one agent for each worktree. A profile can have several CMA agents at once. They are one agent to Guild, so keep `max_concurrent_runs` at 1 until its memory can take two writers.
- CMA rate limits, such as 120 inputs a minute, do not apply to work that starts in process. If CMA prefers to call its own API, they do.

## Why not the Event Gateway

The gateway accepts signed CloudEvents and could start an agent. It does not fit as the main path.

- It takes one event for each request. Guild sends ordered batches.
- It uses its secret in another form than Standard Webhooks.
- Every target needs its own channel and agent key.
- It cannot claim, send heartbeats or stop a turn. CMA would still need steps 4 to 6.

It remains a good way to turn chat messages and GitHub events into Guild webhooks. **Q7**

## Open questions

### Blocks the first integration

| | Question | If nobody answers |
| --- | --- | --- |
| **Q1** | CMA refuses service-account and delegated tokens for personal agents. Does the owner's choice to share an agent with a Guild workspace let a worker inside CMA act for them, and how is it taken back? | Guild does not change and never asks for a person's token. Work offered to a CMA agent stays `queued`, and a person can reassign or close it. We prove the protocol with an example runtime that stands in for CMA |
| **Q3** | A Guild agent keeps one identity for good. We map it to the lasting profile, `agp_…`, because a CMA agent fills its log and is replaced. How do memory, files and access follow the profile into each new CMA agent? A profile is a template today, and it holds none of them | The first integration can start with one CMA agent for each profile. If CMA replaces that agent, Guild still gives the new one the same id, its work history, the last `continuation` and the addresses in `resources`. Whatever CMA does not carry over is lost to the agent, and Guild cannot repair that |

### Can wait

| | Question | If nobody answers |
| --- | --- | --- |
| **Q2** | Organization agents need a live membership check. Whose membership counts for work that starts without a person? | Register personal agents only |
| **Q4** | Can a worker from another product read a deliverable or a document? | Guild passes the address and no access. The reader opens it with their own NyxID identity, or cannot |
| **Q5** | May the runtime MCP server get an "ask a person" tool? | A question ends the turn and arrives as the result. A reviewer can send it back with the answer |
| **Q6** | Will CMA report cost, or will NyxID report it for the model calls of CMA's agents? Only one may report each cost | CMA sends tokens and leaves `spend_micros` at 0. Spend limits do not act on CMA runs. Limits on runs do |
| **Q7** | Is there interest in a gateway output that signs a Guild inbound webhook? | Nothing. A sender must sign for Guild itself |
| **Q8** | Can a turn wait for an approval for hours, or does CMA end it? | Guild accepts both. We assume that a long wait ends the turn, as step 8 says, and that the agent starts a new one after `resumeWorkItem` |
