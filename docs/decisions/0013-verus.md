# 13. Check claim and lease decisions with Verus

**Decision.** Put the decisions that need no I/O in [guild-rules](../../crates/guild-rules/src/lib.rs).
The service calls these functions. [Verus](https://github.com/verus-lang/verus) checks their Rust bodies against the conditions above them.

**Why.** A race test can show that one worker won a claim.
It can miss an equality at the end of a lease or a fence near the largest integer.
Verus uses Z3 to check every input that meets the stated conditions, including whether the arithmetic fits.
There is one implementation to review and to ship.

## What the proofs cover

- [Claims](../../crates/guild-service/src/work.rs) pass the first check exactly when the item is queued and the caller is a candidate.
  An item already in progress fails this check. Other checks can still refuse a claim.
- With zero for no prior fence, the next fence is exactly one higher. The previous value must be below the largest `u64`.
  The [contract](../../crates/guild-contract/src/common.rs) limits a fence to 53 bits.
- After the holder check, a [run call](../../spec/workers.md#hold-the-lease) needs the exact fence and an active run or time left in the grace period.
  The service passes zero seconds for ordinary calls and 60 for the run log. Equality at the deadline is too late.
  The proof takes a grace period of 0 to 60 seconds and an end time no later than year 9999.
- A replica [counts MongoDB as away](../../crates/guild-service/src/agreement.rs) after at least 11 seconds of silence and for less than an hour.
  Dropping fractional seconds preserves both comparisons because the bounds are whole seconds.
- For an expired lease and a [closed outage](0010-database-outage.md#what-the-outage-changes), the extra time ends exactly one lease after the outage ended.
  [The calculation](../../crates/guild-service/src/outage.rs) returns only positive time.
  If another outage already gave extra time, a possible heartbeat confirmation is required.
  Both database timestamps must be between the Unix epoch and the last millisecond of year 9999.

## What still needs tests

The callers supply the inputs. The proofs do not check that callers meet the conditions, that clocks agree,
or that two replicas see the same data. They do not cover MongoDB, the network, Valkey, Lua, the compiler, Verus, or its solver.
In particular, the guard against a second claim depends on the first transaction moving the item out of the queue.
[The replica tests](../../crates/guild-service/tests/replicas.rs) race actual claims.
[Agreement](../../crates/guild-service/tests/agreement.rs) and [outage](../../crates/guild-service/tests/outage.rs) test failures and recovery.

## Cost and upkeep

The [Cargo integration](https://verus-lang.github.io/verus/guide/cargo_verus.html) can build `vstd` from crates.io.
Its MIT licence fits our policy, but it pins dated versions of several macros.
This crate needs no dependencies. We run Verus directly with its matching prebuilt `vstd`.
Ordinary Rust drops the proof attributes. Building the service or its image needs no verifier.

To update, compare the [release](https://github.com/verus-lang/verus/releases) toolchain with [ours](../../rust-toolchain.toml).
Check the SHA-256 of each archive against its release digest. Update the version and all hashes in [verify.sh](../../scripts/verify.sh) together.
Run the proofs on both operating systems, repeat the [fault checks](../proofs.md#check-that-the-proof-fails), and run the ordinary tests.
Reconsider Verus if it blocks Rust updates, needs unchecked exceptions for these rules, or no longer finishes within the CI time limit.
Keep the Rust functions and boundary tests if we drop it.
