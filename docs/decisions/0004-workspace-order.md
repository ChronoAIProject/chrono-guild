# 4. One total order for each workspace

**Decision.** Each transaction that emits events adds to one counter in the workspace document. The counter gives each event its `sequence`. Push sends one batch at a time for each runtime and workspace.

**Why.** One order makes the rest simple. A subscriber needs one number to continue. A user interface can list and then stream with nothing missed. A receiver never sees an answer before its question. MongoDB makes two transactions that touch the counter run one after the other, so the numbers follow commit order without gaps from failed transactions.

**Cost.** Writes in one workspace happen one at a time. A busy workspace is limited by the time of one small transaction. Heartbeats that only renew a lease and run log entries do not use the counter.

We measured it on 22 December 2026 with `tests/measure.rs`. Two replicas and MongoDB 8.0 ran on one Apple laptop that was also busy with other builds. Callers created work items in one workspace as fast as they could.

| Callers at once | Writes a second | Half are faster than | 99 of 100 are faster than |
| --- | --- | --- | --- |
| 1 | 243 | 4 ms | 7 ms |
| 4 | 204 | 18 ms | 51 ms |
| 16 | 214 | 69 ms | 177 ms |
| 64 | 258 | 241 ms | 592 ms |

A database with members in several zones needs longer for each commit, so its limit will be lower. It has to be measured again on such a database. Each replica lets the writers of one workspace wait in line. Before that, 64 callers got 96 refusals in 8 seconds, and the slowest calls took 2 seconds.

These writes were all small. A claim is larger when its agent has hundreds of queued work items, and the first to commit wins. So small writes on the other replica made such a claim lose every time, and after 10 seconds it was refused. Now a request that has lost once takes the workspace document first, and the others wait for it. Heartbeats do not write that document, and one that came often enough won against everyone who wanted to end its run. So the request then takes the runs that it ends as well. If its replica dies at that moment, the workspace waits until MongoDB ends the transaction. That is why we recommend a `transactionLifetimeLimitSeconds` of 10.

Many workers can claim one work item at the same moment. When they all waited in that line, each loser held its place while it looked and while its refusal was stored. On a busy machine, the last one was told after 10 seconds that Guild is unavailable. Now one claim for each work item goes on in the line of a replica. The others wait only for its answer, and then they all look at the same time, outside the line. We also tried to let every claim try once without the line. That made it worse on a machine with little processor time, because all of them did the work of a winner first.

A receiver that is slow for one workspace delays its own later events there. It does not delay other workspaces.

**Alternatives.** An order for each work item allows more writes at once, but a subscriber would need a position for each work item, and events about departments and agents would have no place in it. Timestamps cannot give an order that is safe to continue from.

**What would change it.** A real workspace needs more writes than one counter allows. We could then split the order by root work item in a new API version.
