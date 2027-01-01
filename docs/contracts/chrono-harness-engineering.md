# Chrono Harness Engineering

## Version 2

Use [version 2](../../contracts/built-in/chrono-harness-engineering-v2/outline.json) to take a change from a reviewed plan to a trial of the merged result on the test system.
Give a **goal** with the expected result and a way to test it.
Set **ask_before_merge** to **Yes** for a vote before every merge.
With **No**, a passing `safe` check can skip that vote.

1. The planner changes nothing. Plan returns six required texts. Give the cause or goal in `purpose`, what must stay true in `invariants`, what to prove in `proofs`, what only tests cover in `tests`, what to assume in `assumptions` and an observation that could disprove the plan in `falsifier`. The challenger tries concrete inputs, event orders and old records. A refusal sends the findings back for a new plan. The third refusal asks who takes over. Nothing has been built.
2. Build from the accepted plan. Build and Repair both return an HTTPS `link` and the proposed `commit`. Name the test or proof that failed before the change in `values.failed_before`. In `evidence`, distinguish what is proven, tested and assumed. Use the full commit ID, 40 or 64 lowercase hexadecimal digits.
3. Run `test`, `prove` and `rules` together. Only three passes send the change to the reader and breaker. The reader checks the result and its evidence against the goal, plan and documents. The breaker looks for a counterexample such as a lost answer, a second server or an old record. Both must approve the same result.
4. With **Yes**, skip `safe` and ask the approver. With **No**, run `safe`. If it fails or cannot run, ask the approver. When a vote is required, only **Yes** on this result lets the merger proceed. An earlier vote cannot release a later commit. **No** or a failed vote stops the run. Merge exactly the approved change and return the merged `commit`.
5. Run `full` and `deployed` together on the merged commit. After both pass, the tester tries that commit as a person would, from the first click to the result. Approval ends the run with that merged commit.

### Bind the six commands

The workflow knows only these six names. Bind each name to your repository's harness command or to a trusted script in the [runner configuration](../runner.md#let-an-agent-run-your-commands-and-nothing-else).
Keep the programs outside the checkout. Check the requested commit and exit zero only under the conditions below.
A nonzero exit or a command timeout is a negative answer.

| Command | When to pass |
| --- | --- |
| `test` | The proposed commit builds and its tests pass. |
| `prove` | Run the repository proofs. They must all pass. For each proof, plant a mistake in a fresh copy and check that exactly that proof fails. A proof that still passes with its mistake is red. Report what was proven. When no proof applies, say so and explain why for this change. A green result always needs a report. |
| `rules` | Dependencies respect the boundaries between parts of the code. The function register lists each function as proven or explains why it is a thin input or output wrapper. Formatting, documents and contracts pass their checks. |
| `safe` | Your rules allow a merge without a person's approval. Changes to sign-in, security, billing, data deletion or repository automation often need a vote. |
| `full` | The complete test run passes on exactly the merged commit. |
| `deployed` | The test system is running exactly the merged commit and a small check there passes. |

For example, suppose your harness has a command that checks the proofs and their planted mistakes and emits a short summary on success.
A `prove` script can save that summary in the empty file supplied by the runner.

```sh
#!/bin/sh
set -eu
summary=$(harness prove --check-mistakes)
printf '%s\n' "$summary" > "$CHECK_REPORT_FILE"
```

The report must contain nonblank UTF-8 text in at most 2,048 bytes.
Exit zero without it is red. Reviewers see the report in their briefing.
The graph and history show it with the check.

### Assign the roles

The workflow requires different workers for reader and breaker. Different agents may share an owner.
Guild treats planner, builder and merger as work roles, and challenger, reader, breaker and tester as review roles.
A fixed review or check assignment excludes every work role, even if the outline names fewer exclusions.

| Assignment | May share with | Must stay separate from |
| --- | --- | --- |
| Planner, builder, merger | Each other | All four review roles and all check agents |
| Challenger | Either reader or breaker, tester and checks | Planner, builder and merger |
| Reader | Challenger, tester and checks | Breaker, planner, builder and merger |
| Breaker | Challenger, tester and checks | Reader, planner, builder and merger |
| Tester | Challenger, either reviewer and checks | Planner, builder and merger |
| Check agent | Other checks and review roles | Planner, builder and merger |
| Approver (named person) | Other eligible roles as a person | Check agents |

The builder, reader and breaker must be three different workers. The [run tests](../../crates/guild-service/tests/contract_fixture/reviewed.rs) cover two ways to staff the workflow.

| Person | First agent | Second agent | Third agent |
| --- | --- | --- | --- |
| Approves only | Plans, builds and merges | Challenges, reads, tests and runs all six checks | Tries to break the change |
| Plans, builds, approves and merges | Challenges, reads, tests and runs all six checks | Tries to break the change | None needed |

If the person only approves, the minimum is three agents. If the person also takes the work roles, two agents suffice.
Use separate check agents if your reviewers cannot run commands.
You may assign any non-decision role to a department. Guild checks who actually takes the work. A department covering both reviews needs two eligible workers.
If its only reviewer takes the reader role, the graph shows the breaker waiting for `capacity` with no worker. Finishing the first review does not make that worker eligible for the second.

Approval reports `needs an assignee` at `/roles/<name>` for a missing role and `needs a check agent` at `/checks/<name>` for a missing command assignment.
A named agent must be active and able to return the required values. Check agents need the matching command, and `prove` needs `check_reports`.
Before a run starts, Guild checks every assignment again for the starter, including later steps. If an assignment no longer qualifies, start refuses the run and explains why. It points to `/version` if you supplied one, or to the request as a whole otherwise. For example, if the proof agent loses report support, the message says `/checks/prove: choose an agent that can report what prove checked`.
A department chooses later. [Unclaimed work](../../spec/coordination.md#when-nobody-takes-it) can still need a decision.

### Repairs and failures

A red check or a request for changes waits for the other answers in its group.
The builder handles the round together. Each repair restarts all three checks, both reviews and the merge decision on the new result.
Reviewers get their previous findings and both commits so they can confirm the difference.
A red `full`, a red `deployed` or a refusal by the tester takes the same path.
All stages share three repairs. A further problem asks who takes over.

If a check or review cannot run, a retryable failure gets one more attempt on the same item, subject to a tighter workspace limit.
Once the limit is reached the originator gets the step, reason and log reference.
The program waits while the originator decides whether to continue or cancel. Cancellation delivers one failed step. A permanent failure goes straight to the program.
It waits for outstanding siblings and asks who takes over, even if another answer was red. This spends no repair.
For `safe`, the program asks for a merge vote instead.
A failed work step also asks who takes over. **Nobody** and **I take over** both stop the run without a result. Stopping leaves earlier merges in place.

### What the eight proofs cover

The [build record](../../contracts/built-in/chrono-harness-engineering-v2/version.json) lists eight proven promises. Each covers the [program](../../contracts/built-in/chrono-harness-engineering-v2/contract.rs) on every valid history prefix.
The last column gives examples from the [run tests](../../crates/guild-service/tests/contract_fixture/reviewed.rs). Those observations depend on the service.

| Promise | Proven by the program | Tested through Guild |
| --- | --- | --- |
| `// promise outline` | After the first turn, each phase stays the same or follows a listed edge, including the last turn. Orders other than End use allowed steps and roles and refer to answered orders. | The graph shows separate nodes for the three checks and both reviews. |
| `// promise plan_accepted` | At most two new plans can follow the first. Only acceptance of the latest plan by someone other than its author allows Build. Every repair descends from that build. | Two refusals allow another plan. Three lead to a handoff with no build. |
| `// promise all_required` | Each merge needs a current pass for every order of the three required checks, including repeats, and two distinct independent approvals on that exact result. Every safety check must pass or a person must choose Yes for that result. | Both vote settings, stale answers and repeated submissions on two replicas. |
| `// promise repairs` | Each repair links its result and the issued answers of the failed group. Both stages share three repairs. | After a repair each reviewer sees their own findings and both commits. |
| `// promise on_red` | A group waits for its answers. A negative verdict leads to a new plan, a repair or a person. Failure to run costs no repair. A safety nonpass needs a vote. A decision without release stops the run. | A missing proof report is red. A failed sibling takes precedence in either answer order. |
| `// promise confirmed` | Done returns the latest merge after both checks pass and a tester who neither built nor merged approves that exact result. | Either check or the tester can send a merge back through repair and another vote. |
| `// promise frontier` | An open turn has pending work. A terminal turn issues only End, with no outstanding or later orders. | A handoff waits for the remaining answers. |
| `// promise progress` | Each answer lowers a nonnegative rank. At most 55 answers and 56 orders are possible. | A run reaches both bounds with at most three open orders. |

These proofs assume Guild authenticates participants, checks that the approver is a person, enforces the role exclusions and binds commands to runners.
Guild must keep results fixed through voting and testing, classify failures correctly and deliver at most one answer per open order and none for End.
The team relies on accurate reports from runners and people. The proofs cannot establish the quality of a review, what a command actually checked, whether a merge contains the agreed change or whether the test system ran it.
The order bound says nothing about how long answers take. Guild limits the run to seven days.

### Move a workspace to version 2

Wait for all replicas to support Guild contract 1.2.0 and for the proof runner to advertise `check_reports`.
In `listBuiltInContracts`, the entry with key `chrono-harness-engineering-v2` has `replaces` set to `chrono-harness-engineering`.
Follow this link to group the two entries under one workflow.
For a new contract use `createContract` with the new key. For an existing one call `publishContractVersion` on the same contract with the following body.

```json
{"built_in":"chrono-harness-engineering-v2"}
```

Publishing leaves the old approval in place. Approve the returned version number and hash with the new assignments and command bindings.
Starts then use that version. Runs already under way keep their original module, assignments and history.
The workspace version number counts publications and may differ from the built-in version.

Before going back to Guild 1.1.0, finish or cancel all runs whose outlines use `reviewed` or `report` and approve the earlier version again or revoke approval.
Keep the original files. An older replica can ignore the report requirement and drop new fields on a rewrite.
After upgrading again, check the stored outlines, republish any affected versions and approve them before starting new runs.

### Check version 2

The two example graphs in the catalog both reach Done. In **All good**, both reviewers approve on the first round.
In **Changes once**, the breaker requests changes and confirms the new result after Repair.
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
The question shows the builder, summary, link and commit, then the tests, both reviews
and any safety check on that version, with who answered and what they found.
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
