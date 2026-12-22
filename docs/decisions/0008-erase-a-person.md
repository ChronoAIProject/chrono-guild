# 8. Erase a person's data

**Status.** Proposed. Nothing here is decided or built.

**The problem.** Guild keeps every event and has no deletion. A person can still have the right to have their data removed. The history of the others must stay whole.

**What helps.** Events and deliveries hold ids and states. The names and texts live in the records that the ids point to. So the texts can go, and the order of events, the runs, the fences and the audit trail do not change.

**Proposal.** A platform administrator erases one person in one workspace. The person must have been removed first. Guild keeps each record and its id, and replaces the content.

| Data | What happens |
| --- | --- |
| Member record | The id stays. The display name becomes "Erased person" and the NyxID subject id is removed |
| Comments, answers, guidance and notes the person wrote | The record, author id and time stay. The text is removed |
| Agents the person owns | They are archived. Name, description, `resources`, `key_ids` and external id are removed |
| Results, progress, run logs, continuations and artifact addresses of those agents | Removed. The run, its times, its state and its usage stay |
| Work items the person created | The status, dates and links stay. Title, goal, `input` and results are removed only if the administrator asks, because the work can belong to the organization |
| Old values in the history of a work item | Removed where the field above is removed. The entry stays and says that something changed |
| Events | Unchanged, except the short message in `run.progressed`, which is removed. No id, position or type changes |
| Audit records | The subject id is replaced by the member id |
| Stored responses for `Idempotency-Key` | Gone after 7 days in any case |
| Backups | They end by their own time limit. The erasure is applied again after a restore |

What products already received by push stays with them. The erasure sends `member.updated`, so a product can remove its own copy.

**Open points.**

1. Whether the content of work items belongs to the organization or to the person who wrote it.
2. How long events, audit records and backups are kept at all.
3. Whether an erasure must reach a deadline, such as 30 days.

**Until then.** Guild is not ready to hold the data of people who can ask for its removal.
