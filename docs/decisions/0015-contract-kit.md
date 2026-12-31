# 15. Share the contract rules and wire format

**Decision.** Use [guild-contract-kit](../../crates/guild-contract-kit/src/lib.rs) on both sides of the
module boundary. The crate has no dependencies. A host and a module compile
the same Rust functions. Only the adapter supplies the module exports.

**Why.** The order of answers can vary. A review can arrive before a check, and a failed check
still needs to count as answered. If a host and a contract disagree about the subject or the order
of those answers, replay can approve the wrong result. Both need the same rules and the same
interpretation of the bytes.

## What the proofs establish

The [gate](../../crates/guild-contract-kit/src/kit.rs) tracks one or two reviews and an optional check.
Each slot keeps the first matching answer. A failure settles its slot against the result.
For a gate built with `begin` and `record`, opening implies that the history contains a
passing answer for every required slot on the same subject.
Two approvals must have different reviewer numbers. The number of rounds granted equals the
smaller of the request count and the original limit.

The [history model](../../crates/guild-contract-kit/src/trace.rs) starts with a turn and adds one turn per answer.
In a history that meets the model, each answer matches a pending order, carries the count of orders
issued so far and leads to the specified next turn. No order is answered twice. Adding turns preserves
the prefix of orders, so an order number keeps its meaning.

Each contract's generated `outline.rs` supplies `State` and `Phase`. The kit checks the shared proofs
against a proof-only outline with the state shape of the two built-ins. A contract proof must use
the model fixed by its outline and its actual start and transition rules. Letting a promise choose
its own model could rule out every history. The eleven claims and two ranks in the kit are definitions.
Each built-in still needs its own proofs. A rank measures the remaining answer budget and says
nothing about time spent waiting.

## What crosses the boundary

The [codec](../../crates/guild-contract-kit/src/wire.rs) accepts one event or one turn at a time.
Every field occupies little-endian 64-bit words. Fields follow the declaration order in
[kit.rs](../../crates/guild-contract-kit/src/kit.rs). A vector begins with its element count.
An event carries the order number, issued count and answer. A turn carries the opaque state words
and the orders. Only the generated outline knows how to interpret the state.

| Type | Tags in order, starting at zero |
| --- | --- |
| Answer | Worked, Checked, Reviewed, Decided, Failed |
| Value | Number, Flag, Choice, Hidden |
| Order | Work, Check, Review, Decide, End |
| Outcome | Done, Stopped |
| Optional order number | None, Some followed by the number |

Signed numbers use two's complement. Flags use 0 and 1. The codec rejects unknown tags, values
that exceed a 32-bit field, incomplete words and trailing bytes. Each count must fit the remaining words
before the decoder reads the elements. Each write must fit the 64 KiB frame, including headers.
Verus checks bounds and that every successful read or write agrees with the same byte specification.
[Round-trip tests](../../crates/guild-contract-kit/tests/contract_kit.rs) check acceptance in both directions.

## What Guild must guarantee

Bind each check and review to an immutable result. Freeze that result when asking a person,
authenticate the person who answers, and recheck the result before a merge. Guild must assign
stable reviewer numbers, enforce role exclusions, and verify which runner ran which command and
its exit status. A number alone cannot establish identity or the truth of a review.

Pin the outline, module, inputs and role bindings for a run. Check each state, order and answer
against that outline, including any tighter size limits. Store each turn atomically, serialize
answers and replay retries without applying them twice. The proofs do not cover persistence,
compiled module behavior or external effects.

## Cost and upkeep

The fixed slots keep the proof small. A larger quorum needs a new gate and proofs. A change to
the field order or tags needs a way to read earlier histories. Revisit the format if the
engine's word size or frame limits change. Follow [the proof checks](../proofs.md) on every change.
