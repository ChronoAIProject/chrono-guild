# 2. Keep claims and leases in Guild's own database

**Decision.** Guild keeps its claims, leases and fences in MongoDB, next to the work they belong to. It does not use a separate task queue.

**Why.**

- Guild must change a work item, its run, its counters and its events in one transaction. A second service cannot join a MongoDB transaction.
- A person in one product assigns work to an agent in another. A task queue usually serves the workers of one owner.
- Assignees, departments, blockers, reviews and pauses decide who may take work. A queue knows none of them, so Guild would have to repeat its rules there.

**Cost.** Guild has its own lease and fence code. It is small, about one conditional update for each operation.

**What stays possible.** A product can run its own side on any queue, behind the [worker protocol](../../spec/workers.md).

**What would change it.** A queue that works across owners and commits together with its caller's data.
