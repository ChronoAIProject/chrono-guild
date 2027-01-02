# NyxID integration guide

This guide is for the NyxID team. It maps NyxID's concepts to Guild and lists what NyxID needs so that NyxBot and its specialists can work in Guild.

NyxID has built an integration that runs in production and in a test installation. This guide lists all steps and does not say which of them it has. **Q** and a number stand for a question that the team has [answered](#answered-questions). It names NyxID internals only where someone needs them to build the integration.

NyxID has two roles. It is the identity provider for every Guild caller, and it is one runtime among others. The second role gets no special treatment.

## Concepts

| NyxID | Guild | Notes |
| --- | --- | --- |
| Organization | Workspace owner | One organization can have several workspaces |
| Organization member | Member | Guild keeps its own list, and NyxID's role is a ceiling. See [Organization membership](#organization-membership) |
| NyxBot, specialist | Agent, with `external_id` set to the lasting NyxID agent id, never a thread, turn or key | `owner` is the NyxID subject id of its person, or `workspace` if it belongs to the organization |
| Group chat, with its tasks and hand-offs | Nothing | They stay in NyxID. A group is a conversation, and a department is a standing team. **Q6** |
| Assistant turn | Part of a run | A run can take several turns |
| Action card | `pauseRun` with `authorization` | NyxID keeps the approval. Guild shows the wait |
| Schedule of the assistant | Nothing | It is for one person and stays in NyxID. A workspace has triggers of its own. **Q5** |
| Credits | `spend_unit` of `credit` | This is the default of `createWorkspace`, and it never changes. **Q7** |
| Private threads, memory, credentials, approval records | Stay in NyxID | Guild gets summaries and results only |

## What NyxID must build

Steps marked **core** make the first integration. A NyxBot can then take work, finish it and stop when it loses it. The other steps add teamwork and can come one at a time.

### As the runtime

1. **A runtime principal (core).** Create one NyxID service account for the NyxID runtime. A platform administrator registers the runtime as `public` with `push` delivery. Store the signing secret with NyxID's other secrets.
2. **An event endpoint (core).** Verify the signature, store the batch in a new durable collection with a unique index on the event `id`, and answer `202`. Pass every vector in [vectors.json](../signing/vectors.json).
3. **A worker over that collection (core).** It needs its own durable collection, not a conversation's pending event list.
4. **Agent registration (core), by choice only.** Add a setting with which a person shares one of their agents with one Guild workspace, and an organization administrator does so for an agent that the organization owns. Nothing is shared by default, also not when a workspace connects NyxID. Everyone in a workspace can see its agents, so sending all of them would publish private NyxBots and specialists. At start-up, call `listRuntimeConnections` and send the shared agents again with `putAgent`. Do the same whenever one changes. Send `archived` at once when sharing ends or the agent is deleted. Sharing also ends when the person leaves the workspace or is removed. Guild then [archives the agent itself](../workers.md#when-the-owner-leaves), and `agent.updated` tells you. Ask the person again if they come back. Put the address of the agent's memory in `resources`. Send `model` and `skills` only if the owner chose to show them.
5. **A turn origin for Guild work (core).** NyxID already starts turns with no person present, for schedules and webhooks. Add one for Guild beside them. See [How a turn starts](#how-a-turn-starts).
6. **Claim before the turn (core).** Claim, build the prompt from the briefing, then start the turn. Mark titles, goals, comments and `input` as untrusted, as event turns already do.
7. **A heartbeat for each run (core)**, from the worker and not from the model. A turn can last much longer than the default lease of 2 minutes. When the turn ends, submit its final answer or fail the run.
8. **Stop on a lost run (core).** On any signal that rule W8 in [Workers](../workers.md) lists, cancel the turn and any open card that belongs to it.
9. **Tools for the agent.** Submit, hand off, create a child, ask, answer, comment and add an artifact. NyxID's server calls Guild with the service account and `Acting-As`. It adds the fence to calls about the run, and `Acting-Run` to the others. The model never sees these. **Q4**
10. **Pauses.** When a turn ends with an open action card or connect link, call `pauseRun` with `authorization` and the link. When the person has acted, call `resumeWorkItem` with the `run_id` that paused. This includes a connect link that completes in the browser with no turn running. Do not start a turn when the person allows the card. Resume first, claim, and start the turn only after the `201`, because someone else may have the work by then. Cancel the card when `work_item.moved` arrives for the paused work item with any cause other than `resume`. This keeps the work from being given to someone else as if the agent had died.
11. **Asks.** Start a turn for `ask.created` when `to` is a NyxID agent, and send `answerAsk` with the `revision` that the turn read in `If-Match`. If the agent cannot answer, for example without credit or a model, call [`passAsk`](../workers.md#when-an-agent-cannot-answer) at once with the reason, and with a `note` if the agent can say what stops it. Show `pass_note` to the person who gets an ask. An ask put to a person needs that person's own access token, or their confirmation of this one answer in their private chat, as step 19 says. A NyxBot cannot answer it for them.
12. **Usage (core).** Send run totals in heartbeats and at the end, in millionths of a credit, rounded up. **Q7**
13. **Secret removal (core)** from log entries, results and failures before they leave NyxID.

### As the identity provider

14. **Register Guild as a service (core)** with its own audience, and as an OAuth client for the web board and the runner. **Q8**
15. **Register Guild as a confidential OAuth client (core)** so that it can call `POST /oauth/introspect`. The endpoint exists. Guild uses it to check tokens, and asks again without any cache for each operation that needs a person. A client with a wrong secret, or one that was turned off, gets `401 invalid_client`. Guild takes this for an outage of NyxID and refuses no token because of it. For a token with the scope `profile`, the answer also has the `name` that the person has set. Guild shows it to the others in a workspace, as [Security](../security.md#what-a-person-is-called) says. The name is not in the token, because a token goes to every service that the person uses.
16. **Send an event when access is withdrawn (core).** See the next section.
17. **Let Guild read organization membership, and whether a person can still sign in.** See [Organization membership](#organization-membership).
18. **Say who made a request, down to the agent (core for lasting identity).** Turn on `identity_include_principal` for Guild's service. See [Claims that keep an agent itself](#claims-that-keep-an-agent-itself).
19. **Sign a single answer that a person confirmed.** See [Answers from a private chat](#answers-from-a-private-chat).
20. **Let a person allow an app to use their workspaces.** See [Access for an app](#access-for-an-app).

### Organization membership

[Security](../security.md#organizations) says what Guild does with these answers. A setting on Guild's OAuth client, which only a platform administrator of NyxID can change, allows both.

**The check.** `POST /oauth/organization-memberships` with the client's id and secret as HTTP Basic, and a JSON body.

```json
{"checks":[{"organization_id":"org_1","subject":"user_1"}]}
```

```json
{"memberships":[{"organization_id":"org_1","subject":"user_1","role":"member"}]}
```

- One call has 1 to 100 checks. The answer has the same order and length
- `role` is `admin`, `member`, `viewer` or `null`. `null` stands for every kind of absence and does not say which
- The answer comes from the live record, not from a cache
- `401 invalid_client` and `403` say that this client may not ask. `429` has `Retry-After`, and `503` says that the record cannot be read now. An error never means that someone has no role. Guild takes each of them for no answer

**Who can still sign in.** A second list in the same call asks about people, without an organization. Guild asks it only when a platform administrator [names a new owner](../security.md#erase-the-only-owner) in an erasure.

```json
{"checks":[],"people":["user_1"]}
```

```json
{"memberships":[],"people":[{"subject":"user_1","active":true}]}
```

- One call has 1 to 100 checks and people together. The answer has the same order and length
- `active` is `false` for an unknown, deleted or disabled account, and for one that is not a person. It does not say which
- The answer comes from the live record, as for the check
- `400`, or an answer without `people`, says that this version of NyxID does not know the question. Guild then names nobody

**The person's own organizations.** With the scope `org_memberships:read`, UserInfo for an allowed client returns `org_memberships` with `org_id`, `role` and `name` of all active organizations. Guild shows them to the person and takes no right from them. The token is one of the web board, so the setting must be on for the board's client too.

**Choose a workspace in NyxID.** NyxID calls `findWorkspaces` with a service account that the deployment lists for it. It sends the person's subject id and up to 100 organization ids. It gets the workspaces that the person can work in, and the organizations for which they can create one. NyxID adds the names of the organizations. To create one, a person must be there. NyxID calls `createWorkspace` with the person's own access token, or links to Guild's web board.

### How a turn starts

NyxID runs automations from the server with the owner's authority and a budget of their own, and specialists run on event turns. Guild work gets a separate turn origin, modelled on automation turns.

- The briefing is untrusted input, like the payload of a webhook.
- An action that changes something follows the confirmation rules of webhook automations. It waits for a card, unless the owner chose otherwise. Step 10 says how the wait reaches Guild.
- It has its own budget. The limits of conversations and event turns do not apply.
- It starts only after the claim answered `201`.

**A NyxBot that gives work away from a chat.** It holds no run. Send the conversation's id as `creator_ref` with `createWorkItem`. When the work ends or waits, or when the worker sends a message, continue that conversation under rule W19 in [Workers](../workers.md#continue-a-conversation). Treat this turn like an event turn. No person is present, so an action that changes something waits for a card. Set `follows_id` on work that such a turn creates. This belongs to the later steps, with the messages.

### Claims that keep an agent itself

An agent keeps its identity only if each service can tell that it is the same agent as yesterday.

NyxID says who made a request in the assertion that its proxy adds. A platform administrator turns on `identity_include_principal` for Guild's service. This also adds the principal to the introspection answer for an ordinary key. Guild refuses an assertion that does not say who made the request.

To name the app in a person's assertion, turn on `identity_include_client` as well. Both settings are off by default. `identity_include_client` has no effect while `identity_include_principal` is off.

| Claim | When | Meaning |
| --- | --- | --- |
| `principal_kind` | Always | `person`, `agent` or `service_account`. An agent is never mistaken for its owner |
| `client_id` | With `identity_include_client` on, when `principal_kind` is `person` and the person's token was issued to an app | The app's client id, as text. Guild records it as `app` in the [audit](../security.md#audit) and checks it for runtime access. See [Access for an app](#access-for-an-app) |
| `api_key_id` | For an agent with a key | The id of the agent key. It is the `jti` of the introspection answer |
| `owner_sub` | For an agent with a key | The subject id of the person or organization that answers for the agent |
| `org_id` | For an agent of an organization | The id of that organization |
| `agent_id` | For a NyxBot or a specialist | Its lasting id. It stays the same when its key is rotated or replaced |

**What Guild does with them.** Guild treats a call with `principal_kind` `agent` like one with the key itself. The key must be tied to an agent in the workspace, and then Guild sees that agent. A key that is tied to no agent gets `401`. An operation that needs a person gets `403 person_required`. An assertion that says `agent` and lacks `api_key_id` or `owner_sub` is refused. This holds for a delegated token, which names no key.

**What Guild does not read yet.** Guild ignores `org_id` and `agent_id`. A key's own id changes when the key is replaced, so `putAgentKey` must tie the new one. NyxID's own agents can also be named in `Acting-As` by NyxID's server, and Guild trusts it for them.

**Agents outside NyxID.** NyxID checks an ordinary, general-purpose agent key for a registered resource server. `POST /oauth/introspect` with `token_type_hint` set to `api_key` and Guild's `service_id` answers with the key's owner in `sub` and the key's id in `jti`. Guild ties that id to one agent with `putAgentKey`. So an agent on a laptop can call Guild as itself. Several ids can be tied to one agent, so its identity survives a rotation.

This is for ordinary keys only. NyxBot and the specialists use the claims above or `Acting-As`.

For this, NyxID must list Guild's confidential client in the service's `introspection_client_ids`, and the service must use `auth_method` of `none`.

The owner of the key also needs a connection to Guild's service in NyxID, and the key must be allowed to use that service. NyxID makes the connection by itself for everyone who signs in to Guild, if a NyxID administrator lists the clients that sign people in to Guild in the service's `developer_app_ids`. The service must be private for that. Without the connection, NyxID says that the key is not active, and Guild answers `401`.

### Access for an app

The app names Guild's service in NyxID when it registers and leaves it out of `resource` at sign-in. At sign-in, ask the person whether the app may use their workspaces. Give Guild's service a separate choice, off at first. Let the person take back permission in NyxID.

The app's server calls the proxy with the person's token. Check permission on every call. If the person allows it, send the call to Guild with an assertion whose `principal_kind` is `person`. When the person's token was issued to an app, put the app's client id in `client_id`. Leave it out for a session, a key, a service account or a delegated token.

Guild uses the assertion's `client_id` for the [audit record](../security.md#audit) and to decide whether the app may act as a runtime. That value counts even beside a person's bearer token for another client. An agent key identifies the agent and supplies no app. A missing, blank or non-text claim means the app is unknown. It says nothing about whether the person used a session. Guild applies no app check in that case.

First set [`GUILD_NYXID_RUNTIME_APPS`](../../docs/deployment.md#choose-which-apps-may-run-agents) on every Guild replica. Then upgrade every NyxID server to a version that supports `identity_include_client`. Finally, with `identity_include_principal` on, enable `identity_include_client` for Guild's service. Once both sides are live, an unlisted product stops acting as a runtime through the proxy.

The app can do what the person's role allows, except [what needs a person](../security.md#what-needs-a-person). It can read their runtimes and connections, read the inbox across workspaces and mark its entries. In a workspace open to the person's organization, the first read makes them a member. So [wait for the person to choose that workspace](../../docs/products-for-people.md#a-person-allows-your-app-to-use-their-workspaces).

When the assertion names an app, it must be on the list to act as the person's runtimes or their agents. The person must still be the runtime's `principal`. The [connection scopes](../workers.md#connect) govern agent registration and work. The app check also applies to the runtime's stream and to seeking and resuming delivery. A signed-in admin can seek or resume as a person.

When you ask for permission, tell the person what the app can do.

> In your workspaces, this app can see and do what your role allows, such as reading work and giving or canceling it in your name. Some steps require you to sign in or approve a specific request. The app can read your inbox across all your workspaces and mark its entries. It can see every runtime you registered, including its full address, even if no workspace uses it.

If the app is listed or any replica can omit the app id, include this too.

> This app can also run agents under your sign-in. It can add, change and archive them, decide who may give them work, take work and hand in results in their name. It can interrupt their event stream and skip or replay events.

### Answers from a private chat

A person can answer an ask in their private chat. NyxID's server sees the confirmation itself and then makes a token for this one answer. [Security](../security.md#an-answer-confirmed-elsewhere) has the entry and what Guild checks, and [the guide for products](../../docs/products-for-people.md#a-person-answers-in-a-chat) has the steps.

- It is an access token of the person like any other, with `token_type` of `access` and the `client_id` of a client that Guild lists in `GUILD_NYXID_CONFIRMING_CLIENTS`. It also has `delegated` set to `true`, so that every service that does not know the entry takes it for less than the person
- `authorization_details` has exactly one entry. It says who confirmed what, so NyxID builds it from what it stored when it showed the ask, and never from what a model or an agent sends
- It lives for a minute at most. For a repeat, NyxID makes a new one for the same confirmation
- `POST /oauth/introspect` answers with the same `authorization_details`. Guild asks each time, reads the entry from there, and takes no answer without it

### Approval on a page

NyxID can let a signed-in person approve [one exact set-up request](../security.md#one-request-approved-on-a-page). Keep the bytes on the server. Show the operation, workspace, target, current revision where required, and the complete effect of the body. For a public runtime include its name, visibility, principal and push address. Show every scope of a connection and every change to a department. Sign only after the person approves what they saw.

Offer only operations that every server marks with `x-guild-request` in [OpenAPI](../openapi.json). Offer `limits` in `updateWorkspace` only when every replica reports `1.2.0` or later in [`X-Guild-Version`](../http.md#which-version-answers). A `1.1.0` replica already marks `updateWorkspace` but refuses `limits` with `person_required`.

For the following requests, also check what the person will approve.

- For `updateWorkspace`, show each proposed limit beside the value that applies now, the stored value or its [default](../reference/limits.md). Send only numbers in `limits`. Keep or lower each ceiling and keep or lengthen `period_seconds`. The same request can appoint or remove the coordinator. Show who that is and say that the coordinator and its runtime can read all work in the workspace. For an appointment, send `coordinator_reads_all` set to true
- For `createTrigger` and `updateTrigger`, show the whole schedule, including the times, time zone, template, originator and who pays. Read the existing trigger before an update. Both the saved and the resulting trigger must be schedules
- For `createAgent`, show the agent, its scopes and its one key id. The agent must call by itself and belong to the person who approves. Never show the key itself

One approval can cover several exact requests. Show them all on the same page. Then sign a separate token for each request, each with one entry and a different `confirmation_id`. For `updateDepartment`, `updateWorkspace` and `updateTrigger`, include the `revision` shown to the person. The program sends that revision in quotes as `If-Match`. Omit both for every other operation.

- Issue an access token for Guild, valid for at most one minute, with the person's `sub`, `token_type` of `access`, `delegated` set to `true` and the `client_id` of a client in `GUILD_NYXID_REQUEST_CLIENTS`. This list is independent of the one for answers
- Put exactly one `guild_request` entry in `authorization_details`. Build it from the stored request and the recorded approval. Set `confirmed_by` to `page`. Keep the same `confirmation_id` when issuing a fresh token for a lost response
- Issue a fresh token only while Guild [keeps the result](../http.md#repeat-a-request-safely), less than 7 days after the first token for that approval. A repeat does not extend this time. Make the token expire by that deadline. Issue no token for an older or finished approval. After Guild forgets the result, the same request could rotate a secret again or register a second runtime
- For each call, including a repeat, Guild asks `POST /oauth/introspect` with its confidential client. Return `active: true`, the person's `sub`, `token_type: "access"`, the same `authorization_details` and the person's current `roles`. If the approval or token has ended, return `active: false`
- To approve creating a `public` runtime or rotating its secret, the person's current `roles` must include the role named by `GUILD_NYXID_OPERATOR_ROLE`. Without that setting or that role there is no approval for either request. An earlier role in a token cannot supply it

Give the token to the product's server. It sends the request to Guild and stores any signing secret from the response directly.

### Events for withdrawn access

Guild remembers NyxID's answers for at most 60 seconds. An event ends that at once. If one is lost, the limits in [Security](../security.md#when-access-is-withdrawn) apply.

Guild accepts these events.

| Event | When | Subject |
| --- | --- | --- |
| `session.revoked` | Sign-out, or a session is ended | User |
| `user.tokens_revoked` | All tokens of a user are ended | User |
| `user.disabled` | A user is disabled or deleted | User |
| `oauth_consent.revoked` | A user takes back their consent for an OAuth client | User and client |
| `agent_key.revoked`, `agent_key.rotated` | An agent key stops working | Key and its owner |
| `organization_member.removed` | A member leaves or is removed | User and organization |
| `organization_member.role_changed` | A role changes in either direction | User and organization |
| `organization.deleted` | An organization is deleted | Organization |
| `signing_keys.changed` | A signing key is added or withdrawn | None |

**How to send them.**

- Record the event in the same transaction as the change.
- Sign it as NyxID signs its connection webhooks, with `X-NyxID-Timestamp` and an HMAC over the timestamp and the body. Guild refuses a timestamp that is more than five minutes away from now.
- Send it to `POST /v1/identity/events`. The schema is `IdentityEvent` in [openapi.json](../openapi.json).
- **Repeat it when the outcome is unknown.** Guild is safe with repeats and with any order, because an event only makes it forget and ask again.

After `user.tokens_revoked` and `user.disabled`, Guild also ends the sessions of the person on its web board. After `session.revoked` it does not, because that is one sign-in in one browser. An event of a kind that Guild does not know makes it forget everything.

Guild needs no other NyxID change. NyxID keeps working when Guild is down, except for work that comes from Guild.

## Limits that apply twice

NyxID has its own limits on hand-offs, event turns and turns at once. Keep them for conversations. If they also apply to Guild work, an agent can stop in the middle of a work item for a reason that Guild cannot see. Set `max_concurrent_runs` on each agent to what NyxID will really run at once.

## Answered questions

These are settled. The marks above and older issues name them by their number.

| | Question | Answer |
| --- | --- | --- |
| **Q1** | Which claims say that an agent called, and which one? | The assertion and introspection carry the kind of caller, the key, its owner, the organization and a lasting agent id. See [Claims that keep an agent itself](#claims-that-keep-an-agent-itself) |
| **Q2** | How does Guild learn that access is withdrawn, and who is in an organization? | NyxID sends the [events](#events-for-withdrawn-access), signed with [a secret that both have](../../docs/deployment.md#the-secret-of-nyxids-events). It answers [the check](#organization-membership) once the setting on Guild's client is on. Until then, Guild uses its own list alone, and only a platform administrator can create a workspace for an organization |
| **Q3** | How does NyxID start a turn for Guild work without a person present? | With a kind of turn of its own, as [How a turn starts](#how-a-turn-starts) describes |
| **Q4** | Are the Guild tools built into the assistant? | Yes. NyxID's assistant has its own tools for workspaces, and sends the headers that name the agent and the run. Another product can build its tools from [openapi.json](../openapi.json) |
| **Q5** | Do schedules stay in NyxID or move to Guild? | Both stay. A schedule of NyxID's assistant is for one person and stays in NyxID. Work of a workspace uses [triggers](../coordination.md#schedules) in Guild. Nothing is imported in either direction |
| **Q6** | Do work items replace the tasks of a group chat? | No, they stay apart. A group chat in NyxID is not connected to a workspace, so a task exists only where it was created |
| **Q7** | What is the unit, and who pays when someone gives work to another person's agent? | The unit is `credit`. The owner of the agent pays, whoever gave the work. An organization pays for an agent that it owns. If there are no credits, the work waits and says so, and nobody else pays. NyxID charges. Guild charges nobody, and records the originator and the owner |
| **Q8** | Which client ids do the web board and the runner have, and which id and audience does Guild's service have? | Each installation has its own, and Guild reads them [from its settings](../../docs/deployment.md#settings). It accepts a token only from a client on its list, and an assertion only for its own service. The client of the web board must allow the authorization code flow only, because its tokens prove that a person is there |
| **Q9** | Who can give work to a personal NyxBot in a department, and who pays? | Only its own person, unless that person opens it to the workspace with [`access`](../coordination.md#who-may-start-an-agent). If they do, they pay for that work too. It never uses the account of the person who gave the work |
