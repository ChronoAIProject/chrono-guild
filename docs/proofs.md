# Add a proof

Read [decision 13](decisions/0013-verus.md) for what the checks cover.
Use Linux or macOS on x86-64 or Arm64 with rustup, curl, shasum, unzip, and Python 3.

1. Move a decision with no I/O into [guild-rules](../crates/guild-rules/src/lib.rs). Call it from the service.
   A larger subject gets a file of its own next to `lib.rs`. Keep one Rust body. Leave database reads, time sources, and error messages with the caller.
2. Follow the [Verus attribute guide](https://verus-lang.github.io/verus/guide/exec_attr.html).
   Put the result you expect in `ensures`. Use `requires` only for facts the caller supplies.
   Explain where each fact comes from. Reviewers must check the calls themselves.
   Say what a reader cares about. A promise that only repeats the body proves little.
   A loop needs its own promise, `invariant`, and what gets smaller, `decreases`.
   Properties of many steps go into a `verus!` block with `spec fn` and `proof fn`. [steps.rs](../crates/guild-rules/src/steps.rs) is an example.
3. Add a boundary test to [rules.rs](../crates/guild-rules/tests/rules.rs) and test the service through its public calls.
4. Run `scripts/verify.sh` at the root. It checks the pinned archive before unpacking it and removes the tools on exit.
   CI includes this job in `rust`. Every function that the service can call needs a promise that Verus has checked. No proof skips are allowed.
   [check_proofs.py](../scripts/check_proofs.py) compares the source with what Verus reports.

## Check that the proof fails

In a scratch copy, break the Rust body while keeping the contract. Run the same check.
Look for a failed postcondition or arithmetic check. A compiler or download error proves nothing.
Restore the body, run the check again, and record both results in the pull request.

Verus rejected each of these changes separately.

| Rule | Change to the Rust body | What caught it |
| --- | --- | --- |
| Claim | Allow a candidate to claim an item outside the queue | Its promise |
| Steps | Start completed work again, or let failed work go straight to `working` | Closed work changes in one case only |
| Steps | Let `resume` make an item `working` | Only a claim does that |
| Steps | Refuse to reject work in the backlog | Open work can always be canceled or rejected |
| Steps | Remove the only way to `waiting` or to `in_review` | New work can reach every status |
| Steps | Keep the holder while the item waits | A run holds the item exactly while it is `working` |
| Steps | Keep the fence at a claim, or set it to 0 at a release | Fences only grow, and a new holder has a higher one |
| Steps | Add 1 to the fence without a check | Overflow |
| Steps | Refuse a claim although a fence is left | Nothing is refused without a reason |
| Meters | Count a part one millisecond less or more, or drop one early | What counts is the exact sum of the parts in the period |
| Meters | Swap runs and spend, leave out the spend, or count a run twice | A use adds exactly what was used |
| Meters | Add without a check | Overflow |
| Meters | Put a new use into a part that is over | A use counts for at least one whole period |
| Meters | Make a part twice as long, or empty | The length of a part |
| Meters | Name a millisecond too early or too late for room, or none for a limit of 1 | Room is at the first moment with less than the limit |
| Meters | Name the end of a part without any use | The count goes down at that moment |
| Run call | Accept a lower fence, or accept the exact grace deadline | Its promise |
| Outcome after a stop | Accept it from a run that is not the latest, or after the stop | Its promise |
| Agreement | Speak for 65 minutes, end runs after 79, give an answer 60 seconds, a lease 20 minutes, or let clocks be off by 3 minutes | The wait is long enough |
| Agreement | Speak for a list that the replica is silent for, at once, or for ever | Its promise |
| Agreement | Let an old answer leave | Its promise |
| Agreement | Stay silent for one list less, or forget it | Its promise |
| Agreement | End runs one list too early, or without waiting | Whoever may end runs knows that older lists are dead |
| Agreement | Call the older lists dead after every change, or because of one replica that never speaks | A dead list stays dead |
| Extra lease | Add a millisecond, reverse the prior outage check, or return zero time | Its promise |

The unchanged functions passed. The check also refused each of these ways around a proof:
a function without a promise, a type or a body that Verus should not look at, an assumption, also between the steps of a proof inside a function, another body for Cargo than for Verus,
a function that runs inside a `verus!` block, a macro that makes functions, and a module without a file of its own.
