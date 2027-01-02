# Contracts

A contract describes how work moves from one step to the next. Its outline names the inputs, roles, limits, steps and states. A builder turns the program into a module and records which promises it proves. Only the separate builder compiles the program.

**Availability.** With `GUILD_CONTRACTS` off, all 15 calls return `404 not_found`. They save nothing and send no event. With it on, callers can create, publish, read and approve contracts and revoke approval. Callers can [start a run](#run-the-work), read its state and graph, list its history and verify it. Moving a run is not available yet. Use `listBuiltInContracts` to see the contracts packaged with this build.

## Choose a version

[Chrono Harness Engineering](../docs/contracts/chrono-harness-engineering.md) takes a change from a plan to a trial of the merged result.
[Write a text](../docs/contracts/write-a-text.md) takes a draft through review and a person's approval.

| Call | What it does |
| --- | --- |
| `listBuiltInContracts` | Lists the key, name, version and optional `replaces` key of each built-in contract. An agent key works only inside its workspace, so it cannot read this catalog |
| `createContract` | Adds a contract to a workspace from a built-in key or a pair of files |
| `publishContractVersion` | Adds a version to a contract from the same choice of inputs |
| `listContracts` | Lists contracts in the workspace. Filter by state or search with `q` |
| `getContract` | Shows the newest version number and which version, if any, has approval |
| `listContractVersions` | Lists the versions, including their outlines, promises and build results |
| `getContractVersion` | Reads one version. Only this call includes the source files |

Workspace viewers can read contracts and versions. A runtime or its agent needs `workspace_read` to read them. Members and agents who can create work can also create contracts and publish versions. A runtime can do this only for an agent. Send `built_in` alone or send `outline` and `source` together. The outline takes at most 32 KiB and the two files together take at most 96 KiB.

For submitted and built-in versions, `hash` is the lowercase hexadecimal SHA-256 digest of the original UTF-8 bytes of the outline JSON followed by the Rust source, with each file prefixed by its own byte count as an unsigned 8-byte big-endian integer and no normalization of either file.

In the outline, a `decide` step that allows work to continue names its `release` option exactly as it appears in `options`. Omit it when every answer stops the run. Such a decision requires a role marked `person` and a person to answer it. A role cannot exclude itself. Only work steps can declare `gives`, with at most 30 outputs. At most one output per step can have type `commit`. A check uses that commit to identify the result. Only a check can set `report`. Omit it when false.

### After submission

A built-in copy starts as `built`. Saving files returns at once with the version in `submitted`. Read `getContractVersion` for the current state and `problems`. Repeating the save with the same key returns the original answer. Publishing another version leaves the current approval in place.

[Workflow builds](../docs/deployment.md#workflow-builder) default to off. When enabled, Guild also finds earlier submissions that still have their files, have no build record and have not stopped. There is no queue limit. Archived workspaces wait until active. The owner who has waited longest since their last turn goes first. The same rule selects one of that owner's workspaces. In that workspace, Guild takes the oldest submission. An owner with a build in progress waits.

Guild allows 15 seconds for acceptance. Each accepted build can take up to 90 seconds. Guild reserves the place for 120 seconds from acceptance so the result can arrive. Each owner ahead can take one turn before yours. Within an owner the same applies to workspaces. There is no fixed maximum wait.

| What happened | What you see |
| --- | --- |
| The builder was busy, unreachable or disconnected before acceptance | `submitted`. The explanation gives the next retry time. The pause doubles from one second to at most five minutes. These retries use no attempts. |
| The builder accepted the files and finished | `built`. Check the promises and examples before approval. Building grants no approval. |
| The builder rejected the source, proof or module | `refused`. Read the file, line, column and explanation. The build limits are 64 KiB for the program and 1 MiB for the module. Guild still saves a larger program within the two-file limit. |
| The build reached 90 seconds or 2 GiB | Guild retries after the first attempt. A limit reached on the second or later attempt gives `refused` with the reason. |
| A tool failed or an accepted build lost its result | `submitted`. After three attempts Guild stops and explains the failure. Submit the files as a new version to start over. |

An orderly shutdown returns the place without spending an attempt. A late answer cannot replace a later attempt or restore erased files. Build changes update the version and the contract together and emit `contract.changed` with `build` among the changed fields. The image ID, attempt count and stop flag stay in storage. There is no sharing outside the workspace.

The builder always proves the outline and lists it first. A version has `proven` set to true only if it has at least one promise and every promise has a proof of the library statement for that version.

For an unproven promise on a built version, `reason` tells you what the builder checked.

- `author_rule` means the proof establishes the author's rule. Nobody checked whether the sentence says the same thing.
- `no_proof` means the author supplied only a sentence or a library id without a proof.

Proven promises, refused versions and older records omit `reason`. See [how the builder checks a promise](../docs/contract-builder.md#make-a-promise). Up to two examples show how the steps fit together when all goes well or someone asks for changes once.

For a version from files, [erasing a publisher’s text](security.md#erase-a-person) leaves the version number and hash. Its state becomes `refused` without `problems`. Its files, approval, build, promises and examples are removed. Guild keeps the first answer to a [repeated request](http.md#repeat-a-request-safely) for up to 7 days. Erasure deletes the person’s own saved answers. [Answers to other callers](security.md#what-ends-later) can still contain the text until they expire.

A built-in that follows an earlier version names the earlier key in `replaces`. Guild omits this field for a first version. A catalog can group versions of one workflow by following these links. The earlier key stays available. To upgrade an existing contract, call `publishContractVersion` on the same contract with the new `built_in` key, then approve the returned version. Existing runs keep their original versions.

The name and built-in key describe how the contract started. Publishing a version keeps both. The `q` filter matches all the words in the contract name, ignoring case and allowing part of a word.

Every version has a valid outline. If Guild cannot read the outline, it returns `invalid_request` with field errors and creates no version. A state's `name` is what people see and cannot be blank. If the state uses a library block with a different name, give that block's name in `phase` (up to 100 characters). For example, a state called `Writing` can use the `Building` block. Omit `phase` to look up the block by `name`. Each library block can belong to only one state.

With contracts enabled, [`GUILD_REVIEWED_CONTRACTS`](../docs/deployment.md) controls new reviewed versions and runs. It defaults to off. In that state, `listBuiltInContracts` omits reviewed entries. `createContract` and `publishContractVersion` refuse a reviewed built-in or source outline, and `startContract` refuses a reviewed version. These calls return `invalid_state`. Runs already in progress keep accepting claims and answers. Exact repeats still replay their saved responses.

Set `"reviewed":{"replans":2,"repairs":3,"vote_input":"ask_before_merge"}` to select the [reviewed plan](../docs/contract-builder.md) blocks. The input must be a required yes/no question. Only this profile recognizes the phases `Challenging`, `Reviewing`, `Trying` and `Draining`. Omit `reviewed` or set it to `null` for earlier outlines.

Set `reviewed.plan_input`, `reviewed.delegate_input` and `reviewed.replan_choice` together for `PlanDecision`, `RiskChecks` and `Judging`. The two inputs and `vote_input` must name three different required yes/no questions. The return choice names an option of the plan decision distinct from its release. The builder requires `"report": true` on both steps of `RiskChecks`. The independent judge may approve only the reviewed result, with delegation on, mandatory voting off, a data pass and a safety nonpass. Any uncertainty about deletion requires the person’s vote.

When the builder reports `build.logic_sha256`, it covers exactly the files the prover checked, including the library, generated tables and wrappers, and the author's file. A change to a wrapper can change this hash even if both source files stay the same.

## Approve a version

A workspace admin signs in as a person to approve a version or revoke approval. The application must be one that Guild trusts to attest to that sign-in. An approval on a page cannot stand in for it.

- `approveContract` approves the version with the given hash. Assign each role to a person, agent or department and each check to an agent. Errors point to `/roles/<name>` or `/checks/<name>`.
- `revokeContractApproval` removes approval for that version. A successful reply has no body.

Only a `built` version can have approval. Approving another version replaces the current approval. Publishing a version leaves it in place. Revoking the approved version blocks new starts. A run already in progress keeps the version and assignments it started with.

For a version built from files, approval and start each check the stored module against the version's `build.module_sha256` and check the builder image that made it. A missing image ID, a [withdrawn image](../docs/operations.md#withdraw-a-builder-image) or a module that does not match gives `invalid_state`. Installing a newer image leaves previous builds valid. Withdrawal leaves runs in progress and their history checks alone. Built-in versions use the module copied from the catalog.

A role with `person` set to true needs a named member. For each role in `never`, the two workers must differ. With `apart` set to `owners`, their owners must differ too. A person counts as their own owner. An agent owned by a personal workspace counts as an agent of the person who owns that workspace. Each approval request, even a repeat, checks the current workers and owners. An unknown `apart` rule prevents approval. A department can choose its worker later. An exclusion applies in both directions, with the `apart` rule of the role that declared it. It covers fixed assignments from the start. In a department it covers the worker named on the other role's open order and whoever holds or has answered it. When two roles review the same result, their reviewers must differ. Their owners must also differ if either role says `apart: owners`. Canceling someone else's step does not count as working on it.

Anyone who has run a part at any depth below a step or holds an open part counts as a worker of that step, even for later revisions. When the outline sets `reviewed.delegate_input`, both [ways to review a part](workers.md#two-ways-to-get-a-review) count for that step. Guild counts the recipient of an open review request and whoever answered it. A canceled request does not count. For a separate check with `checks_id`, Guild counts the named worker while the check is open and everyone who ran it. The same rules apply to each part. A part of one step cannot check a part of another step that needs different workers. `createWorkItem` refuses it with `not_independent`. Create that check without a parent. A part of a review cannot go to anyone who did the work under review. A part of a work step cannot go to a check agent or a fixed reviewer of the run.

A fixed reviewer or check agent cannot hold **any** work role in this version, even if `never` names fewer roles. In a `reviewed` outline, the two reviewers in the Reviewing phase always review the same result. Approval and start reject the same fixed worker for both. A department can supply both roles if different workers take them.

Workspace members and connections with `workspace_read` see `contract.changed`. The subject of `contract.changed` is the contract id. Its data gives the revision, which fields changed, the newest version number and the approved version number if one exists.

## Run the work

`startContract` creates a work item for a run of an approved version. Supply the inputs in `needs`. The compact UTF-8 JSON object `{"needs":…}` must fit in 32 KiB. The other 32 KiB of the work item's input are available for dependencies, the subject and details added to later orders. Contract numbers must be whole numbers from −9,007,199,254,740,991 to 9,007,199,254,740,991. An error in one input points to `/needs/<name>`. The caller needs permission to create work. The run is a root of its own. The fields `originator_subject`, `creator_ref` and `follows_id` have the same rules as in `createWorkItem`, and `Acting-Run` is refused.

A connected application can start work with the rights of the signed-in member. An agent can start a run with its own key or through its runtime. It needs both `work_perform` and `work_create`. A runtime with `work_create` can also start a run without an agent. It names itself in `Acting-As` and the member in `originator_subject`. A self-calling agent loses authority when its last key is removed. Reading the resulting run follows the work item's visibility rules even without `workspace_read`. Guild checks the starter's authority again before applying later turns. If the starter loses that authority, the current result stays in the history. The run ends with `reason` set to `"access_lost"`. Its `detail` says whether the starter lost membership or the right to give work.

Approval checks all assignments for the person approving them. Starting checks every assignment again for the starter, including roles needed only in later turns. Assign a decision to a named person. A named agent must be active and able to take work from the starter and the originator under its current `access`. An agent that must return values needs `expected_values` in `supports`. A check also needs `commands` there and the exact capability `command:<name>`. A check with `report` set to true also needs `check_reports` in `supports`. Guild checks the command and report support at approval, start, order and claim. Guild checks the assignment again before issuing each later order. If a fixed agent is now paused or switched off, Guild issues the step and holds it with `capacity` until the agent is back. The [usual time limit](coordination.md#when-nobody-takes-it) for work that nobody claims still applies, and the originator then decides. A temporarily silent agent also keeps its assignment. If the agent has been archived or has left, or the assignment no longer qualifies, the run ends with `reason` set to `"order_refused"`. The history names the role or check, and no order from that turn goes out.

**Who may judge.** For a reviewed outline with a `Judging` phase, assign that review to one named agent. A department or a person cannot judge. The judge and anyone who works on or reviews a part of Judging must be independent of everyone who runs a fixed check, works on a part of it or reviews that part. This holds whether the check comes before or after Judging. Guild checks the assignment on approval, start, order, claim and submission. The judge cannot plan, build, repair, read, break or merge in the same run. Exclusions work both ways and cover every attempt and part, including whoever reviews a part. A member of a department can still submit after leaving it if the claim was valid. A silent judge leaves the order pending. The ordinary unclaimed notice does not authorize a substitute.

The root and every child have the same `originator`, the member who started the run or on whose behalf it was started. Each answer records its own authenticated actor. Guild refuses to start if the stored module is missing or its digest differs from `build.module_sha256`.

Each step's `goal` gives its name, role and instructions, its position among orders of the same step in this turn, and the supplied inputs. It lists earlier orders it builds on and their status. Checks, reviews and decisions identify the result and its links. Text with several lines that a person or a worker wrote appears as a quotation, each line after `>`. The briefing carries the earlier results.

For every contract version, the reviewer's briefing gives the values of the work, the plan it depends on and the checks that have answered for this exact result. A check ordered alongside the review may still be running. A new briefing includes checks that have answered since the order. When a review step repeats after a repair, the briefing gives the previous verdict, findings and commit alongside the current commit. Guild follows the dependencies of this result and prefers the same reviewer on the same step. If someone else reviewed it, the briefing names that reviewer. Confirm the difference without starting the review over. A new plan is not a repair of the earlier one. After a refused plan, the challenger checks all of the new plan.

A repair gets the answers that led to it. A new plan after a refusal gets the previous plan and the challenge. A repair or merge also gets the plan that the earlier result depends on. The runner keeps the goal from the briefing when it starts a new session for the same step after a restart. These details do not enter the program or its history bodies.

The goal in a worker's briefing fits in 16,000 characters. A shortened run input points to `input.needs.<name>`, or to the order itself if other evidence leaves too little room. A shortened result or finding names the key and the id of the item with the full text. If even the labels and short excerpts would exceed the limit, the last line counts the omitted fields and lists the keys and ids of their items. A question to a person names only the key.

While an agent holds the step, it can use `getWorkItem` to read the full results that Guild supplies as evidence in its briefing. This permission ends with the run. It applies only to those items in the same unerased contract run. It grants no access to lists, children, artifacts, messages or history and no right to write. The [usual rights for direct blockers](workers.md#connect) still apply. A key in a decision or note about a returned plan identifies that plan. It gives the challenger no right to read it. The challenger reviews the new plan.

A decision question repeats the goal. Directly below the title, **Why you are asked** names each failed step, check that did not pass or could not run, and review that requested changes. Each line gives the step name, item key and result. A plan question says the plan is waiting for your answer.

For other decisions on a completed result, if at least one check or review ran and all passed, Guild says “Every check and review of this result passed. This workflow asks a person here.” If the input named by `reviewed.vote_input` is true and the release choice leads from `Deciding` to `Merging`, Guild says “Every check and review that ran passed, and this run asks before every merge.” With no checks or reviews on the result, Guild says “The workflow is waiting for your answer.”

The role comes next, followed by the order, its status, who did the work and the commit, if any. Only completed orders contribute a summary or values. The question shows the declared values, branch and link, and points to the item for any extra values.

**What was found about it** lists the checks and reviews of that exact result with their authors, verdicts and findings. Negative results come first, then the rest. Each group keeps its answer order. Reports and review text appear only here. A repair and the judge see findings in the same order in their briefings. If a step could not run, the question names the step, gives the reason and identifies the run for `listRunLog` when one exists.

When a run reaches the limit on new plans, the handoff question says how many it used, or that none were allowed. When repairs run out, it shows the last round and points to earlier rounds across merges, newest first. Earlier rounds include failed work and work that had a check, review or decision. The run inputs come last.

Guild aims to fit the question into 16,000 characters. It keeps **Why you are asked** in full. It shortens inputs first, then older findings and reports in answer order, then the end of the result values. Each shortened field points to the work item with the full text. If needed, Guild leaves out the last inputs and points to `input.needs` on the root item. With an outline much larger than the built-in ones, even the remaining lines can exceed 16,000 characters. Guild sends the longer question so the status, commit and every verdict stay in full.

Work that acts on a result carries its checks and reviews in brief and the answered decisions on that result, newest last. Guild writes `Decided in this run: <question>. <answer>, by "<name>", a person, on <UTC time>. It is about exactly this commit: <commit>.` The last sentence applies when the result has a commit. For an automatic merge Guild writes `No person has to approve: <check> passed for this commit, and the run was started with <input> = no.` For a reviewed plan, `<input>` is the name in `reviewed.vote_input`. Other plans use `input.needs.ask_before_merge` and display `ask_before_merge = no`. The review of the merged result gets its own check. A quoted line never records a decision.

With the three decision inputs, the judge and the person see the accepted plan, exact commit, positive and negative reviews, and both risk reports when the commands ran. A required check with a missing, blank or invalid report cannot pass. Its evidence gives the reason `no report` together with any timeout or nonzero exit code. The merge order names the judge, the person or the commands that released the commit. These details come from the orders and their answers. Report text never selects who can approve.

To request a new plan, send the exact `reviewed.replan_choice` in `answer.text`. You can add `answer.note` with up to 2,000 characters for the next planner. Only this choice on a plan decision accepts a note. Until a plan is accepted, each new planner and challenger sees who returned each plan and when. The decision line names the plan by its work item key even when there is no note. Each note repeats that key. A returned plan is never the accepted plan. The last plan question omits the return choice. After the role description, Guild adds “You can no longer ask for another plan. Choose one of the offered answers.” Guild seals the note with the answer, quotes it in the next plan order and removes it on erasure. The challenger can read the note in that new order. The judge can read it if that plan is accepted. The note never enters the program input or history body.

A decision stands alone. Finish every open order before issuing it and wait for its answer before issuing anything else. A vote names the latest successful work result. A decision without a release may also name a failed order if no successful work followed it. In the outline, a `decide` step can name in `release` the one option that lets work go on, exactly as it appears in `options`. Only the declared `reviewed.replan_choice` on `PlanDecision` can instead request another plan, charging the same budget as a rejected challenge. If an older question still offers that choice at the limit, choosing it ends planning. The program asks who takes over or stops the run. All other refusals must stop the run. Without `release`, every answer requires that end. A signed-in person answers the question. To cancel the question, close its step instead of declining it. A failed decision also requires the program to stop. If it tries to continue or report success, the turn is invalid. A successful end adopts the latest successful work in answer order.

A worker returns the declared values in `result.output.values`. A review or check names the exact result in `input.subject`. When a result gives a commit, the worker sees its full id before the run inputs in the goal and in `input.commit`. The goal and `input.branch` also give the branch if the worker returned `branch` or received one. If repeating a long branch would exceed the input limit, read it in full in `input.needs.branch`. Work that depends on a single such result gets the same details, even when the dependency names a decision or review of that result.

A review lists a required boolean `approved` and optional text `findings` in `expected_values`. Return `true` for approval and `false` to request changes. A check goes to the agent approved for `input.check.run`. The agent returns `command`, `exit_code`, `duration_ms` and `output_sha256`. A timeout or nonzero exit never counts as a pass.

When an outline sets `reviewed.delegate_input`, approval and start require `report` on both risk checks. A check with `report` set to true passes only with exit code zero, no timeout and a nonblank `result.output.values.report` of at most 2,048 UTF-8 bytes. Guild lists `report` as optional in `expected_values` so that a missing report can be submitted. A missing, blank or oversized report gives a negative verdict. The check still ran. Only the command decides what the text means. A report within the limit stays with the evidence even after a nonzero exit or timeout. Treat this text as untrusted.

The runner discards an oversized file in full. For a valid file it removes known secrets before it applies the byte limit to the text it sends. If the replacements make the text too long, it stops at the last complete character within the limit.

Under the default failure policy, a retryable failure tries the same item again. Checks and reviews in a `reviewed` outline get at most two attempts and other steps get three by default. With delegation off, Guild then asks the originator whether to continue or cancel. Lower limits still apply. Retries cost no repairs. The question names the step, the reason and the run for the log, including when a worker returns the step with `counts` set to true. If the last lease expired, it says the runner stopped answering. The program receives no answer during retries or while the question is open. Cancellation delivers one failed step.

For a review or check ordered for a commit, `commit` is also a required expected value. Guild refuses a different id even on a negative verdict. The order stays open for a corrected answer. For a check, `input.check.commit` also contains the requested id.

A result above a spend limit waits for a decision. Accepting it delivers the original worker's answer. If a fixed assignee leaves or becomes a viewer, the step fails with `assignee_gone`. Guild cancels an unanswered decision question and stops the run without answering on behalf of the person. For other steps the program receives the failure.

Guild checks department and role membership when a worker claims a step. The step returns to the department if the chosen worker declines, loses membership before claiming or releases the step after losing membership. A worker who loses membership after claiming can still submit a result, so an admin who does not want the result must cancel the step.

The run item and its orders use the default [failure policies](coordination.md#failures). Only the contract can issue another order after a step fails. A worker can choose `on_failure` and `blocker_failed` for parts below a step. A failed or canceled part closes as ordinary work. Only the outcome of the step goes to the program.

The originator can use a [member key to withdraw](security.md#what-needs-a-person) a step waiting for any open decision. Guild cancels the ask and reports the step's failure to the program. Closing a `decide` step itself requires a signed-in person. Withdrawing the whole run cancels every open step and question without sending another answer to the program.

For a department step, the [ordinary routing rules](coordination.md#assign) apply. If the leader is unavailable, lacks access, passes or misses the question, the escalation contact can choose a worker within the approved department and role. Only this routing choice passes to the contact. A review or decision stays with its approved assignee. To ask the same leader again, the contact sends `assignWorkItem` without an assignee. If nobody can be asked, Guild sends the usual `work_item.unrouted` notice.

Only the contract can add direct children to the run item. Its approved outline sets the order limit, including End. Workspace and department `max_children` limits apply to parts a worker creates below a step. Changing those limits leaves the run's order limit unchanged.

An explicit `max_descendants` on the workspace or the run's department counts the whole tree below the run item, including workers' parts. If either limit is below the outline's order limit, `startContract` returns `invalid_request` and creates nothing. The error names the limit, its value and how many orders the workflow may need. The field is `/version` if the caller supplies a version and the empty string otherwise. An equal limit permits the run to start.

By default, the run item adds the outline's order limit to the ordinary descendant allowance so parts leave room for later orders. Workers' parts keep the ordinary limits on descendants and depth. If the originator lets a step go past the descendant limit, the run item gets the same extra allowance. Limits on runs per period and spending still apply.

Closed runs have no open steps. A failed step goes back to the program. It can order another attempt. Guild checks the whole turn against the outline before creating any children. If the program exceeds the step or concurrency limit or gives an invalid turn, the run fails. The limit in days counts from the start of the run. Stopping the workspace does not extend the deadline.

In the graph, decision evidence includes the `choice`, who answered (`by`) and the time of the answer (`at`). An example shows the outcome `chosen` and omits decision evidence.

A check records the command, exit code and duration in milliseconds. Its evidence includes the command’s `report` when supplied within the byte limit. If the agent stops the command at its time limit, `timed_out` is true. Otherwise the field is absent, even if the command itself exits with code 124. The evidence gives the full id of the commit that the command ended on, if known. A check ordered for a commit passes only if the two ids match.

`output_sha256` covers the raw bytes of standard output and standard error in arrival order. The agent can also report `output_bytes`, the number of bytes it hashed, and `argv_sha256`, the SHA-256 of the program and arguments as UTF-8 with a zero byte after each.

The run item carries `contract`. Each step is a child work item with `step` pointing back to the run item. When a question has `closed` set to true, the answer must equal one of its choices. A question without that field still accepts free text.

When the run starts with the input named by `reviewed.delegate_input` set to Yes, exhausting retries on a step sends one failure to the program. The earlier attempts send none. A part below a step still asks a person if it exhausts its own retries or has no eligible reviewer left. Workspace stops, spend limits and the controls on ordinary work still apply.

If that run ends as `stopped`, read the root with `getWorkItem`. The [OpenAPI contract](openapi.json) describes `result.output` in the `StoppedResult` schema. It includes `open_points` and `merges`. Each open point names the step, order, reason, key and work item ID. It includes the findings or report and commit when available. The `item` and `log` paths open the full work item and the run log when there is a run. The merge list records completed merges, even if later checks failed. Only points with `findings` include `cut`. It is true if Guild shortened the findings and false otherwise. If the output would exceed 64 KiB, `omitted` counts entries left out.

Guild builds this response from items the caller can read. A partial view sets `partial` to true. An empty merge list then means no *visible* merge. Erased histories supply no open points. This display does not adopt a successful result or change the history. With delegation off, a stopped run has no result. A delegated run ending as `failed` also has no open points. This can happen if the judge leaves before the order or stays silent until the run deadline.

A workspace stop adds a `stopped` entry to every live run. The run stays `running` and `ended_at` is absent. A worker can still report an outcome under the [ordinary stop rules](workers.md#when-a-workspace-is-stopped). The history includes that event and its turn. New work cannot be claimed during the stop. Resuming the workspace adds `continued` to each live run. Both entries record `workspace` as the reason and identify the actor in `by`. The operator's explanation stays in the platform audit. When the program itself ends a run as stopped, `ended_at` is present and a workspace resume leaves the run closed.

Anyone who can read the run item can make these calls.

| Call | What it shows |
| --- | --- |
| `getContractRun` | The version, run state, step counts, reason for ending and latest history entry number and hash |
| `getContractGraph` | The steps, how they depend on each other, who does them, what they wait for and the evidence for each result |
| `listContractHistory` | A page of entries. Each contains the hash of the previous entry. After erasure `erased` is true, the body is absent and its hash remains |
| `verifyContractRun` | Whether each entry follows the chain, differs or has an erased body |

### Read the counts and state

- `steps.ordered` counts every order that Guild carried out, including End. A turn that Guild refuses is in the history and does not raise this count. While the run is open, `steps.open` counts the steps without an answer. End is never open, and nothing is open after the run has ended. `steps.limit` is the step limit in the outline.
- Wherever `head` is a number, it is the run's `head.number`.
- On a step item and a graph node, `number` counts orders from 1 in the order the contract gives them. The same step can run more than once. `step` identifies its number in the outline and `version` identifies the contract version that gave the order. Older replies can omit both fields.

The run has an `ended_at` time exactly when its state is no longer `running`.
At that point `ended` gives the same `reason` and optional `limit`, `code` and `detail` as the final history entry.
Open runs and runs that ended on older servers omit `ended`.

| State | Meaning |
| --- | --- |
| `running` | The run is still open, also while its workspace is stopped. The history then records `stopped` and, when work resumes, `continued` |
| `done` | The contract ends with a result |
| `stopped` | The program stops without adopting a result or the person assigned to a decision leaves or becomes a viewer |
| `failed` | A fault ends the run. For example, the contract fails to answer within its limits, gives an order outside its outline or needs more work items than a limit allows, or whoever started the run loses the right to give work |
| `canceled` | Someone closes the run item |

### Read the graph

A node's `id` is its order number as text. The start has number 0, id `"0"` and wave 0. Each turn that gives one or more orders starts a new `wave`, counting from 1 without gaps. Nodes come in order by wave, then by number. Start and end have no `step`. Guild includes the version on every order.

Each pair of nodes has at most one edge. Use the first rule that fits.

1. `result` goes from an order to a check, review, decision or end about its result.
2. `after` goes from each order a work step builds on to that step.
3. `order` goes from each order answered since the preceding wave to each new order. In the first wave it comes from the start.

| Node | `outcome` |
| --- | --- |
| Work with a result | `done` |
| Check | `passed` or `failed` |
| Review | `approved` or `changes` |
| Decision | `chosen` |
| Step that ends without a result | `failed` or `canceled` |
| End | `done` with a result, `canceled` when the contract ends without one |

A check, review or decision becomes `stale` when the same step of the outline is ordered again for a later result. Work becomes `stale` when later work in the same role finishes successfully. A plan or a merge does not by itself make evidence stale. A stale node keeps its `outcome`. The field `replaced_by` gives the id of the node that takes its place. In an example every node is `planned` and carries the outcome the example assumes.

The graph sets `partial` when the caller cannot see all steps or the saved program state was erased. It omits hidden work and edges to or from it.

### Move a run

`moveContractRun` is not available yet. It returns `404 not_found`.

## Check the history

For an event that answers work, a check or a review, `listContractHistory` includes `evidence` alongside `body` if the caller can see the child and the run has not been erased. It uses the graph's values, check verdict and report, or review verdict and findings. Review findings stop at 500 characters with `cut` set to true if more follows. Read the work item for the full findings. Guild adds evidence only to the response. Exclude it when computing the hashes.

A person's decision has no separate `evidence` in the history. The event already records the choice and who made it. The person picks one of the listed options and the event has no comment field.

Anybody who has the entries can repeat the hashes. Whole numbers are unsigned, 8 bytes long and big-endian.

- `number` counts from 1. `prev` of the first entry is 64 zeros.
- `contract` is the hash of the version that is in force from this entry on.
- Keep the exact text of `kind` even when you do not recognize it. The hash includes that text.
- `body` is a JSON object. `body_sha256` is the SHA-256 of its text in the canonical form of [RFC 8785](https://www.rfc-editor.org/rfc/rfc8785), as UTF-8.
- `hash` is the SHA-256 of these parts in this order: the text `guild-contract-history-1` and a line feed, `number`, the 32 bytes of `prev`, the 32 bytes of `contract`, the length of `kind` and its text, `at` in milliseconds since 1970, and the 32 bytes of `body_sha256`. A length counts bytes. Guild gives `at` in whole milliseconds, so nothing is rounded.

The following history uses the [outline](../contracts/builder/tests/small/outline.json) and
[program](../contracts/builder/tests/small/contract.rs) of the small example, including their final line feeds.
The draft input is present and hidden. Work order 1 returns no output fields.
Reviewer 2 approves that result and the last turn adopts it. Each call has a budget of
25,000,000 fuel units. The bytes and fuel come from the
[engine run](../crates/contract-builder/src/tests.rs). The assignments and times illustrate how to record it.
The service also records delivery `facts` on each event.

```json
[
  {
    "number": 1,
    "prev": "0000000000000000000000000000000000000000000000000000000000000000",
    "contract": "e51dcb6d6cb808797f022ee85d25f04f509480207708b984daca5c3c1561cddb",
    "kind": "started",
    "at": "2026-12-31T12:00:00.123Z",
    "body": {
      "approval": {
        "approved_at": "2026-12-31T11:59:00Z",
        "approved_by": "mem_01kd2yq6v8w3x5z7a9b1c2d3e4",
        "checks": {},
        "hash": "e51dcb6d6cb808797f022ee85d25f04f509480207708b984daca5c3c1561cddb",
        "revision": 1,
        "roles": {
          "reader": {
            "id": "mem_01kd2yq6v8w3x5z7a9b1c2d3e5",
            "type": "member"
          },
          "writer": {
            "id": "mem_01kd2yq6v8w3x5z7a9b1c2d3e4",
            "type": "member"
          }
        }
      },
      "engine": {
        "abi": "wasm32-le64-v1",
        "metering": "wasmi-2.0.6-default-eager",
        "profile": "contract-v1",
        "release": "0.1.0",
        "runtime": "wasmi v2.0.6 [deterministic,extra-checks,memory64,portable-dispatch,simd,stable,std,validate]\nwasmi_collections v2.0.6 [std]\nwasmi_core v2.0.6 [deterministic,memory64,simd,std]\nwasmi_ir v2.0.6 [memory64,simd,std]\nwasmparser v0.228.0 [features,simd,std,validate]\n"
      },
      "format": 1,
      "limits": {
        "answer": 65536,
        "depth": 1024,
        "fuel": 25000000,
        "input": 65536,
        "memory": 16777216,
        "output": 65536,
        "program": 1048576
      },
      "module_sha256": "991180af3a3f131f81f7d395e75f3f47e48ab7ce94274cbc6c41bb274a0da89e",
      "needs": "AQAAAAAAAAABAAAAAAAAAAMAAAAAAAAA",
      "version": 1
    },
    "body_sha256": "4c781c681444c9d10739ceaa67c7b36ba97b303be1dafb577c317ec113f7356b",
    "hash": "5b54df31e91dd66f6a946f2afbba46a81a2dc121642df6d121558623e73f60e7"
  },
  {
    "number": 2,
    "prev": "5b54df31e91dd66f6a946f2afbba46a81a2dc121642df6d121558623e73f60e7",
    "contract": "e51dcb6d6cb808797f022ee85d25f04f509480207708b984daca5c3c1561cddb",
    "kind": "turn",
    "at": "2026-12-31T12:00:01.123Z",
    "body": {
      "fuel": 21234,
      "orders": "AQAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAABAAAAAAAAAAAAAAAAAAAA",
      "state": "AQAAAAAAAAADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAA=="
    },
    "body_sha256": "e15b5d723e937fd75bb5fec2a473923d15ae5d23f80fe958bb2547b4372428dd",
    "hash": "0568fbe70c766969aeab68264da6a45e613e38b42c49b718dd35c2fc96e8051b"
  },
  {
    "number": 3,
    "prev": "0568fbe70c766969aeab68264da6a45e613e38b42c49b718dd35c2fc96e8051b",
    "contract": "e51dcb6d6cb808797f022ee85d25f04f509480207708b984daca5c3c1561cddb",
    "kind": "event",
    "at": "2026-12-31T12:00:02.123Z",
    "body": {
      "event": "AQAAAAAAAAABAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
      "order": 1
    },
    "body_sha256": "c726d1cf6e913c18387875ebcc0682f73a70d3e59e6d1146b1f698c3b805b2d8",
    "hash": "7adaad0651a2909bb15b217596f5bb61ba9ba7c94d633023d2f648a7ab7dcdc0"
  },
  {
    "number": 4,
    "prev": "7adaad0651a2909bb15b217596f5bb61ba9ba7c94d633023d2f648a7ab7dcdc0",
    "contract": "e51dcb6d6cb808797f022ee85d25f04f509480207708b984daca5c3c1561cddb",
    "kind": "turn",
    "at": "2026-12-31T12:00:03.123Z",
    "body": {
      "fuel": 30837,
      "orders": "AQAAAAAAAAABAAAAAAAAAAIAAAAAAAAAAgAAAAAAAAACAAAAAAAAAAEAAAAAAAAA",
      "state": "AQAAAAAAAAAKAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAACAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
    },
    "body_sha256": "a3dd5ba2a94be378e67841f6d39e4fe092f11e421145fc9cca83cbedda9280d0",
    "hash": "5a90a887212d3e189b3953f0b90e580d92d9ff7d38ea44866b9c027f3660d0f6"
  },
  {
    "number": 5,
    "prev": "5a90a887212d3e189b3953f0b90e580d92d9ff7d38ea44866b9c027f3660d0f6",
    "contract": "e51dcb6d6cb808797f022ee85d25f04f509480207708b984daca5c3c1561cddb",
    "kind": "event",
    "at": "2026-12-31T12:00:04.123Z",
    "body": {
      "event": "AQAAAAAAAAACAAAAAAAAAAIAAAAAAAAAAgAAAAAAAAABAAAAAAAAAAEAAAAAAAAAAgAAAAAAAAA=",
      "order": 2
    },
    "body_sha256": "2271f2cc0cd407e4ec88d3a6afd97d75347546a649664dc889f6f115f5806011",
    "hash": "4df512bf072d452139a4687c35694391e66ba1f63297e29aac3c2fe4c711b298"
  },
  {
    "number": 6,
    "prev": "4df512bf072d452139a4687c35694391e66ba1f63297e29aac3c2fe4c711b298",
    "contract": "e51dcb6d6cb808797f022ee85d25f04f509480207708b984daca5c3c1561cddb",
    "kind": "turn",
    "at": "2026-12-31T12:00:05.123Z",
    "body": {
      "fuel": 27373,
      "orders": "AQAAAAAAAAABAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAEAAAAAAAAA",
      "state": "AQAAAAAAAAADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAADAAAAAAAAAA=="
    },
    "body_sha256": "8a2792664bc12b85cb83cd7f3a8bb852ec86a3af3659cd91c22ebf5824cedafc",
    "hash": "3ebb10f31545825ec071950cbc41c80cb01d156068d080f3d3f8372e9d706d1a"
  },
  {
    "number": 7,
    "prev": "3ebb10f31545825ec071950cbc41c80cb01d156068d080f3d3f8372e9d706d1a",
    "contract": "e51dcb6d6cb808797f022ee85d25f04f509480207708b984daca5c3c1561cddb",
    "kind": "ended",
    "at": "2026-12-31T12:00:06.123Z",
    "body": {
      "outcome": "done",
      "reason": "contract",
      "result_of": 1
    },
    "body_sha256": "d8f3759f341298ca41168d7a727f1099a3a4c6e29dc594d645a46d9a2245d210",
    "hash": "988cb2e1f95d147d147de5ec44c2b5dc70705e44fc2536fcc38bf84739a020d0"
  }
]
```

| Kind | Fields of the body |
| --- | --- |
| `started` | `version`, `module_sha256`, `logic_sha256` when the builder supplies it, `approval` as in `getContractVersion`, `needs`, `engine`, `limits` and `format` |
| `event` | `order`, the number of the order that it answers, `event` and the delivery `facts`, with `reason` set to `assignee_gone` if a fixed assignee left or became a viewer |
| `turn` | `state`, `orders` and `fuel` |
| `moved` | `from_version`, `to_version`, `by`, and for the new version `state`, `module_sha256`, `approval`, `engine`, `limits` and `format` |
| `stopped`, `continued` | `reason`, and `by` if somebody caused it |
| `ended` | `outcome`, `reason`, `limit` for a work tree limit, `code` for an invalid turn, `detail` for lost access, a refused order or the loss of a decision maker, `by` if somebody caused it, and `result_of`, the number of the order whose result the run adopts |

Verification compares the saved steps with the orders in the history. Each step keeps the phase
of the turn that issued it and has a work item of its own. Each decision also has a question of
its own. Other steps have none.
While the run is in progress, each unanswered order counts as open. Every ended run has zero
open steps. Verification checks the end even when an older server omitted `ended` from the run.

| State or end reason | Meaning | Orders with a saved step |
| --- | --- | --- |
| Running | The history has no `ended` entry. | All orders |
| `"contract"` | The program ordered a successful end or a stop. | All except the end order, which still counts toward `ordered` |
| `"closed"` | The run item was closed. | All orders |
| `"assignee_gone"` | The person assigned to an open decision left or became a viewer. | All orders, including the unanswered decision |
| `"access_lost"` | After an answer, Guild found that the starter had lost membership or permission to give work. | All recorded orders. Guild recorded no new turn. |
| `"order_refused"` | Guild could no longer issue a later order. | All except the last turn's orders |
| `"invalid_turn"` | The program failed to return an allowed turn within its limits. | All recorded orders. Guild recorded no new turn. |
| `"work_limit"` | The next orders would exceed a work tree limit. Only this reason can include `limit`, one of `depth`, `children` or `descendants`. Older runs can omit it. A depth limit can block the first turn. Workers' parts or a lower `max_descendants` can leave too little room for later orders. | All except the last turn's orders |
| `"time_limit"` | The run reached its deadline. | All orders |

For `work_limit` and `order_refused`, the end immediately follows the turn. A work limit can
apply on the first turn. A refused order before the first answer leaves no run.
Only a `contract` end with outcome `done` adopts a result. Its order number must match `result_of`.
Only `access_lost`, `order_refused` and `assignee_gone` can include `detail`.

For `invalid_turn`, read `code`.
Verification checks the code against the replay. Older histories can omit it.

| Code | Meaning |
| --- | --- |
| `too_much_computing` | The program used up its computation budget. |
| `too_much_memory` | The program exceeded its memory or call depth limit. |
| `step_not_allowed` | The program failed in another way, including a forbidden step or an unreadable or oversized answer. |

Store `needs`, `event`, `state` and `orders` as padded base64 of complete
[format 1 frames](../docs/decisions/0015-contract-kit.md#format-1). Each word is an
unsigned 64-bit little-endian integer. This byte order applies inside frames only.

- `needs` is the start input. `event` is the version word and one event.
- `state` is the version word, count of state words and those words.
- `orders` is the version word, count of orders and those orders.
- Reject an unknown version, an incomplete frame or trailing bytes in any field.
  To reproduce a turn append the orders frame without its first eight bytes to the
  complete state frame. To reproduce a next input append the state and event frames
  without their first eight bytes to the complete needs frame. Each reconstructed
  frame must fit in 65,536 bytes.

`format` 1 covers the frames, the delivery facts and the rules of a turn together. A change to any of these raises the format number. `engine` holds `release`, `runtime`, `metering`, `profile` and `abi` as text, and `limits` the limits of the engine under its own names. A field without a value is left out. A later version of Guild can add fields to a body, and the hash covers them.

In `started` and `moved`, `module_sha256` is the SHA-256 digest of the module in lowercase hexadecimal.

The `facts` on an event record the checks that depend on the workspace. They contain flags and numbers for the delivery rule. A principal number identifies the same actor or owner within one run. For work and review results, the membership flag records the check at claim, even when a person accepts the result later. Guild checks a person's right to decide when they answer.

Verification runs the module again with the stored inputs, states and events, and compares every byte. It checks the fuel count under the recorded meter. If this server lacks the recorded engine or ABI, it reports which one is unavailable with `503 unavailable`. The graph remains readable. Each server verifies one history at a time on a separate worker. While it is busy, another verification gets `503 unavailable`. Live turns of built-in and authored workflows use separate workers. Each server admits one authored call per workspace owner at a time. A busy engine returns `503 unavailable`. Retry the same request. An entry is `erased` if a body that it needs is gone. The result has `ok` set to true only if all entries follow and the last hash is the stored head.

Erasing text from the author of the version, the starter or a worker who answered removes the affected run’s history bodies, saved program state and any `ended.detail` text. The reason, limit and code remain. Guild cancels any such run still in progress before removing its inputs. History numbers, times, hashes and links remain available. The author supplies each step's title, goal and expected values. Erasing the starter leaves those fields in place when the author is someone else. Guild is the author of built-in contracts. Erasing the person who imported a built-in contract has no effect on runs or histories solely because they imported it.

Send an [idempotency key](http.md#repeat-a-request-safely) to create a contract, publish a version or start a run. Approval and revocation name the state you want and need no key.

### Replay a turn

The [test module](../crates/guild-service/tests/contract_fixture/guest.rs) takes the number 3 as its only input here. It orders one piece of work. The worker completes it with no declared output values. The next turn adopts that result.

| Entry | Field | Complete frame in base64 |
| --- | --- | --- |
| 1 | needs | `AQAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAwAAAAAAAAA=` |
| 2 | state | `AQAAAAAAAAADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAA==` |
| 2 | orders | `AQAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAABAAAAAAAAAAAAAAAAAAAA` |
| 3 | event | `AQAAAAAAAAABAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==` |
| 4 | state | `AQAAAAAAAAADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAA==` |
| 4 | orders | `AQAAAAAAAAABAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAEAAAAAAAAA` |

Decode each frame separately. Words inside a frame are unsigned 64-bit integers in little-endian order. Give the whole `needs` frame to `start`. For `next`, append the state from entry 2 and the event from entry 3 to that same input, dropping the first eight bytes of each appended frame. Each input and each complete turn must fit in 65,536 bytes.
