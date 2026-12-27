<!-- Generated from crates/guild-contract by `cargo run -p guild-contract --features spec --bin spec`. Do not edit. -->

# Core set

The smallest set that lets a product take work, keep it, finish it and stop when it loses it. Core has 36 of 117 operations and 3 of 29 event types. In `openapi.json` each core operation has `x-core` set to true.

| Operation | Does | Rules and who may call |
| --- | --- | --- |
| `getMe` | Show who the caller is | Has where the caller is a member, and the runtimes that they own or authenticate as. Any verified caller. |
| `createWorkspace` | Create a workspace | A person creates one for themselves. For an organization, the caller must be an admin of it in NyxID, or a platform administrator. An owner can have only one workspace with the same `key_prefix`, and archived ones count. The same holds for `external_id`. Any verified caller. Must be signed in as a person. |
| `getWorkspace` | Read a workspace | Workspace viewers and above, and every connected runtime. |
| `listMembers` | List members | Whoever left is there too, with `active` set to `false`. Workspace viewers and above, and runtimes connected with the scope `work_perform` or `workspace_read`. |
| `putMember` | Add a person or change their role | `subject` is the person's NyxID subject id. Only an owner may grant or remove `owner` or `admin`. In a workspace of an organization, admins of the organization can also grant and remove `admin`. If the workspace belongs to this person and they stop being an owner, it goes to another owner, as in `removeMember`. The agents of a `viewer` do nothing: their runs end, which counts as no attempt, and their open asks go to the escalation contact. If the person was that contact and gets a role below `member`, you become it, or an owner if you are this person. While an erasure of this person runs here, the answer is `invalid_state`. Workspace admins and above. Must be signed in as a person. |
| `removeMember` | Remove a person, or leave | Everyone may also call this for themselves, to leave. That needs no role, so it also works when NyxID names a lower one than Guild, or none. Only an owner may remove another owner, and the last one stays until someone else is an owner. For admins it is the same as in `putMember`. If the workspace belongs to the person who goes, it goes to the other owner. With several others, name one in `new_owner`, and without it the answer is `invalid_request`. The new owner pays for the agents that the workspace owns, so Guild switches these off until the new owner switches them on. It archives the person's agents, disconnects their `private` runtimes, disables triggers they originated and moves their open asks to the escalation contact. Agents that the workspace owns stay. A person who comes back has the same member id, and their triggers stay disabled. Whoever is out already gets the same answer. It also works while the workspace is stopped. Workspace admins and above. Must be signed in as a person. |
| `listRuntimes` | List runtimes the caller owns or may connect | These are the runtimes that the caller owns or authenticates as, and every `public` one. A `private` runtime of another member is not in the list. An admin connects it by its id. With `external_id`, it lists only one that the caller owns. Any verified caller. |
| `createRuntime` | Register a runtime | For `push`, the response holds the signing secret. It is not shown again. Only a platform administrator can create a `public` runtime. Any verified caller. Must be signed in as a person. |
| `getRuntime` | Read a runtime | A runtime that the caller may not see looks like one that does not exist. Any verified caller. |
| `listRuntimeConnections` | List the workspaces that connect this runtime | The runtime's own principal, or the owner of a `private` runtime. |
| `listConnections` | List connected runtimes | Workspace viewers and above. A connected runtime sees what its scopes allow. |
| `putConnection` | Connect a runtime or change its scopes | Delivery starts with the event that records the connection. Workspace admins and above. Must be signed in as a person. |
| `removeConnection` | Disconnect a runtime | Revokes its active runs and archives its agents. Delivery stops after the event that records the disconnection. Events that Guild kept only for this runtime can then be deleted. It also works while the workspace is stopped. Workspace admins and above. Must be signed in as a person. |
| `resumeConnection` | Resume suspended delivery | The runtime's own principal may also call this. Anyone else must be signed in as a person. Workspace admins and above. |
| `listAgents` | List agents | Archived ones are there too. With `may_start_for`, each agent says whether the caller may start it for this work. A runtime with neither `work_perform` nor `workspace_read` sees only its own agents. Workspace viewers and above, and every connected runtime. |
| `getAgent` | Read an agent | With `may_start_for`, the agent says whether the caller may start it for this work, as in `listAgents`. A runtime with neither `work_perform` nor `workspace_read` can read only its own agents. Workspace viewers and above, and every connected runtime. |
| `putAgent` | Register or change an agent | Needs the `agents_manage` scope. A new process, machine or model behind the same agent uses the same `external_id`, and the agent keeps its id and history. The `external_id` of a new agent must not be `.` or `..`, and must not contain `/`, `\` or control characters. The runtime's own principal. |
| `archiveAgent` | Archive an agent without naming its owner | Needs the `agents_manage` scope. It does the same as `putAgent` with the state `archived`. The answer is also `204` if this runtime has no such agent, or if the agent is archived already, so you can send it again. It also works while the workspace is stopped. The runtime's own principal. |
| `listWorkItems` | List work items | Workspace viewers and above. A connected runtime sees what its scopes allow. |
| `createWorkItem` | Create a work item | An agent may create children of a work item it holds. With `Acting-Run`, `parent_id` must be the work item of that run. A runtime needs `work_create` to create a root. A root with `follows_id` counts toward `max_follow_ups`. Workspace members and above, and connected runtimes for an agent or for themselves. |
| `getWorkItem` | Read a work item | `work_item_id` may also be the key, for example `OPS-42`. Workspace viewers and above. A connected runtime sees what its scopes allow. |
| `assignWorkItem` | Assign or reassign a work item | The holder of the parent may also call this. While a decision is open it needs a signed-in person, and answers the decision with `reassign`. The work item's originator, its department leader, or an admin. |
| `closeWorkItem` | Cancel or reject a work item and its open descendants | The holder of the parent may also call this. While a decision is open on the work item it needs a signed-in person. The work item's originator, its department leader, or an admin. |
| `claimWorkItem` | Claim a work item and receive its briefing | Exactly one claim succeeds for each offer. A runtime claims for one of its agents, which it names in `Acting-As`. Without the header, only a signed-in person can claim, for themselves. A repeat with the same key returns the briefing only while that run is active, and `stale_fence` after. Workspace members and above for themselves, and connected runtimes for an agent. |
| `listRuns` | List a work item's runs | Workspace viewers and above. A connected runtime sees what its scopes allow. |
| `getRun` | Read a run | Workspace viewers and above. A connected runtime sees what its scopes allow. |
| `heartbeatRun` | Renew the lease and report progress and usage | Usage is stored even if it uses up a limit. Then the run ends, and `state` in the response says so. It also ends in a workspace that is stopped. It also works while the workspace is stopped. The run's holder, with the run's fence. |
| `submitRun` | Submit the result | Completes the work item, or sends it to review. The result is stored even if its usage uses up a limit. Then the work item waits for a decision that can accept it. If a stop of the workspace has ended the run, the result still counts while the stop lasts. It also works while the workspace is stopped. The run's holder, with the run's fence. |
| `releaseRun` | Give the work back to the queue | It also works while the workspace is stopped. The run's holder, with the run's fence. |
| `failRun` | Report a failure | If a stop of the workspace has ended the run, a failure with `retryable` as `false` still counts while the stop lasts. It also works while the workspace is stopped. The run's holder, with the run's fence. |
| `getAsk` | Read an ask | Workspace viewers and above. A connected runtime sees what its scopes allow. |
| `answerAsk` | Answer an ask | An ask put to a person needs that person signed in, or a token for this one answer, which they confirmed elsewhere. Usage and feedback are stored even if they use up a limit. With `If-Match`, an answer counts only for the ask as the agent read it. An ask can move away and come back with the same id, so an agent should send the header. With it, an agent that is paused or switched off can still finish an answer that it has begun. The agent the ask is put to, or the person, signed in. |
| `listArtifacts` | List artifacts | Workspace viewers and above. A connected runtime sees what its scopes allow. |
| `receiveIdentityEvent` | Forget what NyxID says has changed | Only NyxID can sign it. The answer comes after the clear is stored, so NyxID can repeat a call that got no answer. The sender proves itself with a signature, not a token. |
| `getHealth` | Report that the process serves requests | No token is needed. |
| `getReadiness` | Report that the service can do work | Answers 503 while draining or when the database does not answer. No token is needed. |

## Core events

| Event | Sent when |
| --- | --- |
| `connection.updated` | A runtime was connected or disconnected, its scopes changed, or its delivery was suspended or resumed. |
| `work_item.offered` | A work item can be claimed now. This is the event that starts agents. |
| `work_item.moved` | A work item changed status. `cause` says why. |
