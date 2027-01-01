# Chrono Harness Engineering

[Chrono Harness Engineering](../../contracts/built-in/chrono-harness-engineering/outline.json)
takes a change from a plan to a merge that someone has tried on the test system.
Give it a **goal** with the expected result and a way to test it. Set **ask_before_merge**
to **Yes** to require a person to approve every merge, or **No** to let `safe` decide when to ask.

## Before the first run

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

## Before each merge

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

## After each merge

Only a pass from `deployed` starts **Try it**. The tester must approve that exact
commit before the run ends with the merged commit as the result.

## Repairs and stops

If the test fails or either independent approval is missing, the repair links all three answers.
A `test` or a review that could not run counts the same and uses one repair. The builder can return the same commit then.
A negative deployment check or a tester who requests changes sends the merged result back with
the findings available so far. Every repair starts new tests, reviews and any required approval.

If no repair remains, **The run stops here. Who takes over the rest?** names the result that needs attention.
If a plan, build, repair or merge cannot finish, the question names the failed order.
If the deployment check or tester cannot report an answer, it names the merged result.
Both **Nobody** and **I take over** stop the run without a result.
Stopping does not undo an earlier merge.

## Five example runs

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

## What the proofs cover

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

## Check this version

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
