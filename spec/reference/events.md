<!-- Generated from crates/guild-contract by `cargo run -p guild-contract --features spec --bin spec`. Do not edit. -->

# Event types

| `type` | Sent when | Schema |
| --- | --- | --- |
| `workspace.created` | A workspace was created. | [workspace.created.json](../events/workspace.created.json) |
| `workspace.updated` | A workspace's settings, limits or state changed, or a platform administrator stopped it or ended the stop. Then `fields` has `stopped`, and every connected runtime gets it. | [workspace.updated.json](../events/workspace.updated.json) |
| `department.created` | A department was created. | [department.created.json](../events/department.created.json) |
| `department.updated` | A department changed, including its leader, members and state. | [department.updated.json](../events/department.updated.json) |
| `project.created` | A project was created. | [project.created.json](../events/project.created.json) |
| `project.updated` | A project changed. | [project.updated.json](../events/project.updated.json) |
| `member.updated` | A person was added, changed role, left or was removed. | [member.updated.json](../events/member.updated.json) |
| `agent.updated` | An agent was registered, changed, paused or archived. | [agent.updated.json](../events/agent.updated.json) |
| `connection.updated` | A runtime was connected or disconnected, its scopes changed, or its delivery was suspended or resumed. | [connection.updated.json](../events/connection.updated.json) |
| `work_item.created` | A work item was created. | [work_item.created.json](../events/work_item.created.json) |
| `work_item.updated` | A work item's description, plan or assignee changed without a status change. | [work_item.updated.json](../events/work_item.updated.json) |
| `work_item.offered` | A work item can be claimed now. This is the event that starts agents. | [work_item.offered.json](../events/work_item.offered.json) |
| `work_item.moved` | A work item changed status. `cause` says why. | [work_item.moved.json](../events/work_item.moved.json) |
| `work_item.overdue` | `due_at` passed and the work item is still open. Sent once for each `due_at`. | [work_item.overdue.json](../events/work_item.overdue.json) |
| `work_item.unrouted` | Nobody was asked to do the work item for `max_unclaimed_seconds`. It still waits for an assignee. Sent once for each work item. | [work_item.unrouted.json](../events/work_item.unrouted.json) |
| `work_item.unclaimed` | For `max_unclaimed_seconds`, the work item was on offer to people of its department and to no agent, and nobody claimed it. It stays on offer. Sent once for each work item. | [work_item.unclaimed.json](../events/work_item.unclaimed.json) |
| `work_item.blockers_changed` | Blockers were added or removed, or one completed. | [work_item.blockers_changed.json](../events/work_item.blockers_changed.json) |
| `run.progressed` | A worker reported new progress. Sent at most once every 2 seconds for each run. | [run.progressed.json](../events/run.progressed.json) |
| `ask.created` | Something needs an answer from `to`. This starts an agent when `to` is an agent. | [ask.created.json](../events/ask.created.json) |
| `ask.answered` | An ask was answered. | [ask.answered.json](../events/ask.answered.json) |
| `ask.canceled` | An ask no longer needs an answer. | [ask.canceled.json](../events/ask.canceled.json) |
| `ask.escalated` | An agent passed the ask on, did not answer in time or is gone, so the ask moved to a person. | [ask.escalated.json](../events/ask.escalated.json) |
| `guidance.sent` | Someone sent a message about work that is under way. The worker with this `run_id` reads it now. It must not start an agent, except to continue the conversation in `creator_ref`. | [guidance.sent.json](../events/guidance.sent.json) |
| `guidance.taken` | The receiver has the message. | [guidance.taken.json](../events/guidance.taken.json) |
| `comment.created` | A comment was added. It must not start an agent, not even one that it names. A session of a participant that is open already may answer it. | [comment.created.json](../events/comment.created.json) |
| `artifact.created` | An artifact reference was added. | [artifact.created.json](../events/artifact.created.json) |
| `limit.reached` | A period limit or a limit on a root was used up. Runs and spend put new claims on hold. Messages, questions and follow-ups stop only the next one. | [limit.reached.json](../events/limit.reached.json) |
| `trigger.updated` | A trigger was created, changed, enabled, disabled or deleted. | [trigger.updated.json](../events/trigger.updated.json) |
| `trigger.fired` | A trigger fired or skipped a firing. | [trigger.fired.json](../events/trigger.fired.json) |
| `contract.changed` | A contract, its versions or its approval changed. The subject is the contract id. | [contract.changed.json](../events/contract.changed.json) |
