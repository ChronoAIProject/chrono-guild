# 13. Check work, limits, leases and the agreement of replicas with Verus

**Decision.** Put the decisions that need no I/O in [guild-rules](../../crates/guild-rules/src/lib.rs).
The service calls these functions. [Verus](https://github.com/verus-lang/verus) checks their Rust bodies against the conditions above them.

**Why.** A race test can show that one worker won a claim.
It can miss an equality at the end of a lease, a fence near the largest integer, or an order of steps that nobody tried.
Verus uses Z3 to check every input that meets the stated conditions, including whether the arithmetic fits.
There is one implementation to review and to ship.

## What the proofs cover

- [Claims](../../crates/guild-service/src/work.rs) pass the first check exactly when the item is queued and the caller is a candidate.
  An item already in progress fails this check. Other checks can still refuse a claim.
- [The steps of a work item](../../crates/guild-rules/src/steps.rs) hold for every status and cause, and for any number of steps in any order:
  - Closed work stays closed. The one exception is failed work that someone starts again, which goes back to the queue.
  - A run holds the item exactly while it is `working`. Only a claim from the queue makes it so.
  - Fences only grow. After any further step, an item never belongs again to the fence it had, or to an earlier one.
  - If the fence is still the same after some steps, no run has held the item in between.
  - New work can reach every status, so each row of the table can happen. Whatever is open can be canceled or rejected.
  - If no fence is left, a claim is refused. The [contract](../../crates/guild-contract/src/common.rs) limits a fence to 53 bits, so this never happens in practice.
- [The meters](../../crates/guild-rules/src/meters.rs) of the limits on runs and spend hold for any number of uses:
  - What counts is never less than what was really used in the period. So if a run starts only while less than the limit counts, no period has more runs than the limit.
  - What counts is never more than what was used in the period and one part before it, so room is late by one part at most.
  - A sum that does not fit into 64 bits counts as the largest number. It never starts again at 0.
  - The time when there is room again is the first such moment, if nothing more is used. It is missing only for a limit of 0, because then waiting never helps.
- After the holder check, a [run call](../../spec/workers.md#hold-the-lease) needs the exact fence and an active run or time left in the grace period.
  The service passes zero seconds for ordinary calls and 60 for the run log. Equality at the deadline is too late.
  The proof takes a grace period of 0 to 60 seconds and an end time no later than year 9999.
- The outcome of a run that [a stop of the workspace](../../spec/security.md#stop-a-workspace) has ended counts only while that stop lasts, while the item is queued, and with the fence of its latest run.
  So nobody else has had the work.
- [The agreement of replicas](../../crates/guild-rules/src/agreement.rs) that a run goes on [while MongoDB is away](0010-database-outage.md#the-list-of-members) has one property.
  **Once a replica may end runs, nobody gives a confirmation any more for a list from before it joined.**
  - It holds in any order of joining, leaving, reading, speaking and time passing, and for any number of replicas. A replica that never speaks is one of the cases, which is what the setting 0 means.
  - A replica that may end runs only because it waited for 80 minutes also knows that every lease from such a confirmation is over.
  - The times are part of the proof: 60 and 80 minutes, the time for an answer, the longest lease, and how far a clock may be off. If one of them changes so that the sum no longer fits, the proof fails.
  - An example inside the proof shows that a run can go on at all. Rules that forbid everything would keep the property too.
- For an expired lease and a [closed outage](0010-database-outage.md#what-the-outage-changes), the extra time ends exactly one lease after the outage ended.
  [The calculation](../../crates/guild-service/src/outage.rs) returns only positive time.
  If another outage already gave extra time, a possible heartbeat confirmation is required.
  Both database timestamps must be between the Unix epoch and the last millisecond of year 9999.

There is one table of steps. The [contract](../../crates/guild-contract/src/lifecycle.rs) publishes where each step leads from this function,
and adds who may take it. A test compares the published rows with every status and cause.
[The service](../../crates/guild-service/src/work.rs) takes each step with the proven function. It writes the status, the holder and the fence that come back.
It refuses to store a step if the run does not agree, because the calls of a worker are checked against the run.

[The service](../../crates/guild-service/src/meters.rs) keeps the parts of a meter as `add` returns them, and asks the proven functions what counts and when there is room.

[The service](../../crates/guild-service/src/agreement.rs) asks these functions whether it may speak, whether an answer may leave, whether it may end runs, up to which list it stays silent, and which number a new list gets.

## What still needs tests

The callers supply the inputs. The proofs do not check that callers meet the conditions, that clocks agree,
or that two replicas see the same data. They do not cover MongoDB, the network, Valkey, Lua, the compiler, Verus, or its solver.
In particular, the guard against a second claim depends on the first transaction moving the item out of the queue.
So the proof of the steps speaks about one item whose steps come one after the other. MongoDB has to put them in that order.
The proof of the meters is about one meter whose uses are stored one after the other, which is the work of the transactions too.
It takes the time of each use from the replica that stored it. If their clocks differ, it holds for the period that ends at the latest of them,
and room can be late by the difference as well. It also takes one length of the period. After a workspace chooses a longer one,
use that was over under the old length no longer counts. The proof does not say that every start and every report is counted, and tests cover that.
The proof of the agreement takes these facts from its callers:

- No counted read of the list misses a list that a majority of MongoDB had before the read began.
- A replica that changes the list knows that its own word is over on every server, by Valkey's answer or by the time.
- Once Valkey and all its copies have a list, no server supports an older one again.
- A confirmation needs the word of everyone on the list, which the script in Valkey checks.
- No clock is off by more than 2 minutes over these times.

It is about lists from before a replica joined. For the lists that it is on, its own word is missing, and MongoDB refuses the end of a run that someone else has changed since. The tests cover both.
The proofs also do not say that a row leads to the right place if another place would break none of the properties above.
A changed row shows as a difference in [the published states](../../spec/reference/state-machine.md), which CI refuses until someone generates it again.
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
