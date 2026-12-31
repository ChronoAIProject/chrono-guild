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
the outline. The shared model can name all nine phases. An absent phase has no wire number.
The proof tests include the seven-phase outline for text. Each contract must establish its
advertised claims for its own start and transition rules. The library provides eleven
predicates and their sentences. A text contract omits the check before merge.

A counted reviewer must differ from every actor who made or repaired a version earlier in the run.
The review role excludes both roles. A decision names the subject order and its target must
equal the latest successful work result. The vote's `release` option supplies the choice number
and its label appears in the promise. The escalation role must be a person. The result claim
identifies an order and what it referred to. The contents of a merge require separate evidence.
The rank bounds answers and orders. It puts no limit on waiting time.

## Format 1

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
stores rounds used, round limit and phase number. Deciding and Merging append a subject.
Checking appends the subject, check or zero, first review, second review or zero and
three marks in that order. A mark is 0 pending, 1 no, 2 pass or 3 plus the approving
principal number. Other phases append nothing. The generated outline maps phase numbers
to these payloads.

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
- Check the state and its transition against the outline. Before acting on any turn, call
  [check_turn](../../crates/guild-contract-kit/src/validate.rs) with the step rules in outline
  order, allowed steps in this state, limits, accepted orders, answers and new orders.
  It checks references, kinds, roles, total and concurrent orders. Done needs a successful
  result and Stopped has none. An end must stand alone with nothing pending.
  Enforce time limits and any tighter size limits at the host.
- Bind checks and reviews to immutable results. Record the bound command, runner and exit
  status. Enforce role exclusions, assign stable principal numbers and give the two review
  orders of one gate to **different reviewers**. Use owners for separation when required.
- Freeze the exact subject when asking a person. Authenticate the answer and bind its
  choice to the options of that decision. Recheck the subject before a merge.
- Serialize answers. Check eligibility, the issued count and `is_pending(orders, events, q)` at delivery.
  **Never deliver a second answer to an order.** Store each turn atomically and replay
  retries without applying them twice.

The proofs assume the host facts. They do not verify identity, persistence, compiled module
behavior or external effects.

## Cost and upkeep

The fixed slots keep the proof small. A larger quorum needs a new gate and proofs.
Before changing field order or tags, add a reader for the new version and keep the reader
for existing runs. Revisit the format if the engine's word size or frame limits change.
Follow [the proof checks](../proofs.md) on every change.
