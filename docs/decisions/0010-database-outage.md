# 10. Lose no work while MongoDB is away

**State.** Part 1 and the outbox of part 3 are built. Part 2 was built and taken out again before `1.0.0`. Part 4 was measured and decided against. So while MongoDB is away, work pauses. It goes on by itself afterwards, and each result is stored once.

**Decision.** MongoDB stays the only authority. When it does not answer, Guild ends no run, starts no run and confirms nothing. Workers keep their results on their own side and send them again. Events come from MongoDB and are never copied to Valkey.

## The problem

A request gets `503 unavailable` within 14 seconds. No replica can end a lease either, because that needs MongoDB. But without a record of the outage, every lease that ran out meanwhile would end at once when MongoDB returns, and healthy workers would lose their work.

## Part 1. The outage record and one more lease

### How Guild knows that there was an outage

One document in MongoDB holds the time at which any replica last reached it, and the latest outage. Each replica renews the time every 2 seconds, by MongoDB's own clock. If the last time is more than 10 seconds old, there was an outage from then until now, and the same transaction records it. A normal change of the primary is usually shorter and is no outage.

So the proof of an outage is in MongoDB and not in the memory of a replica. It is still there if every replica was restarted meanwhile. A time in which no replica ran at all counts too, because no worker could send a heartbeat then.

NyxID's outage goes into the same document. A replica whose checks have failed for 10 seconds opens it, unless another replica had a success in that time. For that, the document also holds the last success on any replica. When it is 2 seconds old, whichever replica had a later one stores it.

A replica that gets no answer says so in the document within a second or two. While one says so, and while an outage is open, every replica asks NyxID once a second, also one that nobody calls. So a replica that alone does not reach NyxID makes no outage for the others. The first success on any replica closes an outage, also if the replica that opened it is gone.

### When replicas write at the same time or crash

- **A crash before the commit.** Nothing is recorded, and the old time is still there. The next replica finds the same gap and records it, with a later end.
- **A crash after the commit.** The record is complete, and the others read it.
- **Two replicas at once.** Both write the same document, so MongoDB refuses one of them. That one reads again and finds what the other wrote.
- **Different times.** Outages that overlap, or lie less than 10 seconds apart, become one. It starts at the earliest start and ends at the latest end. This also joins an outage of MongoDB with one of NyxID, because a worker needs both for a heartbeat. A joined outage keeps the id of the first, and its end never moves back. A start is never earlier than the last known success, or than the end of the outage before it. So no moment counts twice, also when a replica reports late.

**No replica ends a lease, ends an offer or escalates an ask before it has read this document in the same transaction.** It goes on only if the last time is fresh and no outage is open. A replica that finds a gap records it first and starts again.

### What the outage changes

- A lease ends at the later of its own time and the end of the outage plus one full lease of that run. The background step computes this when it looks at a run, so nothing has to be updated for all runs at once.
- A run gets this once, and again only after a heartbeat. The run stores the id of the outage for which it got it. If that outage is later joined with another, the extra lease counts from the new end. So a dead worker still expires when outages repeat.
- Offers and asks do not end or escalate during the outage. Their times move by its length, and a joined outage counts once.

## Part 2. No heartbeats without MongoDB

**What it was.** `heartbeatRun` could answer `202` while MongoDB was away. The run went on, and nothing was stored. For that, each replica kept a copy of every active run in Valkey, and all replicas had to agree that MongoDB was away.

**Why it is gone.**

- **Its safety depended on a number that Guild cannot see.** `WAIT` had to be acknowledged by every replica of the Valkey server that could be promoted. A managed service can add one by itself for a time, such as [Google Memorystore during maintenance](https://docs.cloud.google.com/memorystore/docs/valkey/ha-and-replicas). After a failover to that one, two workers could hold the same work. So we recommended to leave it off, and we know of no installation that used it.
- **It helped little.** Without it, work pauses when an outage is longer than what is left of a lease, and goes on later. No work is lost.
- **It cost a lot.** It was most of the difficulty in this record. It added a second answer to a heartbeat that every worker had to know, and a call to Valkey before each end of a run.

**What would bring it back.** A need for work that goes on during an outage of MongoDB, and a way to know for certain which servers can be promoted. It can come back as an addition, because a worker has to ask for such an answer. Longer leases are the simpler choice, but Guild then notices a crashed worker later.

### What the fence guarantees

Every call about a run checks the run and its fence in MongoDB, in the same transaction as the change. A new holder always has a new run and a higher fence. So **a stale worker's result is never accepted**, and it can change nothing in Guild.

The fence cannot undo what a stale worker did outside Guild, such as a commit that it pushed. So a worker stops such effects when its lease ends by its own clock (rule W9). It keeps the run, and part 1 gives it one more lease when MongoDB is back.

### Readiness

A replica that does not reach MongoDB answers `503` at `/readyz`, so the others take its traffic.

One that does not reach NyxID does the same, but only while others do. It reads in the record of part 1 when NyxID last answered a replica that takes calls. If that was in the last 10 seconds, and NyxID has not answered this replica for 30, it answers `503`.

- **An outage of NyxID takes nobody away.** Then no answer in the record is new enough.
- **One replica always stays,** also when several decide at the same moment. The one that heard from NyxID last would have to be silent for 30 seconds and to have an answer from the last 10. The 20 seconds between them are more than any delay or clock costs here.
- **A new replica waits.** Until its first answer from NyxID, it says `503` for as long as another replica gets answers. Otherwise an update would replace good replicas with ones that do not reach NyxID. It asks for 10 seconds first and says so in the record, so that the others ask too. If then nobody has an answer, it takes calls, because a new replica must be able to start during an outage.
- **Its streams end,** as soon as it cannot check who reads them. They would bring nothing, and on another replica they do. While the others cannot take the calls either, a stream stays open and goes on after the outage.
- **Nothing new is stored.** While NyxID is silent for one replica, each one asks it once a second and writes down the answers. A note in Valkey would need a rule of its own for late writes. If Valkey is away, the replica keeps its calls, because the others then have more to do.

## Whose rights count during the outage

- **Sign-in.** Nothing changes. NyxID does not need our database, so Guild checks each token as always and remembers a yes for at most 30 seconds.
- **Withdrawn in NyxID.** Guild clears Valkey before it stores an event, so also when it cannot store it. Then it answers `503`, so that NyxID sends the event again. If the clear fails, the limit of 30 seconds holds.
- **Rights in Guild.** Nobody can change them during the outage, because MongoDB holds them.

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

**On a page for people.** A product shows a comment as "not sent" until Guild has stored it.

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
| No acknowledged result is lost | Workers finish during the outage, one result is stored but its answer is lost, and one kit process is killed and started again | Each result is stored exactly once. No call got a success before its commit |
| Streams are complete | Two replicas write to one workspace at once, in turn with and without Valkey on one of them. One replica is killed and a new one starts | Each stream gets every event once and in order, and the events are those in MongoDB |
| No useless reads | One replica writes and streams | It reads no event back |
| One replica alone makes no outage | Three replicas do not reach NyxID, and the fourth one does. First nobody calls it | No outage is recorded, and the run of a dead worker ends in its time |
| Readiness | One replica cut off, then all | `503` for each replica that does not reach MongoDB |

Not covered by tests on one machine: a failover of a managed Valkey service.

**What would change this record.** A database that stays available when one region is lost would make outages rarer. Part 1 would still be needed.
