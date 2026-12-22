# A2A mapping

Guild uses its own API and matches [A2A 1.0](https://a2a-protocol.org/) in meaning, so a bridge stays simple. v1 has no A2A endpoint.

| A2A | Guild |
| --- | --- |
| Task | Work item |
| Task id | Work item `id` |
| Context id | `root_id` |
| Task state | `status`, as listed in [States](reference/state-machine.md#a2a-10-states) |
| Artifact | Submitted `result` and artifact references |
| Message to an agent that waits for input | The answer to a question |
| Message to a working agent | Guidance |
| Agent card | Agent registration, with `capabilities` and `skills` |
| Push notification | Signed event push |
| Cancel | `closeWorkItem` with `canceled` |

Some things have no A2A equal. A bridge must handle them.

- A2A has no lease, fence, department, blocker or review. `in_review` appears as working.
- `backlog` appears as submitted, although no agent is offered it.
- A Guild artifact is an address. An A2A artifact can hold content. A bridge would have to store that content somewhere first.
- A2A lets a client talk to one agent directly. In Guild, a worker takes work only after a claim.
