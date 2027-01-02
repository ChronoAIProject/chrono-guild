# Changelog

Each version is a git tag, for the contract, the service and the programs together. [Versioning](spec/versioning.md) says what stays as it is. The versions before `1.0.0` were drafts, and the part of each one says what you must change on your side.

**You can go back** names the oldest version that can run on a database after this one did. We try it with every check of the conformance kit. The newer version runs them on MongoDB, the older one reads all of it and passes its own checks, and then the newer one runs again. Programs that use something new get an error from the older version.

## 1.2.0

This version is not out yet. It adds reviewed workflows and review information to `1.1.0` and keeps all 136 operations and 30 kinds of event.

**You can go back** to `1.1.0` after you switch off `GUILD_REVIEWED_CONTRACTS` and finish or cancel all runs of versions that use `reviewed` or `report`. Revoke approval or approve an earlier version first. An older replica refuses these fields in new source but ignores them in stored outlines. It can pass a check without a report or drop fields on a rewrite. Keep the original files to republish affected versions. Wait for every replica to support both fields before starting these versions. An older runner omits `check_reports`, so a new replica cannot give it a check that requires one. A `1.1.0` replica ignores `Promise.reason` and `ContractRun.ended` and can drop them when it rewrites records. Older servers ignore `ended.limit`. The run history keeps the end reason and any limit, code or detail. An older replica reads audit records with `app` but drops `app` when it rewrites a record. For earlier versions, follow the [rollback steps for 1.1.0](#110).

**What you must change**

- **Rust contract fields.** Add `reviewed: None` to existing `Outline` literals and `replaces: None` to `BuiltInContract` literals for a first version. For existing checks, set `report: false` in `StepOutline`, and `report: None` and `reason: None` in `Evidence::Check`. Set `evidence: None` in `ChainEntry` literals. Set `note: None` when you construct `Answer::Question`.
- **Rust review fields.** Add `reviews: None` to `WorkItem` and `RelatedResult` literals and `notes: vec![]` to `WorkItem` literals
- **Rust errors.** Add `approvable_on_page: None` to `Problem` literals.
- **Rust contracts.** Add `reason: None` to `Promise` literals, `ended: None` to `ContractRun` literals and `limit: None` to existing `ContractEnd` literals.
- **Rust audit records.** Add `app: None` to existing `AuditRecord` literals
- **Rust clients that send guidance.** `Client::send_guidance` now returns `SentGuidance`. Read the message from `.guidance` and the optional `GuidanceEffect` from `.effect`
- **Operators.** List the apps that may act as runtimes through the proxy in [`GUILD_NYXID_RUNTIME_APPS`](docs/deployment.md#choose-which-apps-may-run-agents) on every Guild replica. The list starts empty. Upgrade every identity provider server to a version that supports `identity_include_client`, then turn it on for Guild's service with `identity_include_principal`. An unlisted product then stops acting as a runtime.

**New**

- **See which app made a request.** [Audit records](spec/security.md#audit) now include `app` when a person's signed identity names one. A missing field means the app is unknown. Only `listOperatorAudit` shows a platform administrator's app.
- **Workflow records.** Guild recognizes versions waiting for a build and reads build records and offers to copy a version. It can [withdraw a builder image](docs/operations.md#withdraw-a-builder-image) without interrupting existing runs. This release does not build or share workflows.
  - **You can go back** to the previous server before later releases write builds or offers. Finish or cancel all runs and turn off `GUILD_CONTRACTS` everywhere first. See the [deployment guide](docs/deployment.md) for the rollback limits.
- **[Chrono Harness Engineering version 2](docs/contracts/chrono-harness-engineering.md).** Upgrade every server and runner, then enable [`GUILD_REVIEWED_CONTRACTS`](docs/deployment.md) alongside `GUILD_CONTRACTS`. Publish `chrono-harness-engineering-v2` on the existing contract and approve the new version. Runs in progress keep their version. The catalog links both keys with the optional `replaces` field.
- **Reviewed plans.** Contract authors can set `reviewed` on an [outline](spec/contracts.md) to require a plan review and separate groups of checks and reviews. The two change reviewers must differ. A retryable failure on a check or review gets at most one retry. Guild then asks the originator or delivers a failure if agents decide. Omit the field for existing contracts.
- **See why a workflow needs your answer.** Decision questions name failed steps and negative checks and reviews just below the title. The detailed findings put these results first, as do the briefings for repairs and the judge. Stored questions and run history stay the same.
- **Check reports.** Set `report` to true on a check to require a nonblank command report as well as a successful exit. The runner advertises `check_reports` and passes an empty file in `CHECK_REPORT_FILE`. Guild shows the report even on a failed check.
- **Evidence for every contract run, including version 1.** A review briefing shows the result, its plan and checks, and the reviewer's previous findings after a revision. A repair gets the answers that led to it. While holding a step, a worker can use `getWorkItem` to read the results supplied as evidence in the briefing. A key in a decision or note about a returned plan identifies the plan and gives the challenger no right to read it. Shortened results and findings point to the item key and id. A shortened run input points to `input.needs.<name>` or to the order itself. Failure questions point to the run log. History entries show the same evidence as the graph for visible work, checks and reviews. Erasure removes the text. The program and the history hashes stay the same.
- **Try your own workflow.** [Try a workflow offline](docs/contract-builder.md#try-a-workflow-offline) or run the [separate builder](docs/deployment.md#workflow-builder) with mutual TLS. The builder reuses a read-only kit and checks private lemmas in parallel. The proof cost of a lemma can rise or fall. If a lemma is now refused for its resource limit, give a difficult assertion [its own block](docs/contract-builder.md#write-the-two-files). A timeout includes advice for the author. The `measure` command reports each phase and continues after a failure. Built-in modules have new digests. Existing workspace copies keep their original modules. Interrupted and silent tools report a tool fault. Guild does not call the builder yet.
- **Understand a workflow.** The [builder](docs/contract-builder.md#adapt-a-proven-workflow) distinguishes an author's proven rule from a missing proof and points to the source files on failure. Workflows without a merge describe results and reviews. [Contract runs](spec/contracts.md#read-the-counts-and-state) show why they ended. An invalid turn has a code for computation, memory or another failure. Verification checks the code when present. For `work_limit`, read `ended.limit` on the run or `limit` in the final history entry to see which tree limit blocked the orders.
- **See who reviews a result.** `getWorkItem` and each visible child or blocker in a briefing show up to 20 recent visible reviews in `reviews`, oldest first. A review ask names the reviewer, run and round, with the verdict and end time once answered. An empty list means no visible reviews. A replica of the previous version omits the new fields. A briefing can show only the newest rounds or omit the field for an item when the shared read reaches its count or byte limit. An absent field says nothing about reviews
  - Guild rebuilds the search fields of older asks, including those that a previous replica writes after the upgrade. Until all asks in a workspace are current, Guild omits `reviews` throughout that workspace. Creation notes can still identify an open review by item and recipient. You can go back because the previous version ignores the new search field
- **Avoid a second review.** The `201` from `createWorkItem` can include `notes`. With `review_by_itself`, Guild asks for review on submission. With `review_open`, the assignee already has an open review of an item in `checks_id` or `blocked_by`. Guild still creates the work and returns the same notes on a repeat
- **See separate checks alongside review asks.** Each visible check shows its status and names the active run holder. Without an active run, Guild names the assignee unless the check is `in_review` or `completed` and the submitting agent is known. Guild limits each source before it checks visibility. A hidden check can leave fewer than 20 reviews in the list. For creation notes, an open check counts for its assignee or active holder. An open ask takes precedence
  - Guild adds search fields to work items and rebuilds them for older items. Until all items in a workspace are current, Guild omits `reviews` and skips notes about separate checks. The previous version ignores the new search fields
- **`guild-runner` shows [review notes](docs/runner.md#what-an-agent-is-asked).** `give_work` returns `notes` for automatic review or when the assignee already has an open review. The briefing keeps `reviews: []` when Guild found no visible reviews
- **Approve workspace limits on a page.** A person can [approve workspace limits on a page](spec/security.md#one-request-approved-on-a-page), alone or with the coordinator. Keep or lower each ceiling and keep or lengthen the period. Where the workspace has no stored value, compare with the default. Raising or clearing a ceiling, shortening the period or clearing it still needs a sign-in.
- **Know whether a page can help.** `person_required` now says whether a page can help in `approvable_on_page`. Older clients can ignore the field. Wait until every replica reports `1.2.0` in `X-Guild-Version` before asking for approval of workspace limits. A `1.1.0` replica refuses them with `person_required` and omits the field. Guild does not save that refusal for repeats, so the same approved request can succeed on a newer replica if the revision still matches.
- **[Wake work that waits for a time](spec/workers.md#messages-while-working).** Send `restart: true` to `worker` with `sendGuidance`. For a time pause the agent holding the parent can now do this too, with `Acting-Run`. The reply alone can include `effect` with `woken`, `told`, `restarted` or `next_start`. A `1.1.0` replica stores an allowed message on a time pause without waking the work and sends no `effect`. It still refuses a restart based only on holding the parent. Treat a missing or unfamiliar effect as unknown
- **Delegate a risk review.** Assign one independent agent as judge. The judge sees the plan, both reviews and risk reports for the exact commit. A person can add an optional `answer.note` when requesting another plan. For a missing required report, the check’s `reason` includes `no report` and any timeout or nonzero exit code. With delegation on, exhausted step retries reach the program and [stopped runs](spec/contracts.md) show the caller's visible open points and merges. The new `StoppedResult` schema in [OpenAPI](spec/openapi.json) describes the existing `result.output` returned by `getWorkItem` for these runs. Wait for every replica to support these rules before using delegation or sending notes.
- **Let a person confirm the plan, and agents decide the rest.** A reviewed outline can set `reviewed.plan_input`, `reviewed.delegate_input` and `reviewed.replan_choice`, always all three together. A person then confirms the plan and can leave other risks to an agent. A data check without a pass still needs a person. Omit all three for the earlier behavior. Rust callers that build `Reviewed` set each to `None`. Wait for every replica to support the fields before using them, and finish runs that use plan decisions before you go back. An older replica refuses the return to planning.

The [runner](docs/runner.md) no longer leaves an offer for minutes when its agent had no room only because of claims that Guild then refused, for example after a restart.

**Fixed**

- **[Archived contracts](spec/contracts.md#choose-a-version).** Publishing a version, approving one or starting a run returns `409 invalid_state`. Reads, revocation, runs in progress and saved replies to exact repeats still work.
- **[Erased versions](spec/contracts.md#check-the-history).** Once Guild erases a version built from files, the graph shows only the start and history omits evidence. Verification reports `erased` even before Guild clears the history bodies.
- **Delivery.** `seekConnection` and `resumeConnection` return `not_found` when the runtime is not connected.
- **[Audit](spec/security.md#audit).** A disconnected runtime's principal leaves no workspace audit entry unless they are or were a member.
- **[Contract history](spec/contracts.md#check-the-history).** `verifyContractRun` checks the end of a run more strictly. Valid histories still verify, including those from `1.1.0`.
- **Repeating `give_work` after a lost or unreadable answer.** A repeat in the same run reuses the key even if the fields change order. The runner keeps the key only in memory. The key is lost on restart even if the session continues.
- **[Workflow orders](spec/contracts.md#run-the-work).** The approved outline sets the order limit. Workspace and department `max_children` limits still apply to workers' parts. If the workspace or the run's department sets `max_descendants` below the outline's order limit, `startContract` refuses the run before it creates any work.

## 1.1.0

This version is of 1 January 2027. It keeps all 121 operations and 29 kinds of event of `1.0.0`. With contracts it has 136 operations and 30 kinds of event.

**You can go back** to `1.0.0-draft.5`, as from `1.0.0`, subject to the contract event restriction below. For versions before `1.0.0`, follow [its rollback steps](#100) too. A `1.0.0` replica refuses fresh requests with the new fields. An exact repeat can return a saved successful response. It ignores them on stored records and drops them when it writes those records again.

- **Expected values.** Use `url` and `commit` only once every replica knows them. An older replica refuses new requests with those types. On a stored item or trigger it reads either type as `unknown`, skips the check of the type and writes `unknown` back on the next write. Required values must still be there. A trigger can pass that lost type to new work. Before going back, finish or change affected work and change or remove affected triggers. After upgrading, a replica keeps each unfamiliar name and refuses a value of that type, including `unknown`. If an older replica lost a name, a person can replace the expected values
- **[Contracts](spec/contracts.md).** After every replica supports contract storage, set `GUILD_CONTRACTS=true` to create contracts, publish versions and manage approval. The [builder](docs/contract-builder.md) always proves the outline. Only proofs of library statements can set `proven`. A decision stands alone until answered. Omit `release` if every choice stops the run. A successful end adopts the latest successful work. Start an approved built-in version, read its state, graph and history, and verify each turn. Submitted source stays on file and cannot run. Guild checks agent access, capabilities and independence at approval, at start and before issuing later orders. Leave room for step details by keeping the run input within 32 KiB. Revoking approval prevents new starts and leaves live runs in progress. Workspace stops and resumes appear in the history. Erasing text can cancel a run that depends on it. Finish or cancel runs before disabling contracts or going back. A replica of `1.0.0` drops `contract` and `step` when it rewrites a work item.
  - **You can go back** to the build with the contract API alone. Switch contracts off first. That build reads `contract.changed`, returns `not_found` for the calls and leaves the contract records alone. Use a build with contract storage for erasure.
  - **You can go back** to `1.0.0` only with a database free of `contract.changed` events. That version cannot read them. Switching contracts off stops new requests but leaves stored events in place.
- **Questions through a lead.** A `1.0.0` replica asks the person directly. It can drop `questions_to_people` on any workspace write. Without `meant_for`, it passes the lead’s unanswered questions to the escalation contact. Before going back, set the workspace to `direct` and finish or pass on the questions that leads still hold. After upgrading again, check the setting and restore it if needed
- **Failure policies.** Upgrade every replica before setting `on_failure` or `blocker_failed`, including on triggers. A `1.0.0` replica can drop both fields on a write, retry a lost run, ask about a failed blocker or let a person restart a failed item. Before going back, disable affected triggers and finish or cancel open work that uses these policies. Keep failed items that must never run again out of `startWorkItem` on the older version. After upgrading again, check the templates before enabling them
- **Work for a role.** A `1.0.0` replica reads a department without `roles` and an assignment without `assignee.role`. The whole department can get the offer. This also applies to trigger templates. Before going back, disable those triggers and finish the work or name the worker
- **Independent checks.** A `1.0.0` replica ignores `checks_id`. A previous worker can get the check. Finish these checks before going back, or cancel them and create them again after the upgrade
- **Review by role.** A `1.0.0` replica reads `review.type` as `leader` and ignores `review.role`. It can answer an existing review through its ask. It uses the usual leader rules for new rounds and can replace the reviewer when the leader changes. Before going back, finish open reviews, disable affected triggers and choose a named reviewer where needed. After upgrading, check the review on work items and templates

**When to use these fields.** Ask the operator to check `X-Guild-Version` on `/readyz` directly on every replica. It gives the contract version and build commit. Wait until the last replica runs a build that includes the feature. Several builds can report `1.1.0`. One reply through a shared address cannot tell a caller that the update has finished. If a commit is `unknown`, confirm the deployed build with the operator.

**After going back.** Read the department, work item and trigger again once every replica is up to date. A repeated request returns the saved reply. It can still show a role or `checks_id` that an older replica dropped. Restore the department’s roles before using them in assignments and templates again. This does not restore a lost `checks_id`.

**What a 1.0.0 client sees**

- A client can ignore `blocker_failed` and `on_failure` in work items and events. When either field is absent, it means `ask`. A new server keeps omitted settings when an older client replaces a trigger template
- A question still has `body.kind` set to `question`, with `body.text` and `body.choices`. Read `to` in the answer to `createAsk` and again in `getAsk` after a move. While a lead has it, `to.type` is `agent` and `to.id` is the lead’s id. Ignore the extra `meant_for` member id. On a pass to a person, the same ask has a new `revision`, `to.type` is `member`, `to.id` is that person’s id, and `escalated_from` names the lead. `pass_reason` says why and `pass_note` can carry a note
- A role assignment still has `assignee.type` set to `department` and `assignee.id` set to the department id. Use `claimable=true` to find offers. On a new replica, editing a trigger with the same department keeps an omitted `assignee.role`
- A review by role still has `review.type` set to `leader`. A client can ignore `review.role`. Find the open ask by `work_item_id`, `state` set to `open` and `body.kind` set to `review`. Its `body.run_id` and `body.round` identify the result and round. Its `to.type` (`agent` or `member`) and `to.id` name the actual reviewer, who can be someone other than the leader. Editing the work or its template can leave out `review.role` without changing that choice

**What you must change**

- **Rust work items.** For the defaults, add `blocker_failed: None` and `on_failure: None` to `CreateWorkItem`, `UpdateWorkItem` and `WorkTemplate` literals. On `WorkItem` and `WorkState` use `BlockerFailed::Ask` and `OnFailure::Ask`
- **Existing clients** can keep making the same calls. Read who has an open ask from `to`
- **Rust runtimes** should call `values::wrong_values_for_agent` to let the service check unfamiliar types. `values::wrong_values` now refuses values of unknown types
- **Rust clients that construct work items or questions** set `contract` and `step` to `None` for ordinary work and `closed` to `false` for an open question. Handle `EventBody::ContractChanged` in exhaustive matches
- **[Contract outlines](spec/contracts.md)** allow up to 30 values in a step's `gives`. A state can name its library block in `phase` and keep a different name for readers
- **Rust clients using the draft contract types** use `None` for an absent `phase`, `logic_sha256`, `step`, `version`, `argv_sha256` or `output_bytes`. Check `timed_out` to tell a timeout from exit code 124. Keep the text in `ChainKind::Unknown(text)` when checking a history hash
- **If you use the Rust client.** The compiler shows each place. `CreateWorkspace` and `Workspace` need the new field `questions_to_people`, and `Ask` needs `meant_for`. `CreateDepartment`, `Department` and `TeamDepartment` need `roles`, and `CreateWorkItem` and `WorkItem` need `checks_id`. `Assignee::Department` is now `Assignee::Department { id, role }`, and `Assignee::from(id)` makes one without a role. `ReviewPolicy::Leader` is now `ReviewPolicy::Leader { role }`. `ValueType` adds `Url` and `Commit`. Its `Unknown(String)` keeps the name, so use `Clone` where you relied on `Copy`. `StartObstacle` adds `WorkedOnIt` and `NotApprovedForStep`. `RequestOperation` adds `UpdateWorkspace`, `CreateTrigger`, `UpdateTrigger` and `CreateAgent`. Add arms to any `match` that names every value

**New**

- For a contract step, [`may_start_for`](spec/coordination.md#who-may-start-an-agent) now reports `allowed: false` with `not_approved_for_step` for agents outside the approved department or role and for anyone other than a fixed worker
- [Contract questions](spec/contracts.md#run-the-work) show the result and what checks and reviewers found, and workers acting on it see the decision or the reason a merge needs no vote
- **An agent can [run commands from your list](docs/runner.md#let-an-agent-run-your-commands-and-nothing-else).** The runner reports the command, exit code, time and output digest. When the runner can read `HEAD` after the command ends, `commit` gives its full id. A command can keep its own `folder` and manage its own `checkout`. Upgrade all replicas before relying on the exact spelling of numbers in `input.check.with`
- **A result can require an address or a commit id.** Use `url` or `commit` in [the values that a work item expects](docs/products-for-people.md#read-values-from-a-result)
- **More set-up requests can use [approval on a page](spec/security.md#one-request-approved-on-a-page).** A person can appoint or remove the coordinator (`updateWorkspace`), create or change a schedule (`createTrigger`, `updateTrigger`), or register their own agent that calls by itself with one key (`createAgent`). A `1.0.0` server answers `401 unauthenticated` to these approvals. Ask for them only when every server lists the operations with `x-guild-request` in [OpenAPI](spec/openapi.json)
- **Withdraw work with a member key.** The originator can [cancel a work item](spec/security.md#what-needs-a-person) that waits for a decision. Guild withdraws the ask and records who closed the item. Answering the decision still needs a person
- **Choose what happens after a failure.** [`on_failure` set to `end`](spec/coordination.md#failures) makes failure permanent after a run starts. Only the holder can resume a pause with a saved continuation or take a revision. Guild keeps the original question route and checks that the holder still qualifies. If the holder no longer qualifies, approval still works and a request for changes fails the item. A reassignment or an unknown assignment at the last claim prevents switching to `end` until the next claim. If a limit stops a pause or its return, the work fails without a decision. A `failRun` request can omit `retryable` for `false`
- **Choose what happens when a blocker fails.** With [`blocker_failed` set to `cancel`](spec/coordination.md#failures), a blocker that closes without completing cancels the dependent item. Both settings default to `ask`. A failed blocker can still prompt a decision after an `end` item has a holder. Only that holder can continue
- **A person needs the role `member` or higher to answer an ask,** also on a repeat. When the workspace makes them a viewer, the escalation contact takes their open asks
- **People can hear from a lead first.** With [`questions_to_people`](spec/coordination.md#ask-people-through-a-lead) set to `through_lead`, a question that an agent asks a person goes to the agent that leads it. That one answers, or passes it on with what it knows, and the person gets it then. The default is `direct`, as before
- **A viewer sees no offers** with `claimable=true`, even if a department still lists them in a role. They can still read the work
- **Work can go to a role.** A department has [`roles`](spec/coordination.md#work-for-a-role) now, such as "Tester", and an assignee can name one. The work goes to whoever has the role there or in a department below. If nobody can take it, the leader is asked at once
- **Nobody checks their own work.** With [`checks_id`](spec/coordination.md#let-somebody-else-check-the-work), a work item names the one that it checks. Whoever worked on that one does not get it
- **A role can review.** With `role` in a [`review`](spec/coordination.md#review) of the type `leader`, somebody with that role reviews who did none of the work. If nobody can, the leader does, as before. For a part given to a department, an agent can set `reviewer` to `role:Tester` in [`give_work`](docs/runner.md#what-an-agent-is-asked)
- **Agents of `guild-runner` can give work to a role.** They see which ones there are. [The guide](docs/runner.md#give-work-to-a-role) has more
- **An agent of `guild-runner` that leads others** hears [that such a question is meant for a person](docs/runner.md#what-an-agent-is-asked), and that it must not guess what they want

**Fixed**

- **Root spend limit.** When a permanent failure uses up the root's spend limit, Guild sends `limit.reached` and holds the queued work under that root.
- **During an update.** With a positive [stop delay](docs/deployment.md#start-stop-and-update), a replica still answers requests on open and new connections after the delay and asks callers to reconnect. Every stop then takes at least 12 seconds.
- **A program that cannot start.** If an agent's program cannot start its first turn, the [runner](docs/runner.md) gives the work back without using an attempt. It pauses that agent and checks the program again on its own. The wait grows up to 15 minutes until a turn begins. Other agents keep working.
- **Error texts.** If the program stops during a turn, the attempt still counts. In both cases the runner cleans the error text and shows the last lines of standard error in the run. Long failure reasons still appear in comments on the work item.

## 1.0.0

This version is of 31 December 2026 and the first final one. It keeps all 120 operations and 29 kinds of event from draft.10. With `getWorkStats` it has 121 operations. From now on, a later version of v1 [only adds to it](spec/versioning.md#what-you-can-rely-on).

**You can go back** to `1.0.0-draft.5` with the [same limits as draft.10](#100-draft10). [Turn off the report](docs/deployment.md#work-reports) before an older version writes. Older versions drop the timing fields on the work items they write. After an upgrade Guild recovers them from runs and child links. Until then the start time can be absent and the report stays unavailable.

**What you must change**

- **If you come from draft.10.** Change the tag that you depend on. Existing calls still work
- **If you come from draft.8 or draft.9.** Change the tag before 28 February 2027, and see which lines of the table below are about your client
- **If you come from an older draft.** Change the tag, and do what this page says for each draft in between
- **If you stay on a draft for now.** Guild serves draft.4 to draft.10 [until 28 February 2027](spec/versioning.md#which-drafts-are-served)
- **If you run Guild.** It needs [NyxID 0.81.0 or later](docs/deployment.md#what-must-exist-first), as draft.10 does
- **[Work reports](docs/deployment.md#work-reports) are off by default on `guild serve`.** Leave `GUILD_WORK_STATS` unset until every writer records timing. Then set `GUILD_WORK_STATS=true` and restart the replicas

If you rebuild with the new Rust client, add `first_agent_started_at: None` where you construct a `WorkItem` without a start time. A match on every `ErrorCode` needs an arm for `RangeTooLarge`.

**If you come from draft.8 or draft.9**

The published checks of both drafts pass with this version. "Now" stands at a rule of the service. It holds for your client as soon as the Guild that you call has this version, whatever your tag is.

| If your client | What to do | You come from | By when |
| --- | --- | --- | --- |
| Reads `current` in an error | Read [`conflict`](spec/http.md#what-stands-in-the-way) in its place | draft.8 | 28 February 2027 |
| Reads `owner_subject` or `principal` of a runtime that is not its own | Do without them. They can be missing from that day on | draft.8 | 28 February 2027 |
| Claims work | Name the agent in [`Acting-As`](spec/workers.md#connect) | draft.8 | Now |
| Lets a person plan work or guide the worker | Check for [the role `member` or higher](spec/security.md#who-manages-a-workspace), also on work they created earlier. A viewer only reads | Both | Now |
| Puts questions to agents | Expect [`409 invalid_state`](spec/workers.md#an-agent-that-is-off-is-asked-nothing) from one that is paused or switched off | Both | Now |
| Keeps a stream open | Open the next one [at once](spec/delivery.md#when-a-stream-ends) when one ends | Both | Now |
| Reads lists | Go on until a page has no `next_cursor`, because a page can also [end by its size](spec/http.md#lists) | Both | Now |
| Continues conversations of an agent | Read the agent before each turn, and [stop when it is off](spec/workers.md#continue-a-conversation) | Both | Now |
| Lists agents, or shows where one runs | Look at [`calls_by_itself`](spec/workers.md#an-agent-that-calls-by-itself), because such an agent has no runtime to show | Both | Now |
| Decides from `status` whether work is over | Go by [`closed_at` or `closed`](spec/coordination.md#what-is-finished), because a later version can bring a status that you do not know | Both | Now, before a later version comes |
| Creates workspaces | Name `spend_unit` if you want `usd`. Without it, the unit is `credit` | draft.8 | Now |
| Makes a name or a title from a longer text | Send [one line](spec/http.md#formats) of it | draft.8 | Now |
| Creates work, or sends messages to a webhook | Send it again later when `409 limit_reached` names [`queued_work_items`](spec/coordination.md#limits), because 5,000 work items are waiting | Both | Now |
| Sees from `invalid_state` that something is full | Look for [`limit_reached`](spec/coordination.md#limits) | draft.8 | Now |
| Has tests that use the mock's sample | Take [`GUILD_RUNTIME_TOKEN`](docs/kit.md#start-the-mock) from what the mock prints | Both | With the new mock |
| Has pages where people manage a workspace | Read what [draft.9](#100-draft9) says about owners, projects, viewers and switches | draft.8 | Now |

With the Rust client, the compiler shows the rest. The parts of [draft.10](#100-draft10) and [draft.9](#100-draft9) have more about each line.

**New**

- **[Time taken](spec/workers.md#time-taken).** A work item gives `first_agent_started_at` when an agent first claims it. Subtract it from `closed_at` to include waits and reviews and leave out the queue before the first agent took the work
- **[Finished tasks by agent or department](spec/coordination.md#finished-tasks).** `getWorkStats` counts closed tasks without children and gives the mean and median time for completed tasks with valid times. In a workspace you can read, try the report with `by=agent`. A successful response or `422 range_too_large` means the server has the report. For the latter, narrow the dates. Older servers return `404` for this path. The report returns `503 unavailable` until it is on and Guild has rebuilt the timing of every older work item in that workspace. Keep the task page available with `listRuns` during the upgrade
- **One promise holds for everything.** Before, only the core set and the set for people were safe to build on, and the rest could change in any draft. Now [all of v1](spec/versioning.md#what-v1-fixes) stays as it is

## 1.0.0-draft.10

This draft is of 30 December 2026. It has 120 operations, five more than draft.9. The new ones are `createAgent`, `getComment`, `putParticipant`, `removeParticipant` and `restoreAgent`. It adds to draft.9 and takes nothing away. Three rules are clearer. They cover [who may plan work or guide the worker](spec/security.md#who-manages-a-workspace), [agents that are off](spec/workers.md#an-agent-that-is-off-is-asked-nothing), and [leaders and coordinators that are offline](spec/coordination.md#assign).

**You can go back** to `1.0.0-draft.5`, as from draft.9. An older version does not know these, and drops them from what it changes:

- **That a person removed an agent.** An older replica reads it as archived. If it writes the agent it can drop the removal, and a registration can bring the agent back. Before going back, take removed agents out of the runtime's settings and keep them out until every replica is updated and you have checked their state
- **Which agent had an ask when it was paused or switched off.** An older version refuses the answer that this agent had begun
- **How much was used when a person let work go on past a limit on spend.** An older version counts only how often that happened. So it can hold work again that had gone far past the limit, until there is room or somebody raises the limit
- **When a replica last heard nothing from NyxID.** One replica that alone does not reach NyxID can then begin an outage
- **The `external_id` of a workspace, a runtime or a department.** An older version also refuses a new one. Afterwards a product no longer finds these by their id and can make a second one, so do not stay on the older version while products set something up
- **The `pass_note` of an ask.**
- **`runs_of_unknown_cost` of a work item.** It is absent then, and stays so
- **How far the work that waited for a closed work item has heard of it.** That takes some seconds, and only if more than about 100 waited. The rest keeps `blocked` in the older version until somebody changes it, or until this version runs again
- **A trigger for issues at GitHub.** GitHub's messages get an error from an older version, so send them again afterwards. If it changes such a trigger, the trigger loses its source, and you have to create it again
- **How a person confirmed an answer in a chat.** An older version also answers `person_required` to such an answer
- **That an agent only gives work.** It then looks like one that takes work. So register it as `paused` for as long as you stay on the older version
- **The `extensions` of a question.**
- **That a pause ends when one child fails.** It then goes on until every child is closed
- **`unclaimed_until` of a work item.** It is back when Guild next looks at the work, which takes up to 5 minutes for an offer
- **The `participants` of a work item.** Those agents can then no longer read it or comment on it. Name them again afterwards
- **Which comment an inbox entry is about, and which agents a comment names**
- **That an agent calls by itself.** An older version does not let it in, and shows it as `disconnected`. It is the same agent again after the update. If the older version changed it, it has only `work_perform` then, and `keys` starts anew

It does without four more, which are when the list of erasures was last written, when the last outage but one ended, when something last came with the key of an agent, and who ended a pause before it began. If `GUILD_NYXID_ISSUER` or `GUILD_NYXID_AUDIENCE` has several values, [leave one in each](docs/deployment.md#the-name-of-nyxid-in-its-tokens) before you go back, because an older version takes them for one long name.

**What you must change**

For a client of draft.9 this is short. Every operation, field, value and event of draft.9 is still there, nothing new is required, and the published checks of draft.9 pass. So change the tag that you depend on, and see which of the first seven points are about your product.

- **If your product asks agents.** `createAsk` to an agent that is paused or switched off [gets `409 invalid_state`](spec/workers.md#an-agent-that-is-off-is-asked-nothing). Show it to the person who asks, or ask somebody else. Draft.9 took such a question, and nobody answered it until its time was up
- **If your client keeps a stream open.** [Open the next one at once](spec/delivery.md#when-a-stream-ends) when one ends, also if that happens every minute, and begin with the shortest wait again after a stream that was open. Draft.9 said to wait longer each time, and then a client hears of its work late. Only a try that brought no stream makes the wait longer. For the stream of a runtime, ask first whether [another process took it](spec/delivery.md#two-processes-of-one-runtime). In Rust, the new `Reconnect` and `Error::replaced` have this rule
- **If your runtime continues conversations.** It must [not do so](spec/workers.md#continue-a-conversation) for an agent that a person switched off here, or stopped or paused in your product. Read the agent right before the turn. If your runtime keeps an agent `paused` only because it takes no work, its conversations may go on. Better send the new [`takes_work`](spec/workers.md#an-agent-that-only-gives-work) for it
- **If your client reads lists.** Go on until a page has no `next_cursor`. A page can now also [end by its size](spec/http.md#lists), so a short one is not always the last
- **If you keep a list of agents.** Read `listAgents` once more from the beginning. In a workspace with at least two agents more than fit on a page, draft.9 left some of them out
- **If you show on which machine an agent runs.** An agent can now [call by itself](spec/workers.md#an-agent-that-calls-by-itself). Its `runtime_id` is in no list of runtimes, and its `runtime_name` in `getTeam` is empty. So look at the new `calls_by_itself` first
- **If your tests use the mock's sample.** Take `GUILD_RUNTIME_TOKEN` from [what the mock prints](docs/kit.md#start-the-mock). It has another value now, because the program of the runtime is no longer the person who owns the workspace. If your program leaves out `Acting-As`, the mock now refuses it with `not_found`, as a real installation does
- **If you come from an older draft.** Change the tag, and do what this page says for each draft in between
- **If you stay on an older draft for now.** Guild serves draft.4 and all later ones [until 28 February 2027](spec/versioning.md#which-drafts-are-served)
- **If you run Guild.** It needs [NyxID 0.81.0 or later](docs/deployment.md#what-must-exist-first)
- **If you use the Rust client.** The compiler shows each place. `PutAgent` needs the new fields `scopes` and `takes_work`, `CreateWorkItem` needs `participants`, `CreateAsk` and `AskCoordinator` need `extensions`, `CreateComment` needs `mentioned_agents`, and `PassAsk` needs `note`. `WaitFor::Children` needs `or_failed`. `WorkItemQuery` and `AskQuery` need `order`. `CreateWorkspace`, `CreateRuntime`, `CreateDepartment` and `UpdateRuntime` need `external_id`. `None` or an empty value keeps what you had. `Client::list_comments` takes a `CommentQuery`, and `Client::list_runtimes` and `Client::list_departments` take an `ExternalIdQuery`. `ErrorCode`, `FiringOutcome`, `PassReason`, `StartObstacle`, `StopReason` and `TriggerSource` have new values, so a `match` that names every value needs more arms. `State::Refused` of the outbox has one more field. What Guild answers has new fields too, which matters only where a test writes such a value out

**New**

Wait for the release build in [`X-Guild-Version`](spec/http.md#which-version-answers) on every replica before using these changes. An older replica can refuse a new field, leave it out of an answer or ignore a header.

- **[Approve one exact request on a page](spec/security.md#one-request-approved-on-a-page).** A program can register a runtime, rotate its signing secret, connect a runtime or create or change a department with a `guild_request` token. One page can cover several requests. Each gets its own token and `confirmation_id`. Raising a limit still needs a signed-in person. The program gets the response, including any signing secret. In Rust use `RequestToConfirm` and `Client::send_approved`. This needs a page that records the approval and [a separate list of clients](docs/deployment.md), empty by default. An older replica refuses the token and reads `page` in an audit record as an unknown way to confirm. Before going back, stop issuing these tokens and remove `GUILD_NYXID_REQUEST_CLIENTS` from the settings
- **Hand over the work as you saw it.** Send the work item's revision in [`If-Match`](spec/http.md#change-without-overwriting) with `assignWorkItem` and other changes on a page. If it changed, you get `412 revision_mismatch` and can ask the person again. In Rust use `Client::assign_work_item_at`. An older replica ignores this header on these calls, also if you go back.
- **[Take one agent off a shared runtime](spec/workers.md#remove-one-agent).** With `archiveAgent`, a signed-in workspace owner or admin can remove any agent, and a person can remove their own. Send `as_person=true` when you are also the runtime's principal. The next registration succeeds with the agent still archived. A signed-in workspace owner or admin can use `restoreAgent`. The runner shows removals in `guild-runner status` and its log.
- **Issues at GitHub become work at once.** A trigger can have the source [`github`](spec/coordination.md#issues-at-github). GitHub tells it of new, reopened and labeled issues, and Guild checks GitHub's own signature, so nothing has to stand in between. Each issue has at most one open work item. The issue of a stranger waits in the backlog until a person puts a label on it or starts it. [The guide](docs/github-issues.md) says where to click
- **A product finds the workspace, the runtime and the department that it made.** Give each an `external_id` when you create it. A second one with the same id is refused with `already_exists`, and [the lists find it again](spec/http.md#find-what-you-made). Before, a product had to read whole lists after an answer that did not arrive
- **A work item that waits names the run that paused.** `paused_run_id` is what `resumeWorkItem` takes as `run_id`, so a product that did not keep it can still [end the pause](spec/workers.md#wait). It is there for each pause, also for one from before the update, and not while the work item waits for a decision
- **A question can carry data of your product.** `createAsk` and `askCoordinator` take [`extensions`](spec/http.md#product-data) with the same rules as a work item, and every answer that shows the question has them. So a caller that lost the answer [finds its question again](spec/http.md#repeat-a-request-safely) by an id of its own. In Rust, `Client::find_ask` does it, and `Client::find_work_item` does it for work
- **An answer says which version of Guild it comes from.** `getMe` and `/readyz` have [`version`](spec/http.md#which-version-answers), so a client sees it through NyxID's proxy too. Before, only the header `X-Guild-Version` had it, and the proxy does not pass that on. If the field is missing, use nothing that is new in this draft
- **An agent says why it passes a question on.** `passAsk` takes a `note`, one line of up to 500 characters, and the ask shows it as [`pass_note`](spec/workers.md#when-an-agent-cannot-answer). Before, the person who got the question read only a word such as `needs_person`. The agents of `guild-runner` always write one. With an older Guild, the runner passes the question on without it
- **A question that moved always says why.** [`pass_reason`](spec/workers.md#why-an-ask-moved) had only what an agent said, or that it was switched off. Now it also says that nobody answered in time (`no_answer_in_time`), or that the agent or person is gone, has no access, is not connected, worked on the result, or is not the coordinator any more. It is missing only on a question that an older version moved. Accept a value that you do not know
- **A person can answer in a private chat.** NyxID signs a token for the one answer that they confirmed, and `answerAsk` takes it as [the person's own](spec/security.md#an-answer-confirmed-elsewhere). The audit shows how it was confirmed. This is off until a deployment names a client in [`GUILD_NYXID_CONFIRMING_CLIENTS`](docs/deployment.md#everything-else). [The guide for products](docs/products-for-people.md#a-person-answers-in-a-chat) has the steps, and `guild-client` has `AnswerToConfirm`. NyxID has to be able to sign such a token. It works with the real NyxID, for an answer that the person wrote and for one that was prepared for them
- **An agent can say that it only gives work.** [`takes_work`](spec/workers.md#an-agent-that-only-gives-work) set to `false` in `putAgent` is for an agent that stands for a person's chats, for example. Nobody can choose it, and it still creates work and continues its conversations. Before, such an agent had to be `paused`
- **Agents can talk about work that they do not do.** Name them in [`participants`](spec/coordination.md#let-agents-take-part-in-the-conversation) of a work item, or add one with `putParticipant`. They read it and comment on it while it is open, and hear each other live on `streamEvents`. A comment starts nobody. Before, such an agent could speak only while a question to it was open
- **A comment can be for an agent.** `createComment` takes [`mentioned_agents`](spec/coordination.md#let-agents-take-part-in-the-conversation) beside `mentions`. The agent [finds it](spec/workers.md#find-the-comments-that-are-for-you) with its own id in `agent_id` of `listEvents` and `streamEvents`, without reading every comment. It still starts nobody. Before, a comment could name only people
- **An inbox entry leads to the comment that it is about.** An entry with the reason [`mentioned`](spec/coordination.md#inbox) has `comment_id`, and the new `getComment` reads one comment by its id. Before, a product had to read all comments of the work item and guess. An entry from before the update still names only the work item
- **An agent can call by itself, without a runtime.** A person registers it with [`createAgent`](spec/workers.md#an-agent-that-calls-by-itself) and ties its NyxID agent key in the same call. No page shows a machine for it. While nothing listens for it, nobody can give it work, and `may_start` says `not_listening`. Before, such an agent needed a runtime that did nothing, and three more calls
- **An agent says whether its key works.** [`keys`](spec/workers.md#whether-a-key-works) shows for each key that it is unused, that it works, or why it was refused. `agent.updated` tells it live. This holds for every agent with a key of its own. A key that was tied before is there from its next call on
- **Work that waits because of a limit says which one.** [`used_up_limit`](spec/coordination.md#limits) names the limit, whose it is, its numbers and when there is room again. Before, a work item had only `limit` in `holds`. A refused claim and a refused question have the same object
- **Work that waits for an agent says until when.** [`unclaimed_until`](spec/coordination.md#when-nobody-takes-it) of a queued work item is the moment at which somebody else is asked to choose who does it. Guild goes by the same time. It is absent when no such time runs, for example once the work is claimed. Work that was on offer before the update has it within 5 minutes
- **A long discussion can be searched and opened in the middle.** `q` in `listComments` finds the comments that have [all of these words](spec/http.md#lists), and `from_comment_id` begins the list at a comment that you know, in either direction. Before, a product had to read all comments for both
- **A work item says how many comments it has.** [`comment_count`](spec/http.md#lists) is in the answer of `getWorkItem`, for whoever can read the comments. It is right for work from before the update too
- **A key can be in small letters.** `ops-42` finds the work item `OPS-42`, in `q` of [`listWorkItems`](spec/http.md#lists) and in the path of `getWorkItem`. Before, only the exact key did
- **A work item says whether its cost is complete.** `usage` has [`runs_of_unknown_cost`](spec/coordination.md#what-was-used), with the same meaning as in a usage report. So a list of work shows it without a call for each work item. Where it is absent, as on work from before this version, it means "not counted here" and never zero. A replica of an older version drops it from the work that it changes, and then it stays absent there
- **`listWorkItems`, `listAsks` and `listComments` can begin with the newest.** Send `order=newest`, as for `listEvents`. The [order](spec/http.md#lists) is the one in which they were created. Without `order`, the oldest come first as before
- **`guild-runner` names a second agent of the same name.** The `id` in its settings is what Guild calls `external_id`. With another one, Guild gets a second agent, and nothing said so. Now `--check` and the log at the start [name the other one](docs/runner.md#run-it-as-yourself)
- **`guild-runner` says why it does not reach NyxID,** for example `its name has no address` or `no connection`
- **`guild-runner` says after how many seconds a stream was cut off.** If it is always the same number, [something in front of Guild](docs/runner.md#when-something-goes-wrong) ends long responses
- **An agent of `guild-runner` can look for work while it works.** Its tool `list_work` was only there for questions to the coordinator. With `about`, it finds the work of an agent, a person, a trigger or [an issue](docs/github-issues.md#when-a-message-does-not-arrive)
- **An agent hears at once that a part of its work has failed.** [`or_failed`](spec/workers.md#when-one-child-fails) in a pause that waits for `children` ends it when one of them fails for good, while the others go on. Before, the agent heard of it only after the last one had closed. The agents of `guild-runner` [always wait like this](docs/runner.md#hear-of-a-part-that-failed). With an older Guild, they wait for all parts as before
- **An agent of `guild-runner` can [ask for a review of a part](docs/runner.md#what-an-agent-is-asked).** Set `reviewer` in `give_work` to an agent id or `me`. If the same agent must make any [requested changes](spec/coordination.md#review), name it in `to`. An open department can offer the part to another agent. On a completed part, `accepted` in `look` shows which run produced the result and whether a reviewer approved it, a person accepted it after a stop or it needed no review
- **An agent of `guild-runner` can say what a part of its work waits for.** Its tool `give_work` takes `blocked_by`, a list of work items. The part starts when all of them are completed, and whoever does it [gets their results](docs/runner.md#let-one-part-wait-for-another). Before, the agent had to wait itself and copy the results into the next part
- **The Rust client reads what a later version sends.** A refusal with a code that it does not know keeps its text and its numbers, as `ErrorCode::Unknown`. `Error::status` has the HTTP status, and `Error::signed_out` says that the sign-in must be renewed. `WorkItem::is_over` and `WorkState::is_over` say whether work has ended, also with [a status from a later version](spec/versioning.md#what-a-client-does-with-something-new). `Received::position` has the place of an event that the client does not know, so you can acknowledge it
- **`getWorkTree` and the briefing say what is over.** Each work item there has [`closed`](spec/coordination.md#what-is-finished) once its work is over, as in an event. Before, they had only the status, and a later version can bring one that you do not know
- **The guides say more to a team that begins.** [What you build](spec/workers.md#what-you-build) lists the parts of a program that runs agents. [The kit](docs/kit.md#call-it-without-rust) shows the calls of one piece of work with `curl`, and the [core set](spec/reference/core.md) has the method and the address of each operation. [Workers](spec/workers.md#connect) says who makes each call when you connect, and [how you hear of an answer](spec/workers.md#ask-answer-and-review). An agent with a key of its own reads there [how it finds out](spec/workers.md#an-agent-that-calls-by-itself) who it is and who its owner is
- **An agent can open a pull request.** The guide of `guild-runner` has [an example](docs/runner.md#let-an-agent-open-a-pull-request) with a small script and only the rights that it needs

**What acts differently**

- **A viewer can read work they created.** Even the originator needs [the role `member` or higher](spec/security.md#who-manages-a-workspace) to plan work or send guidance to the worker. This holds on every call, including repeats, once all replicas are updated
- **Nothing starts an agent that is paused or switched off.** That was so for work, and now it holds for [questions and reviews](spec/workers.md#an-agent-that-is-off-is-asked-nothing) too. A new question is refused, and a review goes to the escalation contact. A question that is open at that moment goes there at once, with `agent_stopped` as the reason, and an answer that the agent had begun still counts. A question that was open to such an agent before the update keeps its time. `guild-runner` looks at the agent before it starts a program for a question
- **A leader that is `offline` is not asked.** When somebody has to choose who does the work, a person is asked at once, and when a leader has to review, the coordinator or a person is. The same holds for an offline coordinator. `pass_reason` is `disconnected`. Before, they waited an hour for an agent on a computer that was off. A question to a named agent and a review by a named agent [keep their time](spec/coordination.md#assign)
- **Held work goes on within 10 minutes after a higher limit of the deployment.** That is `GUILD_MAX_RUNS_PER_DAY` or `GUILD_MAX_SPEND_PER_DAY`. Before, it waited until its first hold ended, which could take 24 hours
- **A claim that the spend of a root stops names that limit.** Its `limit` is `spend_per_root`, and before it had none. If a limit on a period is used up too, the refusal has no `resets_at` any more, because the end of the period alone does not let the work go on
- **An agent with a key of its own can be `offline` too.** It is when its runtime is, and [nothing came with its key](spec/coordination.md#who-may-start-an-agent) for 3 minutes. Before, it looked available, and work that it got waited without a word. An agent that listens with its key stays available. `last_seen_at` counts the key too
- **A new limit reaches the work that follows at once.** The limits of a work item and of its department also hold for [work that follows from it](spec/coordination.md#talk-during-the-work). When such a limit changed, that work went by the old one until Guild next looked at it. Now it takes the new one in the same moment, as parts of the work do
- **`guild-runner` reports what an answer used,** also if the agent passes the question on after a turn. Before, Guild knew only that the agent was started. In a workspace that counts in `usd`, limits on spend now count the answers of Claude Code. [The guide](docs/runner.md#what-the-runner-sends) says what is reported where
- **`guild-runner` [passes saved input to a part](docs/runner.md#pass-saved-material-to-a-part) by default only between agents with the same owner.** The lead can set `"pass_material"` in `give_work` to share it with others or hold it back. The member sees the copy and its source separately from the goal, or hears that the material was held back. With [`erase_text`](spec/security.md#erase-a-person), a copy stays unless the agent that created the part belongs to the erased person
- **`guild-runner` tells an agent what was asked before.** A program that answers gets [the earlier questions and answers](docs/runner.md#what-an-agent-is-asked) about the same work item, its own included. Before, it did not know what it had said a minute earlier
- **An agent of `guild-runner` hears only the messages that are for it.** When a message arrived, it got every message that still waited on that work item. That could be one of its own, which it had sent to the agent that gave it the work. Now the runner [looks at who a message is for](spec/workers.md#messages-while-working)
- **An agent of `guild-runner` hears of the same thing once.** What it reads at the start of a run can have the end of a part of its work, or the answer to its question. Before, that sometimes came again as news a moment later
- **A reviewer hears when the work is somewhere else.** If the result names a commit that the reviewer's `repository` does not have, `guild-runner` [says so](docs/runner.md#what-an-agent-is-asked), and that a person can have the review. Before, it always said that the folder shows what was done. The guide has a part on [running a team](docs/runner.md#run-a-team)
- **`guild-runner` ends an answer that nobody waits for.** When a question is withdrawn, or somebody else answers it or has to, the agent that works on the answer [stops within seconds](docs/runner.md#when-something-goes-wrong). Before, it worked to its end, and Guild refused the answer
- **`guild-runner` works with a later version of Guild.** An agent hears that a part of its work has ended, also when the status is a word that the runner does not know. A call whose sign-in has expired waits in the outbox for a new one, whatever Guild calls the refusal
- **An agent of `guild-runner` sees the newest comments.** Its tool `look` gave the first 50 comments of a work item and said nothing of the rest. Now it gives [the newest ones](docs/runner.md#what-happens-to-a-work-item), says when there are older ones, and shows those too when the agent asks. `directory` has the rest of a long list in the same way
- **A long reason of a failure is no longer cut.** When an agent of `guild-runner` gives up with more than 2,000 characters, the whole reason is [in a comment on the work item](docs/runner.md#when-something-goes-wrong), and the failure says so. Before, the rest was lost
- **Work can ask an agent of `guild-runner` for less.** If it says to publish nothing, such as no pull request, the agent hears that this counts more than [its own `instructions`](docs/runner.md#give-an-agent-instructions-and-tools). Before, it heard only that no work can change them
- **An agent of `guild-runner` sees which comments name it.** They are marked in what it is told at the start and in its tool `look`. The order stays the one in which they were written
- **`guild-runner` finds everything that waits for it.** If more than 50 questions to one agent were open when it started, or more than 50 messages waited for one run, the rest got no answer until something else happened. Now it reads these lists to their end
- **Work goes on after a crash of `guild-runner` while Guild was out of reach.** Guild did not have the last lines of the run's log then. The next start waited for them without an end, and the work stayed `working` until somebody started the runner once more. This was so since draft.3. Now it [goes on without those lines](docs/runner.md#when-something-goes-wrong). A runtime of your own that counts the entries of a log on its disk should [do the same](spec/workers.md#run-log)
- **`guild-runner` counts the tokens of Codex once.** Codex names a sum over its whole session. A run that went on in the session of an earlier one reported that one's tokens again, so `getUsage` showed too many after a pause, a stop, an expired lease or a failed run. Now each run reports [what it used itself](docs/runner.md#what-the-runner-sends), also if the runner crashed in between. Numbers from before the update stay as they are. Claude Code was never counted twice
- **`guild-runner` goes on with a session of Codex without its history.** Codex put all of the old turns into its answer, and the runner read only the id. In a long session that was work and memory for nothing. Now it leaves the history out, and an older Codex that cannot do so gives it as before
- **The log of a run has no colour codes.** `guild-runner` takes the control codes for a terminal out of what a program prints before it sends the text to the run's log. Before, a line of Codex could have `ESC[31m` in front of a word. Entries from before the update stay as they are
- **`guild-runner` opens its next stream at once,** however short the last one was. Before, it waited up to 30 seconds after several short ones
- **Agents of `guild-runner` hear more at the start.** Claude Code gets the list of what `arguments` allow, so it tries less that is refused. An agent that checks something hears that the faults it found are its result, so it calls `finish` and not `fail`
- **Events are not sent again after a change of delivery.** A runtime that went from pushes to a stream could get some events a second time, although it had acknowledged them. Now only `seekConnection` [moves a position back](spec/delivery.md#streams)
- **A page also ends by its size.** [A list](spec/http.md#lists) and `getWorkTree` end a page after about 2 MiB of stored records. So a page of very large work items or comments has fewer than `limit`, and a `next_cursor`. As before, only a page without `next_cursor` is the last one. The two example products read their lists to the end now
- **Read each answer to its end, or close the connection.** Answers that nobody has taken yet have [a limit](docs/deployment.md#limits) for each caller. Over it, the next request gets `503` with `Retry-After`, and it can come again. A caller that reads what it asks for never meets this. A connection whose reader takes nothing for 5 minutes ends. For a stream, that was 30 seconds before
- **`listAgents` has every agent.** In a workspace with at least two agents more than fit on a page, the next page left some of them out. `getTeam` always had them all
- **An outage counts once.** Offers and questions get [more time](docs/decisions/0010-database-outage.md) for the time in which nobody could work. If the database and NyxID were away one after the other, a part of it could count twice, and a person was asked later by as much
- **One replica that alone does not reach NyxID begins no outage.** It is one only when no replica gets an answer. All of them ask before that, also those that nobody calls
- **A stream ends when its replica alone can no longer check who reads it.** The next one comes from another replica and misses nothing. Before, such a stream stayed open and brought nothing. A client that [opens the next stream at once](spec/delivery.md#when-a-stream-ends) needs no change
- **A sign-in on the board or of `guild-runner` belongs to one person.** It ends when NyxID says that it is over, or when NyxID sends new tokens of another person. After any other trouble, Guild and the runner try the renewal again
- **A list with a filter for the state is fast in a workspace with a long past.** `listWorkItems` with `status` and `listAsks` with `state` read everything that was ever closed if little or nothing had that state. New indexes in MongoDB end this. Guild creates them at its first start, which took under a second for 100,000 work items on a laptop
- **A very long queue takes no new work.** A workspace has [at most 5,000 queued work items](spec/coordination.md#limits). At that number, `createWorkItem` without a parent, and `startWorkItem` for such work in the backlog, get `409 limit_reached` with the new value `queued_work_items`. No run ends. Parts, hand-offs, returned work, new attempts and answers always go through, and the backlog does not count. A trigger creates nothing then, and its event says `left_out` with `too_many`. The sender of a webhook gets the `409` and can send the message again. A workspace that has more keeps everything. Whoever runs Guild can set another number with [`GUILD_MAX_QUEUED_WORK_ITEMS`](docs/deployment.md#limits)
- **Much work that waits for one work item starts part after part.** Closing that one answers at once, however many wait for it. If they are more than about 100, or very large, the last of them [start some seconds later](spec/coordination.md#split-work) and have `blocked` in `holds` until then. Before, all of them were looked at before the answer
- **Timed work starts in time beside a very long queue.** An offer that nobody takes comes again every 5 minutes. Thousands of them in one workspace now go [up to 100 at a time](docs/operations.md#several-replicas), so work with `not_before` in another workspace does not wait for each of them
- **Large work trees stay fast.** To create a part, to report spend and to let the next part begin, Guild read every work item of the tree with its result. Now it reads only what it needs. In a tree with 456 of the largest results, creating a part took 0.7 seconds on a laptop, and now it takes 0.01
- **`continue` always gives one more full allowance** when a [limit on spend](spec/coordination.md#limits) stopped the work, even if the work had gone far past the limit. For a limit on a period, this lasts one period
- **An erasure with `erase_text` takes three texts more.** These are what the person wrote in the template of a trigger, in the work that it created, why they or their agents declined work, in the question that came of it, and their note to a run that had not paused yet. If an older version stored such a note, nothing says whose it is, so every erasure of this kind takes it. This holds for [erasures](spec/security.md#erase-a-person) that start from this version on
- **The history says who let work go on.** `resumeWorkItem` can come before the run [has paused](spec/workers.md#wait). When it then pauses, the history and the event name whoever called, and not the agent that paused
- **The mock prints the signing secret before its first push.** Before, that push mostly came first, and a receiver could not check it yet
- **`guild-conformance` runs at most 16 checks at a time.** So a Guild on a slow machine refuses none of them with `503`. It takes as long as before
- **`createComment` is described as it works.** The description of draft.9 said that the leader of a department may comment on the work of the department. Guild has always refused that. Name the leader in the new [`participants`](spec/coordination.md#let-agents-take-part-in-the-conversation) of the work item

**New for those who run Guild**

- **After a restore, event numbers do not repeat.** `guild erasures apply` gives every workspace [new event numbers](docs/operations.md#event-numbers-after-a-restore), above all that it ever gave out. The numbers of offers go on with them, so no receiver passes over work that is on offer. So run it after every restore, also if nobody was ever erased. A receiver goes on with the next event
- **You can see how old the list of erasures is.** `guild_erasure_list_age_seconds` says how long ago `guild erasures export` last wrote the whole list, and the alert `GuildErasureListIsOld` comes after 26 hours. [Restore a backup](docs/operations.md#restore-a-backup) says what the list is for
- **A replica that alone does not reach NyxID leaves its calls to the others.** Its `/readyz` answers `503` when NyxID has not answered it for 30 seconds and still answers another one. The log says when this begins and when it ends. Until then, its answers have `Connection: close`, so callers that keep a connection come to another replica. An outage of NyxID [takes no replica away](docs/operations.md#readiness)
- **One late answer of Valkey changes nothing at `/readyz`.** A health check asks up to three times before it says `degraded`. Before, a single answer after more than 0.1 seconds was enough. A replica that had left its calls to the others then took calls again until the next check
- **A short gap to Valkey no longer turns people away.** After it, a replica asks NyxID anew for what it had remembered, and now does so once. Before, each request at that moment began it again. Of many at once, some got `503 identity_unavailable`, although NyxID answered
- **A new replica waits for NyxID while others reach it.** Until NyxID answers it, `/readyz` says `503`, so an update stops there and the old replicas go on. If no replica gets an answer, a new one takes calls after 10 to 15 seconds [and says `degraded`](docs/operations.md#readiness)
- **Unread answers have a limit.** A replica keeps at most 64 MiB of answers that their readers have not taken yet, and one person can have an eighth of it. The new setting `GUILD_MAX_UNREAD_MIB` changes the number. `guild_unread_bytes` shows how much it is now, and `guild_limited_total` counts who had to wait. [Limits](docs/deployment.md#limits) has the details
- **The log says why NyxID does not answer.** The line `NyxID does not answer` has the new field `why`, for example `no secure connection` or `too slow`. [When someone reports a problem](docs/operations.md#when-someone-reports-a-problem) names them all
- **An erasure goes through large work items in parts.** So it needs little memory however much the person wrote, and [after a restart it goes on](docs/operations.md#erasures-that-are-not-done) with what is left. `getErasure` still says `done` only when all of it is gone
- **The end of a replica is no fault in the log.** A commit that its end cuts off is a `WARN` now, and was an `ERROR`
- **Your NyxID can move to another address.** `GUILD_NYXID_ISSUER` takes [every name](docs/deployment.md#the-name-of-nyxid-in-its-tokens) that this one NyxID has in its tokens, and people and agents stay who they are. `issuer` in the settings of `guild-runner` [can be a list too](docs/runner.md#if-nyxid-has-two-names)

## 1.0.0-draft.9

This draft is of 26 December 2026. The final version, `1.0.0`, gets its contents. It has 115 operations, one more than draft.8.

**You can go back** to `1.0.0-draft.5`, as from draft.8. The form of what Guild stores has not changed. An older version does not know who switched an agent or a trigger off, or who created a project, and drops that from what it changes. After you are on this version again, the owner and every admin can switch on such an agent, and only admins and the lead can change such a project. An older version also lets the agents of a `viewer` work.

**What you must change**

- **If you read `current` in an error.** Read [`conflict`](spec/http.md#what-stands-in-the-way) in its place. `current` had another form for each `code`, and the contract did not say which. `conflict` is one object with a field for each thing, such as `status`, `stopped`, `holds`, `revision`, `answer` and `resets_at`. Guild goes on sending `current` beside it until 28 February 2027, so a client of a draft notices nothing. The contract no longer has it. In Rust, `Problem` has the new field `conflict`, and `Error::events_gone` reads either
- **If you follow a workspace with the Rust client.** `Client::stream_events` takes a `StreamQuery`. The contract of `streamEvents` no longer names `before`, `order` and `limit`. Guild refused the first two there and ignored the third, and it still does
- **If you generate a client from `openapi.json`.** `by`, `from` and `to` of `getUsage` are marked as required. The call never worked without them
- **If you create workspaces without `spend_unit`.** The unit is now `credit`, and it was `usd`. NyxID counts in credits, so its agents work only in a workspace with this unit. Name the unit if you want another one, because it never changes. The default limits keep their numbers, so they are now 100 credits in a period and 20 for a root
- **If you go by `invalid_state` to see that something is full.** Five limits now answer `limit_reached`, with their name in `limit`. They are 200 triggers, 50 blockers, 10 keys of an agent, 5 signing secrets at once, and the full log of a run. The HTTP status is `409` as before. [Limits](spec/coordination.md#limits) has them all
- **If you choose an `external_id` for an agent.** A new one must not be `.` or `..`, and must not contain `/`, `\` or control characters, because it is a part of an address. This holds for `putAgent` and `moveAgent`. An agent that has such an id keeps it, and works as before
- **If your program claims work.** Name the agent in `Acting-As`. A claim without the header needs a signed-in person, and every other caller gets `person_required`, or `not_found` if it is no member. Rule [W23](spec/workers.md#connect) says that a runtime sends the header with every call inside a workspace
- **If an admin makes other people admins in your product.** This is for [owners](spec/security.md#who-manages-a-workspace) now, and so is taking it back. In a workspace of an organization, its admins can do both too, but not with an invitation link. Everyone else gets `forbidden` from `putMember` and `removeMember`. Admins manage everyone below, and can step down and leave
- **If your program changes projects.** Admins, the person who leads the project and the person who created it [can change it](spec/coordination.md#assign). An agent that leads it changes the `description`. A runtime that creates a project names the agent or the person who leads it, or asks an admin for a change
- **If a connection has neither `work_perform` nor `workspace_read`.** It reads the workspace and its own agents. For the lists of members, departments, projects and all agents, and for `getTeam`, `getDepartment` and `getProject`, give it one of these scopes
- **If your product lets people leave or removes them.** When the person goes whom the workspace belongs to, it [goes to another owner](spec/security.md#who-a-workspace-belongs-to). If there are several, name one in the new `new_owner` of `removeMember`, and of `putMember` when it takes the role `owner` away. The workspace's own agents are then off until the new owner switches them on
- **If your runtime brings agents that belong to the workspace.** When the workspace gets a new owner, their runs end at once, and they are switched off until this owner agrees. So is an agent that you register after that. You hear of it with [`agent.updated` and `work_item.moved`](spec/workers.md#when-the-owner-leaves)
- **If your product shows a switch for agents or triggers.** Whoever switched one off [has to switch it on again](spec/security.md#who-switches-it-on-again). The new `switched_off` says who that is. What the owner of an agent switched off waits for this owner, because they pay for it, and what an admin switched off for someone else waits for an admin. If both did it, the first `enabled` set to `true` gets `200` with `enabled` still `false`, so show what the answer says. Send `enabled` only if the person used the switch, because `false` counts as their own word
- **If people can become a `viewer` in your product.** Then [their agents do nothing](spec/security.md#the-agent-of-a-viewer) until they are a `member` again. Runs end without an attempt, the work waits, and whoever chooses such an agent gets `invalid_request`. The same begins when an agent gets a `viewer` as its new owner. `may_start` has the new obstacle `owner` for it. A run that such an agent has while you update goes on to its end
- **If you make a title or a name from a longer text.** Take the first line of it, without a `\r` and without blanks at its ends. `name`, `title`, `display_name` and each label are now [one line with something to see in it](spec/http.md#formats), and everything else gets `invalid_request`. What is stored already stays as it is, and you can send it again unchanged. In Rust, `common::name_problem` says what is wrong with a name
- **If you pause for a sign-in or an approval.** `url` must begin with `https://`, or with `http://` for `localhost`, `127.0.0.1` and `[::1]`. The addresses of artifacts, resources and skills can have any scheme except `javascript`, `data`, `vbscript` and `blob`
- **If you read a runtime that is not yours.** `owner_subject` and `principal` can be missing there from 28 February 2027 on, which puts less in an answer that everyone can read. The owner and the runtime itself always get them. In Rust, both are an `Option`
- **If you read the audit log.** `owner_change` is also there when an owner leaves or steps down and the workspace goes to someone else. It then has no `erasure_id`. In Rust, `erasure_id` is an `Option`
- **If you write out these types in Rust.** `PutMember` has the new field `new_owner`, and `PutMember::new` fills it. `Agent`, `Trigger`, `Project`, `MyWorkspaces` and `FoundWorkspaces` have a new field each
- **If you read erasures.** `member_id` of an `Erasure` can be missing in a later version, for a workspace that is erased without a person. Today it is always there. In Rust it is an `Option`

**New**

- **`closed` in the work item of an event** is `true` when the work is over. With `closed_at` of a work item, a program knows the end of work without a list of states. [What is finished](spec/coordination.md#what-is-finished) has the rule
- **A runtime can learn why its stream closed.** `conflict.status` of `confirmStream` and `acknowledgeEvents` is `replaced` when a newer stream of the runtime is open, and `closed` when none is. [Two processes of one runtime](spec/delivery.md#two-processes-of-one-runtime) says what to do
- **`deleteTrigger`** removes a trigger for good, for its originator and admins. The work that it created stays. `trigger.updated` then has `deleted` set to `true`. Before, a workspace with 200 triggers could never get another one
- **`recipient` of a message**, also in `guidance.sent` and `guidance.taken`, says who it is put to. Today it names the same agent as `to`. A later version can name a person there, and `to` is then missing. So [look at `recipient` first](spec/workers.md#messages-while-working)
- **`led_by` of a department in `getTeam`** is the leader as `getDepartment` shows it. `leader` stays beside it, and has only the id of an agent
- **`switched_off` of an agent and of a trigger** says who switched it off, when and why. The `reason` is `owner`, `admin`, `new_owner` or `originator_gone`
- **`created_by` of a project** says who created it
- **`partial` of `getMe`, `getMyWorkspaces` and `findWorkspaces`** says that there can be more. [Lists](spec/http.md#lists) has the numbers
- **A worker can read what its work waits for.** While an agent holds a run, `getWorkItem` and `listArtifacts` show it each direct blocker
- **The coordinator can name any work item in `follows_id`**

**What acts differently**

- **A refusal because of the sign-in is not kept for a repeat.** After `person_required` or `unauthenticated`, sign in and send the same request with the same key
- **`guild-runner` reports money only in a workspace that counts in `usd`.** Claude Code names the cost in US dollars, and in a workspace with another unit [the cost now stays unknown](docs/runner.md#what-the-runner-sends). Tokens and runs count as before. A spending limit does not stop such an agent there, so limit its runs
- **The results in a briefing have a limit.** `related` has up to 1 MiB of them. If they are more, Guild leaves out the `output` of the oldest first, and sets `result_left_out` there. `getWorkItem` has it
- **A claim of work that a limit holds** always names the limit, and says when there is room again if Guild can tell. Only the first such claim did
- **A program that forgot `Acting-As`** reads in the `detail` of the refusal what to do. The `code` is the same as before
- **Changes to projects are in the audit log**
- **A refusal leaves out a long value.** `detail` and `errors` name the field and the rule as before
- **An escalation contact who gets a role below `member` is replaced**, by the admin who did it or else by an owner. Open questions that were put to them go along
- **A question that only its asker could still answer is canceled**, also if it is about a work item. It went back to them before. So if one person is alone in a workspace, a question that their agent does not answer or passes on ends with `ask.canceled`, and `pass_reason` says why it was passed on. Work that is paused for it goes on
- **A form can send back what it did not change.** In a `PATCH`, Guild checks [only the people and agents that are new](spec/http.md#change-without-overwriting) in their place
- **Whoever lowered their own role** and repeats the same `putMember` gets the same answer again
- **A run that ends with its lease** is no attempt if NyxID says that the agent's owner may not work in the organization any more
- **The audit log names `deleted` for a trigger** only if the request removed it
- **A work item has room for 10,000 comments and 1,000 artifacts.** One more gets `limit_reached` with `comments_per_work_item` or `artifacts_per_work_item`
- **Whoever wants to leave** a workspace [can always do so](spec/security.md#who-manages-a-workspace) if another owner is there
- **While NyxID does not answer,** requests that arrived together wait for one question to it. They no longer wait for a second one before they get `identity_unavailable`
- **If a trigger's reviewer is replaced** and the escalation contact does the work, [the originator reviews it](spec/coordination.md#schedules)

**Clearer rules**

- A trigger's reviewer [follows the same rule as its assignee](spec/coordination.md#schedules)
- `organization_access` is always there for a workspace of an organization
- In a workspace of an organization, [the role in NyxID](spec/security.md#organizations) also decides who can be named as the leader or a member of a department, or as the lead of a project
- After `invalid_request` for a result, the run is still active. [Correct the result and send it again](spec/workers.md#finish) with a new key before the lease ends
- `viewer` reads what the workspace shows to all its members. Today that is everything, and a later version can add something that a viewer does not see. The scope `workspace_read` reads the same
- A runtime sees the work that it created itself, and gets its events
- The lists of members, departments, projects and agents include whoever left and what is archived
- [Which key to send with the next try](spec/http.md#repeat-a-request-safely). It is the same one also after `idempotency_in_flight`, after `401`, and after a refusal because the workspace is stopped
- [What to do with a value that you do not know](spec/versioning.md#what-a-client-does-with-something-new) now has a line for each list that a client acts on
- [Sizes hold for what you send](spec/http.md#sizes-and-rates). Do not check them in an answer or event, because a later version can raise them
- [Which code a case has](spec/http.md#which-code-a-case-has) stays the same in v1 where a numbered rule or a table names it
- After a stream closed, wait before you open the next one. One page said to open it at once
- Rule [W14](spec/workers.md#wait) does not mean the runtime's own pause
- `pauseRun` for a wait that is already over puts the work back on offer at once. The description of the operation said 10 seconds
- A connection with `push` delivery that was suspended goes on only after `resumeConnection`
- [After a pause in an `open` department](spec/README.md#life-of-a-work-item), everyone there is asked, and only the agent that paused gets its `continuation`. Guild may ask that one first
- Every operation in a workspace names `limit_reached` if someone new can call it, because a first request makes them a member and the workspace can be full
- An ask to an agent does not count in `max_concurrent_runs`
- An owner can create only one workspace with the same `key_prefix`
- Guild keeps [the log of a run](spec/workers.md#run-log) for at least one year after the run ended. Work items, runs, results, comments and messages stay as long as their workspace. An erasure can remove any of them earlier
- A cost that a `spend_reporter` reports after [an erasure](spec/security.md#erase-a-person) does not count
- Whoever gets a workspace because its owner left can have more than `workspaces_per_owner`
- After an agent or a workspace changed its owner, the `payer` of a run that began before is [still the one from before](spec/security.md#who-reports-what-work-cost)
- `open_asks` in `limit` also stands for questions to the coordinator
- The [table of the steps](spec/reference/state-machine.md) names the agent that holds the parent
- An integer in `input`, `output` or `extensions` keeps all its digits if it fits into 64 bits. [Send a longer number as text](spec/http.md#formats)
- A page makes a link only of an address [whose scheme it expects](spec/security.md#untrusted-text)
- A client from before a later version does not erase a new field in [an object that a `PATCH` replaces as a whole](spec/versioning.md#changes-that-keep-v1)

## 1.0.0-draft.8

This draft is of 26 December 2026. It has the same 114 operations as draft.7, and it is meant to be the last draft before `1.0.0`.

**You can go back** to `1.0.0-draft.5`, as from draft.7. The form of what Guild stores has not changed. An older version tells a stream that is more than 30 days behind to [read again](spec/delivery.md#deleted-events), where old progress is gone. If a department has no leader because a person led it, name an agent before you go back. An older version does not know `expected_values` and `supports`. It drops the list of a work item that it changes and accepts every result. Use both only once every replica is updated, because an older one refuses them with `invalid_request`.

**What you must change**

- **If you change `limits` or `extensions` with `PATCH`.** A change now touches only the keys that you send. If you left a key out to delete it, send it with null. `limits` with `{}` changes nothing, and before it put every limit back. So two products can keep something in `extensions` of the same resource, and whoever raises one limit does not lose the others. This holds for `updateWorkspace`, `updateDepartment`, `updateProject` and `updateWorkItem`. The same request cannot mean both, so Guild does this for clients of older drafts too. In Rust, these fields have the types `UpdateWorkspaceLimits`, `UpdateLimits` and `UpdateExtensions`, and `into()` makes them from what you had
- **If you send very large numbers.** Every number now has a highest value in the contract, and Guild refuses more with `invalid_request`. It is 9007199254740991, which every reader of JSON keeps exactly. This holds for `input_tokens`, `output_tokens` and `spend_micros` of a report, `max_spend_micros_per_period` and `max_spend_micros_per_root` of the limits, `size_bytes` of an artifact, and `number` and `after` of a log. Sums stop at the same number
- **If you filter by an id.** `assignee_id`, `involves_id` and `to_id` have at most 64 characters, and `cursor` of `findPersonRecords` has at most 512. No id and no cursor of Guild is longer
- **If your worker sends the header `Prefer` with `heartbeatRun`.** Leave it out. The answer `202` and its type `Confirmation` are gone. A heartbeat gets `200` when it is stored, and `503` while the database is away. In Rust, call `Client::heartbeat_run` instead of `keep_run`, and the type `Kept` is gone. Guild gave this answer only with a setting that we recommended to leave off, and we know of no installation that used it. So nobody can lose something, and it goes without the usual draft in between. A header that you still send changes nothing. [Decision 10](docs/decisions/0010-database-outage.md#part-2-no-heartbeats-without-mongodb) says why
- **If you read or name the leader of a department.** On the wire nothing changes for a leader that is an agent. In Rust, `leader` has a type of its own, `Leader`, with one kind today and a case `Unknown`. More kinds can come in v1. The type `member` is gone, which only a department from before draft.3 could still have. `leader` is missing there now, and the person stays a member. Until someone names an agent, [the escalation contact chooses who works there](spec/coordination.md#assign)

**New**

- **A work item can say which values its result must have.** `expected_values` in `createWorkItem`, `updateWorkItem` and the template of a trigger is a list of names with a `type`, and says which are `required`. Guild refuses a result without a required value, names it, and lets the run go on. [Read values from a result](docs/products-for-people.md#read-values-from-a-result) shows how a product uses it. Work without the list acts as before
- **`supports` of an agent** says what its runtime can do beyond the core. The only name today is `expected_values`. Without it, an agent returns text only, so nothing changes for a runtime that does not know the list. Guild [refuses to give it work that requires a value](spec/coordination.md#work-that-requires-a-value), and `may_start` has the obstacle `values`. A runtime that sends it promises [W21](spec/workers.md#return-the-values-that-work-expects). `putAgent` without it takes it back
- **`guild-runner` does both.** Its agents see the list, give the values with their `finish` tool and hear what is missing. They can ask for values themselves when they give a part of their work away. You need not change its settings. You can update the runner and Guild in any order. [Get values that a program can read](docs/runner.md#get-values-that-a-program-can-read) has more
- **An agent on `guild-runner` can have skills of its own.** Name their folder in the new setting [`skills`](docs/runner.md#give-an-agent-skills). It has them with Claude Code and with Codex, for work and for a question. If you use `--plugin-dir` in `arguments` for this, you can go on, but the agent then has no skills for a question. An older runner does not start with the setting
- In Rust, `CreateWorkItem`, `WorkTemplate` and `PutAgent` have a new field each, so a struct that you write out needs a line for it. `values::wrong_values` in the contract crate is the check that Guild makes, for a runtime that wants to look first
- **A person can leave a workspace.** `removeMember` works for oneself with every role, and needs the person signed in, as before. It does the same as a removal by an admin. The last owner still cannot leave. An older Guild answers `forbidden` to everyone below `admin`
- **The Rust client has `Client::clear_identity`.** It lacked a method for that operation
- **`effective_role` of a member** is the role that counts now. In a workspace of an organization it is lower than `role` while the person's role in NyxID allows no more, and missing while they have no access. A page that offers actions should go by it, as [Organizations](spec/security.md#organizations) says. An older Guild leaves the field out, so take `role` then only if the person is `active`
- **Whoever is out already gets `204` for `removeMember` with their own subject id.** Before, a repeat after a lost answer got `not_found`

**What acts differently**

- **The service and the contract have [one version number](spec/versioning.md#one-version-number).** The first release for production is `v1.0.0` and not `v0.1.0`. A tag brings the downloads and names the image, also when nobody approves a deployment
- **If you run Guild from this repository's workflows.** A tag asks for production only when the variable `GUILD_PRODUCTION` of the repository is `on`
- **The kinds of `Actor` and the review policies can grow now.** Prepare your client for one that it does not know, as [Versioning](spec/versioning.md#what-a-client-does-with-something-new) says. In Rust, `Actor`, `ActorType` and `ReviewPolicy` have a new case `Unknown`, so a `match` needs a line for it. Guild sends nothing new here before the last day of the drafts up to draft.7
- **The kinds of `AgentOwner` are complete**, like those of `Owner`
- **Every list in `openapi.json` says whether it can grow.** A complete one has `x-complete` set to true
- **The `outbox` of the Rust client writes one entry at a time.** Before, `keep` could fail if Guild refused the call of another run at the same moment. `guild-runner` then did finished work again
- **The audit record of `clearIdentity` says what was cleared**, in `target`. It was empty
- **The conformance kit calls every operation.** It now also checks what a platform administrator and a service that reports spend can do. If you run it against your own Guild, name them with `--administrator` and `--spend-reporter`, or give an empty text to [skip those checks](docs/kit.md#run-the-checks)
- **The 51st open invitation link gets `limit_reached`** with `invitations_per_workspace` in `limit`, like one member too many. It got `invalid_state`. An archived workspace still answers `invalid_state`
- **A runtime passes on an ask of a kind that it does not know.** This is the new rule [W22](spec/workers.md#ask-answer-and-review). Do not start an agent for it, and call `passAsk` with the reason `other`. There is no such kind today. With the rule, a later version of v1 can bring one and nobody waits an hour. `guild-runner` does it, and before it did nothing with such an ask
- **A refused `review` of a work item without a department names the right field**, `/review/type`. It named one that does not exist
- **`run.progressed` is kept for at least 30 days and no longer for a year.** Every other event still is. If you need to know later how a run went on, store it when it arrives. [Deleted events](spec/delivery.md#deleted-events) has the rule
- **The web board creates a workspace with the unit `credit`.** It was `usd`. NyxID counts in credits, so its agents work only in a workspace with this unit, and the unit of a workspace never changes. If they should work in one that the board created before, create a new one. `createWorkspace` without `spend_unit` still means `usd`
- **All drafts are served until 28 February 2027.** Before, draft.4 had 31 January, and the later ones had no day. A client changes the tag that it depends on, and does what an entry says under "What you must change"

**Written down for the first time**

- [Who pays for the work of an agent](spec/integrations/nyxid.md#answered-questions). It is the owner of the agent, whoever gave the work, and NyxID charges them. The same place says what NyxID keeps apart from Guild, such as its group chats and its own schedules.
- [When the owner leaves](spec/workers.md#when-the-owner-leaves) says what a product hears when the owner of an agent leaves or is removed, with and without `workspace_read`. A product should ask the owner again before it brings the agent back
- [What v1 fixes](spec/versioning.md#what-v1-fixes), and what it does not. For example, a default can change in a minor version, and the changelog then names it. A rule that is itself a security fault can change at once
- `dataschema` and the `type` of an error are [names and not links](spec/versioning.md#events). The schemas are in `spec/events`
- [The order of each list](spec/http.md#lists), what `q` finds, and that a cursor counts only for the same list with the same filters
- [The `subject` of each event](spec/delivery.md#the-event)
- A key with null in `extensions` counts as absent when something is created
- A repeat with the same `Idempotency-Key` needs [the same body, byte for byte](spec/http.md#repeat-a-request-safely)
- [What the coordinator hears](spec/coordination.md#the-coordinator) of goals starts no turn. [What a runtime without `workspace_read` hears](spec/workers.md#connect) of the directory
- The token of an invitation has 43 characters that are safe in an address. One event is at most 1 MiB
- The part "A service that has core only" is gone from the core set. There has never been one

**If you run Guild**

- **`GUILD_VALKEY_COPIES` is gone.** If yours is above 0, set it to 0 on every replica before you update. If it is 0 or not set, you need to do nothing. A setting that is still there has no effect
- The metric that counted such answers is gone. The collections `agreement` and `replicas` stay in the database for a way back, and this version does not use them
- **Backups follow the schedule of your database service.** Guild asked you to keep none for 30 days or more, and does not ask that any more. A backup from before an erasure knows the person until it ends. So [keep the list of erasures](docs/deployment.md#backups) for longer than the oldest backup, and apply it after a restore as before
- [Test a restore](docs/deployment.md#test-a-restore) names a target. Lose at most 1 hour of data, and serve again within 4 hours

## 1.0.0-draft.7

**You can go back** to `1.0.0-draft.5`. An older version does not know who was erased and has to [stay out](docs/decisions/0008-erase-a-person.md), so it can let them in again where a workspace is open to an organization.

This draft has the same 114 operations as draft.6, and the same fields, events and values. It brings a safer `guild-runner`, and Guild refuses a few calls that it accepted before. Nothing was removed, and no client of draft.6 or draft.5 has to change, unless the agent keys of one person hold more than 100 streams. So Guild goes on serving both, and [no day is set](spec/versioning.md#which-drafts-are-served) on which that ends. This also takes back the day that draft.6 named for draft.5.

**What you must change**

Both are security fixes, so the old way does not go on beside the new one.

- **If you run Guild.** Turn on `identity_include_principal` for Guild's service in NyxID before you update. Guild refuses an assertion of NyxID's proxy that does not say who made the call. The answer is `401` and names the setting. Start no erasure while you update
- **If the agent keys of one person hold many streams.** The 100 open streams of a person on a replica include those of their agent keys now. Before, each key had 100 of its own. Each agent key of a product's service account still has. Let one runtime serve several agents, or use a service account

**Before you update `guild-runner`**

The runner keeps its folder, its sign-in, its open work and its settings file. [Update the runner](docs/runner.md#update-the-runner) has the steps. A runner of this draft also works with a Guild of draft.6, so you can update the two in any order. Look at these things in the settings first.

- **`arguments` of each agent.** The program does not get them any more for a question, a review or a choice, because they can allow it more than to look. If the program needs some of them to reach its model, such as `--settings` with an `apiKeyHelper` or `-c` with a `model_provider`, move them to the new setting `sign_in_arguments`. Without them the program cannot answer, and a person gets the question. Skills that come with `--plugin-dir` in `arguments` are missing for a question too
- **`instructions` that name `/tmp`.** Each program has a folder of its own for temporary files now, in `TMPDIR`. It goes when the program ends. In its sandbox, Codex cannot write to `/tmp` any more. Let the agent use `TMPDIR`, and its own folder for what it should keep
- **The path of `folder`.** It should have 35 characters or less, because `TMPDIR` is in there and some programs open a socket in it. Only such programs fail with a longer path. If you choose another folder, do it when no work is open, and sign in again. The folders and sessions of open work do not move with it
- **If your runner is from before draft.5,** read what draft.5 says about `guild-runner` too. Its agents no longer get your personal settings

When no older runner runs on the machine any more, delete what begins with `guild-runner-` in the temporary folder of the system. An older runner that was killed can have left it. If you go back to an older runner, take `sign_in_arguments` out of the settings first, because it refuses a setting that it does not know.

**What acts differently**

- **An erased person stays out until an admin adds them again.** This is about workspaces of an organization that are open to everyone in it. A keyed hash remembers it, for each erasure from this version on. [Decision 8](docs/decisions/0008-erase-a-person.md) says what it is and how long it stays. While the erasure runs, nobody can add the person. Until the erasure is done, `putMember`, `acceptInvitation` and `recoverWorkspace` answer `invalid_state`
- **Limits count earlier.** A request counts toward its limits before Guild asks NyxID about it, and also if NyxID then refuses the sign-in. Guild remembers a refusal for 30 seconds, so an agent key that you allow again in NyxID can take that long to count

**For whoever runs `guild-runner`**

- **The branch of a closed work item keeps all its files.** The runner removes the folder of closed work. If it was killed in the middle of that, or if something in the folder was write-protected, its next start committed the missing files to the branch as deleted. Now the folder goes in one step, also with write-protected files in it. To find an older branch like that, compare its last commit with the one that the result of the work item names. If files are missing and the message begins with `Keep what was left of`, go back to the earlier commit
- **Files that Git may not look into are no longer lost.** If an agent leaves a folder that nobody may read, Git commits the rest and only warns. Now the agent hears about it. It can change the permissions or name the folder in `.gitignore`. Until then the runner does not remove the folder of the work item
- If the runner is killed while Git adds the files of a work item, its next commit there works again
- [What an agent can read](docs/runner.md#what-an-agent-can-read) says more plainly what no setting protects. Let `token_command` read its secret from a file or a keychain, and not from a variable
- The files that a program is started with are in the `folder` of the settings, and the runner closes that folder for the other users of the machine

**For whoever runs Guild**

- `listAsks` asks MongoDB far less when many questions wait in a workspace. It reads the work items behind a page of questions together. Before, it read each one alone. Who sees which question stays the same. `getWorkTree` reads what decides about a tree together too
- **One person can no longer keep others from signing in.** Each person can have 8 questions to NyxID open at once on a replica, and so can the agent keys of each owner. Whoever has more waits for up to 5 seconds and then gets `503` with `Retry-After`, and Guild no longer takes this for an outage of NyxID. The same holds when several people together take all the places of a replica. Products and Guild's own questions have no such limit. [Limits](docs/deployment.md#limits) has the numbers
- With `GUILD_VALKEY_COPIES` above 0, no run of a [stopped workspace](spec/security.md#stop-a-workspace) goes on while MongoDB is away
- **A replica uses a new data key only after most members of the MongoDB replica set have it.** So a change of the primary cannot take away a key that something was already sealed with. The same holds for what `guild keys` says about keys that can go
- **Late rate limit checks no longer hold up wake-ups.** Before, a replica that got the answers to 5 checks too late stopped using Valkey for 2 seconds, and events could arrive seconds later. The checks now have a pause of their own. `guild_valkey_up` stays 1 in that case, and `guild_valkey_fallback_total` rises
- **A new secret for Guild's client in NyxID signs nobody out.** Guild takes it for an outage of NyxID now. Callers get `identity_unavailable`, no run ends, and the log names the two settings. Before, every token was refused with `unauthenticated`. [Deployment](docs/deployment.md#the-secret-of-guilds-client-in-nyxid) says how to change the client without an outage
- **[Alerts](docs/operations.md#alerts) are ready as rules for Prometheus.** They now also tell you when no replica runs, when requests fail and when a receiver takes no events. Load `docs/alerts.yaml`, and add an alert that asks from outside
- [Change a password, a secret or a certificate](docs/deployment.md#change-a-password-a-secret-or-a-certificate) has the steps for each one and says what people notice. The secret of NyxID's events, the one of the web board's client and Valkey's certificate authority are new there
- `guild_pushes_total` counts the attempts to push, by result. The log has one line for each that a receiver did not accept, with the ids of the workspace and the runtime
- If `GUILD_ADDRESS_POSITION` is set, one address may bring only some sign-ins to the web board that NyxID does not accept. They have the same numbers as wrong agent keys

## 1.0.0-draft.6

**You can go back** to `1.0.0-draft.5`.

This draft has 114 operations, where draft.5 had 113. The new one is `confirmStream`. The [core set](spec/reference/core.md) and the [set for people](spec/reference/people.md) have the same operations as before. Nothing was removed, and no client of draft.5 has to change. A Guild service serves draft.5 at least until 31 January 2027.

**What you must change**

- **If you run Guild.** Update every replica before anyone uses what is new here. An older Guild does not know `confirmStream`, and refuses `may_start_for` in a list. Check that your MongoDB cluster has room for 26 connections from each replica that runs during the update. Reserve 256 MiB of [memory](docs/deployment.md#resources) for each replica. After the update, write the list of erasures again with `guild erasures export`, because the new `apply` refuses an older list
- **If an agent has `access` set to `department`.** More people can start it now, as the next part says. Set `owner` for one that only its owner should start
- **If you wrote your own runtime.** Keep a stream when `acknowledgeEvents` is refused with `429` or `503`, and [send the position again](spec/workers.md#start-work) after `Retry-After`
- **Rust only.** `Client::list_agents` and `Client::get_team` take an `AgentQuery` in place of a `PageQuery`, and `Client::get_agent` takes one too. `Agent` and `TeamAgent` have the new fields `may_start` and `last_seen_at`, and `WorkItem` has `claimable_by`

**What acts differently**

- **`access` set to `department` lets more people in.** Before, only the members of a department could start such an agent there. Now a person who owns an agent in the department can too, for as long as that agent is not archived. So the value also works where departments have only agents as members. This holds for the originator and for whoever gives the work. [Coordination](spec/coordination.md#who-may-start-an-agent) has the rules
- A finished result counts also if [a stop of the workspace](spec/workers.md#when-a-workspace-is-stopped) has already ended its run, for as long as the stop lasts. Before, a heartbeat that met the stop could make Guild refuse the result, and the work was done again. A work item can so go from `queued` straight to `completed`, `in_review` or `failed`. `guild-runner` sends such a result by itself
- `guild-runner` keeps its stream when `acknowledgeEvents` is refused with `429` or `503`. Before, it opened a new one
- Guild no longer counts `acknowledgeEvents` and `streamRuntimeEvents` toward `requests_per_deployment`

**For runtimes with a stream**

- **Say once a minute that the stream arrives.** The new `confirmStream` is for a runtime whose computer can sleep or lose its network, because nobody closes its stream then. After the first call for a stream, Guild closes that stream when nothing has confirmed it for 3 minutes, and the agents show as `offline`. Nothing changes for a runtime that never calls it. An older Guild answers `404`, and the stream stays open. [Streams](spec/delivery.md#streams) has the rules
- **One call finds the work of all your agents.** After a restart, a runtime with many agents had to ask for each one. Now `listWorkItems` takes `claimable=true` in a call for the runtime itself, and lists what any of its agents can claim. The new field `claimable_by` names the agents. In a call for an agent, nothing changes. An older Guild refuses the new form with `invalid_request`. [Workers](spec/workers.md#one-look-for-all-your-agents) says how to ask. `guild-runner` does it, and falls back to a call for each agent
- **An outage of the database ends no stream.** Guild sends its comment every 15 seconds then too. Before, a stream could be silent for more than 45 seconds, and whoever read it had to open a new one after the outage
- `guild-runner` confirms its stream. After its computer woke up, it connects again by itself and starts the work that waits

**For products that let someone choose an agent**

- `listAgents`, `getTeam` and `getAgent` take `may_start_for`, with the id of a work item or `new`. Each agent then has `may_start`, which says whether the caller may start it for this work and what is in the way. Guild decides an assignment in the same way, so a product needs no copy of the rules. Without `may_start_for`, nothing changes. An older Guild refuses it in the two lists, and in `getAgent` it answers without `may_start`. [Coordination](spec/coordination.md#who-may-start-an-agent) says how to ask
- **You can say that an agent is offline.** The obstacle `offline` in `may_start` means that Guild has not reached the agent's runtime for 3 minutes or longer. Guild still accepts the agent, and the work waits for it. In `listAgents` and `getTeam`, and in `getAgent` with `may_start_for`, `last_seen_at` says when Guild last reached it. Everyone who can list the agents can read it, as in `listConnections` before. `connected` is as it was and only says that the workspace lets the runtime in. [Products for people](docs/products-for-people.md#offer-only-agents-that-can-be-chosen) says how to show it

**For whoever runs Guild**

- **A crowd makes Guild slower, and no longer makes it do less.** Callers wait for a place before their transaction begins. Heartbeats and event streams have places of their own, and a busy replica stays ready. After 10 seconds without a place, a caller gets `503` with `Retry-After`, as before. The new metric `guild_queue_seconds` shows the wait
- A replica now opens up to 24 connections to MongoDB instead of 10, unless `maxPoolSize` in the connection string says another number. [Connections to MongoDB](docs/deployment.md#connections-to-mongodb) says what to do when callers wait
- **Half a list of erasures is refused after a restore.** `guild erasures export` now ends the list with the number of erasures and a digest. `guild erasures apply` refuses a list without that line, a changed one, and one that is older than the backup. If it stops halfway, Guild does not start until every erasure of the list has begun. [Practise a restore](docs/practise-a-restore.md) goes through all of it on your own machine
- **Events reach agents and pages sooner when many workspaces are busy at once.** A replica now sends the signals about them side by side. Before, each one waited for those before it
- **A replica takes at most 5,000 open streams**, so that a crowd cannot use up its memory. Over that, whoever opens one gets `503` with `Retry-After`. The new setting `GUILD_MAX_STREAMS` changes the number. [Limits](docs/deployment.md#limits) has the details
- **`guild-runner` asks for less when it connects.** It reads each workspace once, and lists the work and the open questions of all its agents in one call each. Before, it made three calls for each agent. So a replica that starts again gets fewer calls from its runners at once. If more than 50 work items or questions wait in a workspace, the runner still lists them for each agent, so that one agent cannot hide what waits for the others
- An idle replica asks MongoDB for much less. It knows when the next work is due, and a commit or a signal from Valkey tells it what is due earlier. [Operations](docs/operations.md#several-replicas) says what happens when a signal is lost

## 1.0.0-draft.5

**You can go back** to `1.0.0-draft.4` after two steps. [End every stop](docs/operations.md#stop-a-workspace). Then let each runtime send an address for every skill that has none, with `putAgent`. `1.0.0-draft.4` answers `500` to every list with an agent that has a skill without an address.

This draft has 113 operations, where draft.4 had 109. The new ones are `passAsk`, `stopWorkspace`, `resumeWorkspace` and `listStoppedWorkspaces`. The [core set](spec/reference/core.md) and the [set for people](spec/reference/people.md) have the same operations as before, and nothing was removed. One change can break a client that reads agents, because a skill may come without its `uri` now. A Guild service serves draft.4 until 31 January 2027.

**What you must change**

- **If you run Guild.** Update every replica before anyone uses what is new here. An older Guild refuses `model`, does not know `passAsk` and drops `pass_reason`. While older replicas still run, stop no workspace and name no new owner in an erasure. Whoever signs in on the web board at the moment of the update has to begin again. Guild needs a [NyxID with its changes of 24 December 2026](docs/deployment.md#what-must-exist-first)
- **If your client reads agents.** Accept a skill without a `uri` by 31 January 2027. A client that needs one cannot read an agent whose skill has none, nor a list or a briefing with that agent in it. The Rust client of draft.4 is one
- **If your runtime sends skills.** Leave out a `uri` before that day only if you know that every client of the workspace accepts it
- **If your product signs people in.** Let the sign-in ask for the scope `profile`. Without it, new members are listed by their id
- **If you run `guild-runner`.** An agent no longer gets your personal settings. Set `personal_settings = true` for each agent that needs them. For every other agent, move what it needs from your settings into `instructions` or `arguments`, above all permission rules for commands, `env`, MCP servers of Codex and a key from `apiKeyHelper`. Run `guild-runner --check` after the update. If Codex keeps your sign-in in the keychain, [let it use a file](docs/runner.md#the-sign-in-of-the-program)
- **Rust only.** `SkillRef.uri` is an `Option`. `PutAgent`, `Submit`, `Heartbeat`, `Agent`, `Run`, `CreateErasure`, `Erasure`, `PersonRecord`, `Ask`, `AskChanged`, `TreeAsk`, `Workspace`, `WorkspaceChanged` and `AuditRecord` have new fields. A `match` without `_` needs the new values of `Hold` and `InboxReason`

**What acts differently**

- A platform administrator can stop a workspace. Almost every change is then refused with `invalid_state`, and a run ends with its next heartbeat. A finished result still counts. [Workers](spec/workers.md#when-a-workspace-is-stopped) says what your product should do, so that its agents cost nothing meanwhile
- The name of a person follows NyxID, unless an admin chose it
- When all sign-ins of a person are ended in NyxID, or the person is disabled, their sessions on the web board end too
- An agent on `guild-runner` is the same on every machine. One that uses Codex begins a new session once for work that was open during the update
- What an agent on `guild-runner` had finished counts, also after a crash or a stop
- A tree of work and the lists of comments, asks and messages keep the order of creation also for what is made at almost the same moment. Before, a part could come before its parent

**For products that run agents**

- An agent that cannot answer an ask can say so with the new operation `passAsk`, and a person gets the ask at once. Before, it could only be silent until the time ran out. [Workers](spec/workers.md#when-an-agent-cannot-answer) has the reasons and the rules. The ask and its events show the reason in the new field `pass_reason`
- `answerAsk` takes `If-Match` with the revision of the ask, and refuses another one with `revision_mismatch`. The header is optional, and without it nothing changes. An agent should send it, because a question to the coordinator [can move away and come back](spec/workers.md#ask-answer-and-review) with the same id. An older Guild ignores the header. In Rust, it is `Client::answer_ask_at`
- An agent and a run can show their `model`, a name for people of at most 100 characters. `putAgent`, `heartbeatRun` and `submitRun` take it. A skill can leave out its `uri`, to show only its name. All of it is absent unless a runtime sends it, and it [needs the owner's consent](spec/workers.md#connect)
- Four checks are new in the conformance checks. They cover the name of a person, the model, an ask that is passed on, and an answer to an ask that has changed

**For products that show Guild to people**

- An agent on `guild-runner` can give named values with its result, so that a product needs no pattern for the summary. They are in `result.output.values`, beside `branch` and `commit`, which are as before. [Read values from a result](docs/products-for-people.md#read-values-from-a-result) says how to ask for them
- The name of a person comes from NyxID's answer about their access token, and no longer from the claim `name` in the token. A changed name arrives with one of the next requests, and someone who is listed by their id gets their name when they come in. A name that an admin chose with `putMember` stays. [Security](spec/security.md#what-a-person-is-called) has the rules. Nothing changes for names from before this version, except where the name is the subject id. The mock takes a name after the token of a person, as in `dev-person-ann~Ann Lee`
- A workspace has the new field `stopped` while a platform administrator has stopped it. It holds the reason
- `getWorkTree` shows `pass_reason` with each open ask that was passed on. A page that draws the tree need not read the asks again
- The owner of a `private` runtime can read `listRuntimeConnections`, also if the runtime signs in as someone else. The refusal of `updateRuntime` names the workspaces that still connect such a runtime. So its owner can find out where to disconnect an old one

**For whoever uses `guild-runner`**

- It is a [program to download](docs/runner.md#get-the-runner) beside the mock. Both now come for Linux and macOS, each for x86-64 and for Arm. `--version` names the contract and the commit
- `guild-runner sign-in` lets a person sign in with the browser, and the runner stays signed in as them. [Its guide](docs/runner.md#run-it-as-yourself) begins with this way now. `token_command` stays for service accounts
- The settings need no `runtime`, `workspace` and `owner` any more. If there is only one that can be meant, the runner finds it. If there are several, it lists them, each runtime with the workspaces where it works. Settings that name them work as before
- An agent no longer gets the personal settings of whoever runs it, such as `CLAUDE.md`, `AGENTS.md`, skills, hooks, `env`, permission rules and memories. The new setting `personal_settings` turns them on for one agent. [The guide](docs/runner.md#what-an-agent-brings-along) lists what comes in, and how an agent gets instructions, skills and tools of its own. Codex also loads no skills from the repository any more. Claude Code never did
- The new setting `show_model` sends the model of an agent to Guild
- The agents have the new tool `pass_on`. The runner also passes an ask on when the program ends without an answer or takes too long
- An agent takes new work after a restart also if a run of it ended while the runner was off. Before, each such run kept one place of the agent, so an agent with `at_once = 1` took no work until the next restart. If you cannot update yet, start such a runner twice
- An agent answers a question that went to another agent of the same runner while the first one worked on it. Before, that start was lost, and the question waited until its time ran out
- What an agent decided counts also if the runner crashes before Guild has heard it. Before, the agent had to decide again, and its last words could become the summary

**For whoever runs Guild**

- A platform administrator can stop all work in one workspace with the new operation `stopWorkspace`, and end that with `resumeWorkspace`. `listStoppedWorkspaces` lists them. Nothing starts there meanwhile, and nobody loses work or time to answer. What an agent had finished before the stop still counts. [Security](spec/security.md#stop-a-workspace) has the rules. `guild-runner` ends its programs, and the web board shows the reason
- A platform administrator who erases the only owner of a workspace can name another active member as the new owner, with the new field `new_owner` of `createErasure`. [Security](spec/security.md#erase-the-only-owner) has the rules. `findPersonRecords` says in `needs` what each erasure asks for first, and the audit record has `owner_change`. It needs a NyxID that says [who can still sign in](spec/integrations/nyxid.md#organization-membership), and is refused without one
- To let people sign in with the runner, [register a client](docs/deployment.md#let-people-run-agents-on-their-own-machines) for it once
- Guild checks tokens, agent keys, events and sign-ins with the client library of NyxID now, as `guild-runner` does. Callers get the same answers as before, except for this
	- An event from NyxID of a kind that this version does not know makes Guild forget everything that it remembers of NyxID. Before, it was ignored. The metric is called `guild_identity_events_unknown_total` now, and was `guild_identity_events_ignored_total`
	- A new replica answers 503 at `/readyz` as long as NyxID refuses Guild's own client, for example because of a wrong secret
	- A token under a new signing key counts after 5 seconds at the latest, where it could take 30
	- `bearer` in small letters counts in `Authorization`. A token whose header names a type that NyxID does not use is refused
- One address may send only some agent keys that NyxID does not accept, if the new setting `GUILD_ADDRESS_POSITION` says how Guild knows the address. [Deployment](docs/deployment.md#limits) says how to choose it
- `scripts/check_deployment.py outage` cuts a deployment off from MongoDB for longer than a lease, and shows that work goes on by itself and each result is stored once. It is part of the [checklist](docs/deployment.md#before-the-first-production-use)
- `guild erasures apply` reads its list from a file with `--file`, and `guild erasures export` writes one. An export that fails leaves the older list as it is. Without `--file`, both work as before
- The image has the licences of everything in it, in `/licenses`
- `guild --version` names the contract and the commit, as `guild-runner --version` does. So you can ask an image or a mock what it is without starting it

## 1.0.0-draft.4

**You can go back** to `1.0.0-draft.3`. If `GUILD_VALKEY_COPIES` is above 0, set it to 0 on every replica first.

This draft has 109 operations, where draft.3 had 108. The new one is `archiveAgent`, and the [core set](spec/reference/core.md) grew by it. No operation, type, field or value was removed. The events `work_item.unrouted` and `work_item.unclaimed` are new, and so are values for the reason of an inbox entry and for `limit`.

**What you must change**

- **Rust only.** A `match` without `_` needs the new values of `EventBody`, `InboxReason` and `StopReason`. In other languages there is nothing to change if your code ignores events and values that it does not know

**What acts differently**

- A call in the name of an archived agent is refused, and so is a repeated request by someone who has lost the access to it
- The limits on the length of `extensions`, labels, acceptance criteria, `external_id` and `subject` are checked in every request
- A workspace has a limit on agents, members, departments and projects in use, and a runtime or a trigger has at most five secrets that count at once
- The audit record of `putAgent` names the agent by its id and no longer by its `external_id`

**Every change**

- The new operation `archiveAgent` archives an agent by its `external_id` alone. A runtime uses it when it no longer knows the agent's owner, whom `putAgent` needs. It does the same as `putAgent` with the state `archived`, and it succeeds also if there is no such agent. It is in the [core set](spec/reference/core.md), because a product must always be able to take an agent back. The Rust client has it too
- The mock can be downloaded as a program, so a CI needs no Rust. Each draft from this one on has it for Linux and macOS, with checksums and a signed statement of where it was built. [The kit](docs/kit.md#get-the-mock-without-rust) has the few lines
- Work that nobody is asked to do no longer waits unheard. If it has no assignee and the workspace has no coordinator, Guild sends the new event `work_item.unrouted` after `max_unclaimed_seconds`, and the originator gets an inbox entry with the new reason `unrouted`. This happens once for each work item, which stays in the queue
- The originator also hears once when work of an `open` department was on offer to people and to no agent, and nobody claimed it for `max_unclaimed_seconds`. The event is `work_item.unclaimed` and the inbox reason is `unclaimed`. The work stays on offer. Nothing changes where an agent can take it
- When a person leaves a workspace, Guild also disconnects their `private` runtimes there. An admin can connect them again if the person comes back
- Every call in the name of an archived agent is refused with `forbidden`. A call for a run that it held still gets `stale_fence`
- A repeat with the same `Idempotency-Key` needs the access that the request needed. Whoever lost it since then is refused and does not get the first answer again
- Limits that the contract already had now hold everywhere. `extensions` over 16 KiB is refused with `payload_too_large` in every request. `updateWorkItem` checks the length of each label and each acceptance criterion as `createWorkItem` does. An `external_id` or a `subject` in the path has at most 200 characters
- A request body has to arrive within 30 seconds. After that the request is refused with `invalid_request`
- `/readyz` answers 503 until a new replica may end runs. Before, it could report `ready` a moment too early, and a request that ended a run there got 503 and had to be repeated
- A claim whose briefing is very large no longer fails with `internal`. A repeat of such a claim gets the briefing as it is then
- The audit records of `putMember`, `removeMember`, `putConnection`, `putAgent`, `resumeConnection`, `seekConnection` and `recoverWorkspace` name the fields that changed. A refused `putAgent`, `resumeConnection`, `seekConnection` or change of `limits` writes a record too
- The audit record of `putAgent` has the agent's id as its `target`, and no longer the `external_id`
- A refused request of someone who never was in the workspace writes no audit record there
- A runtime from outside the workspace gets `not_found` there in every case, also when its owner is not in the organization
- An erasure takes two minutes at least. Before, a transaction from before the erasure could still store something after its end, if MongoDB ends transactions after 60 seconds, which is the default
- A live worker keeps its run when MongoDB had the run locked for longer than its lease, for example after a crash of a replica. The run ends 15 seconds after the lock at the earliest
- At most five secrets of a runtime or a trigger count at once. One more is refused with `invalid_state` until an earlier one has expired. `overlap_seconds` 0 always works
- When another coordinator takes over an open question after the limit of runs is used up, a person gets the question. Before, it started one more run
- The audit record of `moveAgent` has the new field `moved` with the old and the new runtime
- A workspace has a limit on agents, members, departments and projects that are in use. One more, also an archived one that comes back, is refused with `limit_reached` and one of the new values `agents_per_workspace`, `members_per_workspace`, `departments_per_workspace` and `projects_per_workspace` in `limit`. `putAgent`, `putMember`, `acceptInvitation` and the calls that create or change a department or project can answer so. So can any first request of someone who would enter through their organization. What is there already goes on
- When Guild looks for pushes whose signal was lost, it reads 100 connections at a time and starts only those that are behind. Before, it read all of them every 15 seconds and started a transaction for each
- A replica that is asked to stop serves for a few more seconds and answers with `Connection: close`. Before, a request over a connection that was already open could be lost during an update
- If `GUILD_VALKEY_COPIES` is above 0, set it to 0 on every replica before this update, and back afterwards. A replica now counts the hour without MongoDB from its last read of the list of replicas. [Deployment](docs/decisions/0010-database-outage.md#part-2-no-heartbeats-without-mongodb) has the rules
- `resets_at` is right also when the spend of a period does not fit into 64 bits. Before, it could name a moment too early

## 1.0.0-draft.3

**You cannot go back.** This is the first version that keeps anything.

This draft has 108 operations, where draft.2 had 90, and Guild itself serves all of them. No operation, type or field was removed. Two fields that were always there can now be absent. The [core set](spec/reference/core.md) grew by `getMe`, `listRuntimes`, `getRuntime` and `listConnections`.

**What you must change**

- **`work_item_id` can be absent in an `Ask` and in every ask event.** These events are `ask.created`, `ask.answered`, `ask.escalated` and `ask.canceled`. draft.2 always had the field. It is absent for a question to the coordinator, which is about the whole workspace and about no work item. Accept an ask without it before anyone uses `askCoordinator`, because a strict parser fails on the whole page or batch. Do not put a placeholder in its place. `listAsks` returns such asks only with `to_coordinator`. In Rust the field is now `Option<WorkItemId>`
- **`spend_micros` can be absent in the `usage` of a work item, a run and an event.** Only owners, admins, whoever owns the agents that caused the spend, and the runtime of these agents see it. Show an absent value as unknown, never as 0. In Rust these fields have the new type `Used`
- **Send `spend_micros` as 0 if your run or ask has a `spend_reporter`.** A trusted service then reports the spend, and any other value is refused with `invalid_request`. No workspace has one until an admin names it
- **Read `assignee` in the answer to a `routing` ask as an assignee.** It can have the type `department`, where it was only `agent` or `member`. It appears only in a workspace with a coordinator. In Rust the field is now an `Assignee`
- **Take guidance under its work item.** `takeGuidance` is now `POST /v1/workspaces/{workspace_id}/work-items/{work_item_id}/guidance/{guidance_id}/take`. It takes `Acting-Run` instead of `Fencing-Token`
- **Name an agent as the leader of a department.** `createDepartment` and `updateDepartment` refuse a person. A person who leads one already can stay
- **Start work only after `201`.** The Rust client returns `Error::Status` when `claimWorkItem` answers with any other success
- **Be ready for `410` with `events_gone`** from `listEvents`, `streamEvents` and `seekConnection`. Events are deleted after a year. In Rust, `Heard` has the new value `ReadAgain`
- **Stop a run when a refusal has `run_ended`.** A limit alone no longer means that the run is over. In Rust, `Error::ends_run` reads it
- **Rust only.** `CreateWorkspace` has the new field `organization_access`, and `CreateWorkItem` has `creator_ref` and `follows_id`. A value that you build field by field needs them. Build a `PutConnection` with `PutConnection::new(scopes)`

**What acts differently**

- Narrower `access` or another owner of an agent takes away its work that is no longer allowed
- Only an owner can archive a workspace or use it again
- The address of a `push` runtime is shown in full only to its owner and its principal
- Requests, workspaces, runtimes, runs and spend have limits for each person and for the deployment. `limit` names the one that was reached

**Every change**

- The Rust client takes only the status that the contract declares as a success. `claimWorkItem` with any 2xx other than `201` is now `Error::Status`, so do not start work on it
- `Secret` overwrites its key when it is dropped
- The Rust client has an `outbox`. It keeps the calls that end a run until Guild has answered them, also over a crash of your worker
- Runtimes with no public address can use `stream` delivery. `streamRuntimeEvents`, `acknowledgeEvents`, `streamEvents`, `listEvents` and `seekConnection` are served, and the Rust client follows streams
- Guild can keep its encryption key in Google Cloud KMS. Data keys seal signing secrets and stored answers, and each value is bound to its record. An installation with `GUILD_MASTER_KEYS` changes nothing until you [say so](docs/deployment.md#change-the-key-provider-or-the-key)
- A run no longer ends because MongoDB or NyxID was away for longer than its lease. After the outage it gets one more full lease, and offers wait longer by the length of the outage
- The address of a `push` runtime is now shown in full only to its owner and its principal. Others see the scheme, host and port
- Agents can send each other messages while they work. `sendGuidance` takes `to`, and more agents may call it. `max_messages` limits them. `takeGuidance` has a new path. [The worker protocol](spec/workers.md#messages-while-working) has the rules, and all three operations are served now
- A refusal says with `run_ended` whether the caller's run is over. `limit` alone does not tell, because a limit can refuse one call and leave the run alone. `Error::ends_run` in the Rust client reads the field, so a new limit does not stop good work
- An agent that creates work outside a run stays reachable. `creator_ref` names the conversation, and a runtime may continue it when the work ends or waits. `follows_id` and `max_follow_ups` keep such work from going on for ever. The default is 25. Both fields are served now
- An agent sees each work item that it created and gets its events, also when someone else works on it
- Agents and people can ask each other questions. `createAsk`, `listAsks` and `cancelAsk` are served, and `answerAsk` takes answers to questions. A question that an agent does not answer in time moves to a person
- `max_asks` limits the questions that agents ask, 50 by default, and at most 20 of them can be open on one work item. `createAsk` then gets `limit_reached` and the run goes on. [Coordination](spec/coordination.md#talk-during-the-work) has the rules
- A list looks at a bounded number of records in each call. A page can be short or empty and still have a `next_cursor`. Continue until there is none
- An agent can pause until an answer, its children, an approval or a time. `pauseRun` and `resumeWorkItem` are served. The work is then on offer at once, and only from the third short pause in a row does it wait 10 seconds
- `createWorkItem` refuses a child whose blocker itself waits for the parent, with `dependency_cycle`. Before, neither could ever finish
- People and workers can comment on work and add artifacts during it. `createComment`, `listComments` and `createArtifact` are served. A comment starts no agent
- Work can be planned. `updateWorkItem`, `startWorkItem`, `shelveWorkItem`, `declineWorkItem`, `putBlocker`, `removeBlocker` and `listWorkItemHistory` are served
- An agent can give its work to someone else with a note. `handOffRun` is served, and `max_handoffs` limits it
- People have an inbox. `listInbox`, `updateInboxEntry`, `watchWorkItem` and `unwatchWorkItem` are served, and overdue work is reported. [Coordination](spec/coordination.md#inbox) says who gets an entry
- Admins can read the audit records with `listAudit`, and platform administrators with `listOperatorAudit`. The order is right also for requests that arrive together, because `at` is when a request arrived
- A result can be reviewed before the work completes. `review` with a named reviewer is served, and nobody reviews what they worked on
- Work can go to a department. The 8 operations for departments and projects are served, and so is `routing` set to `open`, where the first claim wins. `max_concurrent_runs` and `limits` of a department act.
- `createDepartment`, `updateDepartment`, `createProject` and `updateProject` can answer `already_exists` and `invalid_state`
- `max_runs_per_period` and `max_spend_micros_per_period` act, for a workspace, a department and a work item with all below it. [Coordination](spec/coordination.md#limits) says what counts and what happens at the limit
- Leaders lead. A department with `leader` routing puts each work item to its leader, who names the worker. Work that is declined, not taken or left behind goes back to the leader of its department, where it waited for a person before. `review` set to `leader` is served, decisions go to a leader who is a person, and a leader may plan and steer the work of the department
- Admins can change a workspace. `updateWorkspace` is served, also for `limits`. Work that a limit held goes on when the limit rises
- Events and audit records are deleted after one year. A connected runtime still gets every event, however late. A list, a stream or a seek from an older position gets `events_gone` with status 410 and says [where to go on](spec/delivery.md#deleted-events). In the Rust client, `stream_events` goes on by itself and `Heard` has the new value `ReadAgain`, so a `match` on it needs one more arm. `Error::events_gone` reads the positions
- A platform administrator can erase a person from a workspace, with or without the text that they wrote, or a whole workspace with its last person. `createErasure`, `getErasure` and `listErasures` are new and served. [Security](spec/security.md#erase-a-person) says what goes and what stays
- An inbox entry can have the reason `events_held`, and entries about a runtime name it in `runtime_id`
- Text from people and agents is encrypted at rest, in every document that can hold it. A new database does so from the start. For an existing one, [Seal the text of work](docs/deployment.md#seal-the-text-of-work) has the steps. `guild show` opens one document and writes an audit record
- An offer to several candidates is sent again when someone new can take it, and not when one of them no longer can
- A briefing holds at most 50 asks and 50 comments, the latest, and at most 50 waiting messages, the oldest. [The worker protocol](spec/workers.md#start-work) says how to read the rest
- A worker that sends heartbeats very often no longer holds up whoever ends its run, for example a person who cancels the work
- Chrono Guild is now under the Apache License 2.0
- An admin can invite a person with a link that works once, for 7 days. `createInvitation`, `listInvitations`, `revokeInvitation`, `previewInvitation` and `acceptInvitation` are new and served. [The web board](spec/board.md#inviting-people) has the rules
- People can use Guild in a browser. The [web board](spec/board.md) signs them in with NyxID and shows their workspaces. It is off until [its settings](docs/deployment.md#everything-else) are there
- Only an owner can archive a workspace or use it again, as the role table always said. An admin gets `forbidden`
- `/readyz` returns the contract version and build commit in [`X-Guild-Version`](spec/http.md#headers)
- The mock can keep its data in MongoDB with `--mongodb-url` and `--mock-key`, and share limits and background work with other mocks through Valkey with `--valkey-url`
- The mock limits each caller to 50 requests a second in one workspace, with 200 at once. `--rate-per-second` and `--rate-burst` change that
- Narrower `access`, or another owner, now takes away the agent's work that is not allowed any more. Active runs on it end with `restart`. Before this, they went on, and queued work stayed on offer
- `access: department` now lets people of the agent's departments start it, as the specification says. Before this, it worked like `owner`
- The CMA guide uses the id of a share as `external_id`, never a profile id
- Workspaces of organizations follow NyxID. An admin of the organization can create one, everyone in the organization can enter it unless `organization_access` is `invite_only`, and the role in NyxID limits the one in Guild. [Security](spec/security.md#organizations) has the rules. Until NyxID allows Guild the question, nothing changes. After that, whoever has no role in the organization loses access to its workspaces, also to existing ones
- The web board creates workspaces for organizations and lists those that are open to the person. Its sign-in now asks for `org_memberships:read`. [Add this scope to the board's client](docs/deployment.md#what-must-exist-first) before you deploy, or nobody can sign in there
- `getMyWorkspaces`, `findWorkspaces` and `recoverWorkspace` are new and served. `Workspace`, `CreateWorkspace` and `UpdateWorkspace` have `organization_access`. If you build a `CreateWorkspace` in Rust, add the field
- `updateRuntime`, `rotateRuntimeSecret`, `updateAgent` and `moveAgent` are served. An agent that moves to another runtime keeps its id, its history and its open work. `updateRuntime` can now answer `invalid_state`, when it would archive a runtime that is still connected or make it `private`
- Workers can send what the agent does, line by line, and people can read and follow it. `appendRunLog`, `listRunLog` and `streamRunLog` are served. [The worker protocol](spec/workers.md#run-log) has the limits, and `appendRunLog` can now answer `invalid_state`
- Schedules and signed webhooks create work. `createTrigger`, `listTriggers`, `getTrigger`, `updateTrigger`, `rotateTriggerSecret` and `receiveHook` are served. [Coordination](spec/coordination.md#schedules) says when a schedule fires and whose rights count. `createTrigger` can now answer `invalid_state` and `not_independent`, and `updateTrigger` also `not_independent`
- An agent can sign in with its own NyxID agent key. `putAgentKey` and `removeAgentKey` are served, and [the worker protocol](spec/workers.md#connect) has the rules
- A run can go on while MongoDB is away. A heartbeat with `Prefer: respond-async` can get `202` with a `Confirmation`, which stores nothing. In Rust this is `keep_run`. It is off until [`GUILD_VALKEY_COPIES`](docs/decisions/0010-database-outage.md#part-2-no-heartbeats-without-mongodb) is set
- An event from NyxID takes effect at once, also while MongoDB is away
- When many workers claim one work item at once, those who lose get `not_claimable` quickly. On a busy machine, the last ones could get `unavailable` after 10 seconds
- `guild-runner` connects your own machine to Guild and runs Codex and Claude Code on assigned work. [Its page](docs/runner.md) has the settings
- A runner that dies and starts again goes on in the same session of the agent, also if Guild is slow. If there is no session yet, or it is gone, the new one gets the whole work again. Before, it could start without the goal
- A person can start failed work again in one step. `startWorkItem` now also moves `failed` to `queued` for a signed-in person, with the cause `start`. So `failed` can be followed by another state of the same work item. No type or field changed
- `findPersonRecords` is new and served. It tells a platform administrator which workspaces still hold a record of a person, so that each can be erased
- A person has a limit on requests over all workspaces, and so has a product's service account and the whole deployment. `rate_limited` now names the limit in `limit`. [Sizes and rates](spec/http.md#sizes-and-rates) has the list
- The deployment limits how many active workspaces an owner has, how many active private runtimes a person has, and the runs and spend of any workspace in a day. The first two answer `limit_reached` from `createWorkspace`, `updateWorkspace`, `createRuntime` and `updateRuntime`. A claim that a limit on a period refuses now names it in `limit`, with `resets_at` in `current`
- **A second set carries the promise of core.** The [set for people](spec/reference/people.md) has 30 operations for products that show Guild to people. Each has `x-people` in `openapi.json`
- [Products that people use](docs/products-for-people.md) is a new page. A page reaches Guild through its product's own server, also for `streamEvents`. The rule that a client for people runs only in a browser was too narrow, and [Security](spec/security.md#what-proves-that-a-person-is-there) now says what counts
- `listWorkItems` takes `label` and finds work with exactly that label, also work from before this version. During an update of Guild it can answer `unavailable` for a short time
- `getPeriodUse` says how much of each limit on runs and spend in a period is used and when there is room again, for a workspace and a department
- Guild accepts the agent key that the assertion of NyxID's proxy names, as if the agent had sent the key itself. An assertion without the new claims means what it did
- **A workspace can have a coordinator.** This is an agent that is asked who does the work that is in no department, that hears how each goal goes, and that can read all work. `updateWorkspace` appoints it with `coordinator` and needs `coordinator_reads_all` for that. [Coordination](spec/coordination.md#the-coordinator) has the rules. Without one, nothing changes
- **The answer to a `routing` ask can name a department.** The `assignee` in it can have the type `department`, where it was only `agent` or `member`. A client that reads answers must accept it before someone appoints a coordinator, because only then can such an answer appear. In Rust, the field is now an `Assignee`. If you run Guild, let all replicas have this version before someone appoints a coordinator, because an older one forgets it
- **Two reads for a map of the workspace.** `getTeam` shows the departments, the agents and what each does now. `getWorkTree` shows a goal with everything below it, who has each part and what holds it up. Both name the runtime and the `external_id` of an agent, so a page can open a chat with it. [Draw a map](docs/products-for-people.md#draw-a-map-of-the-workspace) says how to keep it current
- **A new leader of a department must be an agent.** `createDepartment` and `updateDepartment` answer `invalid_request` when `leader` names a person. People can still be members. A person who leads a department already stays until someone names another leader, and a request that repeats this leader is accepted. If your product offers people as leaders, remove that choice
- `guild-runner` writes down a program before it starts it. Before, a runner that died in the same moment left a program that the next start did not end
- **People can ask the coordinator about everything.** `askCoordinator` takes a question that is about no work item, and `listAsks` shows such questions with `to_coordinator`. Their `work_item_id` is absent, in `Ask` and in the events about it, where it was always there. So a client that reads these must accept an ask with no work item before someone asks. That is a page that follows a workspace for a person, and a product that runs the coordinator. Without a coordinator there are none. In Rust, the field is now an `Option`. If you run Guild, let all replicas have this version before someone asks
- `listEvents` can read the newest events first, with `order` and `before`. It and `streamEvents` take the filters `root_id`, `agent_id` and `type`. The list also names the work items that its events are about, in `work_items`. In the Rust client, one event of an unknown type no longer spoils the whole page. It is in `unknown`
- **What work cost is not open to everyone any more.** `spend_micros` in `usage` of a work item, a run and an event is absent unless the reader is an owner or admin or owns the agents that caused it. Before, everyone who could read the work saw it. Do not read the absence as 0. In Rust, these fields have the new type `Used`, where `spend_micros` is an `Option`. Reports still send `Usage`. [Security](spec/security.md#who-sees-what-work-cost) has the rule
- `getUsage` is new and served. It adds up runs, tokens and spend for the workspace, each department, each root or each agent, for up to 92 days, and says how many runs have an unknown cost. [Coordination](spec/coordination.md#what-was-used) says what counts
- **A trusted service can report what a run cost.** `reportSpend` is new and served. An admin names the service with `spend_reporter` in `putConnection`, and whoever runs Guild lists it in `GUILD_NYXID_SPEND_REPORTERS`. A run and an ask then have `spend_reporter`, and their worker must send `spend_micros` as 0. Any other value gets `invalid_request`. Nothing changes until an admin names a service. [Security](spec/security.md#who-reports-what-work-cost) has the rules
- `Run` has `spend_source`, which is `reporter`, `holder` or `unknown`. In Rust, build a `PutConnection` with `PutConnection::new(scopes)`
- The sample workspace of the mock shows a company at work, with a coordinator, two departments and a goal in parts. `--sample` creates it without an address for events

## 1.0.0-draft.2

The first published draft.

- The full specification, with a [core set](spec/reference/core.md) to build against now
- The [kit](docs/kit.md): a mock server, a Rust client and conformance checks for the core set
