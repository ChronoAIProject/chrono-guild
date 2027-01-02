# Add a proof

Read [decision 13](decisions/0013-verus.md) for service rules and [decision 15](decisions/0015-contract-kit.md) for workflow contracts.

## What you need

Use Linux or macOS on x86-64 or Arm64. Install the following tools before the first run.

- Use a POSIX shell (`sh`), `env`, `python3` (3.9 or later), `git`, `curl`, `uname`, `shasum` (from `perl`) and `unzip`.
  The scripts and builder tests also use `cat`, `chmod`, `dirname`, `mkdir`, `mktemp`, `mv`, `rm` and `tr`.
  The shell supplies `echo`, `printf`, `test` and `wait`.
- Install a C compiler (`cc`), linker (`ld`) and archiver (`ar`).
  Native dependencies can also use `cmake`, `make` and `pkg-config`.
- Install `rustup`. The [toolchain file](../rust-toolchain.toml) selects `cargo`, `rustc`, `rustdoc`,
  `cargo-fmt`, `rustfmt`, `cargo-clippy` and `clippy-driver`. The proof check adds the WebAssembly target
  and uses Rust's bundled linker (`rust-lld`).

The commands fetch and check the pinned tools themselves. The `openchrono` dependency gate calls
`cargo metadata`. The proof gate uses the same `verus` as the passing run. Its archive includes
`rust_verify` and the `z3` solver. Cargo builds the local `spec` and `contract-builder` programs.

## Run the checks

On Linux x86-64 or macOS Arm64, run [scripts/prove](../scripts/prove) and [scripts/rules](../scripts/rules).
In [CI](../.github/workflows/ci.yml), the job `lint` runs `scripts/rules` and the job `proofs` runs `scripts/prove`.
Both take no arguments. You can call them from any directory. Neither reads `CHECK_WITH_*` settings.
They check the SHA-256 of the OpenChrono release before use and remove the tools on exit.

- `scripts/prove` runs `scripts/verify.sh --contracts --controls`. It checks the two crates and the generated
  contracts, then reports which proofs caught a planted mistake. In `proved`, each pair counts executable rules
  and lemmas, in that order. `rejected` lists the mistakes that failed in the expected function.
  The names above the last five lines account for every `unchallenged` rule and lemma.
  `unproved` lists the remaining crates under `crates/`, including the builder, and two separate workspaces,
  [compat](../compat/Cargo.toml) and the [guest](../crates/program-engine/guests/typescript/Cargo.toml).
- `scripts/rules` checks the [allowed crate dependencies](../scripts/boundaries.json) before
  `scripts/check.sh lint`. Cargo must resolve the graph. The optional client dependency of the service
  and its test dependency count separately. The two proof crates allow no outside production dependencies.
  The report lists the rule sets that passed. This command proves no Rust code.

On success the last five lines name the check, the commit at `HEAD`, the state of the tree and the results.
Both commands discard inherited `GIT_*` settings, disable replacement objects and check that Git found the checkout
that contains the scripts. A link to a command keeps the command's original name.
With a pull request checkout, `HEAD` is the proposed merge commit. Leave `CHECK_COMMIT` unset there.
For a particular revision, set it to the full commit ID. The check then requires that commit and a clean tree
both before and after the run. Otherwise the report says `tree=clean` or `tree=changed`.

Exit 0 means all required checks passed. A failed check gives 1 and no summary. Arguments give 2.
Exit 3 means there is no pinned OpenChrono binary for this platform and nothing was verified.
You can still run `scripts/check.sh lint`, `scripts/verify.sh` and `scripts/verify.sh --contracts`
on all four platforms without OpenChrono.

Unless the caller ignores the signal, SIGHUP, SIGINT and SIGTERM stop the check without a summary
and give exit codes 129, 130 and 143 respectively.
The programs each command starts run in separate sessions, so if SIGKILL ends the command or its process group,
those programs keep running until they finish and the temporary folder under `target/` remains.

## Add a rule

1. Move a decision with no I/O into [guild-rules](../crates/guild-rules/src/lib.rs). Call it from the service.
   A larger subject gets a file of its own next to `lib.rs`. Keep one Rust body. Leave database reads, time sources, and error messages with the caller.
2. Follow the [Verus attribute guide](https://verus-lang.github.io/verus/guide/exec_attr.html).
   Put the result you expect in `ensures`. Use `requires` only for facts the caller supplies.
   Explain where each fact comes from. Reviewers must check the calls themselves.
   Say what a reader cares about. A promise that only repeats the body proves little.
   A proof about it proves no more, so write there who may do what in the words of the published rule.
   A loop needs its own promise, `invariant`, and what gets smaller, `decreases`.
   Properties of many steps go into a `verus!` block with `spec fn` and `proof fn`. [steps.rs](../crates/guild-rules/src/steps.rs) is an example.
3. Add a boundary test to [rules.rs](../crates/guild-rules/tests/rules.rs) and test the service through its public calls.
4. Run `scripts/verify.sh` at the root. It checks the pinned archive before unpacking it and removes the tools on exit.
   Every function that the service or a module can call needs a promise that Verus has checked. No proof skips are allowed.
   [check_proofs.py](../scripts/check_proofs.py) compares each crate's source with its own Verus report.

## Workflow contracts

Put shared rules and wire types in [kit.rs](../crates/guild-contract-kit/src/kit.rs).
Start a gate with `begin` and apply each event with `record`. An open gate has evidence
for the same subject from distinct reviewers when two are required.
The round count never exceeds the original limit. In a valid [history](../crates/guild-contract-kit/src/trace.rs),
orders keep their numbers and each answer consumes a pending order exactly once.
The [builder](contract-builder.md) checks each library promise against the contract's own
transitions. The [sample histories](../crates/guild-contract-kit/tests/proofs/claims.rs)
exercise each predicate and its counterexamples. They cannot prove a particular program.
Guild must bind reviews and checks to immutable results and authenticate each person who answers a decision.

Check [the codec](../crates/guild-contract-kit/src/wire.rs) against the same byte specification in both directions.
Run `cargo test --locked -p guild-contract-kit` for [boundaries and round trips](../crates/guild-contract-kit/tests/contract_kit.rs).
The workspace tests build the host library. [verify.sh](../scripts/verify.sh)
with `--contracts` installs `wasm32-unknown-unknown` with rustup, builds the kit for it
and runs the builder tests, including the history proofs and both phase sets.
Keeping the target in that step avoids an extra download for unrelated workspace builds.

The [builder test](../crates/contract-builder/tests/cli.rs) lists the solver units for each private
lemma in the built-in workflows and the reviewed and confirmation examples. It fails above 20 million
units, two thirds of the limit. Only the test asks Verus for the detailed report.
To check these proofs alone with the [pinned verifier](contract-builder.md#try-the-example), run
`cargo test --locked -p contract-builder --test cli private_lemma_costs -- --ignored --nocapture`.

## Check that the proof fails

`scripts/prove` takes a private copy of the sources and the control lists for
[guild-rules](../crates/guild-rules/proof-controls.json) and [guild-contract-kit](../crates/guild-contract-kit/proof-controls.json)
under `target/` before it starts the verifier. The gate and the report use those same lists.
The gate returns a count for each crate. The names in `rejected` come from the checked lists.

Give each change a unique ID across both lists. Use only the eight fields in the examples.
Keep `src/lib.rs` as the root, use the same crate name and edition as the passing run and edit a file under `src/`.
Each change must alter executable code. Before running Verus, `scripts/prove` checks both lists on the private copies
and names the control if it refuses an edit.

- Match `find` exactly once inside one function body, after the opening brace and up to and including the closing brace.
  Keep the edit clear of line comments, nested block comments, attributes, specifications and proof blocks.
- Leave every promise and proof byte for byte intact. Neither `find` nor `replace` may contain
  `#`, `//`, `/*`, `*/`, a double quote or the words `fn` or `macro_rules`.
- `replace` may not add a single quote, `?` or one of the words `let`, `const`, `static`, `type`, `use`, `mod`, `struct`,
  `enum`, `union`, `trait`, `impl`, `extern`, `return`, `break` or `continue`. A new name could give a promise another
  meaning, and an early exit could skip a proof.
- Keep the count of each opening and closing brace, parenthesis and bracket the same in both strings.

These checks catch slips. They cannot tell whether an edit is a real mistake: `x ^ y != 0` instead of `x != y` means
the same, and Verus still rejects it. Whoever reviews a new control checks that the edited code does something wrong.

Verus must report `postcondition not satisfied` in the named function, even if the edit was in a function it calls.
Changes to `spend::raise` and `trace::is_pending` failed in those functions.
The lemmas `spend::a_report_counts_once` and `trace::once` use the specifications and remain unchallenged.
Changing `>` to `>=` in `wire::read_u32` still passed because the promise only describes a successful decode.

The [builder tests](../crates/contract-builder/src/tests.rs) change the first order from step 1 to step 2
in copies of the small, confirmation and basic reviewed examples, both phase sets and all three built-in contracts.
Each must fail a postcondition and produce neither a proven record nor a module.

In a scratch copy, break the Rust body while keeping the contract. Run the same check.
Look for a failed postcondition or arithmetic check. A compiler or download error proves nothing.
Restore the body, run the check again, and record both results in the pull request.

To repeat the reviewed cases, install the pinned tools once, then run the
[scratch builds](../scripts/check_reviewed.py) from the repository root.

```sh
scripts/verify.sh --install-verus target/contract-tools
VERUS="$PWD/target/contract-tools/tools/verus" python3 scripts/check_reviewed.py
```

The script checks eight mistakes in the [basic profile](../contracts/builder/tests/reviewed-basic/contract.rs) and twelve in [version 2](../contracts/built-in/chrono-harness-engineering-v2/contract.rs). Each mistake changes the executable body. The builder must reject it
at exactly one transition postcondition and produce no module or build record.
The script then passes the corresponding bad [history](../crates/guild-contract-kit/tests/proofs/claims.rs)
to the named predicate in place of the good one. Only that postcondition may fail.
It restores the program and proves all eight promises after each change. A final
run checks all the original history pairs.

Verus rejected each of these changes separately. For a property of histories, change the
specification that builds the history and keep the theorem unchanged.
**Auto** marks the changes in this table that `scripts/prove` now makes in executable code.
The linked files above list the exact edits, including checks that go beyond the table.

| Rule | Change to the Rust body | What caught it |
| --- | --- | --- |
| `// promise outline` | Jump from Building to Reviewing | `reacts()` and `claim_outline()` or `claim_reviewed_outline()` |
| `// promise plan_accepted` | Build on a refused challenge in the basic profile | `challenge_answer()` and `claim_reviewed_plan_accepted()` |
| `// promise all_required` | Merge on a negative safety check without a vote in the basic profile | `reacts()` and `claim_reviewed_all_required()` |
| `// promise repairs` | Drop the last issued dependency | `check_response()` or `check_group_response()`, and `claim_reviewed_repairs()` |
| `// promise on_red` | Spend a repair when a check could not run | `check_response()` or `check_group_response()`, and `claim_reviewed_on_red()` |
| `// promise confirmed` | Use an earlier result for the trial after a repair | `check_response()` or `check_group_response()`, and `claim_reviewed_confirmed()` |
| `// promise frontier` | Enter Planning without issuing its order | `one()` and `claim_frontier()` |
| `// promise progress` | Replan without charging a round in the basic profile | `challenge_answer()` and `claim_reviewed_progress()` |
| `// promise all_required` in version 2 | Accept a judge's approval of a prior result, with delegation off, after a negative or unavailable data check, or before both answers arrive | `risk_response()` and `claim_reviewed_all_required()` |
| `// promise plan_accepted` in version 2 | Build after Stop | `decision_answer()` and `claim_reviewed_plan_accepted()` |
| `// promise progress` in version 2 | Return a plan without spending a replan | `decision_answer()` and `claim_reviewed_progress()` |
| Gate | Count two reviews by the same reviewer in `opens` (**Auto**), or accept a review of another subject in `mark` | The promise of each function |
| Rounds | Grant a round at the limit | The promise of `try_round()` and possible overflow |
| `kit::gate_law` | Remove the reviewer comparison from `ready` | The open gate can lack distinct approvals |
| `kit::rounds_law` | Charge a round on a false request instead of a true one | The exact tally |
| `kit::seen_iff` | Treat a single event as an empty history | The event is missing from the evidence |
| `trace::every_edge` | Accept an issued count below the number sent | The exact count at delivery |
| `trace::once` | Let an already answered order stay pending | Two answers can name the same order |
| `trace::sent_prefix` | Prepend the next turn's orders | Earlier orders move |
| Words | Copy the third byte into the second, accept trailing bytes, or write one word too many | The byte specification, full consumption and the frame limit |
| Claim | Allow a candidate to claim an item outside the queue (**Auto**) | Its promise |
| Steps | Start completed work again, or let failed work go straight to `working` (**Auto**) | Closed work changes in one case only |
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
| Spend | Count a higher report whole (**Auto**), an older one, or one less | A report counts once |
| Spend | Compare the whole use with the limit or with twice the limit after a yes, or allow one more | After a yes, the whole limit can be spent and no more |
| Spend | Let a yes never end, or end a millisecond late | A yes lasts exactly one period |
| Spend | Leave out the part that is open at the yes, or count one that is over | What was spent since a moment |
| Spend | Add, multiply or subtract without a check | Overflow |
| Limits | Let a yes go on for good, ignore it, or allow twice the limit after it | Work goes on exactly while there is room or a yes lets it |
| Limits | Allow one more than the limit (**Auto**), compare it with the runs, or never stop | The same |
| Limits | Name another limit than the one that stops the work, or forget what an older version stored | The limit that stops the work |
| Limits | Multiply without a check | Overflow |
| Switches | Let an owner take back what an admin did, or an admin what the owner did | Everyone keeps their own say |
| Switches | Let every admin switch on an agent that waits for the new owner | No agent works before the new owner agrees |
| Switches | Register an agent for the workspace again without the wait, or end the wait by registering it once more | The same |
| Switches | Give a waiting agent to a person and leave it on | To register an agent switches nothing on |
| Switches | Let nobody take back one of the reasons | Nothing stays off for good |
| Switches | Switch on out of turn, leave a reason that is theirs, or take back one more | Whoever has the turn takes back exactly what is theirs |
| Switches | Forget an earlier reason when someone adds theirs, or note an owner as an admin | One more reason changes no other one |
| Switches | Show the reason of the owner before that of an admin, or none although one is left | The first one is the one whose turn it is |
| Switches | Let a viewer switch what is theirs, or let a member switch what is not (**Auto** for both) | Who may change it |
| Roles | Take the higher one of two roles, only the stored one, or the stored one for someone without access | The role that counts is above neither of the two |
| Roles | Count a viewer as someone who may work (**Auto**) | Its promise |
| Members | Let an admin make or remove an owner, or an admin of the organization do it | Owners change only when an owner acts |
| Members | Let an admin make or remove an admin, or let anyone below do it as a step down | Admins change only when an owner acts, or by themselves |
| Members | Let the last owner leave or step down | A workspace always has an owner |
| Members | Ask for a role from whoever leaves, or for an owner from an admin who leaves | Everyone can leave |
| Members | Let a member manage people, or refuse an owner, an admin who steps down or an admin of the organization | The published rule |
| Members | Offer `owner` in a link (**Auto**), let a member make links, or let an admin make none | A link gives less than its maker has |
| Run call | Accept a lower fence (**Auto**), or accept the exact grace deadline | Its promise |
| Outcome after a stop | Accept it from a run that is not the latest (**Auto**), or after the stop | Its promise |
| Leases | End one before its time, while the record is old, during an outage of NyxID, or before there is a record | A worker had a whole lease |
| Leases | Give more time for every outage, none if the same outage went on, one second less, or no time at all | More time for one outage, and one whole lease after it |
| Outages | Record no gap, treat exactly 10 seconds as a gap (**Auto**), or record only one of 11 | Only a gap of more than 10 seconds is an outage, and every one is |
| Outages | Join two and take the earlier end or the later beginning, or count them as two | A joined outage covers both |
| Outages | Let one silent replica be enough, forget the last answer of the others, or never call silence an outage | NyxID is away when no replica heard from it |
| Outages | End one with an answer from before, at the time of the answer, or never | The first answer after the beginning ends it |
| Outages | Let a late report reach into an earlier one, or let it move no start or the wrong one | All outages together are never longer than the time that has passed, and silence counts from its beginning |
| Outages | Forget the length or the end of an earlier one, or count a joined one twice | No moment counts twice, and the sum never goes down |
| Positions | Stop before what is not for the runtime, leave the position there, or go one too far | Every event is looked at once, and what is for the runtime is in the batch |
| Positions | Take one more or one less than fits, forget the count or the size, or never send a large event | A batch ends only when it is full, and a single event always fits |
| Positions | Go past the event of the disconnection, stop before it, end the delivery before it, or never | A runtime hears of its disconnection |
| Positions | Go back with a late answer, or stay where it was | Only a seek moves a position back |
| Positions | Keep a batch after the position has moved (**Auto**), or drop one that still waits | A batch begins at the position |
| Rates | Give each replica the whole rate or the whole burst, one more than its part, or nothing if there are many | Together they keep to the whole limit, and each lets one in |
| Rates | Forget the last request (**Auto**), do not count this one or count it twice, or let somebody save up while they do not ask | At most the burst, and one more for each interval. Nobody is refused who keeps to that |
| Rates | Let in one more or one less at once, or name a wait that is a microsecond too short | The same, and the wait is right |
| Rates | Skip a limit, never refuse, refuse without a reason, or name another limit than the one with the longest wait | What refuses a request, and how long |

The unchanged functions passed. The check also refused each of these ways around a proof:
a function without a promise, a type or a body that Verus should not look at, an assumption, also between the steps of a proof inside a function, another body for Cargo than for Verus,
a function that runs inside a `verus!` block, a macro that makes functions, and a module without a file of its own.
