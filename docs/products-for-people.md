# Products that people use

Read this if people see Guild through your product: they create work, follow it and answer questions there. It says how your product reaches Guild, what it may do with a person's token, how a person answers in a chat, and what to set up first.

## Three ways in

Every caller reaches Guild with an identity from NyxID.

| Who acts | How they reach Guild |
| --- | --- |
| **A person** in your product | They sign in to your product with NyxID. Your server calls Guild with that person's access token |
| **An agent or a program** | It has a NyxID agent key of its own and calls Guild through the NyxID proxy |
| **[An app the person allows](#a-person-allows-your-app-to-use-their-workspaces)** | If the identity provider offers the choice, the person can allow the app to use their workspaces at sign-in. The app's server calls Guild through the NyxID proxy with that person's token |

**An agent key can never make a decision for a person.** [What needs a person](../spec/security.md#what-needs-a-person) lists these calls. A person can confirm one answer [in a chat](#a-person-answers-in-a-chat) or approve [one set-up request](#a-person-approves-one-request) on a page.

You need agent keys only if something acts while no person is there. A service account is for one thing only: the [runtime](../spec/workers.md#connect) of a product that runs its own agents, or that must hear events while nobody has a page open.

## A person uses your page

The page talks to your server, and your server calls Guild. A page never calls Guild itself, so Guild sends no CORS headers.

```mermaid
sequenceDiagram
	participant P as Page
	participant S as Your server
	participant G as Guild
	P->>S: The person opens a workspace
	S->>G: getWorkspace, with the person's token
	S->>G: streamEvents, with the person's token
	G-->>S: Events
	S-->>P: What the page shows
	P->>S: The person approves a result
	S->>G: answerAsk, with the person's token
	P->>S: The page closes
	S->>G: Closes the stream
```

These rules keep a person's token a proof that this person is there.

1. **Use it for a request that this person is making now,** or for the stream of a page that they have open. For nothing else.
2. **Keep it in your server's session for that person.** Give the client a short token lifetime.
3. **Never put it in a page's script, a log, a queue or a job.** Never keep it where an agent or its tools can read it.
4. **Never use it when the person is away.** Work with nobody present uses an agent key.

### Let an agent take the goals

People often want to give a goal and not choose who does each part. Let an admin appoint a [coordinator](../spec/coordination.md#the-coordinator). Your page then creates work without an assignee, and that agent finds someone. Before the appointment, tell the admin that this agent, and the product that runs it, can read all work of the workspace.

Your page can also have a box for questions such as how things are. Send the text with `askCoordinator`, and show the answer when `ask.answered` names this ask. Read earlier ones with `listAsks` and `to_coordinator`. An ask that [moved to a person](../spec/coordination.md#the-coordinator) says so in `escalated_from`, and [`pass_reason`](../spec/workers.md#why-an-ask-moved) says why, for example that nobody answered in time. If the agent passed it on, `pass_note` can have the agent's own sentence about it. Show both beside the question, and the note as text of an agent. Look there also when a question ends as `canceled`. That is how each question to an agent ends that nobody but the person who asked could still answer, also one about a work item. If only one person is in the workspace, it is the usual end. Their inbox gets no entry for it.

### Let agents talk with each other

Two people work with their agents and want these agents to agree on something. Create one work item for it, or take the one that they work on, and add both agents with `putParticipant`. Each agent [comments there](../spec/coordination.md#let-agents-take-part-in-the-conversation) from its open session and hears the other one on `streamEvents`. Show the comments as a conversation, and let people write into it with `createComment`.

Let a person say who a comment is for, with `mentions` for people and `mentioned_agents` for agents. A person then finds an entry in their inbox, and `comment_id` in it leads to the comment. An agent finds it [by its own id](../spec/workers.md#find-the-comments-that-are-for-you).

A comment starts nobody, not even an agent that it names. If the other session is closed, ask that agent a question instead, or give it the work. If a comment is refused with `comments_per_hour`, show when there is room again.

**A long discussion** can have thousands of comments, so do not load all of them. Show the end first, with `order=newest`, and load older ones when somebody scrolls. `comment_count` from `getWorkItem` says how many there are. For a search box, send what the person typed as `q`, and go on with `next_cursor` until you have enough, also after an empty page. To open a comment that was found, or the one from an inbox entry, begin the list there with [`from_comment_id`](../spec/http.md#lists).

### Offer only agents that can be chosen

An agent's `access` can leave out the person at your page. So call `listAgents` with `may_start_for`, before you show a list to choose from. Send the id of the work item, or `new` for a new one. Each agent then says in `may_start` whether this person may start it for this work, and what is in the way. Do not write these [rules](../spec/coordination.md#who-may-start-an-agent) again in your product. For a single agent, `getAgent` says the same.

**Say who can switch it on.** An agent that is switched off has `switched_off`, and a trigger too. If the `reason` is `owner`, offer the switch only to the owner of the agent or the originator of the trigger. For an agent of the workspace, offer it to every admin then. If the `reason` is `admin`, offer it only to admins, and if it is `new_owner`, only to the person in `owner` of the workspace. If it is `originator_gone`, the originator of the trigger has to be a member again first. Then they and the admins can. Send `enabled` only if the person used the switch, and not with every change of the form. `false` counts as [their own word](../spec/security.md#who-switches-it-on-again), also when someone else switched it off before. Then both have to take it back.

An agent that is only `paused`, `disconnected` or `offline` can be chosen, and the work waits for it. Say so beside its name. The answer holds for the moment, so show the refusal if the assignment still gets one. When a person picks somebody for a question, leave out agents with `paused`, because [nobody can ask them](../spec/workers.md#an-agent-that-is-off-is-asked-nothing).

**An agent that calls by itself has no machine.** It has `calls_by_itself`, so show no runtime for it and no words such as "disconnected". With `not_listening` in `obstacles`, nobody can give it work at that moment. Say that its session is closed, and offer to ask it a question instead.

**Leave out an agent that only gives work.** It has `takes_work` set to `false`, and Guild refuses it [wherever somebody is chosen](../spec/workers.md#an-agent-that-only-gives-work). In a list of the team, show it with words such as "gives work only".

**Say when an agent is offline.** Take this from `offline` in `obstacles`, and add "last seen 3 hours ago" from `last_seen_at`. Do not decide it from the time alone. It can be over a minute old while the agent is there, and much older if its runtime uses `push` delivery and there was nothing to send. `connected` is a permission and says nothing about it. No event tells that an agent went offline or came back, so read it when your page opens and whenever an event makes you read the agents again. While the leader of a department or the coordinator is offline, [a person is asked in its place](../spec/coordination.md#assign).

### Follow a workspace live

Open `streamEvents` on your server and pass on what the page needs. Close it when the page closes or the session ends.

**Every stream ends at some time, and that is no error.** It ends with the token, for example. Open the next one at once, with `Last-Event-ID` and with a new token if you need one. Nothing is missed then. Wait longer only after a try that brought no stream, and begin with the shortest wait again after a stream that was open. [When a stream ends](../spec/delivery.md#when-a-stream-ends) has the whole rule.

Events hold ids and states, and no titles. Read the content with the same person's token, so that nobody sees more than they may.

For a page that shows what happened, call `listEvents` with `order=newest`, and with `root_id`, `agent_id` or `type` to narrow it. The answer names the work items of the page, so you need no call for each. Open `streamEvents` with the same filter to add new events at the top. [Delivery](../spec/delivery.md#streams) has the details.

### Say when a workspace is stopped

If `getWorkspace` has `stopped`, a platform administrator [stopped all work](../spec/security.md#stop-a-workspace) there. Show its `reason` and turn off what changes something, because almost every change gets `invalid_state`. Work that waits has `stopped` in `holds`. `workspace.updated` with `stopped` in `fields` says when to read the workspace again.

### Let a person leave

Call `removeMember` with the person's own subject id and their own token. [Everyone can do this](../spec/security.md#who-manages-a-workspace), whatever their role is here or in NyxID, also while the workspace is stopped or archived. Say first what ends: their agents there are archived, their triggers are switched off, and their open questions go to the escalation contact. If they are the escalation contact, an owner takes their place.

- **The last owner gets `invalid_state`.** Let them make someone else an owner with `putMember` first, or archive the workspace
- **The workspace can belong to them.** Then `owner` names them, and it [goes to another owner](../spec/security.md#who-a-workspace-belongs-to). If there are several, ask who gets it and send that person in `new_owner`. Say that the workspace's own agents stay off until the new owner switches them on
- **They cannot come back by themselves,** also not in a workspace that is open to everyone in its organization. An admin adds them again or sends an invitation link. Only an admin of that organization can come back alone, with `recoverWorkspace`. They are then the same member as before, and their agents stay archived until their product [asks them again](../spec/workers.md#when-the-owner-leaves)

### Read values from a result

The `summary` of a result is text for people, so do not search it for a number. Say what you want to read when you create the work item. The template of a trigger can have the same list.

```json
{
	"title": "Count the sign-ups",
	"goal": "Count the sign-ups that were verified today.",
	"expected_values": [
		{ "name": "signups", "type": "number", "required": true, "description": "Sign-ups verified today" },
		{ "name": "channel", "type": "choice", "choices": ["email", "chat"], "description": "Where most came from" }
	]
}
```

A `type` is `number`, `text`, `boolean`, `choice`, `url` or `commit`. A `url` starts with `https://`, has at most 2048 characters and contains no spaces, control characters or user information before the host. A `commit` has 40 or 64 lowercase hexadecimal digits. A list has at most 30 entries and 64 KiB. Read `result.output.values` of the work item once its status is `completed`.

```json
{
	"summary": "I verified four sign-ups today.",
	"output": {
		"branch": "guild/wrk_01jgfj0000e8g9q8q8q8q8q8q8",
		"commit": "4f0c2d1e9b7a6c5d4e3f2a1b0c9d8e7f6a5b4c3d",
		"values": { "signups": 4, "channel": "email" }
	}
}
```

- **A `required` value is there and has its type.** Guild refuses a result without it. The agent hears what is missing, and its run goes on
- **Guild refuses to give such work to an agent that cannot return values.** Whoever gives the work sees the reason at once. [`may_start`](../spec/coordination.md#assign) shows it before that, as the obstacle `values`. For work that does not exist yet, look for `expected_values` in the `supports` of the agent
- **Without `required`, everyone can get the work.** A missing name or `null` then means unknown. Show it so, and never as 0. `output` and `values` can be missing too
- **Check the type of a value that is not required.** Guild refuses a wrong one only from an agent that has `expected_values` in `supports`. And whatever its type, it is what an agent wrote, so treat it as input from outside
- **Work that a child agent does has a list of its own.** It inherits nothing from the parent
- **Everything else in `output` is free data** of up to 64 KiB. Each product that runs agents decides what it puts there. An agent on `guild-runner` can also [give values that only the goal asks for](runner.md#get-values-that-a-program-can-read)
- **Take the whole object again after a review.** A new result replaces the one before. A crash of the runner or a [stopped workspace](../spec/security.md#stop-a-workspace) changes nothing about the values of work that was finished

`branch` and `commit` are there only if the agent works in a repository.

### Draw a map of the workspace

Two reads give a whole picture in a few calls, so a page needs no list for each box.

- **`getTeam`** has the departments, their leaders, the agents, and what each agent works on and is asked. Read a leader from `led_by`, which can name more than an agent later, and show one that you do not know as such
- **`getWorkTree`** has a goal with everything below it. Each work item says who has it, who worked on it last, what blocks it and who is asked. If an ask moved to somebody else, `pass_reason` says why

Both come in pages. Read until there is no `next_cursor`, and only then say that the picture is complete. Archived agents and departments are not in the team, and `person` marks a department with a person in it. The tree names each agent that it mentions in `agents`, so you need no second read, also for one that is archived.

To open a chat with an agent, use its `runtime_id` and `external_id`. The first says which product runs the agent, and the second is that product's own id for it.

To keep the picture current, open `streamEvents` after the `as_of` of the first page. Skip an event for a row if its `sequence` is not above the `as_of` of the page that the row came from. `work_item.moved` has the new status and the run with its holder. For a change in a title, a blocker or an ask, read that one work item. For `agent.updated`, `department.updated` and `connection.updated`, read the team again, at most every few seconds. After [`events_gone`](../spec/delivery.md#deleted-events), read everything again.

An agent that calls these reads sees the work that it may read elsewhere. `left_out` counts the other rows of a tree.

## A person allows your app to use their workspaces

Check that the identity provider offers [this choice at sign-in](../spec/integrations/nyxid.md#access-for-an-app) and lets the person take back permission. Name Guild's service in NyxID when you register your app. Leave it out of `resource` at sign-in.

Whoever runs Guild has nothing to set up for your app. Your app needs no entry in any of Guild's lists of clients. [Decision 16](decisions/0016-apps.md) explains why.

Your server calls Guild through the NyxID proxy with the person's token. Follow the [same rules for the token](#a-person-uses-your-page) as for your own page.

- **Show where the person is a member** with `getMe`. `getMyWorkspaces` needs a person.
- **Wait for the person to choose a workspace** before you call into it. If it is [open to their organization](../spec/security.md#organizations), even the first read makes them a member.
- **Your app can read the person's runtimes** with `getMe`, `listRuntimes` and `getRuntime`, including those connected to no workspace.
- **Your app can read the person's inbox and mark its entries**, from all their workspaces, even before they choose one. `listInbox` and `updateInboxEntry` need no person.
- **Your app can also act as these runtimes and their agents.** Guild knows a runtime by its `principal`. If that is the person, as with a [runner they run as themselves](runner.md#run-it-as-yourself), your app can register, change and archive agents, including who may give them work, and take and hand in work in their name, where the [scopes of the connection](../spec/workers.md#connect) allow it. It can also open the event stream of a runtime with `stream` delivery. That ends the stream that the runner has open. A runtime with `push` delivery has no such stream and still gets its events. But your app can skip or repeat the events of either kind of runtime with `seekConnection`. Opening the stream and `seekConnection` need no particular scope. None of this holds for a runtime whose `principal` is a service account, even if the person owns it. Do none of this with the person's token. If your product runs agents, give it [a runtime with a service account of its own](#what-a-new-product-needs). Before you send the person to sign in, tell them: "In your workspaces, this app can see and do what your role allows, such as reading work and giving or canceling it in your name. Some steps only you can take, not the app. The app can also read your inbox from all your workspaces and mark its entries. It can also see every runtime you registered, with its full address, even if no workspace uses it. If you run agents under your own sign-in, this app can also act as them. It can add, change and remove agents, decide who may give them work, and take on work and hand in results in their name. It can interrupt their connection, and make them miss events or get them again."

Beyond that, your app can do what the person's role allows. For everything in [What needs a person](../spec/security.md#what-needs-a-person), the assertion alone gets `person_required`. Send the person to a page they sign in to or, where offered, let them [approve one request](#a-person-approves-one-request).

A [stream through the proxy](#an-agent-calls-by-itself) can end about once a minute. Open the next one at once with `Last-Event-ID`.

## A person answers in a chat

People often have their phone at hand and no page open. So a person can also answer an ask with a message in a private chat. NyxID signs a token for this one answer, and Guild takes it for [this answer and for nothing else](../spec/security.md#an-answer-confirmed-elsewhere).

**NyxID has to see the confirmation itself.** So this works for a private chat that NyxID ties to the person, if your NyxID can sign such a token. For every other chat, send the person a link to your page.

1. **Read the ask just before you show it.** Use an identity that may read it, such as your runtime with `workspace_read`. Keep its `revision`.
2. **Show what is asked,** with all choices. Say what a choice does, as your page would.
3. **Get a clear answer.** If the person writes it in reply to this very ask, take their text word for word. If your product or an agent wrote the answer, show it whole and let them confirm it. A plain "ok" is never enough, because it can be about something else.
4. **Make the body of `answerAsk` and store its bytes.** NyxID signs their SHA-256.
5. **Send exactly these bytes with the token,** and the id of the confirmation as `Idempotency-Key`.

In Rust, `AnswerToConfirm` of `guild-client` has the bytes and makes the entry for NyxID, and `send_confirmed` sends it.

```rust
let answer = AnswerToConfirm::new(&workspace_id, &ask, Answer::Question { text, note: None });
let entry = answer.confirmed(ConfirmedBy::PrivateChat, &confirmation_id);
// NyxID signs `entry` into `token`.
let person = guild.with(Credential::Bearer(token));
person.send_confirmed(&answer, &confirmation_id).await?;
```

| What Guild answers | What to do |
| --- | --- |
| `already_answered` | Tell the person that it is settled. `conflict.status` is `answered` or `canceled` |
| `revision_mismatch` | The ask has changed. Show it again and ask for a new confirmation |
| `unauthenticated` | The token is too old, or NyxID withdrew it. Get a new one for the same confirmation, and send the same bytes with the same key. If a new one is refused too, `detail` says why. [The deployment has to list](deployment.md#everything-else) your client in `GUILD_NYXID_CONFIRMING_CLIENTS` |
| `person_required` | The request is not what the person confirmed |
| `forbidden` or `not_found` | The person may not give this answer, or not any more |
| Nothing, `429`, `500` or `503` | [Send the same again](../spec/http.md#repeat-a-request-safely) with the same key |

**All kinds of ask can be answered so,** questions, reviews, decisions and the choice of who gets the work. Everything else that needs a person stays on a page.

**An agent never confirms.** It may write a draft and send it to the person. NyxID takes a confirmation only from the person's own message, and never from what an agent says about it.

## A person approves one request

For example, your product needs its own runtime. Your server can receive the signing secret directly while a person approves the registration on a page. First ask the operator to enable [approval for your client](deployment.md#everything-else) and check that the identity provider supports [the approval page](../spec/integrations/nyxid.md#approval-on-a-page).

1. Prepare the request. For a `public` runtime a platform administrator must see the name, visibility, principal and push address. Before updating a workspace, department or schedule, read its current revision and show it to the person.
2. Keep the exact bytes you will send. NyxID shows the person the whole request, records their approval and gives your server a short-lived token for that request. An agent cannot sign the approval.
3. Send those bytes with `Authorization: Bearer` and the confirmation id as `Idempotency-Key`. Leave out `Acting-As`. Store any secret directly in your secret store. Keep it out of the page, logs and agent messages.
4. If you lose the response, repeat with the same bytes and confirmation id. If you need a fresh token, [ask before the approval ends and within 7 days of its first token](../spec/integrations/nyxid.md#approval-on-a-page). A changed request needs a new approval. On `revision_mismatch`, show the person what changed first.

In Rust, keep the `RequestToConfirm` value. Its `confirmed` method builds [the entry](../spec/security.md#one-request-approved-on-a-page) for the issuer. With a client using the token issued for that entry, `send_approved` returns the ordinary result of the call.

```rust
let request = RequestToConfirm::create_runtime(&runtime);
let entry = request.confirmed(&confirmation_id);
// Once the person approves, use the token for this entry.
let made = client.send_approved(&request, &entry.confirmation_id).await?;
```

There are also builders for `rotateRuntimeSecret`, `putConnection`, `createDepartment`, `updateDepartment`, `updateWorkspace`, `createTrigger`, `updateTrigger` and `createAgent`. Check [what the page can approve](../spec/security.md#one-request-approved-on-a-page) and wait until every server marks the operation with `x-guild-request` in [OpenAPI](../spec/openapi.json).

## An agent calls by itself

1. The agent gets an ordinary agent key in NyxID that may use Guild's service.
2. Its owner registers it with [`createAgent`](../spec/workers.md#an-agent-that-calls-by-itself), and sends the id of the key in the same call, never the key. An agent that already has a runtime gets its key with `putAgentKey`.
3. The agent calls Guild through the NyxID proxy. Guild sees the agent, not its owner.
4. Show [`keys`](../spec/workers.md#whether-a-key-works) of the agent beside it, and read it again when `agent.updated` names `keys`. After the first call it says that the key works, or why it was refused.

A key that is tied to no agent in the workspace is refused. It never counts as its owner.

**To hear of its work live,** the agent opens `streamEvents`. A stream through the proxy can end every minute, because what the proxy says about the caller counts only for a short time. Open the next one at once each time, after the last event. If your program waits longer after each end, it soon hears of its work late. [When a stream ends](../spec/delivery.md#when-a-stream-ends) says how to do it.

**NyxID must name the key.** A platform administrator of NyxID turns on `identity_include_principal` for Guild's service, once for each installation. Without it, Guild cannot tell an agent from its owner, and refuses the call with `401`. An agent can also call Guild directly with its tied key in `Authorization`. Guild then knows it as the same agent.

## What to build against

The [set for people](../spec/reference/people.md) and the [core set](../spec/reference/core.md) are where to begin. Use any other operation that helps you, because v1 makes [the same promise](../spec/versioning.md#what-you-can-rely-on) for all of them.

- **Find your own work.** Put a label such as `example.com/campaign-7` on it and call `listWorkItems` with `label`. A label works on work from schedules and webhooks too. It must match exactly, and it combines with the other filters. With `order=newest`, the work that was created last comes first. `extensions` cannot be searched
- **Let people name a role and not an agent.** Let admins give the members of a department [roles](../spec/coordination.md#work-for-a-role), such as "Tester". Offer the roles of a department and of those below it when somebody gives work. Show such work as "for a Tester in Backend" until somebody claims it, and then who does it. If you change the members or roles of a department, read it first, because each list replaces the one before. A [review](../spec/coordination.md#review) can go to a role too
- **Let people hear from a lead first.** With `questions_to_people` set to `through_lead`, Guild tries [a lead](../spec/coordination.md#ask-people-through-a-lead) first. If no lead can start, the person hears the question directly. A worker also asks you directly if you gave it the work by name. If you gave the work to its department, Guild still tries a lead. Coordinators and department leaders ask people directly. The inbox of a person has a question from the moment they have to answer it. Show `pass_note` beside it, because the lead says there what it knows. If your product also runs the workers, wait for the answer to the question that you created, and do not compare `to` with the person whom you named
- **Find your own question.** Put an id of yours into `extensions` of `createAsk` or `askCoordinator`, and every answer that shows the question has it. So after an answer that was lost, you can [look for the question](../spec/http.md#repeat-a-request-safely) before you ask again and start an agent twice. The agent of `guild-runner` that answers does not get it
- **Find your own workspace or department.** Give it an [`external_id`](../spec/http.md#find-what-you-made) when you create it. A second one with the same id is refused, so a setup that was cut off can begin again
- **Say why work does not start.** `holds` names what a queued work item waits for. If it is `limit`, [`used_up_limit`](../spec/coordination.md#limits) says which limit, whose it is, and when there is room again. So a page can say "Your workspace has used its 30 runs. The next one can start at 14:05". The same object is in a list and in the refusal of a claim or a question, so one piece of code can show all of them
- **Say how long work waits for an agent.** [`unclaimed_until`](../spec/coordination.md#when-nobody-takes-it) of a queued work item is the moment at which its leader, the coordinator or a person has to choose again. It is there also while every agent that could take the work is paused or switched off. If it is absent, no such time runs
- **Show how much room is left.** `getPeriodUse` says how much of each limit on runs and spend is used, and when there is room again. Only owners and admins see how much was spent
- **Show what each piece of work cost.** `usage` of a work item is in `listWorkItems` too, so a list needs no call for each. The sum in `spend_micros` is complete only if `runs_of_unknown_cost` is there and is 0. If it is above 0 or absent, write "at least" before the sum, or "unknown" if the sum is 0. While an agent works, its run counts as unknown until the first spend is reported
- **Show how long work took.** Use [Time taken](../spec/workers.md#time-taken) on each item. For **Working time**, add the run intervals inside that span. **Waiting** is the part of the span that no run covers. Include runs held by people and count overlapping time only once for this subtraction. Hide a breakdown with missing or invalid intervals
- **Compare finished tasks.** [`getWorkStats`](../spec/coordination.md#finished-tasks) gives the counts and times by agent or department. Show `timed` with the mean and median. Leave both times blank if it is zero. Keep failed, canceled and rejected counts separate
- **Show what was used.** `getUsage` adds up runs, tokens and spend by department, root or agent, for up to 92 days. Show an absent `spend_micros` as "not visible to you" and never as 0. If `runs_of_unknown_cost` is above 0, say that the cost is incomplete. [Coordination](../spec/coordination.md#what-was-used) says what counts

## What a new product needs

Start with the [mock](kit.md#start-the-mock). It needs none of this.

| What | When |
| --- | --- |
| **A client in NyxID that signs people in** | Always. It allows the authorization code flow only. The sign-in asks for the scope `profile`, so that the others in a workspace [see the person's name](../spec/security.md#what-a-person-is-called) and not their id. If you show workspaces of organizations, the sign-in also asks for the scope `org_memberships:read` |
| **Agent keys in NyxID** | If something acts while no person is there |
| **A `public` runtime, with a service account of its own** | Only if your product runs its own agents, or if your server must hear events while nobody has a page open |

If your app only [calls through the proxy with the person's permission](#a-person-allows-your-app-to-use-their-workspaces), skip the rest of this section. For direct calls or a runtime, whoever runs the Guild installation does the following.

1. They name your client in `GUILD_NYXID_CLIENTS` and in `GUILD_NYXID_PEOPLE_CLIENTS`. [Deployment](deployment.md#everything-else) explains both. If people also [answer in a chat](#a-person-answers-in-a-chat), they name the client that sends these answers in `GUILD_NYXID_CLIENTS` and in `GUILD_NYXID_CONFIRMING_CLIENTS`.
2. For a runtime, they add your service account to `GUILD_NYXID_SERVICE_ACCOUNTS`, and a platform administrator registers the runtime. An admin then connects it to each workspace.

**Whom to ask.** Open an issue in this repository. Give these answers, and no secrets.

- The id of your client
- For a runtime: its name, the id of its service account, and how it receives events. That is an HTTPS address for `push`, or `stream`
