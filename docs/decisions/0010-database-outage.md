# 10. Keep held work going while MongoDB is away

**State.** Parts 1 and 2 and the outbox of part 3 are built. Part 4 was measured and decided against. Guild relies on part 1. While MongoDB is away, work pauses. It goes on by itself afterwards, and each result is stored once. Part 2 stays off, with `GUILD_VALKEY_COPIES` at 0. It is there for an installation that knows the exact number of replicas of its Valkey server at every moment.

**Decision.** MongoDB stays the only authority. When it does not answer, Guild ends no run, starts no run and confirms no result. It can still tell a worker that its run goes on, from a copy in Valkey, and only while every replica agrees that MongoDB is away. Workers keep their results on their own side and send them again. Events come from MongoDB and are never copied to Valkey.

## What happens today

A request gets `503 unavailable` within 14 seconds. No replica can end a lease either, because that needs MongoDB. But when MongoDB returns, every lease that ran out meanwhile ends at once, and healthy workers lose their work. This is a gap with or without the rest of this record.

## Part 1. The outage record and one more lease

### How Guild knows that there was an outage

One document in MongoDB holds the time at which any replica last reached it, and the latest outage. Each replica renews the time every 2 seconds, by MongoDB's own clock. If the last time is more than 10 seconds old, there was an outage from then until now, and the same transaction records it. A normal change of the primary is usually shorter and is no outage.

So the proof of an outage is in MongoDB and not in the memory of a replica. It is still there if every replica was restarted meanwhile. A time in which no replica ran at all counts too, because no worker could send a heartbeat then.

NyxID's outage goes into the same document. A replica whose checks have failed for 10 seconds opens it, unless another replica had a success in that time. The first success on any replica closes it. While it is open, every replica asks NyxID once a second, so it also closes if the one that opened it is gone.

### When replicas write at the same time or crash

- **A crash before the commit.** Nothing is recorded, and the old time is still there. The next replica finds the same gap and records it, with a later end.
- **A crash after the commit.** The record is complete, and the others read it.
- **Two replicas at once.** Both write the same document, so MongoDB refuses one of them. That one reads again and finds what the other wrote.
- **Different times.** Outages that overlap, or lie less than 10 seconds apart, become one. It starts at the earliest start and ends at the latest end. This also joins an outage of MongoDB with one of NyxID, because a worker needs both for a heartbeat. A joined outage keeps the id of the first, and its end never moves back. A start is never earlier than the last known success.

**No replica ends a lease, ends an offer or escalates an ask before it has read this document in the same transaction.** It goes on only if the last time is fresh and no outage is open. A replica that finds a gap records it first and starts again.

### What the outage changes

- A lease ends at the later of its own time and the end of the outage plus one full lease of that run. The background step computes this when it looks at a run, so nothing has to be updated for all runs at once.
- A run gets this once, and again only after a heartbeat. The run stores the id of the outage for which it got it. If that outage is later joined with another, the extra lease counts from the new end. So a dead worker still expires when outages repeat.
- A heartbeat that part 2 confirmed counts here. If Guild cannot know whether there was one, because Valkey was emptied, the run gets the extra lease.
- Offers and asks do not end or escalate during the outage. Their times move by its length, and a joined outage counts once.

## Part 2. Heartbeats without MongoDB

The limits of this part:

- MongoDB stays the only authority. Valkey only keeps a run going that already has a lease.
- No claim, no result and no end of a lease is ever confirmed from Valkey.
- A Valkey that is empty or out of reach never leads to two holders.

Here a replica counts MongoDB as away after 10 seconds without a successful call of its own. It makes one every 2 seconds, so an idle one notices too.

### The copy

After a claim or a heartbeat commits, the replica writes a copy of the run to Valkey. It holds the fence, the length of the lease, a hash of who may act for the run, and the roles in an organization that their right depends on. It holds no text. Only these two commits write a copy, because both write the run in MongoDB. So a copy always comes from a run that was active at that commit.

What was held up on its way does no harm. A copy says until when it may be stored, on Valkey's clock. A statement ends at a time that counts from when it was written, so a late one has already ended.

### Three rules

**Every replica must agree.** Replicas are members in a list. Each writes a statement to Valkey every 5 seconds, `reached` or `away`, and it ends after 15 seconds. The script that confirms a heartbeat checks that every member's statement is there and says `away`. One replica that reaches MongoDB, or one that is missing, is enough to stop all confirmations.

**Mark first, then end.** Before a commit that ends a run, for whatever reason, the replica runs a script that marks the copy as ended and sets its own statement to `reached`. A mark is final, and a later write of the copy is refused. If the commit then fails, the run goes on in MongoDB and is only not confirmed in an outage.

**Without Valkey, wait and then clean up.** A replica that cannot mark waits until its own last `away` statement must have ended. It knows that moment, at most 15 seconds after it wrote the statement. Then it ends the run. Before it may ever say `away` again, it changes the generation of all copies, which makes them useless. A lost connection to Valkey counts as a mark that failed, even if a new one works at once. The new server may have old data, and another replica may still talk to the old one. So the replica waits and cleans up then too. New copies come with the next heartbeats.

### The hard case

Replica A loses MongoDB. Replica B still reaches it and gives the run to someone else.

| Can B reach Valkey? | What happens |
| --- | --- |
| Yes | B says `reached`, so A confirms nothing. A answers `unavailable` and reports itself as not ready. The worker's next try goes to B, which knows the truth |
| No | B's statement ends within 15 seconds and A confirms nothing without it. If B never said `away`, A never confirmed anything. If it did, B waits for the end of that statement before it ends a run |

A commit can also succeed without B hearing of it, just as MongoDB goes away. The mark came first, so nobody confirms that run.

So no heartbeat is confirmed from Valkey after MongoDB has ended the run. The price is availability. If a replica crashes during an outage, its statement ends and confirmations stop until MongoDB is back. Work is then paused and not lost.

### When Valkey fails over

The old server can stay alive for a while, cut off from the new one. Replicas that also lost MongoDB may still talk to it. The wait above covers members that said `away` on the old server, because their statements end there within 15 seconds. It does not cover a replica that joined through the new server. The others do not have it in their list, and they could confirm a run that it ends.

So two servers must never both be able to support a confirmation.

**Every Valkey replica acknowledges the write.** The script that confirms a heartbeat also writes. The replica of Guild then sends `WAIT` on the same connection and reads how many Valkey replicas have the write. It answers `202` only if all of them do. Fewer, a timeout or an error means "not confirmed", and the worker gets `503`. A mark counts only with the same acknowledgement. Otherwise it is a mark that failed.

`WAIT` does not make Valkey strongly consistent. With two replicas, one can acknowledge and the other can be promoted. That is why the rule asks for all of them. A server that was promoted no longer acknowledges writes of the old one, so the old one can confirm nothing.

| Setup | Confirmations |
| --- | --- |
| One primary, and every replica that can be promoted acknowledges. Guild's setting names their exact number | Allowed |
| Some of the replicas acknowledge | Never |
| More replicas exist than the setting says | Not safe. The operator must change the setting before adding one |
| No replica, or the service does not allow `WAIT` | Off. This is the default |

While a Valkey replica is missing, nothing is confirmed and work pauses. `WAIT` holds up its connection, so it needs one of its own.

A late answer means "not confirmed" too, but the replica keeps its connection. If it gave the connection up, it would need a new list from MongoDB, so one slow moment would pause all work until the end of the outage. Only after 15 seconds in which every answer was late does it take the connection for lost.

Tests prove this with one Valkey replica and with two. A replica of Guild joins through the new server and ends the run, while the others still talk to the old one. Another test tells Guild of one Valkey replica when there are two. Then the old server does confirm a run that has ended, so the tests would notice a broken rule. The managed service that we tried answers `WAIT` with the right number, but we have not seen it fail over.

### What the fence still guarantees

The rules above keep two workers from acting at the same time. If all of them failed, one guarantee would remain, because it does not depend on Valkey. Every call about a run checks the run and its fence in MongoDB, in the same transaction as the change. A new holder always has a new run and a higher fence. So **a stale worker's result is never accepted**, and it can change nothing in Guild.

The fence cannot undo what a stale worker did outside Guild, such as a commit that it pushed. That is why a wrong confirmation still matters.

### The list of members

The list is in MongoDB, with a copy in Valkey. Each change gives it a higher number. A replica joins when it starts, leaves when it stops, and is removed when it was silent for 60 seconds.

A confirmation counts for one list and needs everyone on it. So a list is dead as soon as one of its members never speaks for it again. A replica takes back its word before it changes the list, and from then on it speaks only for the new one. MongoDB holds the number below which all lists are dead.

- **A replica ends a run only when every list without it is dead.** This is so when a member that is allowed to end runs has adopted the new list, or when Valkey and all its copies have it. Until then, the new replica answers `503` to a call that would end a run.
- **If neither happens, it waits.** Without Valkey, a new replica waits until a member returns, or until it has been on the list for 80 minutes. By then every confirmation has ended by the limit below, and so has the longest lease.
- **Whoever reads a newer list is silent for the older ones from then on.** This is so even if the rest of that round fails.
- **A replica speaks for a list only after it has read it again.** It gives the list to Valkey, reads in MongoDB that the list is still the newest, and only then adopts it. So nobody speaks for an old list that came back to an emptied server.
- **Without this part, nobody waits.** A replica whose setting is 0 is on the list too and never says `away`. A list with such a member can confirm nothing.
- **Valkey marks each copy of the list with the moment at which it got it.** After Valkey was emptied, the same list has another mark. So nothing that was on its way before counts any more, and the replicas start a new list.

### The hour and the 80 minutes

The two times are measured on different machines, so it matters where each one starts.

- **The hour of a replica starts before it asks for the list.** A slow answer does not make it longer. An answer from MongoDB about something else does not start it again.
- **Only a read counts whose transaction also wrote something and was acknowledged by a majority.** A former primary can answer a read for a moment [with old data](https://www.mongodb.com/docs/manual/core/read-preference/), but it cannot complete such a write. A replica writes in this transaction every 20 seconds, so the hour can end that much sooner.
- **The 80 minutes start when the new replica knows that a majority has the list with it.** That is after its commit has returned, and not when it asked.
- **Both use a clock that goes on while the machine is suspended.** On Linux this is [`CLOCK_BOOTTIME`](https://man7.org/linux/man-pages/man2/clock_gettime.2.html).
- **A confirmation leaves only within 10 seconds of the question to Valkey.** The replica checks this, and the hour, right before it answers. After that the answer can still be late, but the worker counts its lease from when it asked (rule W9).

What remains is assumed and not checked: over these times no clock is off by more than 2 minutes. A machine can also be stopped from outside, so that no clock on it notices. Then its words count for nothing after 15 seconds, because they end by Valkey's clock. The 2 minutes cover the rest. If a worker counted from the answer instead, the answer could take 30 seconds more.

The numbers fit together: 60 minutes, 10 seconds for the answer, 30 seconds on the way, 15 minutes for the longest lease, and twice 2 minutes for the clocks are 79 minutes and 40 seconds. [Verus](0013-verus.md) checks this sum, so none of the numbers in the code can change alone.

### What the worker gets

A worker says with `Prefer: respond-async` that it knows this answer. Then `heartbeatRun` answers `202` with the run's id, its fence, `state` and the length of the lease. It means that the run goes on and that nothing was stored. Progress, usage and `continuation` have to be sent again. A `200` still means stored. The worker measures its lease from when it sent the call, as after any heartbeat.

Everything else gets `503 unavailable`. A claim needs a commit in MongoDB, and an item is free there only after the old run has ended. So there are never two holders.

### If Valkey is lost too

The copies are gone, and heartbeats get `503`. The worker stops outside effects when its lease ends by its own clock (rule W9) and keeps the run. When MongoDB is back, part 1 gives it one more lease. If Valkey returns empty before MongoDB does, it has no copies and no list, so nothing is confirmed.

### Readiness

If every replica answered `503`, a load balancer would send heartbeats to nobody. So `/readyz` answers `200` with `degraded` while all replicas agree that MongoDB is away, and `503` when only this one has lost it.

## Whose rights count during the outage

- **Sign-in.** Nothing changes. NyxID does not need our database, so Guild checks each token as always and remembers a yes for at most 30 seconds. If NyxID is away too, those 30 seconds are the end, and heartbeats get `identity_unavailable`.
- **Withdrawn in NyxID.** Guild clears Valkey before it stores an event, so also when it cannot store it. Then it answers `503`, so that NyxID sends the event again. If the clear fails, the limit of 30 seconds holds. NyxID has to repeat for longer than the outage. Whether it does is a question for its guide.
- **Rights in Guild.** The copy says which subject held the run when MongoDB last knew it. Withdrawing a connection or a scope ends its runs, and that marks the copies. A [stop of a workspace](../../spec/security.md#stop-a-workspace) marks the copies of its runs too, although each run ends only with its next heartbeat. If the stop ends before that heartbeat, the run goes on, and without MongoDB it pauses. During the outage nobody can change rights in Guild, so there is no withdrawal that a replica could miss. Whoever must stop a runtime at that time does it in NyxID.
- **Limit.** Confirmations stop one hour after the outage began, or a few seconds sooner. No replica says `away` for longer. After that work pauses. Leases still do not end.

## Part 3. Results, new work and comments

| | The worker keeps it and repeats (chosen) | Guild takes it into a persistent stream |
| --- | --- | --- |
| Answer during the outage | `503`, which means "send it again" | "Received, not yet done" |
| What Guild can lose after its answer | Nothing. It confirmed nothing | What Valkey had not yet copied. A restart loses up to a second with an append-only file, and everything without one. A failover can lose the last writes, because replication does not wait |
| What else can be lost | A result whose worker loses its disk before MongoDB is back. The run then expires and someone does the work again | The same for what was never sent |
| A result that Guild must refuse | The worker hears it and still has the result | The worker has moved on. Guild must find someone to tell |
| Order and limits | As always, in one transaction | A second set of rules for work that waits |
| What Valkey becomes | Stays disposable | An authority that needs backups |

We chose the first. "Received" sounds like a promise, and Valkey cannot keep it. The second is better only for a caller with no storage of its own, such as a sandbox that ends with its answer. Such a caller should hand its result to the product that started it.

**What an answer means.** `429` means that Guild did nothing. After `500`, `503` or no answer, the outcome is unknown, because MongoDB can store a change just before Guild loses it. In all these cases the caller sends the same call again with the same key. If it was stored, Guild returns the first answer and does nothing twice.

**In the kit.** A small outbox stores each call before it is first sent, with its `Idempotency-Key` and its fence. It keeps the call after `429`, `500`, `503` or no answer, and removes it after any other answer. It sends one run's calls in order. The default writes a file that only its user can read. A product can use its own database instead. The outbox gives up before the key's 7 days are over and tells its caller. A refused result goes back to the caller and is never dropped silently.

A result that arrives after the outage finds its run still active, because of the extra lease. If the run ended for another reason, the worker gets `stale_fence` as usual.

**On the web board.** A comment stays in the browser as "not sent" until Guild has stored it.

## Part 4. No event feed in Valkey

The plan was that a replica adds each new event to a short stream in Valkey after the commit, and that readers take events from there. We built a trial of it, compared it with what Guild does today, and decided against it.

**Why not.** Events reach readers no faster. The feed saves about a quarter of MongoDB's work for each write. For that, every event has a second copy, with rules of its own for gaps, for its length, for the text it may hold and for a restored database. It would not carry Guild through an outage either, because no new events arise while MongoDB is away.

**What we do instead.** Each replica already keeps the last events of the workspaces that its streams follow in memory, and all streams of a workspace share them. A message through Valkey says that something is new. Two reads for each event were useless. A replica read back what it had just stored, and it read again when its own message came back. Both are gone.

- **MongoDB stays the only source.** A replica keeps an event in memory only after its commit, and only if the event has the next number. After a gap, a lost message or a restart, it reads from MongoDB.
- **Every 5 seconds** each followed workspace is looked at again, as before. That is the longest time for which a lost message can hold an event back. While a replica does not hear Valkey, it looks every second.

| 50 workspaces, 100 writes a second, one stream for each workspace on each replica | Before | Feed in Valkey | In memory only |
| --- | --- | --- | --- |
| Start of the write to the reader, 95 of 100 cases | 33 and 37 ms | 33 and 33 ms | 35 ms |
| The same with 1 ms more each way to MongoDB and Valkey | 67 ms | 64 ms | 62 ms |
| Reads in MongoDB for each write | 11.3 | 8.2 | 9.3 |
| MongoDB's processor time for each write | 4.6 and 4.7 ms | 3.4 and 3.4 ms | 4.3 ms |

**What these numbers are worth.** They come from one laptop that did other work too, with two replicas, one MongoDB server and one Valkey server in containers. Most runs took 12 seconds. A cell with two numbers had two runs, and all others had one. The last column comes from the trial, not from the version that was built after it. A difference of a few milliseconds is noise. They are not from real infrastructure, and the 1 ms was added by a program between the servers. With 400 streams on each replica the runs differed too much to compare.

**What would reopen this.** Measurements in production that show that reads of events are a large part of MongoDB's load, and that this load limits Guild. A feed must then be compared with a larger database and with a read from a secondary. Slow delivery alone is no reason, because a feed does not make it faster.

## How each claim is tested

All tests run real replicas. Each replica reaches MongoDB and Valkey through a line of its own, which can be cut or made silent. Workers in the tests follow W9 and write down when they believed that they may act.

| Claim | Test | Passes when |
| --- | --- | --- |
| No lease ends because of an outage | MongoDB stopped, and in a second run silent, for longer than the lease | Every live worker keeps its run. A dead one expires after one more lease, also when outages repeat |
| The outage is recorded once and whole | The replica that records it is killed just before and just after its commit. Two replicas record at once, with different start times. All replicas are killed during the outage and new ones start. NyxID goes away before MongoDB is back | There is one record with the earliest start and the latest end. No lease ends before one full lease after that end, and no run gets two for it |
| No lease ends on old knowledge | A replica that is about to end leases is held up until the outage is over | It reads the record first and ends none that has the extra lease |
| Never two holders | A storm of claims, heartbeats, reassigning and crashes, while the lines of single replicas and of all are cut at random | No two workers believed at the same time that they may act on one item, unless a person took it away. The first one's next heartbeat was then refused |
| No confirmation after the end | One replica is cut off from MongoDB. The other ends the run, once with Valkey and once without | The first never answers `202` after the commit's time |
| An unknown commit | MongoDB goes away between the commit and its answer | The run gets no `202` |
| A late command | One replica's line to Valkey holds a statement, a copy and a mark for 30 seconds | None has an effect |
| Agreement | A replica dies, joins or leaves during an outage | No `202` without a statement of every member |
| Valkey fails over | A second server takes over with old data, while the first stays alive for some replicas. A replica joins, one is removed, and one ends a run at that time. Once with one Valkey replica and once with two | Nothing is confirmed after the run has ended in MongoDB, and never two holders |
| A server that never got the write is promoted | One of two Valkey replicas is held back and then promoted | The write was never confirmed. A build that asks for only one acknowledgement must fail this test |
| No acknowledgement | Valkey replicas are stopped, or their line is silent | The worker gets `503` within the time limit and never `202` |
| A stale worker's result | The rules of part 2 are switched off, so that a worker is confirmed after its run has ended. It then submits | It gets `stale_fence`, and the work item does not change |
| Valkey is lost too | Valkey stopped, emptied, and started with old data during the outage of MongoDB | No wrong `202`. Workers get `503`, stop on time and go on afterwards |
| Withdrawn access | A user is disabled in NyxID during the outage, with and without the event | `202` stops within 5 seconds with the event, and within 30 without it |
| No acknowledged result is lost | Workers finish during the outage, one result is stored but its answer is lost, and one kit process is killed and started again | Each result is stored exactly once. No call got a success before its commit |
| Streams are complete | Two replicas write to one workspace at once, in turn with and without Valkey on one of them. One replica is killed and a new one starts | Each stream gets every event once and in order, and the events are those in MongoDB |
| No useless reads | One replica writes and streams | It reads no event back |
| Readiness | One replica cut off, then all | `503` for the one, `200` with `degraded` for all |

Each rule of part 2 is also switched off once, and its test must then fail.

Not covered by tests on one machine: a failover of a managed Valkey service, and clocks of replicas that differ. The rules use only Valkey's clock and time measured inside one process. [How far](#the-hour-and-the-80-minutes) those may be apart is an assumption.

## Order of the work

1. **Part 1 and the outbox of part 3.** They close the gap of today. They add no way for a wrong answer, because MongoDB alone decides.
2. **Part 2.** It helps when an outage is longer than what is left of a lease, 120 seconds by default. Without it, work pauses and goes on later. It adds one call to Valkey before each end of a run and most of the difficulty in this record.

Each is a pull request of its own. Part 2 builds on part 1 and is merged only when all its tests in the table above pass.

**Alternatives for part 2.** Longer leases need no new rule, but a crashed worker is then noticed later. Letting one replica confirm while another still reaches MongoDB would need the second to ask before each end, and to wait when it cannot. A lock in Valkey for the run cannot help, because a lock can be lost.

**What would change it.** A database that stays available when one region is lost would make part 2 unnecessary.
