# 13. Check work, limits, leases, events, switches and roles with Verus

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
- [The rate of requests](../../crates/guild-rules/src/rates.rs) that a replica lets in while it [counts without Valkey](../operations.md#when-nyxid-or-valkey-is-down) holds for any number of requests at any moments:
  - In any stretch of time, one replica lets in at most its share of the burst, and one more request for each interval of its share.
  - All replicas together keep to the whole limit, as long as no more run than `GUILD_MAX_REPLICAS`. The one exception is a burst that is smaller than this number. Then each replica still lets one request in.
  - Nobody who keeps to the share of a replica is refused there. A request is refused only if it would be one too many since some earlier moment.
  - The wait in the answer is right. If nobody else comes in between, the request gets in after that time and not before, also if several limits count it.
  - The interval is a second divided by the limit, rounded down to a microsecond.
- [The meters](../../crates/guild-rules/src/meters.rs) of the limits on runs and spend hold for any number of uses:
  - What counts is never less than what was really used in the period. So if a run starts only while less than the limit counts, no period has more runs than the limit.
  - What counts is never more than what was used in the period and one part before it, so room is late by one part at most.
  - A sum that does not fit into 64 bits counts as the largest number. It never starts again at 0.
  - The time when there is room again is the first such moment, if nothing more is used. It is missing only for a limit of 0, because then waiting never helps.
- [Spend and a person's yes](../../crates/guild-rules/src/spend.rs) hold for any number of reports in any order:
  - A report counts once. What Guild counts for a run or an ask adds up to its highest report, also if reports repeat or an older one comes late.
  - When a person lets work go on past [a limit on spend](../../spec/coordination.md#limits), the whole limit can be spent from then on, and no more. What was used before does not matter, however much it was.
  - For a limit on a period, a yes lasts exactly one period. All spend under this limit that is counted in it counts, also that of other work.
- [How far work can go past a limit on spend](../../crates/guild-rules/src/limits.rs) holds for any number of runs, reports and answers in any order:
  - Work goes on exactly while the period has room, or while a yes still lets it. The limit that stops it is used up then.
  - As long as work goes on, all that it spends in one period is at most the limit, and the whole limit once more for each yes in that period. So without a yes it is the limit alone.
  - The same holds for a root and all below it, over their whole life and with each yes that they ever got.
  - The last report of each run comes on top, because a run hears only after a report that it has to stop.
- After the holder check, a [run call](../../spec/workers.md#hold-the-lease) needs the exact fence and an active run or time left in the grace period.
  The service passes zero seconds for ordinary calls and 60 for the run log. Equality at the deadline is too late.
  The proof takes a grace period of 0 to 60 seconds and an end time no later than year 9999.
- The outcome of a run that [a stop of the workspace](../../spec/security.md#stop-a-workspace) has ended counts only while that stop lasts, while the item is queued, and with the fence of its latest run.
  So nobody else has had the work.
- [The end of a lease](../../crates/guild-rules/src/leases.rs) holds for any number of heartbeats, outages and looks, in any order:
  - A run ends only after a whole lease without a heartbeat, in which its worker could have sent one. In this time the replicas wrote the [record of outages](0010-database-outage.md#what-the-outage-changes) at least every 10 seconds, and it knew of no outage.
  - The one exception is a run that already got more time for an earlier outage. Between two heartbeats, a run gets more time for one outage only.
  - The end lies one lease after the last heartbeat. If it lies later, it is not more than one lease after the end of an outage.
  - A lost run ends. Whoever looks one lease after its last heartbeat and after the latest outage ends it, unless the record is old or knows of an outage that still lasts.
  - Only what lasts longer than 10 seconds is an outage, and the record misses none in which nobody wrote it for so long. NyxID is away when no replica heard from it for so long, as far as the record knows. The first answer that came after the beginning ends this.
  - No moment counts twice. All outages together are never longer than the time that has passed, whatever the replicas report, however late and in whatever order. Their sum never goes down. Questions and offers get [their extra time](0010-database-outage.md#what-the-outage-changes) from this sum.
- [How far a runtime has come](../../crates/guild-rules/src/positions.rs) in the events of a workspace holds for any number of batches, answers, acknowledgements and seeks, in any order:
  - No event is passed over. The runtime has said that it has every event up to its position that is for it. The rest is still to come. Two things are left out: what somebody passed over with `seekConnection`, and what was deleted for its age after the runtime was disconnected.
  - Nothing is acknowledged ahead of its turn. A position moves only to the end of a batch that the runtime took, to what it acknowledged itself, or past events that are not for it. It is never after the newest event.
  - Only `seekConnection` moves a position back. An answer that comes late or twice does not.
  - A batch ends only when it is full or at the event of the disconnection. An event that is larger than a batch goes alone, so none holds up the others.
  - A runtime that was disconnected [still hears of that](../../spec/delivery.md), unless its receiver refuses everything for a day.
- [The switches of agents and triggers](../../crates/guild-rules/src/switches.rs) hold for any number of steps in any order, by any number of people:
  - Everyone who switched it off [keeps their own say](../../spec/security.md#who-switches-it-on-again). It is on again only after each of these reasons was taken back later, by someone who has that say in the published table.
  - The reason that everyone sees is the one whose turn it is. Whoever comes earlier is refused and changes nothing. Whoever has the turn takes back all that is theirs and nothing else.
  - Nothing stays off for good. For what belongs to a person, an admin and then this person are enough. For an agent of the workspace, one admin is, or whoever the workspace belongs to while the agent waits for them.
  - While [the new owner of a workspace](../../spec/security.md#who-a-workspace-belongs-to) has agreed to pay for none of its agents, none of them is on. That holds also if a runtime gives the agent to a person in between, and back.
  - A runtime that registers an agent once more switches nothing on.
  - A viewer switches nothing, not even what is theirs.
- [The role that counts](../../crates/guild-rules/src/roles.rs) is never above the one that Guild stores, and never above [the ceiling](../../spec/security.md#organizations) in the organization.
  - A lower role on either side never gives a right, and a higher one never takes one away.
  - Where the organization has no say, or NyxID gives no answer, the stored role counts as it is.
  - Someone may work by the role that counts exactly if both roles allow it. So the parts of the service that look at only one of the two never disagree with those that look at both.
    [The agent of a viewer](../../spec/security.md#the-agent-of-a-viewer) stops by the stored role alone, whatever NyxID says.

- [Who gives and takes a role](../../crates/guild-rules/src/members.rs) follows [the published rule](../../spec/security.md#who-manages-a-workspace) for every pair of roles and everyone who asks. For any number of people and steps in any order, whatever NyxID says about them in between:
  - A workspace always has an owner.
  - Who the owners are changes only in a step that an owner takes. There are two exceptions. `recoverWorkspace` makes an admin of the organization an owner, and a platform administrator who erases a person can name the next owner.
  - In a workspace of a person, the same holds for admins. Nobody becomes one without an owner, and an admin who is one no longer without an owner has done that alone.
  - Every member can leave, with any role and with none in NyxID. The one exception is the last owner.
  - Nobody gives a role above their own. An invitation link gives nothing that its maker could not give without one, and never `owner`.

There is one table of steps. The [contract](../../crates/guild-contract/src/lifecycle.rs) publishes where each step leads from this function,
and adds who may take it. A test compares the published rows with every status and cause.
[The service](../../crates/guild-service/src/work.rs) takes each step with the proven function. It writes the status, the holder and the fence that come back.
It refuses to store a step if the run does not agree, because the calls of a worker are checked against the run.

[The service](../../crates/guild-service/src/outage.rs) keeps the record in MongoDB and reads it in the transaction that ends a run. The proven functions say what is in the record, and what happens with the lease.

[The service](../../crates/guild-service/src/meters.rs) keeps the parts of a meter as `add` returns them, and asks the proven functions what counts, whether a limit is used up and when there is room.
It stores the moment of a yes, and what the proven function says was used, in the transaction of the answer. [The work items](../../crates/guild-service/src/work.rs) do the same for a root.

[The limiter](../../crates/guild-valkey/src/rate.rs) keeps one moment for each limit in memory. It asks the proven functions what a request finds there and which limit refuses it, and stores the new moments only if none does. The time is that of the replica, read inside the lock.
The [script in Valkey](../../crates/guild-valkey/src/rate.lua) has the same rule for the count of all replicas, with the same functions for its interval and burst. No proof covers it. [A test](../../crates/guild-valkey/tests/rate.rs) runs it beside the proven rule on 5,000 requests and compares every answer.

[The service](../../crates/guild-service/src/background.rs) makes the batches for a push with the proven function, and [the streams](../../crates/guild-service/src/streams.rs) decide with it how far they have come. Every place that moves a position forward asks the same function.

[The service](../../crates/guild-service/src/switches.rs) keeps who said what and when. The proven functions decide which of these records stay, which one is new and which one everyone sees.

[The service](../../crates/guild-service/src/org.rs) reads who asks, both roles and whether NyxID names an admin of the organization. The proven function answers what it takes, and the service then looks for another owner in the same transaction.

## What still needs tests

The callers supply the inputs. The proofs do not check that callers meet the conditions, that clocks agree,
or that two replicas see the same data. They do not cover MongoDB, the network, Valkey, Lua, the compiler, Verus, or its solver.
In particular, the guard against a second claim depends on the first transaction moving the item out of the queue.
So the proof of the steps speaks about one item whose steps come one after the other. MongoDB has to put them in that order.
The proof of the meters is about one meter whose uses are stored one after the other, which is the work of the transactions too.
It takes the time of each use from the replica that stored it. If their clocks differ, it holds for the period that ends at the latest of them,
and room can be late by the difference as well. It also takes one length of the period. After a workspace chooses a longer one,
use that was over under the old length no longer counts. The proof does not say that every start and every report is counted, and tests cover that.
The proof of a yes needs that the clock of the replica that counts later spend is not behind the moment of the yes. If it is, a little of what it counts right after the yes can be missing, and the work can use that much more.
The proof of how far work can go takes one clock for all replicas, and a limit and a period that nobody changes in between. All that is spent has to fit into 64 bits. It does not cover a yes that only an older version stored, which adds the limit once more for as long as it stays.
How much the last reports can be depends on how often a worker reports and how many runs go on at once, and no proof covers that.
That a yes and a report at the same moment have an order is the work of the transactions.
The proof of the lease is about one run, and one clock that never goes back. In the service, a lease goes by the clocks of the replicas and the record by the one of the database, so their difference comes on top.
It takes the record as the replicas store it, and does not say that everything a replica has heard is in it.
That no moment counts twice holds from a record on in which the outages lie one after the other, as in every new one.
It also takes from the service that a claim and a heartbeat give a whole lease, and that each outage has an id of its own.
The proofs also do not say that a row leads to the right place if another place would break none of the properties above.
A changed row shows as a difference in [the published states](../../spec/reference/state-machine.md), which CI refuses until someone generates it again.
The proof of the rate is about counts that begin at nothing or at what a replica kept. A replica that starts has forgotten what it let in before. While some replicas count together in Valkey and others alone, both kinds keep to the limit, so a caller can get up to twice as much.
It takes from the service that a limit has one name and one size, and that a request names each limit once.
The proof of the positions is about one runtime in one workspace, whose steps are stored one after the other. It takes from the database that a read returns the events in order and leaves none out.
What is for a runtime is what its connection allows when a replica looks, and a later change of its scopes brings nothing back. That a runtime has stored what it says it has is its own promise.
The proof also takes from the service that events are deleted only after every connected runtime has them, and that a stream which was replaced can acknowledge nothing.
It does not cover what a replica keeps of the newest events in memory, or the positions that readers of `streamEvents` keep themselves. [The tests of streams](../../crates/guild-service/tests/streams.rs) and [of replicas](../../crates/guild-service/tests/replicas.rs) cover these.
The proofs of the switches are about one agent or trigger. They take from the service that the caller is who they say, whose the agent is, and that whoever the workspace belongs to is one of its owners.
They do not say that a stopped agent has no run left, that every place asks for the role that counts, or that the answer of NyxID is new enough.
The proofs of who gives a role are about one workspace whose changes are stored one after the other. Another owner there is a member who is stored as `owner`, also if NyxID allows them less now.
They do not say that the organization allows a new role, which is a check of its own, or that agents, links and questions follow when a role changes.
[The tests of rights](../../crates/guild-service/tests/rights.rs), [of a new owner](../../crates/guild-service/tests/new_owner.rs), [of links](../../crates/guild-service/tests/invitations.rs)
and [of organizations](../../crates/guild-service/tests/organizations.rs) cover these.
[The replica tests](../../crates/guild-service/tests/replicas.rs) race actual claims.
[The outage tests](../../crates/guild-service/tests/outage.rs) cover failures and recovery with real databases, among them that no run ends while its worker could not reach Guild.

## Cost and upkeep

The [Cargo integration](https://verus-lang.github.io/verus/guide/cargo_verus.html) can build `vstd` from crates.io.
Its MIT licence fits our policy, but it pins dated versions of several macros.
This crate needs no dependencies. We run Verus directly with its matching prebuilt `vstd`.
Ordinary Rust drops the proof attributes. Building the service or its image needs no verifier.

To update, compare the [release](https://github.com/verus-lang/verus/releases) toolchain with [ours](../../rust-toolchain.toml).
Check the SHA-256 of each archive against its release digest. Update the version and all hashes in [verify.sh](../../scripts/verify.sh) together.
For [OpenChrono](https://github.com/ChronoAIProject/OpenChrono/releases), compare both binaries with their release digests.
Update the release tag and both SHA-256 sums together in [openchrono.py](../../scripts/openchrono.py).
Run `scripts/prove` and `scripts/rules` on Linux x86-64 and macOS Arm64.
Repeat the other [fault checks](../proofs.md#check-that-the-proof-fails) and run the ordinary tests.
Reconsider Verus if it blocks Rust updates, needs unchecked exceptions for these rules, or no longer finishes within the CI time limit.
Keep the Rust functions and boundary tests if we drop it.
