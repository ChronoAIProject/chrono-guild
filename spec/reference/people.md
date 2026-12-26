<!-- Generated from crates/guild-contract by `cargo run -p guild-contract --features spec --bin spec`. Do not edit. -->

# Set for people

What a product needs that shows Guild to people, beyond the [core set](core.md). It has 33 operations, and [Versioning](../versioning.md#what-you-can-rely-on) promises the same for them as for core. In `openapi.json` each has `x-people` set to true. [Products that people use](../../docs/products-for-people.md) shows how to call them.

| Operation | Does | Rules and who may call |
| --- | --- | --- |
| `getMyWorkspaces` | List where the signed-in person can work | Shows the workspaces that the person is in, and those of their organizations that they can enter. The names of organizations come from NyxID, which tells them only to clients that it approved. Any verified caller. Must be signed in as a person. |
| `listInbox` | List the caller's inbox across workspaces | Any verified caller. |
| `updateInboxEntry` | Mark an inbox entry | It also works while the workspace is stopped. Any verified caller. |
| `updateWorkspace` | Change a workspace | Workspace admins and above. Must be signed in as a person. |
| `getPeriodUse` | Read how much of each period limit is used | Counts the same numbers as a claim. Work can also wait for a limit of its own, of work above it, or of another department above it. A runtime needs the `workspace_read` scope. Workspace viewers and above. A connected runtime sees what its scopes allow. |
| `getUsage` | Read what was used on some days, by department, root or agent | For costs over time. How much room a limit has is in `getPeriodUse`. A runtime needs the `workspace_read` scope. Workspace viewers and above. A connected runtime sees what its scopes allow. |
| `getTeam` | Read who is here and what they work on | Departments and agents in one list, with all departments first. An agent or runtime without the `workspace_read` scope sees the work of its own agents only. With `may_start_for`, each agent says whether the caller may start it for this work. Workspace viewers and above, and every connected runtime. |
| `listInvitations` | List open invitation links | Workspace admins and above. |
| `createInvitation` | Make an invitation link | The link works once, for 7 days. No link gives `owner`, and only an owner's link gives `admin`. A workspace can have 50 open links, and one more gets `limit_reached` with `invitations_per_workspace`. A repeat with the same key gets a new `token`, and the earlier one stops working. Workspace admins and above. Must be signed in as a person. |
| `revokeInvitation` | Revoke an invitation link | Also works for a link that is used, expired or revoked already. It also works while the workspace is stopped. Workspace admins and above. Must be signed in as a person. |
| `previewInvitation` | See what an invitation link offers | Changes nothing. The token is in the body, so that it is in no address. An unknown, used, revoked or expired link always gets the same `not_found`. It also works while the workspace is stopped. Any verified caller. |
| `acceptInvitation` | Join a workspace with an invitation link | Uses the link up. The caller's name comes from their sign-in. Someone who is in the workspace already gets `already_exists`, keeps their role and leaves the link unused. An unknown, used, revoked or expired link always gets the same `not_found`. While an erasure of the caller runs here, the answer is `invalid_state`, and the link stays good. Any verified caller. Must be signed in as a person. |
| `listDepartments` | List departments | Workspace viewers and above, and every connected runtime. |
| `createDepartment` | Create a department | Workspace admins and above. Must be signed in as a person. |
| `getDepartment` | Read a department | Workspace viewers and above, and every connected runtime. |
| `updateDepartment` | Change a department | An archived department takes no new work, and only `state` can bring it back. Runs go on. Work queued for it waits for a decision. Workspace admins and above. Must be signed in as a person. |
| `getWorkTree` | Read the tree that a work item is in | The root and everything below it, whichever of them the path names. A page has at most 100 work items. Workspace viewers and above. A connected runtime sees what its scopes allow. |
| `updateWorkItem` | Change a work item's description or plan | The holder of the parent may also call this. Raising or removing a limit, or changing a review that is already set, needs a signed-in person. So does every change while a decision is open. The work item's originator, its department leader, or an admin. |
| `startWorkItem` | Move a work item from the backlog to the queue, or start failed work again | The holder of the parent may also call this for work in the backlog. Failed work needs a signed-in person, and its parent must be open. It keeps its id, its assignee, its history and what the agent saved. The work item's originator, its department leader, or an admin. |
| `resumeWorkItem` | End an authorization or time pause | Only the runtime that paused, or a signed-in person. Refused while a decision is open. The work item's originator, its department leader, or an admin. |
| `listRunLog` | Read a run's log | Workspace viewers and above. A connected runtime sees what its scopes allow. |
| `streamRunLog` | Follow a run's log | The SSE `id` is the entry number. Its `event` is `log`. Reconnect with `Last-Event-ID`. The stream ends when the run does. `listRunLog` has the entries that come after that. Workspace viewers and above. A connected runtime sees what its scopes allow. |
| `listAsks` | List asks | Workspace viewers and above. A connected runtime sees what its scopes allow. |
| `askCoordinator` | Ask the coordinator about the workspace | For questions such as how things are. The ask belongs to no work item, and `answerAsk` answers it. An agent needs `workspace_read`, because the answer can tell about all work. The coordinator itself cannot ask. Each caller can have one such question open, and a workspace 20. Workspace members and above, and connected runtimes for an agent or for themselves. |
| `listComments` | List comments, oldest first | Workspace viewers and above. A connected runtime sees what its scopes allow. |
| `createComment` | Add a comment | An agent may comment on work that it holds, that its department received while it leads it, or that has an ask for it. Workspace members and above, and connected runtimes for an agent or for themselves. |
| `listTriggers` | List triggers | Workspace viewers and above. A connected runtime sees what its scopes allow. |
| `createTrigger` | Create a schedule or webhook | The caller becomes the originator of every work item it creates. Workspace members and above, and connected runtimes for an agent or for themselves. Must be signed in as a person. |
| `getTrigger` | Read a trigger | Workspace viewers and above. A connected runtime sees what its scopes allow. |
| `updateTrigger` | Change, enable or disable a trigger | Only the originator or an admin may call this. Workspace members and above, and connected runtimes for an agent or for themselves. Must be signed in as a person. |
| `deleteTrigger` | Delete a trigger | Only the originator or an admin may call this. It cannot be undone. The work items that it created stay. The answer is also `204` if there is no such trigger, so you can send it again. It also works while the workspace is stopped. Workspace members and above, and connected runtimes for an agent or for themselves. Must be signed in as a person. |
| `listEvents` | Read events in order | For recovery and history. Live consumers use a stream or push. A history for people reads `order=newest` and continues with `before`. All filters combine. Workspace viewers and above. A connected runtime sees what its scopes allow. |
| `streamEvents` | Follow one workspace | For user interfaces. The SSE `id` is the event's `sequence`. Reconnect with `Last-Event-ID`, or start with `after`. All filters combine. Workspace viewers and above. A connected runtime sees what its scopes allow. |
