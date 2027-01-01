# 15. Share the contract rules and wire format

**Decision.** Use [guild-contract-kit](../../crates/guild-contract-kit/src/lib.rs) on both sides of the
module boundary. The crate has no dependencies. A host and a module compile the same Rust functions.
Only the adapter supplies the module exports.

**Why.** A review can arrive before a check, and a failed check still counts as answered.
If a host and a contract disagree about the subject or the order of those answers, replay can
approve the wrong result. Both need the same rules and the same interpretation of the bytes.

## What the proofs establish

The [gate](../../crates/guild-contract-kit/src/kit.rs) tracks one or two reviews and an optional check.
Each slot keeps the first matching answer. A failure settles its slot against the result.
For a gate built with `begin` and `record`, opening implies that the history contains a passing
answer for every required slot on the same subject. Two approvals must have different
reviewer numbers. The number of rounds granted equals the smaller of the request count
and the original limit.

The [history model](../../crates/guild-contract-kit/src/trace.rs) starts with a turn and adds
one turn per answer. A valid answer names a pending order and gives the number of orders
issued so far. Verus checks that `is_pending(orders, events, q)` agrees with the specification. It follows from
the conditions on histories that no order is answered twice. Adding turns preserves the
prefix of orders, so an order number keeps its meaning.

The [builder](../contract-builder.md) generates the phases and binds each step and role to
the outline. Weighing and Confirming are optional. An absent phase has no wire number.
The proof tests include the seven-phase outline for text. Each contract must establish its
advertised claims for its own start and transition rules. A text contract omits the check before merge.
An optional [reviewed profile](../contract-builder.md#review-the-plan-before-starting-work)
binds eight promises. It separates the plan and repair counts, keeps checks and reviews
in distinct batches, and waits for outstanding siblings after a failure.
Omitting the profile keeps existing state variants and exhaustive matches valid.

The builder always proves the outline first. After the first turn, each phase stays the same or follows a listed edge, including the final turn. Each non-End order uses an allowed step and role and refers to answered orders.
It uses the same batch rule as the host, with permissions from the current
state and the declared kind and role of each step.
For a prefix of model answers, Verus checks both directions of this batch rule.
The outline proof also guarantees that a refusal, a failed vote or any answer to a
decision without a release option is followed by just `End(Stopped, None)`.
There is one exception. In a reviewed profile with `replan_choice`, that answer to the plan decision
returns to Planning and spends one new plan. With none left, it leads to the handoff. The service accepts only this return.
`validate::check_turn` does not enforce that response. It checks that a decision stands alone,
so an immediate end is possible. The escalation role must be a person.

No reviewer whose approval counts made or repaired an earlier version.
The review role excludes both roles. The gate claim reconstructs each batch from
issued orders and folds the actual answers, even when the state stayed in Building.
A partial batch waits. A negative answer makes the completed gate red.

A vote names the latest successful work result. Its `release` option supplies the
choice number and its label appears in the promise. With conditional voting, an
explicit false input allows automatic merge after a green gate on that same result.
Every safety order for the result through the merge batch must already have passed.
This includes other steps that use the same command. A negative answer or a
failure to run `safe` rules out automatic merge for
that change, even if a later check passes. This is part of `// promise person_where_needed`
even without `// promise on_red`. Ask a person, repair and run a fresh gate, or stop.

After a successful merge, the confirmation promise requires a deployment check
followed by a tester's approval on that exact result before Done. The tester role
excludes everyone who made, repaired or merged the change.

For version 1 of Chrono Harness Engineering, the two gates have different rules.
Each repair links the result and the issued findings of its failed gate. Both gates share three repairs.

The pre-merge gate waits for all three answers. A nonpass requests repair or help. A pass follows the voting rule. Safety nonpass requests a vote. Refused or failed decisions and answered handoffs stop the run.

The result claim identifies an order and what it referred to. The contents of a
merge and where it runs require separate evidence.
The rank bounds answers and orders. It puts no limit on waiting time.

## Format 1

The builder and service use the [kit](../../crates/guild-contract-kit/src/lib.rs)
constant `FUEL_PER_CALL` for each turn. The budget of 25,000,000 units covers
`input` and one call to `start` or `next` together.
Use the [codec](../../crates/guild-contract-kit/src/wire.rs) for every call.
The [engine](0014-program-engine.md) writes the input into the module's memory at
`input()`. Pass the byte length to `start` or `next`. The result packs the byte length
in the upper 32 bits and the address in the lower 32. There are no imports.

Every frame starts with one little-endian 64-bit word, `FORMAT_VERSION`, currently 1.
Every other word has the same size and byte order. A list starts with its element count.
Each complete frame, including its version and counts, occupies at most 65,536 bytes.

| Frame | After the version word |
| --- | --- |
| `wire::encode_start` | List of needs in outline order |
| `wire::encode_next` | Same list of needs, list of previous state words, event |
| `wire::encode_event` | One event, for storage or replay |
| `wire::encode_turn` | List of state words, list of orders |
| `wire::encode_state_frame` | List of state words for storage |
| `wire::encode_orders` | List of orders for storage |

Store the two lists in a [turn entry](../../spec/contracts.md#check-the-history) as separate
frames. Each starts with its own version and count, including for an empty list. Read each
with `wire::decode_state_frame` or `wire::decode_orders` and reject any trailing bytes.
Keep the entire state frame and append the orders frame after its first eight bytes.
The result must match the module output byte for byte and fit the frame limit.

An event inside a frame has no second header. It gives the answered order number, the
issued count and the answer. Number orders across turns starting at 1. Step, role, phase,
command and choice numbers also start at 1 in outline order. These numbers and the issued
count fit in 32 bits. A principal number is an opaque 32-bit value.

| Part | Tag followed by fields in order |
| --- | --- |
| Value | 0 signed number, 1 flag, 2 choice, 3 Hidden, 4 Absent |
| Worked | 0, list of output values in outline order |
| Checked | 1, subject, pass flag |
| Reviewed | 2, subject, approval flag, principal |
| Decided | 3, choice, principal |
| Failed | 4 |
| Work | 0, step, role, list of dependencies |
| Check | 1, step, subject |
| Review | 2, step, role, subject |
| Decide | 3, step, role, subject |
| End | 4, outcome (0 Done or 1 Stopped), optional result (0 absent or 1 followed by the order) |

A flag is 0 or 1. Numbers are whole numbers from −9,007,199,254,740,991 to
9,007,199,254,740,991 in two's complement. A present text, URL or commit reaches
the module as `Hidden`. A missing optional value occupies its slot as `Absent`.

Pass the state words back unchanged. The [state codec](../../crates/guild-contract-kit/src/state.rs)
stores rounds used, round limit and phase number. Weighing, Deciding and Merging append a subject.
In a reviewed profile, Challenging, Trying, PlanDecision and Judging do too.
Checking and Confirming append the subject, check or zero, first review, second review or zero and
three marks in that order. In a reviewed profile, so do Reviewing, Draining and RiskChecks. A mark is 0 pending, 1 no, 2 pass or 3 plus the approving
principal number. Other phases append nothing. The generated outline maps phase numbers
to these payloads.

For merge order `h`, the first Confirming state records `h + 1` for the deployment
check and `h + 2` for a possible tester review. Only the check has been issued.
After a pass, the review gets `h + 2`. If deployment is negative or fails to run,
the repair or escalation gets that number instead. Store only orders actually issued.

The decoder checks version, tags, lengths, ranges and complete consumption. Each count must
fit the remaining words before the decoder reads the elements. Verus checks bounds and that
successful reads and writes agree with the same byte specification.
[Fixed frames and round trips](../../crates/guild-contract-kit/tests/contract_kit.rs)
test acceptance and pin the tag values.

## What Guild must guarantee

- Store the format version with each run. Pin the outline, module, inputs and role bindings.
  Reject unknown versions. Validate values against the declared fields before encoding.
  Refuse a fractional number such as 1.5 or an out-of-range number with a field error,
  for example at `/needs/count`. Never round it.
- **Server.** Accept any declared first state. Check the state number and payload on
  every turn. Staying in place is allowed. A change must follow a listed successor,
  including a change on the final turn. An end is allowed in every state, even one
  with steps and successors. Enforce time and size limits. Freeze subjects and bind
  commands, work and reviews to immutable results. Recheck the subject before merging.
- **Turn.** Before acting, call [`validate::check_turn`](../../crates/guild-contract-kit/src/validate.rs)
  with step rules in outline order, the new state's steps, limits, prior orders,
  accepted answers and new orders. It checks step, kind, role, answered dependencies,
  subjects, total and concurrent counts and a nonempty frontier. Issue a decision
  only when nothing else is open. Issue nothing else with it or while it is open.
  Votes and Done name the latest successful work in answer order. For a decision
  without a release use `StepRule::Escalate` only for a role marked `person` and
  assign it to a person. It can also name a failed order if no
  successful work followed the failure. Stopped has no result. An end stands alone,
  with nothing pending and no later turns.
- **Delivery.** Before every `next`, call `validate::check_answer` on prior orders and
  events, the candidate event and `validate::AnswerFacts`. It checks the issued count,
  a pending order, answer kind and subject, output validity and membership for work,
  command, runner, exit and target for a pass, identity for reviews and decisions,
  exclusions and target for approval, and the choice and target for a vote.
  Use `AnswerFacts::Escalate` for a decision without a release. The role must
  require a person and the assignee must be one, even on failure. For a failed
  subject, compare the target with the immutable record of the failure.
  Even a failed decision must refer to an eligible subject. Verus proves equivalence
  to the model's answer rule for the same host facts.
- **Evidence.** Authenticate answers. Project facts from the pinned order and outline,
  including output validation, option count and whether the role requires a person.
  Supply actual membership, person status, the bound and actual runner and command,
  exit code and whether the target equals the original result. Use stable principal
  numbers in both directions. Compare owners when the role requires it. Include every
  holder of an excluded role in the exclusion list under that same comparison.
  Give the two reviews of one gate to different reviewers. Keep these facts consistent
  for the whole run. Serialize delivery, store each turn atomically and replay retries.
  Never deliver a second answer to an order.

The proofs assume the host facts. They do not verify identity, persistence, compiled module
behavior or external effects.

## Cost and upkeep

The fixed slots keep the proof small. A larger quorum needs a new gate and proofs.
Before changing field order or tags, add a reader for the new version and keep the reader
for existing runs. Revisit the format if the engine's word size or frame limits change.
Follow [the proof checks](../proofs.md) on every change.
