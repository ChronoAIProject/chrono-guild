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
| `planner` | Describe how to reach the goal and check the result. |
| `builder` | Make the change from the plan and repair it when needed. Return a review link and the commit to check each time. |
| `reviewer` | One reviewer checks the goal and plan. The other looks for ways the change might fail. Neither may have built or repaired a version in this run. |
| `approver` | A person answers both merge votes and requests for help. |
| `merger` | Merge the approved version and report the merged commit. |
| `tester` | Try the merged commit against the goal. Anyone who built, repaired or merged the change is ineligible. |

Build and Repair must return `link` (an HTTPS URL for review) and `commit` (the full commit ID).
Merge must return `commit` for the merged result. Use 40 or 64 lowercase hexadecimal digits for each ID.
Guild keeps the values with the work. The module sees only that each value is present.

Configure [runner commands](../runner.md#let-an-agent-run-your-commands-and-nothing-else)
with these exact names. Bind each command to a trusted runner. Exit zero only when
the condition in the table holds for the requested commit. A nonzero exit reports a negative answer.
The command report must identify the same commit as the work it checked.

| Command | When to pass | On a negative answer |
| --- | --- | --- |
| `test` | The tests pass on the proposed change. | Wait for both reviews, then request a repair. |
| `safe` | The proposed change can merge without a person's approval under your rules. | Ask a person whether to merge. |
| `deployed` | Wait for the merged commit to run on the test system, then pass a small check on that commit. | Request a repair of the merged result. |

## Before each merge

The `test` command and both reviews start together on the new version.
The contract waits for all three answers, even when a problem is already clear.
When the test passes and both reviewers approve that version, **ask_before_merge** determines the next step.

- **Yes** asks a person **Merge this change?** every time.
- **No** runs `safe` once on this version. An automatic merge requires a passing
  answer to every safety check ordered for this version. An open check blocks it.
  If the check reports a concern or cannot run, a person must decide.
  A later pass cannot cancel a negative answer on the same version.

When a person is asked, only **Yes** lets the merger proceed. A refusal or a failed vote stops the run.
The merger receives the version that passed these checks.

## After each merge

Only a pass from `deployed` starts **Try it**. The tester must approve that exact
commit before the run ends with the merged commit as the result.

## Repairs and stops

A failed test, a failed review task or fewer than two independent approvals sends the change back with all three findings.
A negative deployment check or a tester who requests changes sends the merged result back with
the findings available so far. Every repair starts new tests, reviews and any required approval.
All stages share a budget of three repairs.

If no repair remains, **This run stops. What happens to the work?** names the result that needs attention.
If a plan, build, repair or merge cannot finish, the question names the failed order.
If the deployment check or tester cannot report an answer, it names the merged result.
Both **Stop** and **I continue by hand** stop the run without a result.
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
| No repair left | A reviewer requests changes four times. After three repairs, order 18 asks what to do. The person continues by hand and the run stops. | 19 |

## What the proofs cover

The [proofs](../../contracts/built-in/chrono-harness-engineering/contract.rs) cover each turn of a valid history.
The next phase must be one of the successors listed in the outline, even after a failure.
Orders use the declared steps, roles and earlier answers. A decision stands alone until it is answered.
Each open turn has an outstanding order. Each answer brings the run closer to its end.
There can be at most 38 answers and 39 orders including the final one. Nothing follows that order.
The seven-day limit cannot guarantee that anyone will answer.

The host must authenticate participants, enforce role exclusions, bind commands to runners and keep
results fixed through review, voting, merge and testing. The proofs cannot establish whether
the reviews were thorough, the commands tested the right conditions or the merge actually happened.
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
