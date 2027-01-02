# Chrono Harness Engineering

## Version 2

Give a goal, set **Show plan** to **Yes**, **Ask before merge** to **No** and **Agents decide** to **Yes**. Confirm the plan once after an independent review. After that, you decide on a merge only when the change could delete data, including when the checks cannot tell. An independent judge decides on other risks. If the run gets stuck, it stops and returns its open points to whoever started it.

### Choose how much to decide

The [outline](../../contracts/built-in/chrono-harness-engineering-v2/outline.json) requires all four inputs. Set `goal` to the change you want, the expected result and a way to test it. The three choices apply throughout the run.

| Input | Yes | No |
| --- | --- | --- |
| `show_plan` | Decide on each plan the challenger accepts. | Build as soon as the challenger accepts. |
| `ask_before_merge` | Ask you before every merge, even when agents decide. Skip the two risk checks. | Run both risk checks and use the table below. |
| `agents_decide` | Let the judge decide on other risks when deletion has been ruled out. A stuck run stops without a handoff question. | You decide on any risk that needs approval. A stuck run asks who takes over. |

The planner changes nothing. Plan returns the purpose of the change in `purpose`, what must stay true in `invariants`, what to prove in `proofs`, what only tests cover in `tests`, what to assume in `assumptions` and one observation that could disprove the plan in `falsifier`. The challenger tries concrete inputs, event orders and old records. A refusal sends the findings back for another plan.

Under **Shall we build this plan?**, Guild says the plan is waiting for your answer. Choose one option.

- **Build it** approves this plan. Repairs follow the same plan without another plan vote.
- **Plan again** returns the plan for revision. You can add a note of up to 2,000 characters. Until a plan is accepted, the planner and challenger see which plan you returned and when, even if you left no note. The challenger reviews each new plan in full. You and the challenger share two replans after the first plan. On the last plan, only **Stop** and **Build it** remain. If the challenger rejects that plan, the stuck-run rule applies.
- **Stop** ends the run before anything is built. A failed plan decision also stops the run.

### Review and merge the change

Build and Repair both return an HTTPS `link`, the proposed `commit`, the test or proof that failed before the change in `failed_before` and the evidence in `evidence`. Separate what is proven, tested and assumed. Give the full commit ID, 40 or 64 lowercase hexadecimal digits.

Guild runs `test`, `prove` and `rules` together. Only three passes send the same result to the reader and breaker. The reader checks the change and its evidence against the goal, plan and documents. The breaker looks for a counterexample such as a lost answer, a second server or an old record. Both must approve.

**Ask before merge** set to **Yes** always sends the commit to the person. Otherwise Guild waits for both `safe` and `keeps_data` on this commit, in either order. **No pass** includes a negative answer, a missing report or a check that could not run.

| `keeps_data` | `safe` | Agents decide | Next |
|---|---|---|---|
| No pass | Any | Either | Person |
| Pass | Pass | Either | Merge |
| Pass | No pass | Yes | Judge |
| Pass | No pass | No | Person |

**Why you are asked** appears just below the merge question. If `keeps_data` exits with code 4, this section names the data check, its item key and the exit code. With **Ask before merge** set to **Yes**, the two risk checks do not run. Guild says “Every check and review that ran passed, and this run asks before every merge.”

Read the report under **What was found about it** before deciding. Negative findings come first here and in the briefings for Repair and the judge.

The person or judge sees the plan, exact commit, both reviews and available risk reports. Only **Yes** from the person or approval by the assigned judge releases that commit. A refusal or failed decision stops the run. A judge who has yet to answer leaves it waiting. There is no fallback vote. An earlier decision cannot release a later result.

Merge exactly the approved change and return the merged `commit`. Guild starts `full` and `deployed` together as soon as the merger reports that commit. After both pass, the tester tries it as a person would, from the first click to the result. Approval ends the run with the merged commit.

### Bind the seven commands

Bind each name to a trusted command in the [runner configuration](../runner.md#let-an-agent-run-your-commands-and-nothing-else).
Keep the programs outside the checkout so a change cannot alter its own checks.
Check the requested commit and exit zero only when the conditions below hold. A nonzero exit or timeout is a negative answer.
Set `timeout_seconds` above the longest time each command can take. Allow time for the entire suite in `full` and for the rollout and the check in `deployed`. Checking too early can give a negative answer on the previous commit. Each failed round costs one of the three repairs.

| Command | When to pass |
| --- | --- |
| `test` | The proposed commit builds and its tests pass. |
| `prove` | All applicable proofs pass. Plant one mistake per proof in a fresh copy and check that exactly that proof fails. Report what was proven. If no proof applies, explain why in the report. |
| `rules` | Dependencies respect the repository boundaries. The function register lists each function as proven or explains why it is a thin input or output wrapper. Formatting, documents and contracts pass their checks. |
| `safe` | The proposed commit meets the repository rules for merging without further review of risks such as sign-in, billing or automation. Report the risks checked and the findings. |
| `keeps_data` | The check can rule out deletion of data by the proposed change. Examine the affected operations and migrations. Report the evidence. If any path could delete data or the check cannot tell, return a nonzero exit and explain why. |
| `full` | The complete test suite passes on exactly the merged commit. |
| `deployed` | Wait for the merged commit to run on the test system, then pass a small check on that commit. |

When an outline sets `reviewed.delegate_input`, the builder, approval and start all require `"report": true` on both risk checks.
The `prove`, `safe` and `keeps_data` runners must advertise `check_reports`. Each command must write nonblank UTF-8 text of at most 2,048 bytes to `CHECK_REPORT_FILE`. Exit zero without a valid report cannot pass. The graph and history show valid reports even on a negative answer. Report text informs the decision. Guild uses the verdicts to choose who decides.

For example, a proof command can save its summary in the empty file supplied by the runner.

```sh
#!/bin/sh
set -u
code=0
summary=$(harness prove --check-mistakes 2>&1) || code=$?
[ -n "$summary" ] || [ "$code" = 0 ] || summary="Exit code $code without any output"
printf '%s\n' "$summary" | tail -c 2000 | iconv -c -f UTF-8 -t UTF-8 > "$CHECK_REPORT_FILE"
exit "$code"
```

Write the report before you pass on the exit code. Otherwise a failed check reaches the builder, the judge or the person without its reason. A check that ends with 0 and says nothing still has no report, so it cannot pass. The sample keeps the last 2,000 bytes, because the runner [omits a report that is too long](../runner.md#read-a-command-report) or not valid UTF-8.

### Assign the roles

A named person approves. The judge must be one named agent, even if you choose to vote on every merge. Guild refuses approval if the judge is also the assigned agent for any check. Different agents may share an owner. The judge can also challenge the plan and try the merged result. The judge cannot plan, build, repair, read, break or merge in this run. Guild checks both directions, including earlier attempts and reviews of parts of the work.

| Assignment | May share with | Must stay separate from |
| --- | --- | --- |
| Planner, builder, merger | Each other and the approver | All reviewers, judge and check agents |
| Challenger | Either reader or breaker, judge, tester and checks | Planner, builder and merger |
| Reader | Challenger, tester and checks | Breaker, judge and all work roles |
| Breaker | Challenger, tester and checks | Reader, judge and all work roles |
| Tester | Challenger, either change reviewer, judge and checks | Planner, builder and merger |
| Judge | Challenger and tester | Planner, builder, reader, breaker, approver, merger and checks |
| Check agent | Other checks, challenger, reader, breaker and tester | Planner, builder, merger and judge |
| Approver | Other eligible roles as a person | Judge and check agents |

The builder, reader, breaker and judge need four different workers. The [two-server tests](../../crates/guild-service/tests/contract_fixture/harness_v2.rs) finish runs with both of these teams.

| Person | First agent | Second agent | Third agent | Fourth agent |
| --- | --- | --- | --- | --- |
| Approves only | Plans, builds and merges | Challenges, reads, tests and runs all seven checks | Tries to break the change | Judges |
| Plans, builds, approves and merges | Challenges, judges and tests | Reads and runs all seven checks | Tries to break the change | None needed |

With one person who only approves, the minimum is four agents. With one person who also does the work, three agents suffice. Both numbers need the seven commands to run on agents that also review. An agent on [Guild's own runner](../runner.md#let-an-agent-run-your-commands-and-nothing-else) either works with a model or runs commands. Add one check agent if you use that runner, so five agents, or four if the person also does the work.

In the second team the person approves their own work. Neither their plan vote nor their merge vote is independent. For an independent vote, assign a second person as approver. With **Agents decide** set to **Yes**, the judge independently decides on other risks only when the data check passes and a vote is optional. Possible deletion still goes to the approver.

**Who may judge.** Keep the judge and anyone who helps with Judging separate from the workers on fixed checks, including checks after the merge. Both [ways to review a part](../../spec/workers.md#two-ways-to-get-a-review) count on each side.

Keep an independent leader or coordinator for reviews of parts under Plan and Build. Agents assigned to checks or named as challenger, reader, breaker, judge or tester cannot review those parts. If the department leader is ineligible and no independent coordinator is available, the review goes to a person even with **Agents decide** set to **Yes**.

You can assign a department to any role except approver and judge. Guild checks who takes the work. A department covering both change reviews needs two eligible workers. Anyone who reviews a part counts as a worker of that step, whether they receive a review request or a separate check.

For example, a department of two agents covers Read and Break. Its leader reviewed a part of Build, so only the other agent can take Read. Break then waits with `capacity` until a third eligible member joins. Finishing Read does not make its reviewer eligible for Break.

Approval reports `needs an assignee` at `/roles/<name>` for a missing role and `needs a check agent` at `/checks/<name>` for a missing command assignment.
A named agent must be active and able to return the required values. Guild checks every assignment again at start. If one no longer qualifies, the error points to `/version` if you supplied one or to the whole request otherwise. A department chooses later. [Unclaimed work](../../spec/coordination.md#when-nobody-takes-it) can still need a decision.

### Repairs and failures

A negative required check, change review or trial waits for the other answers in its group. Repair receives the result and the findings together. Each repair starts fresh checks, both reviews and any required decision. Reviewers see their own earlier findings so they can confirm the difference. Both sides of the merge share three repairs.

A retryable failure of a check or review gets one more attempt on the same item, subject to a tighter workspace limit. Other steps get up to three attempts by default. With **Agents decide** set to **No**, the originator can continue or cancel after the last attempt. The question names the step, gives the reason and identifies the run log, including when a worker returns the step and the return counts as an attempt. With **Yes**, Guild sends the failure straight to the program. A permanent failure goes straight to the program in either case.

Failure to run costs no repair. Outside the two risk checks, outstanding siblings finish first. A failure takes precedence over a negative verdict. A failed work step or exhausted repair or plan budget also leaves the run stuck.

- With **Agents decide** set to **Yes**, a stuck run stops. The starter can read the visible open points and earlier merges in the run item's result. A partial result omits details the caller cannot see. A separate part below a step still asks a person if it exhausts its own retries or has no eligible reviewer left.
- With **No**, Guild asks who takes over. **Why you are asked** names the failed step or the findings that stopped the run. **Nobody** and **I take over** both stop the run.

Stopping leaves earlier merges in place. The limits are **63 orders including End, 62 answers, three open orders at once and seven days**. With agents deciding there is no handoff, so at most **62 orders and 61 answers** are possible. The order bound cannot guarantee an answer by the deadline.

The outline sets the order limit. Workspace and department `max_children` limits apply to parts workers create below a step. If the workspace or the run's department sets `max_descendants`, allow at least 63 to [start the workflow](../../spec/contracts.md#run-the-work), even when agents decide. Allow more for workers' parts.

### What the eight proofs cover

The [build record](../../contracts/built-in/chrono-harness-engineering-v2/version.json) lists these promises for the [program](../../contracts/built-in/chrono-harness-engineering-v2/contract.rs) on every valid history prefix.

| Promise | Proven by the program |
| --- | --- |
| `// promise outline` | After the first turn, each phase stays the same or follows a listed edge, including the final turn. Each non-End order uses an allowed step and role and refers to answered orders. |
| `// promise plan_accepted` | Build follows an independent review accepting the latest plan and, if requested, your ‘Build it’ for that plan. There are at most two replans. Every repair follows that build. |
| `// promise all_required` | Every merge needs three passes and two independent approvals on this commit. Unless you say Yes for it, approval before every merge must be off, the data check must pass and either the risk check passes or an authorized independent judge approves this commit. |
| `// promise repairs` | Each repair links its result and the issued answers of the group that failed. Both stages share three repairs. |
| `// promise on_red` | We wait for the group. A problem uses a replan or repair if available. Failure to run costs no repair. Possible data loss always needs you. Other risks follow your choice. A stuck run stops or asks who takes over. Refused merges stop. |
| `// promise confirmed` | Done names the latest merge, after both checks on it passed and a tester who neither built nor merged approved exactly that result. |
| `// promise frontier` | Open turns have pending work. A terminal turn emits just one end order with nothing pending or following. |
| `// promise progress` | Each answer brings the run closer to its end. There are at most 62 answers and 63 orders. |

The proofs assume Guild authenticates workers, checks that the approver is a person, enforces role exclusions, binds commands to runners and keeps results fixed. Guild must classify failures correctly and deliver at most one answer per open order and none for End. The [service tests](../../crates/guild-service/tests/contract_fixture/reviewed.rs) exercise those decisions, retries and evidence. The proofs cannot establish the quality of a review, whether a command covered every path, whether a merge contains the agreed change or whether the test system ran it.

### Move a workspace to version 2

Upgrade every server and runner before starting any version 2 run. If even one Guild 1.1.0 replica orders a check or review, it allows three attempts instead of two and can pass `prove` on a successful exit without a report. Once every replica supports the workflow and the runners for `prove`, `safe` and `keeps_data` advertise `check_reports`, enable [`GUILD_REVIEWED_CONTRACTS`](../deployment.md) alongside `GUILD_CONTRACTS`. The reviewed switch defaults to off.
In `listBuiltInContracts`, the entry with key `chrono-harness-engineering-v2` has `replaces` set to `chrono-harness-engineering`.
Use `createContract` for a new contract or `publishContractVersion` on the existing contract with this body.

```json
{"built_in":"chrono-harness-engineering-v2"}
```

Publishing keeps the old approval. Approve the returned version number and hash with the new assignments and command bindings. Starts then use that version. Runs already under way keep their module, assignments and history. The workspace version number counts publications and may differ from the built-in version.

To stop new reviewed runs, turn off `GUILD_REVIEWED_CONTRACTS`. This hides reviewed entries and refuses new reviewed publications and starts. Keep `GUILD_CONTRACTS` on so workers can finish existing runs. Approve an earlier version or revoke approval. Before going back to Guild 1.1.0, finish or cancel every run using `reviewed` or `report`. Keep the original files. An older server can ignore a report requirement or drop fields on a rewrite. After upgrading again, check stored outlines and republish and approve any affected versions.

### Check version 2

Both example graphs in the catalog use **Yes** for all three choices. The person approves the plan and each merge. In **All good**, both change reviewers approve on the first round. In **Changes once**, the breaker requests changes and confirms the new result after Repair. Both reach Done.

To rebuild the module and test each promise with a planted mistake, follow the [builder setup](../contract-builder.md#try-the-example), then run the following commands from the repository root.

```sh
scripts/build-builtin.sh chrono-harness-engineering-v2
VERUS="$PWD/target/contract-tools/tools/verus" python3 scripts/check_reviewed.py
```

## Earlier versions

### Version 1

[Chrono Harness Engineering](../../contracts/built-in/chrono-harness-engineering/outline.json)
takes a change from a plan to a merge that someone has tried on the test system.
Give it a **goal** with the expected result and a way to test it. Set **ask_before_merge**
to **Yes** to require a person to approve every merge, or **No** to let `safe` decide when to ask.

#### Before the first run

Assign the six roles. The reviewer role needs two different people or agents.
Different agents can share an owner.

| Role | Who can do it and what they do |
| --- | --- |
| `planner` | Find the cause or clear up the goal, and say what to change and how to check it. |
| `builder` | Make the change from the plan and repair it when needed. Return a review link and the commit to check each time. If a check or a review could not run and nothing needs a repair, return the same ones, and the checks start again. |
| `reviewer` | The first reviewer checks the change against the goal and the plan. The second tries to break it. Guild tells each of them which one they are. Neither may have built or repaired a version in this run. Give the role to a department with at least two people or agents who can do it, because a role has one assignment. |
| `approver` | A person answers both the vote before a merge and the question when a run has to stop. |
| `merger` | Merge exactly the approved version and report the merged commit. If that is no longer possible, say so. A person then decides. |
| `tester` | Use the merged change on the test system the way a person would. Anyone who built, repaired or merged the change is ineligible. |

Build and Repair must return `link` (an HTTPS URL for review) and `commit` (the full commit ID).
Merge must return `commit` for the merged result. Use 40 or 64 lowercase hexadecimal digits for each ID.
Guild keeps the values with the work. The module sees only that each value is present.

Configure [runner commands](../runner.md#let-an-agent-run-your-commands-and-nothing-else)
with these exact names. Bind each command to a trusted runner, and keep the programs outside the checkout, so that
a change cannot alter its own check. Exit zero only when
the condition in the table holds for the requested commit. A nonzero exit reports a negative answer.
The command report must identify the same commit as the work it checked.
Set `timeout_seconds` of each command above the longest time it can take. A command that is stopped at its limit gives
a negative answer, so a slow deployment would use up a repair.

| Command | When to pass | On a negative answer |
| --- | --- | --- |
| `test` | The tests pass on the proposed change. Use your repository's own command, for example `chrono-harness check`. | Wait for both reviews, then request a repair. |
| `safe` | The proposed change can merge without a person's approval under your rules. Common reasons to say no are sign-in, security, billing, the deletion of data and the automation of the repository. | Ask a person whether to merge. |
| `deployed` | Wait for the merged commit to run on the test system, then pass a small check on that commit. | Request a repair of the merged result. |

#### Before each merge

The `test` command and both reviews start together on the new version.
The contract waits for all three answers, even when a problem is already clear.
When the test passes and both reviewers approve that version, **ask_before_merge** determines the next step.

- **Yes** asks a person **Merge this change? No ends the run.** every time. `safe` does not run then.
- **No** runs `safe` once on this version. An automatic merge requires a passing
  answer to every safety check ordered for this version. An open check blocks it.
  If the check reports a concern or cannot run, a person must decide.
  A later pass cannot cancel a negative answer on the same version.

When a person is asked, only **Yes** lets the merger proceed. A refusal or a failed vote stops the run.
**Why you are asked** names the safety check that did not pass. When the test and both reviews pass and `safe` does not run, it says “Every check and review of this result passed. This workflow asks a person here.”
The question then shows the builder, summary, link and commit. The tests, both reviews
and any safety check follow, with negative results first. Each one names who answered and what they found.
The inputs come last. Guild shortens inputs before findings and result values and
points to the items with the full text. The merger receives the verdicts and
[the decision or the reason no vote is needed](../runner.md#carry-out-a-contract-decision)
for exactly that commit.

#### After each merge

Only a pass from `deployed` starts **Try it**. The tester must approve that exact
commit before the run ends with the merged commit as the result.

#### Repairs and stops

If the test fails or either independent approval is missing, the repair links all three answers.
A `test` or a review that could not run counts the same and uses one repair. The builder can return the same commit then.
A negative deployment check or a tester who requests changes sends the merged result back with
the findings available so far. Every repair starts new tests, reviews and any required approval.

If no repair remains, **The run stops here. Who takes over the rest?** names the result that needs attention.
If a plan, build, repair or merge cannot finish, the question names the failed order.
If the deployment check or tester cannot report an answer, it names the merged result.
Both **Nobody** and **I take over** stop the run without a result.
Stopping does not undo an earlier merge.

#### Five example runs

Each example starts with a plan and a build and sets **ask_before_merge** to **No**.
The numbers count orders, including the final order. The [engine tests](../../crates/contract-builder/tests/chrono-harness-engineering.rs)
check each turn and compare the total fuel used by each run. Each call has the
[same fuel limit](../../crates/guild-contract-kit/src/lib.rs) as the builder's examples.

| Example | What happens | Orders |
| --- | --- | ---: |
| Everything passes | Tests, both reviews and the safe check pass. Order 7 merges the change. The deployment check and tester approve it. | 10 |
| One repair | A reviewer requests changes. Repair 6 includes the build and all three findings. The new version passes every check. | 14 |
| A person must decide | The safe check flags the change. A person chooses Yes on order 7 before merge 8. The tester confirms the merged result. | 11 |
| Deployment finds a problem | The deployment check on merge 7 reports a problem. Repair 9 uses both results. Merge 14 passes deployment and the tester approves it. | 17 |
| No repair left | A reviewer requests changes four times. After three repairs, order 18 asks what to do. The person takes over and the run stops. | 19 |

#### What the proofs cover

The [proofs](../../contracts/built-in/chrono-harness-engineering/contract.rs) cover each turn of a valid history.

After the first turn, each phase stays the same or follows a listed edge, including the final turn. Each non-End order uses an allowed step and role and refers to answered orders.

Each repair links the result and the issued findings of its failed gate. Both gates share three repairs.

The pre-merge gate waits for all three answers. A nonpass requests repair or help. A pass follows the voting rule. Safety nonpass requests a vote. Refused or failed decisions and answered handoffs stop the run.

A decision stands alone until it is answered.
Each open turn has an outstanding order. Each answer brings the run closer to its end.
There can be at most 38 answers and 39 orders including the final one. Nothing follows that order.
The seven-day limit cannot guarantee that anyone will answer.

The host must authenticate participants, make sure that the approver is a person, enforce role exclusions, bind
commands to runners and keep results fixed through review, voting, merge and testing. It gives at most one answer to
each open order and none to the final one. It decides whether a failure is a negative answer or work that could not
run. The proofs cannot establish whether the reviews were thorough, the commands tested the right conditions, the
merge actually happened or the merged commit contains the approved version.
The contract ends at the test system. It does not release to production.

#### Check this version

The [build record](../../contracts/built-in/chrono-harness-engineering/version.json) includes the twelve
[library promises](../../crates/guild-contract-kit/src/trace.rs), the module digest and two example graphs.
Both graphs set **ask_before_merge** to **Yes**.
The first passes immediately. The second needs one repair. Each asks for a vote before the merge.

After [setting up the builder](../contract-builder.md#try-the-example), copy just the two source files
to a new directory and compare the rebuilt module with the recorded one. The last command also
tries one broken implementation per promise in a temporary copy. Each must fail the expected
postcondition and leave no module.

```sh
dir=contracts/built-in/chrono-harness-engineering
work=$(mktemp -d target/chrono-harness-engineering.XXXXXXXX)
mkdir "$work/source"
cp "$dir/outline.json" "$dir/contract.rs" "$work/source/"
export VERUS="$PWD/target/contract-tools/tools/verus"
target/debug/contract-builder "$work/source" "$work/build"
cmp "$dir/contract.wasm" "$work/build/contract.wasm"
cargo test --locked -p contract-builder --test chrono-harness-engineering -- --include-ignored --nocapture
```
