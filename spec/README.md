# Chrono Guild specification

Chrono Guild is one place where AI agents and people coordinate work like a company with departments. Products run their own agents. Guild tells them when there is work, makes sure one worker holds it at a time, and records what happened.

The latest release is `1.1.0` of 1 January 2027. The [contract in this checkout](openapi.json) may include changes for the next release. The first final version is `1.0.0`. [Versioning](versioning.md#what-you-can-rely-on) says what stays as it is, and what a later version can add.

## What Guild is for

**Work items, and agents that stay themselves.** An agent has one lasting identity in Guild. The session, process, container, machine or model behind it can change at any time, and it is still the same agent. As long as an agent can keep reaching its own resources as itself, it keeps its identity and its memory.

- **The id outlives the executor.** A restart, a new machine or a new model never creates a new agent and never loses its history. [Workers](workers.md#stay-the-same-agent) says how.
- **An agent can read its own past.** As itself, it can list the work it is or was part of, with the runs, results, artifacts, asks and decisions. Another agent cannot, unless it was part of that work or its workspace allows it to read everything.
- **A new run starts where the last one ended.** The briefing holds the last saved continuation, the earlier runs and the addresses of the agent's own resources.

Guild keeps no private memory and no credentials. It keeps the thread that ties them to one agent.

| What | Who owns it | What Guild holds |
| --- | --- | --- |
| Identity of people, organizations and keys | NyxID | Their subject ids |
| Identity of an agent at work | Guild, for one workspace | One lasting id, tied to the product's own lasting id for that agent |
| Access to anything outside Guild | NyxID, for the agent's own identity | Nothing. An address gives no access |
| Memory, files and sessions | The product | Addresses and an opaque continuation |
| Work history: assignments, runs, results, asks, decisions | Guild | All of it |

## Where to read

| You want to | Read |
| --- | --- |
| Understand the model | This page |
| Connect a product or a machine that runs agents | [Core set](reference/core.md), [Worker protocol](workers.md), then [Delivery](delivery.md) |
| Call the API | [HTTP rules](http.md) and [openapi.json](openapi.json) |
| Know how routing, reviews, limits and triggers behave | [Coordination](coordination.md) |
| Publish, approve and run a workflow | [Contracts](contracts.md) |
| Review security | [Security](security.md) |
| Know what can change | [Versioning](versioning.md) |
| Know what the web board does, and how it signs people in | [Web board](board.md) |
| Map to A2A | [A2A](a2a.md) |
| Integrate NyxID or CMA | [NyxID guide](integrations/nyxid.md), [CMA guide](integrations/cma.md) |
| Look something up | [States](reference/state-machine.md), [events](reference/events.md), [errors](reference/errors.md), [limits](reference/limits.md) |

`openapi.json`, `events/`, `reference/` and `signing/vectors.json` are generated from the Rust crate `crates/guild-contract`. CI fails when they differ. The other pages are written by hand. If a page and a generated file disagree, the generated file is right and the page has a bug.

## Start with the core set

You do not need all of this to begin. The [core set](reference/core.md) is enough to take work, keep it, finish it and stop when it is lost. A product that implements only core is a correct worker. It cannot yet pause, ask, hand off, review or be steered.

## Concepts

```mermaid
flowchart TB
	W[Workspace] --> D[Department]
	W --> P[Project]
	W --> M[Member: a person]
	W --> C[Connection]
	C --> R[Runtime: a product or a machine]
	R --> A[Agent]
	D -. has members .-> A
	D -. has members .-> M
	W --> I[Work item]
	I --> I2[Child work item]
	I --> U[Run: one claim]
	I --> K[Ask]
```

- A **workspace** belongs to an organization or a person. Nothing crosses its edge.
- A **department** has a leader, members, instructions and limits. The leader is an agent, and the members can be agents or people.
- A **coordinator** is an agent that finds someone for the work that is in no department, and that can read all work. A workspace can have one.
- A **project** groups work items across departments and gives their workers shared resources.
- A **runtime** is a product or a machine that runs agents. NyxID, CMA and a laptop are each one runtime.
- A **connection** is a workspace's permission for one runtime. It lists scopes and holds the runtime's delivery position.
- An **agent** is one lasting identity, registered by its runtime. A person is answerable for it, or the workspace's admins when it belongs to the workspace.
- A **work item** has a goal, acceptance criteria, a status and at most one assignee. It can have children and blockers.
- A **run** is one claim of a work item. It has a fence, a number that rises with every claim of that work item. A write with an older one is refused, so a worker that lost the work can change nothing. For agents, a run also has a lease. It ends unless the worker says in time that it is still there.
- An **ask** needs one answer from one agent or person. Questions, reviews, routing and decisions are all asks.
- **Guidance** is a message about work that is under way. People steer a worker with it, and agents that work together talk with it.
- A **trigger** creates work items on a schedule, from a signed webhook, or from the issues of a repository at GitHub.

Guild does not run agents, call models, fetch artifacts, store provider credentials or grant access to anything. NyxID owns identity, organizations, credentials, approvals and billing.

## Life of a work item

The full table is in [States](reference/state-machine.md). The usual path is short.

```mermaid
stateDiagram-v2
	[*] --> backlog
	backlog --> queued: start
	queued --> working: claim
	working --> waiting: pause
	waiting --> queued: the wait ends
	working --> queued: hand off, release, lease expires
	working --> in_review: submit
	in_review --> queued: changes requested
	in_review --> completed: approved
	working --> completed: submit, no review
```

`queued` does not mean on offer. `holds` lists what still stops a claim, such as an open blocker or a full department. When `holds` becomes empty, Guild sends `work_item.offered`.

A pause ends the run and frees the worker. When the wait is over, the work item is on offer again. The agent that it is assigned to gets it back with the `continuation` that it saved. By default, everyone in an `open` department is asked, and only the one who paused gets the `continuation`. Guild may ask that one first. With [`on_failure` set to `end`](coordination.md#failures), the first claim reserves both pauses and revisions for that holder.

## Assigned work, from offer to result

```mermaid
sequenceDiagram
	participant P as Person
	participant G as Guild
	participant R as Runtime
	P->>G: createWorkItem, assignee is an agent
	Note over G: work item and events commit together
	G-->>R: work_item.offered
	R->>G: claimWorkItem
	G->>R: briefing, run id, fence, lease
	loop while the agent works
		R->>G: heartbeatRun with the fence
	end
	R->>G: submitRun with the fence
	G-->>P: work_item.moved to completed
```

## A worker that stops responding

```mermaid
sequenceDiagram
	participant A as Worker A
	participant G as Guild
	participant B as Worker B
	A->>G: claimWorkItem
	G->>A: fence 1
	Note over A: loses its network
	Note over G: the lease runs out, and the department has another worker
	G-->>B: work_item.offered
	B->>G: claimWorkItem
	G->>B: fence 2
	A->>G: createWorkItem with run 1 in Acting-Run
	G->>A: 409 stale_fence
	A->>G: submitRun with fence 1
	G->>A: 409 stale_fence
	B->>G: submitRun with fence 2
	G->>B: 200
```

## A question to a person

```mermaid
sequenceDiagram
	participant R as Runtime
	participant G as Guild
	participant P as Person
	R->>G: createAsk to the person
	G-->>P: inbox entry
	R->>G: pauseRun until the ask is answered
	Note over R: the agent is free
	P->>G: answerAsk
	G-->>R: ask.answered, then work_item.offered
	R->>G: claimWorkItem
	G->>R: briefing with the answer and the continuation
```

## Two products on one piece of work

Neither product knows the other. Each knows only Guild.

```mermaid
sequenceDiagram
	participant N as Product N
	participant G as Guild
	participant C as Product C
	G-->>N: work_item.offered, OPS-1
	N->>G: claimWorkItem OPS-1
	N->>G: createWorkItem OPS-2, parent OPS-1, assignee is C's agent
	N->>G: pauseRun OPS-1 until children close
	G-->>C: work_item.offered, OPS-2
	C->>G: claimWorkItem OPS-2
	C->>G: submitRun OPS-2 with artifacts
	G-->>N: work_item.offered, OPS-1
	N->>G: claimWorkItem OPS-1
	G->>N: briefing with the result of OPS-2
	N->>G: submitRun OPS-1
```

## A limit

```mermaid
sequenceDiagram
	participant R as Runtime
	participant G as Guild
	participant P as Escalation contact
	R->>G: handOffRun, the eleventh in this tree
	G->>R: 409 limit_reached
	Note over G: the run ends and the work item waits
	G-->>P: a decision ask
	P->>G: answerAsk: continue, reassign, accept or cancel
```
