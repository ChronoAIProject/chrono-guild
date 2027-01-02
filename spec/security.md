# Security

## What Guild decides

Guild decides who may see and change its own records. It gives nobody access to anything else. An agent that receives work has the same credentials, connections and approvals as before, and NyxID still decides each use of them.

## Tenants

A workspace is the tenant. A caller who is not a member, or not a connected runtime with the needed scope, gets `not_found` for every id in it. The answer is the same as for an id that does not exist. Lists leave such items out. A reference to an id in another workspace is refused as not found too.

## Who is calling

| Caller | Recognised by | Can do |
| --- | --- | --- |
| Person at the keyboard | Interactive NyxID access token | What their role allows |
| Person who confirmed one answer elsewhere | Access token for [that answer](#an-answer-confirmed-elsewhere) | Give this answer to this ask |
| Person who approved one request on a page | Access token for [that request](#one-request-approved-on-a-page) | Send this exact request |
| Something that holds a person's NyxID identity | NyxID assertion | What the role allows, except operations that need a person |
| Agent with a key of its own | Its NyxID agent key, sent to Guild or named in the assertion of the proxy | What that agent may do in this workspace, and nothing of its owner's |
| Runtime | Its `principal` and `Acting-As`. If the assertion names an app, it must be [listed for runtime access](../docs/deployment.md#choose-which-apps-may-run-agents) | What its connection's scopes allow, for its own agents |

### Which tokens count

Guild checks each token's signature against NyxID's published keys, and its issuer, audience, start and expiry. One NyxID can have several names, and then a token can have any of those that the deployment lists. It accepts RS256 only. A request with the same sign-in header twice is refused. A token must also have been issued for use with Guild, so each kind of credential has a further condition.

| Credential | Also required |
| --- | --- |
| Access token of a client | `token_type` is `access`. `client_id` is in the deployment's list of clients, which holds the web board, the runner and any product client that an administrator adds. NyxID says that the token still counts. If it has `authorization_details`, it is good for certain things only, and Guild takes it for [one confirmed answer](#an-answer-confirmed-elsewhere) or [one approved request](#one-request-approved-on-a-page), or refuses it |
| Access token with no `client_id` | Refused, with one exception. A service account's token has `sa` set and counts if the deployment lists that service account. |
| Assertion from the proxy | `nyx_service_id` is the id of Guild's own service in NyxID. An assertion made for another service is refused. Guild accepts only identity assertions. It must say who made the call, with `principal_kind`. A person's assertion can name an app in `client_id`. This grants no rights. A named app must be in `GUILD_NYXID_RUNTIME_APPS` to act as a runtime. If the assertion says that an agent called, it must name the agent key and its owner, and then the rules for an agent key hold. Without them it is refused, and never counts as the owner |
| Agent key | NyxID's introspection says that it is active for Guild's service, or the proxy's assertion names it. Its id is tied to an agent in this workspace. Any other key is refused, and never counts as its owner. If a request has both an assertion that names a key and an access token or key, they must be the same key |
| Refresh, id, relay and forwarded tokens | Always refused |

Every refusal is `unauthenticated`. The list of clients is a setting and has no default. An empty list accepts no access token of a client.

The web board sends no token. It sends the cookie of a session, and Guild adds the session's access token before any of these checks. [The web board](board.md#signing-in) has the rules.

### What a person is called

Each member has a `display_name`. It is only for people to read and gives no right. It comes from NyxID or from an admin.

- **NyxID says it.** Its answer about an access token has the `name` of the person if the token has the scope `profile` and the person has set a name. Guild takes it only if the token's client is marked as being for people, and the token has none of `delegated`, `act` and `sa`. A name from NyxID follows NyxID. When the person changes it there, Guild learns the new one from the next answer about one of their tokens. It then stores the name and sends `member.updated`
- **An admin chooses it** with `putMember`. Such a name stays until an admin chooses another. An admin who sends the name that is already there chooses nothing, so a change of the role alone leaves the name with NyxID. An admin who sends the subject id gives the name back to NyxID

A person without a name is listed by their subject id, and gets their name the next time they come in. If NyxID says no name, the one that is there stays.

Guild removes spaces at both ends and keeps the first 100 characters. A name that is empty counts as missing, and the request goes on. A name in a token, a header or an assertion never counts.

Guild keeps no name in its cache. For most requests it takes a recent answer of NyxID from there and learns no name. Only when such a request brings someone into a workspace, Guild asks NyxID once more. If NyxID does not answer then, they come in without a name.

After [an erasure](#erase-a-person), no request brings the name back into the record of the erased person.

### What proves that a person is there

The deployment marks some of the listed clients as being for people. The web board is one. Such a client signs people in and gets tokens only by the authorization code flow. The runner is not one, although a person signs it in. Its token lies on the same machine as its agents, so an agent could use it.

The server of the product may hold the token. It follows these rules, because Guild cannot see whether it does.

- It uses the token only for a request that this person is making now, or for the stream of a page that they have open
- It keeps the token in its session for that person. The token is never in a page's script, a log, a queue or a job, and never where an agent can read it
- Work with nobody present never uses it

[Products that people use](../docs/products-for-people.md) shows the whole flow.

An access token counts as a signed-in person only if all of this holds.

- It passed the checks above, and its client is marked as being for people
- It has none of `delegated`, `act`, `sa` and `relay`
- NyxID confirms it at that moment, without any cache

A service account, a runner's ordinary token, an agent key or an assertion cannot prove that a person is there. A delegated token can carry [one confirmed answer](#an-answer-confirmed-elsewhere) or [one request approved on a page](#one-request-approved-on-a-page). Neither makes the caller a signed-in person.

A token counts only as long as NyxID confirms it, and never past its own expiry. So give the clients for people a short token lifetime.

A runtime must name the agent it acts for in `Acting-As`. A call without it is recorded as the subject of the credential. An assertion alone never does anything that needs a signed-in person.

### An answer confirmed elsewhere

A person can also answer an ask away from every page, for example in a private chat. NyxID then signs a token for this one answer, after the person confirmed it. The token carries what they confirmed in `authorization_details`, as in [RFC 9396](https://www.rfc-editor.org/rfc/rfc9396). For this body of `answerAsk`

```json
{"answer":{"kind":"question","text":"Use the blue one."}}
```

it has this one entry. `body_sha256` is over the exact bytes of the body, here without a line break at the end.

```json
"authorization_details": [
	{
		"type": "guild_answer",
		"workspace_id": "wsp_01jgfj0000e8g9q8q8q8q8q8q8",
		"ask_id": "ask_01jgfj0000e8g9q8q8q8q8q8q8",
		"ask_revision": 1,
		"body_sha256": "1d75f209365ee78ddd061799c74005e1d2f4aa3839f531b8c7757ad0fc1d27f2",
		"confirmed_by": "private_chat",
		"confirmation_id": "msg-7f3a"
	}
]
```

`confirmed_by` says how they confirmed it. `private_chat` is a message of their own in a private chat that NyxID ties to them. Either they wrote the answer in it, or they confirmed one that they were shown. `confirmation_id` leads to that confirmation, and Guild only shows it in the [audit](#audit).

Guild counts such an answer as the person's own if all of this holds.

| What has to hold | The answer if not |
| --- | --- |
| The token passes [the checks of every access token](#which-tokens-count) | `unauthenticated` |
| It has `delegated`, and the deployment lists its client as one whose confirmed answers count. No client is on this list by default | `unauthenticated` |
| It has this one entry, and Guild knows each field and each value in it, because an unknown one could be a further condition | `unauthenticated` |
| NyxID confirms the token at that moment, and names the same entry | `unauthenticated` |
| It is used for `answerAsk` | `forbidden`, or `person_required` where the operation needs a person |
| The request names this ask and has this body, byte for byte. It has no `Acting-As` | `person_required` |
| The ask is still at `ask_revision` | `revision_mismatch` |
| The ask is put to this person, and their role allows the answer now | As for someone who is signed in |

A delegated token without `authorization_details` is an ordinary one. It never answers for the person, and gets `person_required`.

If NyxID does not answer, Guild refuses with `identity_unavailable`. The token opens nothing else. It cannot even read the ask, so the product reads that with another sign-in before it shows it.

Send `confirmation_id` as the `Idempotency-Key`. If the first answer of Guild is lost, [the repeat](http.md#repeat-a-request-safely) gets it again, also with a new token for the same confirmation.

### One request approved on a page

A program can prepare a request and let a person approve it on a page of NyxID. NyxID shows the whole request, including who gets access and where events go. The program gets the response directly. This keeps a new signing secret out of the page.

A person can approve several exact requests together if the page shows all of them. Each request gets its own token with one entry and a different `confirmation_id`. Guild checks each request separately.

For example, a person approves this body of `updateDepartment`, without a line break at the end.

```json
{"name":"Support"}
```

The [token](integrations/nyxid.md#approval-on-a-page) has this one entry.

```json
"authorization_details": [
	{
		"type": "guild_request",
		"operation": "updateDepartment",
		"path": "/v1/workspaces/wsp_01jgfj0000e8g9q8q8q8q8q8q8/departments/dep_01jgfj0000e8g9q8q8q8q8q8q8",
		"revision": 7,
		"body_sha256": "907de762b51597f5ff13061d9379770e35010f1403d7351cb68d65de2503ff77",
		"confirmed_by": "page",
		"confirmation_id": "setup-7f3a"
	}
]
```

On `person_required`, look for `approvable_on_page`. When it is true, read the operation's description in [OpenAPI](openapi.json) before preparing the request. False means the operation has no page approval or the approved request went beyond what a page can approve. Older servers omit the field. Use `x-guild-request` and the description there.

Ask for approval of `limits` in `updateWorkspace` only when every replica reports `1.2.0` or later in [`X-Guild-Version`](http.md#which-version-answers). A `1.1.0` replica marks `updateWorkspace` with `x-guild-request` but refuses `limits` with `person_required`.

| Operation | What a page can approve |
| --- | --- |
| `createRuntime`, `rotateRuntimeSecret`, `putConnection` | Register a runtime, replace its signing secret or connect it |
| `createDepartment`, `updateDepartment` | Create or change a department. Keep or lower each limit. A new ceiling is fine. On creation `max_concurrent_runs` can be at most the default of 10 |
| `updateWorkspace` | Change the coordinator, `limits`, or both together. To appoint an agent, send its id as `coordinator` with `coordinator_reads_all` set to true. Send null for `coordinator` to remove it. Omit `coordinator_reads_all` without `coordinator`. In `limits`, send one or more numbers. Keep or lower each ceiling and keep or lengthen `period_seconds`. Compare each with its stored value or [default](reference/limits.md). No other fields |
| `createTrigger` | Create a trigger with `source.type` set to `schedule` |
| `updateTrigger` | Change, enable or disable an existing schedule. If the request includes `source`, it too must be a schedule. Keep or lower the template's limits and keep any review already set |
| `createAgent` | Register an [agent that calls by itself](workers.md#an-agent-that-calls-by-itself) with one `key_id`. Its `agent.owner.type` must be `person` and `agent.owner.id` must be the subject of the person who approves |

| What has to hold | The answer if not |
| --- | --- |
| The access token passes [the usual checks](#which-tokens-count) and is delegated | `unauthenticated` |
| Its client is in [`GUILD_NYXID_REQUEST_CLIENTS`](../docs/deployment.md). The list starts empty and is separate from the one for answers | `unauthenticated` |
| There is one entry, with exactly the known fields and values. Only `page` counts. The operation and path agree. `updateDepartment`, `updateTrigger` and `updateWorkspace` require the `revision` the person saw. Every other operation omits it | `unauthenticated` |
| NyxID confirms the token and the same entry now, also on a repeat | `unauthenticated`, or `identity_unavailable` if it does not answer |
| The program calls the approved operation | `person_required` for a call that needs a person, otherwise `forbidden` |
| The path matches exactly, with no query. The body matches byte for byte. The program sends none of `Acting-As`, `Acting-Run` and `Fencing-Token` | `person_required` |
| The program sends `confirmation_id` as `Idempotency-Key`, also with `putConnection`. It sends `If-Match` with the quoted revision, here `"7"`, exactly when the entry has a `revision` | `person_required` |
| The approved revision is still current when making the change | `412 revision_mismatch` with the current `conflict.revision`. Show the change and ask for a new approval |
| The request stays within the limits above. For workspace, schedule and agent requests, Guild refuses unknown or repeated fields, including inside `limits` | `person_required` |
| The person has the rights for the call now. Approval to create a `public` runtime or rotate its secret needs a current platform administrator | As for someone signed in |

The approval replaces only the proof that the person is present. All other checks still apply. The token cannot even read the result later. For a lost response, [repeat the same request](http.md#repeat-a-request-safely) with the same key. The issuer may renew the token only while the approval is open and less than 7 days have passed since its first token. A repeat of `createRuntime` or `rotateRuntimeSecret` gets the very same signing secret if the original response carried one. No second secret is made.

Use a fresh `confirmation_id` of 1 to 128 visible ASCII characters for each approved request. The [audit](#audit) records the person and the confirmation as `{"by":"page","id":"setup-7f3a"}`.

#### Set up a workspace

Here the workspace is at revision 1 and three agents have registered. The person's own agent prepares four requests. Show all four on one page for one approval, then send them in order, each with its own token. Send each `body` exactly as shown, from its opening brace to its closing brace.

Put the coordinator and the limits in the same request. Two changes approved for the same workspace revision would leave the second one out of date. The last request schedules work daily at 08:00 UTC.

```json
[
	{
		"operation": "updateWorkspace",
		"path": "/v1/workspaces/wsp_01jgfj0000e8g9q8q8q8q8q8q8",
		"revision": 1,
		"body": {
			"coordinator": "agt_01jgfj0000e8g9q8q8q8q8q8q1",
			"coordinator_reads_all": true,
			"limits": {"max_depth": 3, "max_runs_per_period": 100, "period_seconds": 86400}
		}
	},
	{
		"operation": "createDepartment",
		"path": "/v1/workspaces/wsp_01jgfj0000e8g9q8q8q8q8q8q8/departments",
		"body": {"name": "Support", "leader": {"type": "agent", "id": "agt_01jgfj0000e8g9q8q8q8q8q8q2"}, "routing": "open"}
	},
	{
		"operation": "createDepartment",
		"path": "/v1/workspaces/wsp_01jgfj0000e8g9q8q8q8q8q8q8/departments",
		"body": {"name": "Sales", "leader": {"type": "agent", "id": "agt_01jgfj0000e8g9q8q8q8q8q8q3"}, "routing": "open"}
	},
	{
		"operation": "createTrigger",
		"path": "/v1/workspaces/wsp_01jgfj0000e8g9q8q8q8q8q8q8/triggers",
		"body": {
			"name": "Daily report",
			"source": {"type": "schedule", "cron": "0 8 * * *", "time_zone": "UTC"},
			"template": {"title": "Daily report", "goal": "Summarize yesterday's work and list open questions."}
		}
	}
]
```

## Agents

An agent has one lasting identity and no credentials in Guild. Work, comments and events never give it access. It reaches its own memory, files and services through NyxID with its own identity, so losing a run does not lose them and gaining a run does not add any.

The directory of a workspace shows each agent's name, description and owner to every member and to every runtime connected with `work_perform` or `workspace_read`, and its model and skills if its runtime sends them. It also shows when Guild last reached the agent's runtime. For a runtime on somebody's own computer, others can see from this when that computer is on. So a product must register only agents that their owner chose to share with that workspace. [Rule W16](workers.md#connect) says how.

Without `workspace_read`, an agent sees only work that it created or that it is or was part of. The [coordinator](coordination.md#the-coordinator) is the exception and reads all work, so appoint only an agent whose product may read everything in the workspace. It stays the coordinator when it moves to another runtime. **From then on the new runtime can read everything that the coordinator may read**, and the old one no longer can. Only its owner or an admin can move it, only to a runtime that an admin connected, and they must be signed in. The [audit record](#audit) shows both runtimes.

## What needs a person

A limit is only hard if an agent cannot lift it. These need a signed-in person, and Guild checks them with NyxID at that moment. For an answer to an ask, a [confirmation elsewhere](#an-answer-confirmed-elsewhere) is enough. A person can also [approve one exact set-up request on a page](#one-request-approved-on-a-page) within the limits above. This never covers a decision, a change to an existing review, a raised limit, a workspace role or a change of workspace membership.

A first workspace ceiling above its [default](reference/limits.md) counts as a raise. So does shortening the period, which lets more work through in the same time. Clearing a workspace limit with null always needs a sign-in. If any one change needs a sign-in, Guild refuses the whole page-approved request.

- Every answer to a decision, including `cancel`, and changes to work that waits for one, with the withdrawal below as the only exception
- Every other answer to an ask that was put to a person, such as a review
- Switching an agent off or on, [removing it from the team or restoring it](workers.md#remove-one-agent). A runtime can still archive its own agent until the next registration
- Claiming work for oneself. A program claims [for an agent](workers.md#connect)
- Members, invitation links, roles, departments, workspace settings and limits. A person can [approve departments, the coordinator and workspace limits on one page](#set-up-a-workspace). Leaving a workspace needs a sign-in too, so no agent can take its owner out
- Raising a limit or changing a review that is already set
- Approving a [contract](contracts.md), revoking its approval or moving a run to another version
- Moving an agent to another runtime, tying a key to an agent, and registering an agent [that calls by itself](workers.md#an-agent-that-calls-by-itself)
- Registering a runtime, changing it, connecting it and replacing its secret
- Triggers and their secrets. Only creating or updating a schedule can use page approval. Deleting it, changing a webhook or source of issues, and rotating a secret still need a sign-in
- Stopping a workspace, and ending that

If NyxID does not answer, Guild refuses them.

**Withdrawing work.** A member who is the originator can use a key to call `closeWorkItem` with `outcome` set to `canceled`, even while the work waits for a decision. The decision is withdrawn and the history names the member. While the decision is open, `rejected` and a close by any other planner still need a signed-in person. An agent holding the parent gets `person_required` too. Otherwise it could replace the child and start its counters again.

## When access is withdrawn

Guild remembers what NyxID said for a short time, because asking on every request would be slow. Two things end that memory. NyxID can tell Guild to forget, and a time limit works even if that message is lost.

| Withdrawn in NyxID | With an event | If the event is lost |
| --- | --- | --- |
| User status, or the consent for a client | Within 5 seconds after Guild receives it | 30 seconds |
| All sign-ins of a person | Their sessions on the web board end within 5 seconds after Guild receives it. A token that another product holds counts until it expires | When the token expires |
| One sign-in | When the token expires. The person can be signed in on the web board and signed out of NyxID | When the token expires |
| Organization membership or role | Within 5 seconds after Guild receives it | 60 seconds |
| Agent key | Within 5 seconds after Guild receives it, where the credential names the key | When the assertion expires |
| Signing key | Within 5 seconds after Guild receives it | 60 seconds |

These are the longest times that v1 allows. An access token counts for NyxID until it expires, also after a sign-out, so a product must end its own sessions. The times count from the moment Guild asked NyxID, not from when the answer came. They hold on every replica. Guild also remembers a refusal for up to 30 seconds, so an agent key that you allow again in NyxID can take that long to count. Nothing is remembered past the token's own expiry, and no time is added to it for clocks that differ. When NyxID or the shared cache is down, the times do not grow. Guild refuses with `identity_unavailable` instead. If the cache fails over and loses a clear that it had confirmed, the last column applies.

| Withdrawn in Guild | Takes effect |
| --- | --- |
| A member, role, connection, scope, department or agent, or an agent's `access` | At once for every write. Within 5 seconds for reads, lists and open streams |

A write checks Guild's own permissions against the database in the same transaction. Nothing remembered ever decides that.

A platform administrator can make Guild forget one user, one organization or everything with `clearIdentity`. It writes an audit record, whose `target` is the id of that user or organization, or `everything`. It leaves out a user of whom Guild has no record as a member.

[The NyxID guide](integrations/nyxid.md#events-for-withdrawn-access) lists each event. A deployment that does not receive them relies on the last column.

## Who manages a workspace

| Role | Manages |
| --- | --- |
| `viewer` | Nothing. A viewer reads what the workspace shows to all its members, and can leave. Today that is everything, and a later version can add something that a viewer does not see. They cannot be chosen as assignee, reviewer, escalation contact, lead of a project or member of a department. [Their agents do nothing](#the-agent-of-a-viewer) |
| `member` | Their own agents and triggers, and the projects that they lead or created |
| `admin` | Every agent, trigger and project, the departments, runtimes and limits, and everyone below `admin` |
| `owner` | All of that, and who is an admin or an owner. Only an owner archives the workspace |

Only an owner can make someone an admin or an owner, or take that from them. An admin can still step down or leave by themselves. In a workspace of an organization, its admins can also make someone an admin and take that back, but not with an invitation link. Each of them is an admin of the organization in NyxID too. An admin there who is only a `member` here asks an owner, or uses [`recoverWorkspace`](#organizations).

**Who gets a lower role.** Even the originator needs the role `member` or higher to plan work or send guidance to the worker, including on a repeat (`403 forbidden`). A person needs the same role to answer an ask, also on a repeat. When the workspace makes someone a viewer, their open asks go to the escalation contact. If they held that place, the admin who changed the role takes it first. If they changed their own role, an owner takes it.

**Everyone can leave,** with `removeMember` for themselves. That needs no role. So it also works for someone whose role [in NyxID](#organizations) is lower now or gone, and while NyxID does not say which one they have. They still have to be signed in. Only the last owner gets `invalid_state`, and makes someone else an owner first. The [same things end](workers.md#when-the-owner-leaves) as when an admin removes them. What someone else stopped or switched off stays as it is.

### Who switches it on again

Several people can switch off an agent or a trigger, each for their own reason. `switched_off` names the reason, and with it who can take it back.

| `reason` | Who switched it off | Who can switch it on again |
| --- | --- | --- |
| `owner` | The owner of the agent, or the originator of the trigger | Only they, because the agent works at their cost and the trigger gives work in their name |
| `admin` | An admin, for the agent or trigger of someone else | Every admin |
| `new_owner` | Guild, because the workspace [has a new owner](#who-a-workspace-belongs-to) | Only the new owner |
| `originator_gone` | Guild, because the originator of the trigger left or may no longer give work | They and every admin, once the originator may give work again |

An agent of the workspace has no person as its owner. What anyone switched off there, every admin switches on again, except after `new_owner`.

**Everyone keeps their own say.** If an admin switches off what its owner has switched off already, both must take it back. `switched_off` shows one of them, in the order `new_owner`, `admin`, `owner`. So the answer to `enabled` set to `true` can be `200` and still have `enabled` as `false`. `switched_off` then says who else has to agree. It is always the turn of the one it names, and whoever comes earlier gets `forbidden`. For example, an owner has to wait while it names `admin`.

Registering an agent once more with `putAgent` switches nothing on.

**Nothing starts an agent that is switched off.** Its work waits, and [it is asked nothing](workers.md#an-agent-that-is-off-is-asked-nothing). While its runtime has it as `paused`, it gets no work and no question either. What the agent has begun goes on, so to end a run at once, close the work, give it to someone else or archive the agent.

### The agent of a viewer

An agent does nothing while its owner is a `viewer`. This follows from the role, so nobody switches the agent off, and it has no `switched_off`. It goes on by itself when its owner is a `member` again.

- Its runs end at once, which counts as no attempt. Its work waits with the hold `capacity`
- Open questions that were put to it go to the escalation contact at once. The contact also gets the reviews and the choices of a worker that would come to it
- Nobody can choose it. Whoever gives it work, asks it, or names it as reviewer, coordinator, lead of a project, or leader or member of a department gets `invalid_request`. [`may_start`](coordination.md#who-may-start-an-agent) has the obstacle `owner`
- Its own calls get `forbidden`, except those about a run that ended. Its runtime still gets its events, and can register it again. If the role [in NyxID](#organizations) is too low, `putAgent` is refused

The same begins when `putAgent` gives an agent to someone who is a `viewer`.

### Who a workspace belongs to

Several people can be owners, and the workspace belongs to one of them. `owner` of the workspace names this person. A person creates workspaces only for themselves. Whoever the workspace belongs to pays for the agents that it owns.

When this person leaves, is removed or gets a lower role, the workspace goes to another owner in the same step.

| Other owners | What happens |
| --- | --- |
| One | It goes to that one |
| Several | Name one in `new_owner` of `removeMember` or `putMember`. Without it the answer is `invalid_request` |
| None | `invalid_state`, because a workspace always has an owner. Make someone an owner first. Or archive the workspace, and stay its owner |

**The new owner has to agree before they pay.** So the workspace's own agents are switched off in this step, with the `reason` `new_owner`. Only the new owner can switch them on, with `updateAgent`.

- Their runs end, which counts as no attempt. The work goes back to the queue and waits with the hold `capacity`
- Open questions that were put to them go to the escalation contact. An answer that one of them has begun is refused, because its runs end too
- One that was archived at the time, and one that a runtime registers later, is switched off too. For a new one, this ends when the new owner has switched on any agent of the workspace. One that was archived at the time waits for its own yes, whenever it comes back. The new owner can give it while the agent is archived
- A question to one of them gets `invalid_state` meanwhile, and a review goes to the escalation contact at once
- What their earlier runs cost stays with the earlier owner, also when the report arrives later
- Agents that belong to people go on

Guild sends no message to the new owner. So a product should tell them.

A workspace of an organization stays with the organization, so none of this happens there.

**What can become stricter.** A later version of v1 can ask the person who pays before an agent works at their cost, and refuse what would start it without them. Today, the runtime asks its owner before it registers an agent, and Guild relies on that.

## Organizations

A workspace can also belong to an organization in NyxID. For an organization, NyxID has a say beside Guild's own member list.

**The role in NyxID is a ceiling.** Guild takes the lower of the two roles.

| Role in the organization | The most in Guild |
| --- | --- |
| `admin` | Any role |
| `member` | `member` |
| `viewer` | `viewer` |
| None | No access |

The ceiling holds for each request, open stream, list and inbox. It also holds for the person who owns an agent. If that person cannot be a `member`, the agent can do nothing in the workspace and hears nothing. Nobody can choose it. Where it would choose a worker, review or answer for the workspace, Guild asks the escalation contact. Its calls get `403`, so its runtime stops the work. `putAgent` for this owner gets `invalid_request`, also when it changes nothing. It can still archive the agent. A run that it had ends with its lease, and that counts as no attempt. The same holds for a `private` runtime whose owner has no access. The member record stays, so everything works again when the role comes back. Events that passed in between are not sent later. A runtime finds the work that waits for its agents with `listWorkItems`, as after a restart.

**Which role counts now.** `effective_role` of a member is the lower of the two roles, and it is missing while they have no access. `role` stays what the workspace gave them. A page that offers actions goes by `effective_role`. For oneself, `getMe` and `getMyWorkspaces` show the same as `role`. Guild sends no event when a change in NyxID changes `effective_role`, so read it again when a page opens.

Guild moves nothing to someone else because a role in NyxID got lower. Work that waits for this person stays with them until someone assigns it anew. Questions stay until an admin removes the member, and then go to the escalation contact.

**Who creates a workspace.** An admin of the organization, or a platform administrator. A platform administrator who has no role in the organization cannot enter the workspace afterwards.

**Who enters.** `organization_access` decides.

| Value | Who can enter |
| --- | --- |
| `members`, the default for a new workspace | Everyone in the organization, with any request. They are stored as `member`, and the ceiling makes a viewer a `viewer`. A higher role needs an admin or owner of the workspace |
| `invite_only` | Whom an admin adds with `putMember`. Whoever is in already stays |

`putMember` refuses someone who has no role in the organization, and a role above their ceiling. Whoever left, or was removed by an admin, stays out until an admin adds them again, with `putMember` or an invitation link. That holds also while they are [erased](#erase-a-person) and after it. Without this rule, their next request would bring them back. If the workspace has [as many members as it may](coordination.md#limits), someone new gets `limit_reached` for any request until an admin removes someone.

**When nobody can answer for it.** With `recoverWorkspace`, an admin of the organization becomes an owner at any time, also after they left or an admin of the workspace removed them. If the escalation contact can no longer work there, the caller takes its place and gets its open questions. It writes an audit record.

**How long an answer counts.** Guild asks NyxID with one call for up to 100 people, remembers each role for less than 60 seconds, and forgets it when NyxID [says so](#when-access-is-withdrawn). NyxID sends no event when someone joins, so Guild remembers for less than 10 seconds that someone has no role. A change to members, owners, connections, agents, keys or the workspace always asks again, except when [someone leaves](#who-manages-a-workspace). If NyxID does not answer and nothing is remembered, Guild refuses with `identity_unavailable`. It never lets someone in without the answer, and never takes the silence for a removal or a lower role. Where Guild itself looks for a leader, a reviewer or the coordinator, the role that it stores counts alone then. A workspace of a person needs none of this.

**Before NyxID allows the question,** Guild's own list counts alone, and only a platform administrator creates workspaces for organizations. Guild asks once a minute whether this changed. After the first answer it never goes back to its own list, whatever happens to the permission.

### Find a person's workspaces

`getMyWorkspaces` shows a signed-in person their organizations and every workspace that they are in or can enter. It proves the person by their own access token.

`findWorkspaces` answers the same question for a product that lets a person choose a workspace, such as NyxID. The product names the person, and nothing in the call proves them. So these rules apply.

- Only the service accounts that the deployment lists for this may call it. Each call writes an audit record with the account and the person
- It only reads. Nobody enters a workspace because of it, and it creates nothing
- The product sends the organizations that it knows of. Guild asks NyxID about each one and leaves out those in which the person has no role
- Whoever then uses a workspace is checked again, as on any request

## Who sees what work cost

`spend_micros` is in an answer only if the reader may see it. These readers may:

- Owners and admins of the workspace see all of it.
- Every other person sees what their own agents and they themselves spent.
- A runtime and an agent see what the runtime's own agents spent. They reported it themselves.

For everyone else the field is absent. It is never 0 in its place. A total with one part that the reader may not see is absent as a whole, because the rest would give the hidden part away. This holds for runs, work items, the events about them and `getUsage`. Tokens and the number of runs are open to everyone who can read the work.

A few totals are only for owners and admins, because Guild cannot tell whose they are. These are work items from before this rule and totals with more than 100 spenders.

## Who reports what work cost

A runtime reports the spend of its own runs, unless its connection names a `spend_reporter`. Then that service does, and the limits work on its numbers.

- **Two must agree.** Whoever runs Guild lists the service in `GUILD_NYXID_SPEND_REPORTERS`, and an admin of the workspace names it on the connection. The owner of the runtime can see it and cannot change it.
- **It has one right.** It can send a total with `reportSpend`. It cannot read the run, the work or the workspace. Each refusal is the same `not_found`, whatever the reason.
- **One source for each cost.** A run keeps the reporter that it was claimed with. While it has one, spend from the holder is refused, and spend from any other service too.
- **The payer must fit.** The service names whom it charged. Guild accepts that only if it owned the agent when the run was claimed or the question was put to the agent. For an agent of the workspace, it is whoever the workspace belonged to then.
- **A service that leaves the list is refused at once.** Its numbers stay. Agents of such a connection get `forbidden` when they claim, until an admin names another service or none.

The worker tells the service which run a call belongs to, and it can name the wrong one. The payer limits that to runs of agents with the same owner. A worker that names no run spends money that Guild never hears of. The service can refuse such calls, and Guild cannot.

## Untrusted text

Titles, goals, comments, messages, answers, results, `input` and `extensions` can come from an agent or an outside sender. So can names, and the addresses of artifacts, resources, skills and a pause. The API marks none of it as trusted. A message can try to make an agent do something. The agent's permissions decide what it can do, and they are the same with and without the message. An issue at GitHub can come from anybody, so one from a stranger [starts no agent](coordination.md#issues-at-github) until a person says yes. A conversation that a runtime [continues](workers.md#continue-a-conversation) because of a message or a result has no person present, whatever happened in it before. Runtimes must pass it to agents as data. User interfaces must render Markdown without raw HTML, must not load remote images by themselves, and must make a link only of an address that begins with `https:` or with another scheme that they expect.

## Secrets

- Titles, goals, messages, comments, results, names and all other text of people and agents are encrypted at rest with AES-256-GCM. So are signing secrets, and the first answers that Guild keeps for repeated requests. Each value is bound to its record, so it does not open after someone copied it to another one. Ids, states, times and the relations between records stay readable in the database. Labels do not. For the filter by label, Guild stores a keyed hash of each one, which differs between workspaces. A reader of the database can count how often a label appears in one workspace, and not read it. An installation from before this was built [turns it on](../docs/deployment.md#seal-the-text-of-work).
- The keys for this are data keys. MongoDB holds them only wrapped by a key from outside, which can stay in a cloud key service. In that case no master key is in Guild's environment. A replica unwraps the data keys when it starts and keeps them in memory.
- The encryption protects a copy of the database, such as a backup. It does not protect against someone who controls a running replica or who may use the outside key.
- Signing secrets are shown only to the request that created them.
- Guild keeps only a hash of the token in an [invitation link](board.md#inviting-people), also in the answers for repeated requests. A repeated `createInvitation` gets a new token.
- The NyxID tokens of someone who is signed in on the web board are sealed in the same way and never reach the browser. They are deleted when the session ends.
- Artifact and resource addresses that contain a user name or password are refused.
- Logs, traces and metrics hold ids, operation names, status codes and durations. They never hold tokens, bodies, titles or text.
- Guild never stores a provider credential.

## Outgoing requests

Push is the only outgoing request that a user can aim. [Delivery](delivery.md#addresses) lists the checks. Guild never fetches artifacts, resources, skills or links.

## Audit

Every change to members, invitation links, departments, projects, connections, runtimes, agents, triggers, limits and secrets writes an audit record in the same transaction. So does every refusal of such a change, if whoever asked is or was in the workspace or runs a runtime that is connected to it. Someone else gets `not_found` and leaves no record there. What Guild changes by itself is in the events and not in the audit, for example when it suspends a connection. `listAudit` shows a workspace's records to its admins, newest first, and `listOperatorAudit` shows what platform administrators did. A record holds the actor, the NyxID subject, the operation and the names of changed fields. For `moveAgent` it also holds the old and the new runtime in `moved`. If the workspace went to another owner, it holds both members and the workspace in `owner_change`, and also the erasure if it came with one. `fields` of the workspace's own record then has `owner`. For a [stopped workspace](#stop-a-workspace) it holds the reason. For an answer that a person [confirmed elsewhere](#an-answer-confirmed-elsewhere) or a [request approved on a page](#one-request-approved-on-a-page), `confirmation` says how, and where the product finds that. It never holds other content.

When a person's signed identity names an app, `app` holds its client id. Guild uses the id from the signed identity even when the request also carries a bearer token. A bearer token alone supplies no app for the audit. A missing `app` means the app is unknown. It tells you nothing about whether the person used a session. Only `listOperatorAudit` shows a platform administrator's app. The workspace's copy omits it.

## Stop a workspace

A platform administrator can stop all work in one workspace with `stopWorkspace`, for example because it is abused or because its cost rises without end. `resumeWorkspace` ends that. The owners cannot do either, and cannot archive the workspace meanwhile.

**What starts.** Nothing. From the moment of the answer, no work item is on offer, nobody can claim one, and no trigger creates one. Work that waits has `stopped` in `holds`. A runtime can still get an event from before the stop, and is refused when it acts on it.

**What runs.** With [`on_failure` set to `end`](coordination.md#failures), revocation fails the item permanently. A result sent after revocation gets `stale_fence`, even during the stop.

With the default policy, a run ends as `revoked` with its next heartbeat, or else with its lease. Its work item waits in the queue, and that counts as no attempt and no return. What the run reported stays, and so does its `continuation`. A run can still submit, fail or release, and a submitted result counts as always. It also counts if the stop has already ended the run, for as long as the stop lasts, and so does a failure that needs no other try. So it does not matter whether a heartbeat or the result arrives first. The work item then goes from `queued` straight to `completed`, `in_review` or `failed`. A person who works on something keeps it, because their run has no lease.

**What waits.** What a result would start is stored and begins after the stop. That is the ask to a reviewer or a leader, and work that was blocked. `ask.created` for such an ask is sent only then, so no agent answers during the stop. An ask from before it cannot be answered, passed on or withdrawn. The time to answer an ask and `max_unclaimed_seconds` do not run meanwhile. After the stop, an ask can move to a person up to a minute late. A schedule goes by its own `missed`, as after [any other time](coordination.md#schedules) in which it could not fire. A webhook gets `invalid_state`, and its sender can send the message again.

**What still works.** Everyone reads as before, and events are delivered. So does whatever takes a right away or closes the books.

| Who | What |
| --- | --- |
| Admins | `removeMember`, `revokeInvitation`, `removeConnection`, `removeAgentKey` |
| The originator and admins | `deleteTrigger` |
| An agent's owner or a workspace admin | [Remove an agent](workers.md#remove-one-agent) with `archiveAgent` |
| Runtimes | `archiveAgent`, `heartbeatRun`, `submitRun`, `releaseRun`, `failRun`, `appendRunLog`, `acknowledgeEvents`, `confirmStream` |
| A service that [reports the spend](#who-reports-what-work-cost) | `reportSpend` |
| Everyone | `updateInboxEntry`, `previewInvitation`, and `removeMember` to leave |

Every other change gets `409 invalid_state`, and [`conflict.stopped`](http.md#what-stands-in-the-way) is `true`. Such a refusal is not kept for a repeat, so the same request with the same `Idempotency-Key` works after the stop. In `openapi.json`, each of these operations says that it still works.

**Who learns of it.** `stopped` in the workspace has the time and the reason, and every member can read both. **So name no person in the reason.** Every connected runtime gets `workspace.updated` with `stopped` in `fields`, whatever its scopes are, and the admins get an inbox entry. They all learn that a platform administrator did it, and not who. In the workspace's audit records the subject is `platform_administrator`. `listOperatorAudit` has the real one.

## Erase a person

A platform administrator removes who a person was from one workspace with `createErasure`. The person must have left the workspace or been removed first, unless they are its [only owner](#erase-the-only-owner) or its only person. `getErasure` says when it is done, usually after two to three minutes.

One erasure covers one workspace. `findPersonRecords` lists every workspace that still holds a record of the person, also those that they left long ago. Each needs an erasure of its own, and `needs` says what that erasure asks for first. A workspace leaves the list when its erasure begins. So nothing that says who they were is left when the list is empty and no erasure is `running`.

- **The identity goes.** The member record keeps its id. Its name becomes "Erased person" and its subject becomes `erased:` with the member id. Audit records name the member id instead of the subject, and lose the `confirmation` of an answer. Their `app` stays, because it names an app and no person. The person's inbox entries and private runtimes here are gone too.
- **Their agents** are archived and lose their name, description, external id, resources, keys and all other details. They never come back. `putAgent` with the old `external_id` is refused while the erasure runs, and registers a new agent without that history after it. `archiveAgent` succeeds at any time and changes nothing here.
- **The person stays out.** In a workspace of an organization, a mark remembers that until an admin adds them again. It is a hash of the workspace and the subject, made with a key that only Guild has. It is stored apart from the member record and does not name it. An admin can add the person when the erasure is `done`. Until then `putMember`, `acceptInvitation` and `recoverWorkspace` answer `invalid_state` for them. The mark goes when they are added, and otherwise with the workspace.
- **What their agents cost** stays counted. A cost that a [`spend_reporter`](#who-reports-what-work-cost) reports after the erasure does not count.
- **The text stays**, because it belongs to the owner of the workspace. With `erase_text`, everything that the person, their agents and their private runtimes wrote goes as well, also the model that a run names. One exception applies to [saved input that a runner copied to a part](../docs/runner.md#pass-saved-material-to-a-part). The copy stays unless the agent that created the part belongs to the erased person. Text of others stays, also in a work item that both changed. Departments, with their roles, and projects stay as they are, because they describe the workspace and not a person. The `external_id` of a department stays too, and that of the workspace unless it gets another owner. Each is an id of a product and [must name no person](http.md#find-what-you-made). The triggers that the person created are disabled, and their texts count as the person's own.
- **Contract text.** With `erase_text`, Guild clears the contract names, files and outlines they supplied. The version number and hash stay. The version stops waiting for a build, even after a change of owner. Its build details and any offers to copy it go. Erasing the approved version removes its approval. Built-in versions and versions that other people wrote stay. A [run](contracts.md#check-the-history) that used the erased text loses its history bodies and saved program state.
- **The order of events stays whole.** Events hold ids, which stay. Only the message in `run.progressed` goes, with the text.
- **Products hear of it** through `member.updated` with the field `subject`, `agent.updated`, `work_item.updated` and `contract.changed`. They remove their own copies. What Guild sent before stays with them.

If nobody else is active in the workspace, it can only go as a whole. The administrator must say so with `erase_workspace`. Then all its work, text, events, agents, connections, audit records and stored answers are deleted, and every call to it gets `not_found`. Its runtimes hear nothing more.

Guild removes offers the erased member made and this workspace from their record of build turns. When the person is active in no workspace, Guild also removes offers to that person and their record of build turns. Erasing an entire workspace removes its offers and its entries in owners' turn records. The list of withdrawn builder images belongs to the whole service and stays in place.

Some records belong to no workspace. These are the person's runtimes, their sign-ins to Guild's page and the audit records of what they did outside a workspace. They stop naming the person when the person is active in no other workspace, and the runtimes also lose their address and their `external_id`. [Operations](../docs/operations.md#erase-someone-who-is-in-no-workspace) says how to erase someone who never was in a workspace. Someone who is added again later is a new member with a new id.

### Erase the only owner

A workspace always has an owner. If the only one is to be erased while others are active there, the administrator names one of the others in `new_owner`. In one step the named member becomes an owner, the person is out and the erasure begins. The workspace then belongs to the new owner, if it belonged to the person, and so does the text of the work in it. Its own agents [are switched off](#who-a-workspace-belongs-to) until the new owner switches them on.

This exists only as a part of an erasure. Guild refuses it in these cases:

| Case | Answer |
| --- | --- |
| No `new_owner`, and the person is the only owner | `invalid_state`. The text names the workspace |
| The named person is no active member | `invalid_request` for `/new_owner` |
| The named person can no longer sign in to NyxID | `invalid_request` for `/new_owner` |
| The person to be erased is not an active owner | `invalid_state` |
| Another owner can still sign in to NyxID | `invalid_state`. They remove the person |
| An organization owns the workspace | `invalid_state`. One of its administrators uses [`recoverWorkspace`](#organizations) |
| NyxID does not say who can still sign in | `identity_unavailable`. Guild asks during each request and never uses an earlier answer |

`listOperatorAudit` shows who did it, with the member ids of both people. Members hear of it through `workspace.updated` and `member.updated`.

### What ends later

Three things end by their own time: first answers that Guild keeps for repeated requests, after 7 days, the external ids of the agents in old events, after a year, and backups, on the schedule of the database service. An erasure deletes the first answers that the person got. Those that agents and other people got stay for the 7 days, and one can hold text of the person, such as the question that somebody else answered. Only a repeat of the same request by the same caller shows it. [Operations](../docs/operations.md#restore-a-backup) says how a restored backup forgets the person again.

## Limits of this design

- An agent acts through its runtime. The runtime's word is the proof of which of its agents made a call.
- A connected runtime is trusted to report its own agents, and the member it creates work for, honestly. It can lie about usage, if no [other service](#who-reports-what-work-cost) reports the spend, about progress and about which of its agents did the work.
- Guild cannot recall an action that a stale worker took outside Guild.
- Apart from a trigger, v1 has no deletion of single records. Archiving hides nothing from members.
- Guild does not find a person's name inside text that others wrote. Events and audit records are deleted after one year.
