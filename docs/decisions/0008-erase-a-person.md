# 8. Erase a person's data

**Status.** Accepted and built.

**The problem.** Guild keeps every event and has no deletion. A person can still have the right to have their data removed. The history of the others must stay whole.

**Finding the person.** An erasure covers one workspace. `findPersonRecords` lists every workspace that still holds the person's member record.

**What helps.** Events and deliveries hold ids and states. The names and texts live in the records that the ids point to. So the texts can go, and the order of events, the runs, the fences and the audit trail do not change.

**Decision.** A platform administrator erases one person in one workspace. The person must have been removed first, with the two exceptions under "The last person" below. Guild keeps each record and its id, and replaces the content.

| Data | What happens |
| --- | --- |
| Member record | The id stays. The display name becomes "Erased person" and the NyxID subject id is removed |
| Comments, answers, guidance and notes the person wrote | The record, author id and time stay. The text is removed only if the administrator asks |
| Agents the person owns | They are archived. Name, description, `resources`, `key_ids` and external id are removed |
| Results, progress, run logs, continuations and artifact addresses of those agents | Removed only if the administrator asks. The run, its times, its state and its usage stay |
| Work items the person created | The status, dates and links stay. Title, goal, `input` and results are removed only if the administrator asks |
| Old values in the history of a work item | Removed where the field above is removed. The entry stays and says that something changed |
| Events | Unchanged, except the short message in `run.progressed`, which is removed with the results. No id, position or type changes |
| Audit records | The subject id is replaced by the member id |
| Stored responses for `Idempotency-Key` | Gone after 7 days in any case |
| Inbox entries of the person | Deleted |
| Private runtimes of the person | Disconnected from the workspace. When the person is active in no other workspace, they are archived and lose their name, owner, address and secrets |
| Invitation links that the person made | Deleted when the person is removed from the workspace, which comes before an erasure |
| Sessions of the person on the web board | Deleted when the person is active in no other workspace |
| Backups | They end by their own time limit. The erasure is applied again after a restore |

What products already received by push stays with them. The erasure sends `member.updated`, so a product can remove its own copy.

**Who owns the text.** The owner of the workspace owns the text of the work in it: goals, inputs, comments, messages, answers and results. For a workspace of an organization, that is the organization. Whoever is named as the new owner in an erasure owns the text from then on. So an erasure removes who the person was, and removes the text only if the administrator asks for that too.

**How long Guild keeps data.**

| Data | Kept for |
| --- | --- |
| Events and deliveries | 1 year |
| Audit records | 1 year |
| Backups | 30 days |
| Work items, with their history, runs, comments and messages | As long as the workspace exists |

A background job deletes what is older. It never deletes an event that a connection still has to receive. Whoever asks for an older event gets the error `events_gone`, never an empty list. If a connection never comes back, an admin releases its events with `removeConnection`.

**The time limit.** An erasure is complete within 30 days after the administrator asked for it, also in the backups. Guild erases the records at once. A backup from before ends within its 30 days, and the erasure is applied again after a restore.

**The last person.** An erasure must not leave a workspace without an owner. If others are active, one of them becomes an owner first. Another owner does that, or an administrator of the organization that owns the workspace. If a person owns the workspace and no owner can do it any more, the platform administrator names one of the active members. They can do this only as a part of the erasure. The new owner, the removal and the start of the erasure are one step with one audit record. If nobody else is active, as in a personal workspace, the erasure takes the whole workspace with it. The administrator must ask for that by name, so that nobody loses a workspace by surprise.

**After a restore.** Guild exports a list of all erasures with ids only. A restored database must not serve before the list was applied to it.
