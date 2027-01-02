# Build a contract

Use the builder image to try a workflow on Linux or a Mac. It checks two
files without network access and returns the result locally. The repository
command below runs tools directly and is only for trusted repository sources.
Neither command publishes, approves or starts a contract.

## Try a workflow offline

Build the image once with `scripts/builder-image.sh` in the repository, or
load a [published image](deployment.md#workflow-builder) under the local tag
`chrono-guild-builder:local`. On a Mac, use Linux containers. Give the container
two processors and 3 GiB of memory. Put only [outline.json](../contracts/builder/tests/small/outline.json)
and [contract.rs](../contracts/builder/tests/small/contract.rs) in a directory called `workflow`. From its parent run this one command.

```sh
docker run --rm --pull=never --network none --read-only --cap-drop ALL --security-opt no-new-privileges --cpus 2 --memory 3g --tmpfs /tmp:size=512m -v "$PWD/workflow:/input:ro" chrono-guild-builder:local trial >result.json
```

Read `outcome` in `result.json`. For `built`, `record` holds the proof results,
file digests and up to two example courses. A build can succeed with unproven
promises. Check `record.proven` and read the `reason` on each unproven promise.
The `module` field holds the WebAssembly bytes in standard Base64.
To save them after a successful trial, run
`python3 -c 'import base64,json; open("contract.wasm","xb").write(base64.b64decode(json.load(open("result.json"))["module"]))'`.

For `refused`, read `refusal.problems` for one-based file locations. A refusal
after parsing the outline also gives the version record under `refusal`.
For `too_long`, read `message`. The builder stops after 90 seconds.
Split long proofs into smaller lemmas so the two workers can check them
separately. Keep the lemmas private and call them from the public proof.
The other outcomes indicate a memory limit or tool failure.
Only a successful build returns a module. The result omits the source files.

These times cover five builds of each example on Linux with two arm64
processors and 3 GiB of memory. They exclude container startup.
[Run the same measurements](deployment.md#workflow-builder) on your machine.

| Workflow | Time per build |
| --- | --- |
| Write a text | 2.2 to 2.6 seconds |
| Supplier invoice | 2.2 to 2.7 seconds |
| Chrono Harness Engineering | 8.9 to 13.2 seconds |
| Reviewed plan | 9.1 to 13.4 seconds |
| Chrono Harness Engineering version 2 | 13.7 to 15.8 seconds |

## Adapt a proven workflow

Start with a proven workflow that already puts the work in the right order.
Take both files from the same version. An agent or runtime needs `workspace_read`
to read them with [getContractVersion](../spec/contracts.md). Otherwise ask a person
who can read the version to hand over both files.

For example, [Write a text](contracts/write-a-text.md) prepares a result, sends it
for review and asks a person to approve it. A supplier invoice can follow the same steps.

1. Copy the [outline](../contracts/built-in/write-a-text/outline.json) and
   [program](../contracts/built-in/write-a-text/contract.rs) into a new folder.
   Leave the program alone. Write your own only when the work needs a different order.
2. In the outline, change the workflow and step names. Describe each role's instructions
   in `about`. Rename the roles wherever they appear, including `never`.
   Keep their positions, the step and state numbers, the phases, and the order of choices.
   The program uses those numbers. The first choice in the approval step must still
   match `release`.
3. Replace the inputs with the invoice, purchase order and record of goods received.
   Name the output of both work steps `record`. Set `limits.days` to five.
   Compare your file with the [invoice outline](../contracts/examples/supplier-invoice/outline.json).
4. Build the pair and read the promises and example runs. Check that the approval
   question refers to the latest record, including after a correction.

Accounts payable prepares the record. A separate checker compares it with the invoice,
order and goods received. Each correction goes back for review. After two corrections,
another unsuccessful review asks the finance manager whether to stop or continue by hand.
Both choices end the run without a result. If review passes, the finance manager chooses
**Yes** to accept the record or **Stop** to end without one. Guild moves no money.

Read each promise on a built version.

| What the record says | What the builder checked |
| --- | --- |
| `proven: true` | The proof establishes the library rule for this workflow. The library supplies the sentence. |
| `proven: false`, `reason: author_rule` | The author's proof establishes their own rule. Nobody checked that the sentence says the same thing. |
| `proven: false`, `reason: no_proof` | There is only a sentence. Naming a library rule without its proof also gives this result. |

A failed proof refuses the version. Proven promises, refused versions and older records
have no `reason`. The proofs cover the order of work. They cannot tell whether the
invoice is correct.

## Submit the files

Send the original outline and Rust text with [createContract or publishContractVersion](../spec/contracts.md#after-submission).
Guild saves them as `submitted` and returns immediately. Check `getContractVersion` for changes.
When [builds](deployment.md#workflow-builder) are off, the files stay on record.
When builds resume, owners take turns, then each owner's active workspaces take turns.
Guild builds the oldest waiting version in the chosen workspace first.

Allow up to 15 seconds for the builder to accept each request and 90 seconds to build.
Guild waits up to 120 seconds after acceptance for a result. The queue and retries add time.
A busy or unreachable builder can delay a build indefinitely. Check `problems` for the next retry time.
An archived workspace waits until active again.

- For `built`, read the promises and examples. Ask a workspace owner or admin to approve the version and its assignments.
- For `refused`, follow the explanation in `problems`. Fix the indicated source or proof, or reduce the program to 64 KiB and its module to 1 MiB. If the build hits 90 seconds or 2 GiB on its first attempt, Guild tries once more before refusing it.
- If `submitted` says the builder failed, Guild retries automatically. After three attempts the message says it stopped. Submit a new version to try again. The earlier files remain available.

## Try the example

These steps run the repository tools directly. Use them only with trusted sources.

Start in the repository root with rustup, Python 3.9 or later, curl, shasum and unzip.
Set up Rust 1.100.1, its WebAssembly target and Verus 0.2026.12.20.7c69201 once.
The [installer](../scripts/verify.sh) checks the archive digest and keeps the solver with Verus.

```sh
rustup target add wasm32-unknown-unknown
scripts/verify.sh --install-verus target/contract-tools
cargo build --locked -p contract-builder
```

The builder includes the [shared library](../crates/guild-contract-kit/src/lib.rs).
The following command works offline. Give it a source directory and a **new** output directory.

```sh
export VERUS="$PWD/target/contract-tools/tools/verus"
target/debug/contract-builder contracts/builder/tests/small target/read-a-draft
python3 -m json.tool target/read-a-draft/version.json
```

Read `state`, `problems`, `promises`, `proven`, `examples` and `build` in the record.
The small example builds with an author's own promise, so `proven` is false.
Local records use version 1 and the system actor.

- A successful build publishes the complete `target/read-a-draft/contract.wasm` first, then `version.json`.
  Read the record before using the module. Check its digest against `build.module_sha256`.
- A refusal exits with a failure status. Read the one-based locations in `problems`.
  Before the builder has a valid outline it can record only the refusal state, proof flag and problems.
- A tool or storage error goes to standard error. The builder leaves no success record.
  Use a fresh destination for the next attempt.

## Write the two files

Use exactly two regular UTF-8 files. The [outline](../contracts/builder/tests/small/outline.json)
takes at most 32 KiB and the pair at most 96 KiB. Use the field names of
[Outline](../crates/guild-contract/src/contracts.rs) at every depth. The builder refuses unknown fields.
Only work steps can have `gives`, up to 30 outputs. A step can declare at most one
`commit` output, even if it is optional. Checks use that commit to identify the result.
If a decision can continue work, name the exact option that does so,
for example `"options":["No","Yes"],"release":"Yes"`. Omit `release`
when all answers stop the run. Every decision without `release` needs a role with
`"person":true`, in any phase. A role cannot list itself in `never`.

Number states and steps consecutively from 1. Roles, commands and choices also start at 1
in array order. List the steps each state can issue and its successors. Count the final
`End` order in the step budget. The [generated outline](../contracts/builder/outline.rs)
supplies `State { phase, rounds }`. Use a distinct step for each purpose. The builder binds
`ids()` by phase and step kind. A state can have a readable `name` such as `Writing` and
a library `phase` such as `Building`. Omit `phase` to use the state name to select the block.

| Phase | Step and field of `Ids` |
| --- | --- |
| Planning | Work, `plan` |
| Building | Work, `make` |
| Checking(Gate) | Review, `review`. Code also has a check, `test` |
| Repairing | Work, `fix` |
| Deciding(OrderNo) | Decide, `vote`. Its release option gives `yes` |
| Merging(OrderNo) | Work, `merge`, code only |
| Asking | Decide, `ask`, without a release option |
| Done, Stopped | No steps |

Code without confirmation uses these nine phases, issues the review step twice per gate and needs room for 20 orders,
three at once. Text omits Planning and Merging, with eight orders and one at a time.
Only declared phases have a number. Use a wildcard for the remaining cases in a match.
Other state names give variants such as `State3`. Mark the people who answer decisions
with `person`. List makers and repairers in the review role's `never` and use
`apart: owners` when different owners are required. A decision carries its subject
in `Order::Decide { step, role, of }`. Use the release option's number in the program
and `ids().yes` in the vote proof. Zero means the decision has no release option.
Only a vote with a release option can support `// promise person_said_yes`.
No reviewer whose approval counts made or repaired an earlier version.
In `// promise fresh_gate`, stay in Checking and send no new orders while any
gate answer is pending. In `// promise on_red`, a green gate that asks for a vote
must offer a release option. The gate must agree with the answers recorded for its batch.
A negative check or review still counts if the phase stayed in Building.
Refusal and escalation lead to Stopped with just
`Order::End { outcome: Outcome::Stopped, of: None }`.
For `// promise right_result`, enter Done only with a single successful end order.

An outline can include other work steps. If it does, only the library promises
`outline`, `// promise start_order`, `frontier` and `progress` remain available. The other promises
depend on identifying every work step as planning, making, repairing or merging.

Follow the imports and attributes in [contract.rs](../contracts/builder/tests/small/contract.rs).
Write total functions `start(n: Needs) -> Turn<State>` and
`next(n: Needs, s: State, e: Event) -> Turn<State>`. Guard arithmetic even for unexpected inputs.
Define `initial(n, turn)` and `reacts(n, state, event, turn)` as public open specifications.
The wrappers must prove these relations for the two executable functions. The generated
`model()` connects them to the outline's inputs, outputs, commands, roles and choices.

The [parser](../crates/contract-builder/src/syntax.rs) admits these forms before verification.

- Use private imports of `crate::kit::*`, `crate::outline::*` and `crate::trace::*`.
  Put `#[cfg(verus_only)]` on `use vstd::prelude::*;` and on each `verus! { ... }`
  or `proof! { ... }` block. Keep the layout of the example for the coverage check.
- Write private or public functions. Give each executable function one
  `#[cfg_attr(verus_only, verus_spec(...))]` with a nonempty `ensures`. It may have one
  `verus_verify(dual_spec(name))` under the same condition. Reserve the library's names,
  the generated names and the `check_` prefix. Use ordinary signatures without generics.
- Use booleans, integers through 64 bits, tuples, references, `Option`, `Vec` and the listed
  contract types. Use local bindings, unlabelled blocks, conditions, early returns, matches,
  arithmetic, fields, indexing, construction, destructuring and `..` for remaining fields.
  Function names can occur as values. Calls and methods must be among those in the parser
  or functions defined in the source.
- Proofs can use `int`, `nat`, `Seq`, `Set`, `seq!`, `set!`, closures, quantifiers, views,
  triggers, assertions, `reveal` and `hide`. Use ordinary proof blocks without selecting a prover.
  The parser checks proof bodies and attributes too. Verus and Rust must still accept the file.
- A single proof can reach its resource limit before the 90 seconds expire.
  Give a difficult assertion its own `by {}` block. See how the
  [confirmation example](../contracts/builder/tests/confirm/contract.rs) proves permission to merge.

## Confirm a merge

The [confirmation example](../contracts/builder/tests/confirm/contract.rs) adds two phases.
Its [outline](../contracts/builder/tests/confirm/outline.json) allows three orders at once.
Always send `test` and both reviews together on the same version. Wait for all three
answers, including failures, before requesting a repair. Each repair links the result and the issued findings of its failed gate. Both gates share three repairs.

The pre-merge gate waits for all three answers. A nonpass requests repair or help. A pass follows the voting rule. Safety nonpass requests a vote. Refused or failed decisions and answered handoffs stop the run.

Choose one vote promise. With `// promise person_said_yes`, send a green gate to Deciding.
With `// promise person_where_needed`, declare a required `yes_no` input named
**ask_before_merge**. A true value also goes straight to Deciding. A false value
goes to `Weighing(OrderNo)` for the `safe` command on that version. Automatic merge
requires a green gate on this version and a pass for every safety check on it.
An open check blocks automatic merge, even one issued alongside the merge.
Any other answer, including failure to run, goes to Deciding. A later pass cannot
undo a refusal. A repair needs its own green gate before the safety check.
The vote promise checks these rules even if the contract omits `// promise on_red`.

Add `// promise confirmed`. After a successful merge, `Confirming(Gate)` orders
the `deployed` check, then a tester review only on a pass. List the maker, repairer
and merger roles in the tester role's `never`. Both answers must be green on the merged result for
Done to name it. A negative answer sends the merge and its findings to Repairing.
The next version starts with a fresh parallel gate. Ask for help when a work step,
deployment check or tester cannot finish, or no repair remains.

Set `limits.steps` to `12 + 9 * repairs`. For three repairs use 39 and `rounds(3)`.
The builder derives `ids().repairs` by subtracting 12 and dividing by 9, rounding down.
Both gates draw from this count. One plan, four attempts of up to nine orders,
an escalation and an end can use all 39.

## Review the plan before starting work

For a complete example see [Chrono Harness Engineering version 2](contracts/chrono-harness-engineering.md).
Use the [basic reviewed outline](../contracts/builder/tests/reviewed-basic/outline.json) and its
[program](../contracts/builder/tests/reviewed-basic/contract.rs) together. Set
`"reviewed":{"replans":2,"repairs":3,"vote_input":"ask_before_merge"}`.
The input name must refer to a required yes/no input. Omitting the object or setting it to `null`
keeps the original phase names, gate meanings and library promises.

Build, Repair and Merge each need a required `commit` output. Checks, approvals and the trial are promised for
exactly that commit, so the builder refuses an outline without it.

For plan confirmation and delegated risk decisions, use the [extended outline](../contracts/built-in/chrono-harness-engineering-v2/outline.json)
and its [program](../contracts/built-in/chrono-harness-engineering-v2/contract.rs). Add all three bindings to `reviewed` together.

```json
{
  "replans": 2, "repairs": 3, "vote_input": "ask_before_merge",
  "plan_input": "show_plan", "delegate_input": "agents_decide",
  "replan_choice": "Plan again"
}
```

Each input must name a different required yes/no question. The return choice must
appear in the plan decision alongside a distinct release and a stop option.

Import `use crate::reviewed::*;`. The builder binds the [reviewed blocks](../crates/guild-contract-kit/src/reviewed.rs)
by phase, kind and position in the state's step list. Give each step its own number
and each check a different command. Omit `role` on checks. The two review roles must use the same
`apart` rule, so the contract compares two actors or two owners.

| Phase | What to issue and what to keep |
| --- | --- |
| Planning and Challenging | Start with a plan. The challenger excludes the planner. A refusal can order another plan. A new plan and the first build both cite the plan and its review. |
| PlanDecision | If requested, ask a person about the accepted plan. Build only on release. A return uses the same replan budget as a refused challenge. Both orders cite the plan, challenge and decision. Stop or failure ends the run. |
| Building and Repairing | Start a fresh repair count on acceptance. Each successful result starts three checks together. |
| Checking and Reviewing | After three passes, request two reviews together. Both roles exclude builders and repairers. The breaker must also list the reader in `never`. A true vote input sends two distinct approvals to Deciding. A false input sends them to RiskChecks in the extended profile or Weighing in the basic profile. |
| Weighing and Deciding | With Weighing, a safety pass allows the next work step. Any other safety answer needs a vote. When asked, a person must choose the release option to proceed. |
| RiskChecks | Order safety first, then the data check, for the same result in one batch. The builder requires `"report": true` on both steps and tells them apart by their order. Wait for both answers in either order. A failed command counts as a negative answer. Two passes allow a merge. Any data nonpass requires a person. |
| Judging | With a data pass and a safety nonpass, request a vote unless delegation is on. With delegation, only an approval by the judge for this result permits a merge. Refusal or failure stops the run. Exclude the planner, builders, repairers, reviewers and merger in the judge’s `never`. |
| Merging, Confirming and Trying | On the new result run two checks together, then ask a tester who excludes builders, repairers and mergers. Only approval returns that result. |
| Draining and Asking | Outside RiskChecks, a failed check or review waits for outstanding siblings. When stuck, stop directly with delegation or ask a person who takes over. Every handoff answer stops the run. |

Every order for a required command on the result must have a current passing answer
before a merge, including repeats under another step name and orders in the merge turn.
A release vote can override a risk or data failure. It cannot override the three required checks.
The proof uses authenticated roles, result identifiers and command outcomes. The host must bind a named
judge, enforce exclusions and require both reports. A timeout or missing report must never count as a pass.
The data command must pass only when it can rule out deletion.

Use `check_batch()` with an extra step for three checks and without it for two.
Use `review_batch()` for the pair. Each constructor numbers slots from the event's
issued count. A negative group waits for all siblings. Pass `dependencies(g.b)`
to Repair to include the result and that group's answers in issue order.
A failed sibling takes precedence over a negative verdict and costs no repair.
A negative trial links only the second result and the trial.

The basic budget is `2 * (1 + replans) + 12 * (1 + repairs) + 2` orders.
The extended budget is `3 * (1 + replans) + 13 * (1 + repairs) + 2`.
With two replans and three repairs, the built-in workflow allows 62 answers and 63 orders
including the handoff and End. Delegation removes the handoff, leaving at most 61 answers
and 62 orders. Both profiles allow three outstanding orders. The built-in workflow sets a seven-day deadline.
Use `// promise outline` and `// promise frontier` as before.
The other six library promises have their own predicates.
Prove each with `claim_reviewed_<id>(model(), reviewed_ids(), r, i)`. The builder
inserts the release label into `// promise all_required` and the limits into
`// promise plan_accepted`, `// promise repairs` and `// promise progress`.
The [proof checks](proofs.md#check-that-the-proof-fails) cover both loops.

## Make a promise

The builder always checks the outline first, even without `// promise outline`.
With a plan decision it checks `claim_reviewed_outline(model(), reviewed_ids(), r, i)`,
which applies the ordinary `claim_outline()` rules with the exception for a charged
return or an exhausted handoff. Other profiles use `claim_outline(model(), ids(), r, i)`.
Supply a public proof named `outline` as in the
[small example](../contracts/builder/tests/small/contract.rs) if the generated check
needs help. Prove the actual state, orders, roles, references and limits for every turn.
Wait for every open order before issuing a decision. Send it alone and wait for its answer.
A vote and Done name the latest successful work in answer order. A decision without
a release may also name a failed order if no successful work followed it.
The first turn may use any declared phase. After the first turn, each phase stays the same or follows a listed edge, including the final turn. Each non-End order uses an allowed step and role and refers to answered orders.
The builder generates `follows` from each state's `next` list. Updating gate
marks in the same phase needs no entry. List every change, including a move to
Stopped when the first work fails.
The [host rules](decisions/0015-contract-kit.md#what-guild-must-guarantee) allow
an end in any state with no orders pending.

Write `// promise` at column one. When reading promises, the builder skips one byte order mark
at the start of the Rust file and ignores trailing whitespace. The source hash still covers both.
The builder ignores promise lines inside block comments, including nested comments.
For a reviewed property supply only its id. This example shows the proof signature.
See the [phase fixture](../contracts/builder/tests/phases/contract.rs) for the body.

```rust
// promise start_order
#[cfg(verus_only)]
verus! {
pub proof fn start_order(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    ensures claim_start_order(model(), ids(), r, i),
{
    // Prove the claim for this history and turn.
}
}
```

The [library](../crates/guild-contract-kit/src/trace.rs) pairs each id with an English
sentence and a predicate. Without Planning or Merging, the
[builder](../crates/contract-builder/src/outline.rs) describes results, reviews and revisions.
With Planning and Building but no Merging, the library can prove `// promise start_order`, `frontier`
and `progress` in addition to `outline`. These describe the plan and first result, pending
orders and the limit of 19 answers and 20 orders. The other library promises need a merge step
when the workflow starts with a plan.

The builder inserts the exact release label for either vote promise. The whole sentence must fit in 300 characters.
This leaves 166 characters for the release option in `// promise person_where_needed`.
The usual 200-character option limit fits `// promise person_said_yes`.
The builder generates a separate proof that calls the matching
public lemma and must establish the library predicate for every valid history and turn.
A narrower precondition or weaker conclusion can fail that check. A missing lemma or
one without a postcondition leaves the promise unproven. Only code can promise `// promise test_before_merge`.

For a new property write, for example, `// promise one_order The first turn issues one order.`
Use a unique id of up to 64 lower-case letters, digits and underscores and a sentence of
1–300 characters. A lemma may take no arguments, a trace, or a trace and turn index.
Verus checks it as written. The record keeps the author's sentence with `proven: false`.
A version needs at least one promise and every promise must pass the library check to be proven.

To add a property to the library, review its sentence and predicate together. Add the
`// promise id Sentence` line and `claim_id(m, d, r, i)` definition in the library,
include it in `goals` where applicable, and add [histories](../crates/guild-contract-kit/tests/proofs/claims.rs)
that satisfy and violate it. Check the binding to a real outline and run the proofs below.

## Clear problems for the author

Use LF or CRLF line endings in both files. A lone carriage return can make the proof checker
and Rust disagree about where a comment ends. Use at most 64 KiB for the Rust file.
Keep both files at most 64 levels deep in parentheses, brackets and braces. Delimiters in a
string or comment do not count.

The builder limits each Rust expression to a nesting score of 160. It counts punctuation,
operators written as words and groups along a path. A brace group counts as five because
blocks also invoke the statement parser. Names and literals add nothing. Functions and
comma-separated proof clauses have independent limits. Split long operator chains and
method calls into local bindings. Use `match` for many alternatives to a chain of `else if`.
In a list of up to 256 `&&&` or `|||` clauses, each counts separately and `&&&` right after a `matches` pattern adds one level.
Each generated table takes at most 256 rows. Count all state-step pairs together, all transitions
together and all role exclusions together.

The builder copies a decision option into the sentence about a person's choice. Use visible
labels without quotation marks, control characters, line breaks, invisible characters or
surrounding spaces. Apostrophes inside words such as `don't` and `don’t` are fine.

The [parser](../crates/contract-builder/src/syntax.rs) checks the layout that the
[proof checker](../scripts/check_proofs.py) reads. Keep `#[cfg(verus_only)]` on its own line
immediately above `verus! {` or `use vstd::prelude::*;`. Start both at column one.
For a proof inside a function use `#[cfg(verus_only)] proof! {`. Copy the spelling and spacing
of the attributes in the example. Use ASCII function names without a raw prefix.

| What the proof checker refuses | Where the builder checks it |
| --- | --- |
| A string that could hide a brace, or a block without an end | The Rust tokenizer pairs delimiters. `Check::visit_lit` accepts only integers and booleans. |
| A forbidden word in a proof or in executable code | `Check::visit_ident` checks names, including local bindings. `Check::visit_attribute`, `Check::visit_macro` and `Check::visit_expr` check the allowed forms. |
| A conditional import or proof block it cannot recognize | `parse` checks the import and `verus!` opening. `Check::visit_stmt` checks the `proof!` opening. |
| A function that runs inside a proof | `parse` admits only specification and proof functions there. `Check::visit_stmt` rejects nested functions. |
| A function without a promise or with an unrecognized attribute | `Check::function` checks the exact attribute opening, a nonempty `ensures` and the optional `dual_spec(name)`. |
| A module without its own file, a file outside the crate or one without a rule | `source::pair` limits the input files. `parse` rejects modules and requires both entry points. The builder supplies the other files. |
| An incomplete or unsuccessful report, missing names or too few verified functions | Only the report can show these. `tools::check_names` and `Tools::coverage` require a complete result for the whole crate. |

A problem in the Rust file has a line and column even when only the independent checker notices it.
If a generated promise check fails, the builder points to the `// promise` line,
then to the matching proof if the line is absent. If neither exists, it points to the
start of `outline.json`. Errors in the generated model and wrappers point to the corresponding
`initial`, `reacts`, `start` or `next` function in the program file.
A table error points into `outline.json`. When there is no exact location, the builder
names the rule and points to the start of the file.
Excerpts in diagnostics are escaped and limited to 80 characters. Missing tools, broken reports
and failures to read or write files are build errors.

## Reproduce the checks

The source hash covers the exact outline and Rust bytes, in that order, each preceded by its
unsigned 8-byte big-endian length. Keep whitespace and line endings. The record also has each
file's SHA-256 in lowercase hexadecimal. The library field gives the workspace version and one
SHA-256 over the other logical files, generated tables, checks, adapter, tool versions,
coverage checker and compiler arguments. It leaves out how many threads the linker uses, because the
module is the same with any number. A proof-only change can change this field.
`logic_sha256` covers the files sent to Verus, first the shared kit and then
the workflow crate. The builder adds a scheduling attribute to each private
proof after it checks the author's syntax. The logic hash includes those
attributes. The source hash covers the original text. Each file name and then
each file's contents have their own unsigned 8-byte big-endian length prefix.

Verus runs with `--no-cheating`. The builder checks the parsed function names and runs
[the coverage check](../scripts/check_proofs.py) on each whole crate. The image
stores the kit's proof data and compiled library read-only. The repository
command builds the same kit in a temporary directory. Rust compiles the same
source with unsafe code forbidden. Only the [adapter](../contracts/builder/adapter.rs)
assigns export names. Two fresh builds must agree byte for byte.

The [example host](../crates/contract-builder/src/examples.rs) loads the module in the
[engine](decisions/0014-program-engine.md) and uses the [shared format](decisions/0015-contract-kit.md).
Each call to `start` or `next`, including `input`, gets 25,000,000 fuel units.
Going over budget refuses the build. The builder can repeat the call once at the
engine ceiling to report its cost. It discards the result.
Answers follow issue order. Work supplies sample values, checks pass, reviews approve
and decisions choose the release option or the first option when all answers stop.
In the second run, the first review asks for changes. With `reviewed`, the challenger
accepts the plan and the second reviewer in Reviewing asks for changes once.
Both reviewers then approve the repaired result. The host checks each answer
against the history model before calling `next`. It also tries the all-good run with all
yes-or-no inputs false. A failure refuses the build. This extra graph is never stored.
A contract without a review gets one graph. Examples exercise particular histories.
Verus does not verify the adapter, compiler, engine, host facts or external effects.

```sh
cargo test --locked -p guild-contract-kit -p contract-builder
cargo test --locked -p contract-builder -- --include-ignored --test-threads 1 --nocapture
scripts/verify.sh --contracts
```

The first command works without Verus. The second uses the local installation.
The last downloads and checks the pinned tools as CI does.
The ordinary [built-in tests](../crates/contract-builder/tests/built_in.rs)
compare each pair of source files with the hash in its version record.
The proofs job also rebuilds each pair on Linux and macOS. It keeps the original
publication and build times, then compares the module and the whole record byte for byte.

## Add a built-in contract

1. Create `contracts/built-in/<key>/`. The key must match `^[a-z0-9_][a-z0-9_-]{0,63}$`
   (1 to 64 characters). Keys cannot start with `-` because `--all` is an option.
   Use a real folder and regular files. Links are refused.
2. Write [the two files](#write-the-two-files), [outline.json](../contracts/built-in/write-a-text/outline.json)
   and [contract.rs](../contracts/built-in/write-a-text/contract.rs).
   Prove every promise with a library predicate. The small example above has a
   custom promise, so it cannot be a built-in as written.
3. From the repository root run [`scripts/build-builtin.sh <key>`](../scripts/build-builtin.sh).
   For example, run `scripts/build-builtin.sh write-a-text`. Include the generated
   [contract.wasm](../contracts/built-in/write-a-text/contract.wasm) and
   [version.json](../contracts/built-in/write-a-text/version.json) beside the sources.
   Keep only these four files. If this key follows another one, set its
   `replaces` entry in the [catalog build script](../crates/guild-service/build.rs).
   The earlier key must still exist.
4. Follow [write_a_text.rs](../crates/contract-builder/tests/write_a_text.rs).
   Run the module in the engine, validate answers and turns, check state payloads,
   and cover success, failure and limits. Add one change that breaks each proof.
   Run [the checks](#reproduce-the-checks), including `scripts/verify.sh --contracts`.
5. Write a page in `docs/contracts/` and link it from this guide and the
   [contracts specification](../spec/contracts.md). The checks find new folders
   automatically. Adding a folder does not enable the server calls.

After a library change, rebuild every built-in with `scripts/build-builtin.sh --all`.
The script uses `VERUS` or the installation above and downloads the pinned release
if neither is available. It waits for every selected contract to pass before
replacing any files.
