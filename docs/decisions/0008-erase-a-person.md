# 8. Erase a person's data

**Status.** Accepted and built.

**The problem.** Guild kept every event, and it had no way to delete anything. But a person can have the right to have their data removed. The history of the others must stay whole.

**Finding the person.** An erasure covers one workspace. `findPersonRecords` lists every workspace that still holds the person's member record.

**What helps.** Events and deliveries hold ids and states. The names and texts live in the records that the ids point to. So the texts can go, and the order of events, the runs, the fences and the audit trail do not change.

**Decision.** A platform administrator erases one person in one workspace. The person must have been removed first, with the two exceptions under "The last person" below. Guild keeps each record and its id, and replaces the content.

| Data | What happens |
| --- | --- |
| Member record | The id stays. The display name becomes "Erased person" and the NyxID subject id is removed |
| That the person stays out | A keyed hash stays, in a workspace of an organization |
| Comments, answers, guidance and notes the person wrote | The record, author id and time stay. The text is removed only if the administrator asks |
| Agents the person owns | They are archived. Name, description, `resources`, `key_ids`, `keys` and external id are removed |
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
| Backups | They end on the schedule of the database service. The erasure is applied again after a restore |

What products already received by push stays with them. The erasure sends `member.updated`, so a product can remove its own copy.

**Why a mark stays.** A workspace of an organization can be open to everyone in it. Whoever an admin removed stays out, and until the erasure the member record says so. Someone has to remember it after that, or an erasure would undo what the admin decided. So Guild keeps one hash for each erased person and workspace.

- **It is made of** the workspace id and the subject id, with a random key that only Guild has. The key is stored like the text of work, so it is sealed if text is sealed. Without the key, nobody can check whether a hash belongs to a person, also not with a list of all subject ids.
- **It stands alone.** It is not in the member record and does not name it. So it says that somebody stays out, and not which of the erased members that was.
- **It serves one purpose.** Guild looks for it only when someone without a member record wants to enter, or asks which workspaces are open to them.
- **It stays** until an admin adds the person again, and otherwise as long as the workspace exists. An end by time would let the person in one day without anyone having decided so.

A workspace of a person needs no mark, because nobody enters it without an admin.

While the erasure runs, it still removes what it finds of the person. So nobody can add them in that time, and an erasure never ends while the person has a new member record in the workspace.

**In what order the text goes.** A person can have written more about one work item than fits into one transaction. Then its records go in parts, each in a transaction of its own. Guild repeats some of what people say in the records of others, for example why an agent declined some work. So the order matters:

1. Guild reads all records and remembers a hash of what the person said.
2. It takes these words out of the work item first, then out of the asks, the history and the runs. The first two repeat what the history and the runs say, and the history repeats what the runs say. If Guild stops before the end, the words that are left still say what else has to go.
3. Comments, messages and artifacts go last. Nothing repeats them.

If someone changes the work item meanwhile, their change could repeat the words once more. Each part of the first two steps looks at the revision of the work item for that, and then all of it begins again for this work item. The erasure is `done` only when nothing was left anywhere.

**Who owns the text.** The owner of the workspace owns the text of the work in it: goals, inputs, comments, messages, answers and results. For a workspace of an organization, that is the organization. Whoever is named as the new owner in an erasure owns the text from then on. So an erasure removes who the person was, and removes the text only if the administrator asks for that too.

**How long Guild keeps data.**

| Data | Kept for |
| --- | --- |
| Events and deliveries | 1 year. `run.progressed` 30 days, since 1.0.0-draft.8 |
| Audit records | 1 year |
| Backups | As long as the database service keeps them |
| Run logs | At least 1 year after the run ended, since 1.0.0-draft.9. Until now Guild deletes none |
| Work items, with their history, runs, results, comments and messages | As long as the workspace exists |

A background job deletes what is older. It never deletes an event that a connection still has to receive. Whoever asks for an older event gets the error `events_gone`, never an empty list. If a connection never comes back, an admin releases its events with `removeConnection`.

**The time limit.** An erasure is complete in the live database within 30 days after the administrator asked for it, except for [what ends later](../../spec/security.md#what-ends-later). Guild begins at once and needs two minutes at least.

**Backups.** A backup from before an erasure still knows the person until that backup ends. The database service decides when that is. Names and text in it are sealed, so reading them needs the outside key too. This record first promised 30 days for backups as well. Guild does not make or delete them, so it cannot promise that.

**The last person.** An erasure must not leave a workspace without an owner. If others are active, one of them becomes an owner first. Another owner does that, or an administrator of the organization that owns the workspace. If a person owns the workspace and no owner can do it any more, the platform administrator names one of the active members. They can do this only as a part of the erasure. The new owner, the removal and the start of the erasure are one step with one audit record. If nobody else is active, as in a personal workspace, the erasure takes the whole workspace with it. The administrator must ask for that by name, so that nobody loses a workspace by surprise.

**After a restore.** Guild exports a list of all erasures with ids only. A restored database must not serve before the list was applied to it. The backup says who the people are, so the marks are made again from it. If someone joined after the backup, the restored database does not know them, and nothing says that they stay out.
