<!-- Generated from crates/guild-contract by `cargo run -p guild-contract --features spec --bin spec`. Do not edit. -->

# Work item states

```mermaid
stateDiagram-v2
	[*] --> backlog: created with start false
	[*] --> queued: created
	backlog --> queued: start
	backlog --> failed: permanent_failure
	failed --> queued: start
	queued --> backlog: shelve
	queued --> working: claim
	queued --> queued: reassign
	queued --> waiting: blocker_failed
	queued --> waiting: declined
	queued --> waiting: unclaimed
	queued --> waiting: assignee_gone
	queued --> waiting: limit_reached
	queued --> completed: submit
	queued --> in_review: submit_for_review
	queued --> failed: permanent_failure
	working --> completed: submit
	working --> in_review: submit_for_review
	working --> waiting: pause
	working --> queued: hand_off
	working --> queued: release
	working --> queued: lease_expired
	working --> queued: retryable_failure
	working --> failed: permanent_failure
	working --> queued: reassign
	working --> queued: restart
	working --> waiting: limit_reached
	waiting --> queued: resume
	waiting --> queued: reassign
	waiting --> failed: permanent_failure
	waiting --> completed: approve
	in_review --> completed: approve
	in_review --> queued: request_changes
	in_review --> waiting: limit_reached
	in_review --> waiting: no_reviewer
	backlog --> canceled: cancel
	backlog --> rejected: reject
	queued --> canceled: cancel
	queued --> rejected: reject
	working --> canceled: cancel
	working --> rejected: reject
	waiting --> canceled: cancel
	waiting --> rejected: reject
	in_review --> canceled: cancel
	in_review --> rejected: reject
	completed --> [*]
	failed --> [*]
	canceled --> [*]
	rejected --> [*]
```

A move that is not in this table answers `invalid_state`.

| From | Cause | To | Who |
| --- | --- | --- | --- |
| `backlog` | `start` | `queued` | The originator, the department leader, an admin or the agent that holds the parent |
| `backlog` | `permanent_failure` | `failed` | Guild when the holder can no longer continue work with `on_failure` set to `end` |
| `failed` | `start` | `queued` | The originator, the department leader or an admin, as a signed-in person, unless `on_failure` is `end` |
| `queued` | `shelve` | `backlog` | The originator, the department leader or an admin |
| `queued` | `claim` | `working` | The assignee, or a member of the assigned `open` department |
| `queued` | `reassign` | `queued` | The originator, the department leader, an admin or the agent that holds the parent. Also the assignee who declines, or Guild, when it goes back to the leader |
| `queued` | `blocker_failed` | `waiting` | Guild |
| `queued` | `declined` | `waiting` | The assignee, when no leader can route the work item again |
| `queued` | `unclaimed` | `waiting` | Guild, when no leader can route the work item again |
| `queued` | `assignee_gone` | `waiting` | Guild, when no leader can route the work item again |
| `queued` | `limit_reached` | `waiting` | Guild |
| `queued` | `submit` | `completed` | The holder of the latest run, if a stop of the workspace ended that run and the stop still lasts |
| `queued` | `submit_for_review` | `in_review` | The holder of the latest run, if a stop of the workspace ended that run and the stop still lasts |
| `queued` | `permanent_failure` | `failed` | The latest holder during a workspace stop, or Guild when started work with `on_failure` set to `end` cannot continue |
| `working` | `submit` | `completed` | The holder, with the current fence |
| `working` | `submit_for_review` | `in_review` | The holder, with the current fence |
| `working` | `pause` | `waiting` | The holder, with the current fence |
| `working` | `hand_off` | `queued` | The holder, with the current fence |
| `working` | `release` | `queued` | The holder, with the current fence |
| `working` | `lease_expired` | `queued` | Guild |
| `working` | `retryable_failure` | `queued` | The holder, with the current fence |
| `working` | `permanent_failure` | `failed` | The holder with the current fence, or Guild when a run is lost with `on_failure` set to `end` |
| `working` | `reassign` | `queued` | The originator, the department leader, an admin or the agent that holds the parent |
| `working` | `restart` | `queued` | Whoever may send guidance, move the agent or remove it |
| `working` | `limit_reached` | `waiting` | Guild |
| `waiting` | `resume` | `queued` | Guild when the wait ends, the runtime that paused, or a signed-in person. For a time pause, the originator, the department leader, an admin or the agent holding the parent can also send guidance with `restart` |
| `waiting` | `reassign` | `queued` | The originator, the department leader, an admin or the agent that holds the parent. A signed-in person if a decision is open |
| `waiting` | `permanent_failure` | `failed` | Guild when the holder can no longer continue work with `on_failure` set to `end` |
| `waiting` | `approve` | `completed` | The person who accepts the last result when Guild stopped |
| `in_review` | `approve` | `completed` | The reviewer, by answering the review ask |
| `in_review` | `request_changes` | `queued` | The reviewer, by answering the review ask |
| `in_review` | `limit_reached` | `waiting` | Guild |
| `in_review` | `no_reviewer` | `waiting` | Guild |
| `backlog` | `cancel` | `canceled` | The originator, the department leader, an admin or the agent that holds the parent |
| `backlog` | `reject` | `rejected` | The originator, the department leader, an admin or the agent that holds the parent |
| `queued` | `cancel` | `canceled` | A planner, or Guild when a blocker fails and `blocker_failed` is `cancel` |
| `queued` | `reject` | `rejected` | The originator, the department leader, an admin or the agent that holds the parent |
| `working` | `cancel` | `canceled` | The originator, the department leader, an admin or the agent that holds the parent |
| `working` | `reject` | `rejected` | The originator, the department leader, an admin or the agent that holds the parent |
| `waiting` | `cancel` | `canceled` | The originator, also with a member key. Other planners need a signed-in person if a decision is open |
| `waiting` | `reject` | `rejected` | The originator, the department leader, an admin or the agent that holds the parent. A signed-in person if a decision is open |
| `in_review` | `cancel` | `canceled` | The originator, the department leader, an admin or the agent that holds the parent |
| `in_review` | `reject` | `rejected` | The originator, the department leader, an admin or the agent that holds the parent |

## A2A 1.0 states

| Status | A2A `TaskState` | When waiting for authorization |
| --- | --- | --- |
| `backlog` | `TASK_STATE_SUBMITTED` | Same |
| `queued` | `TASK_STATE_SUBMITTED` | Same |
| `working` | `TASK_STATE_WORKING` | Same |
| `waiting` | `TASK_STATE_INPUT_REQUIRED` | `TASK_STATE_AUTH_REQUIRED` |
| `in_review` | `TASK_STATE_WORKING` | Same |
| `completed` | `TASK_STATE_COMPLETED` | Same |
| `failed` | `TASK_STATE_FAILED` | Same |
| `canceled` | `TASK_STATE_CANCELED` | Same |
| `rejected` | `TASK_STATE_REJECTED` | Same |
