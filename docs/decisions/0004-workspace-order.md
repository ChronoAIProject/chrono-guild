# 4. One total order for each workspace

**Decision.** Each transaction that emits events adds to one counter in the workspace document. The counter gives each event its `sequence`. Push sends one batch at a time for each runtime and workspace.

**Why.** One order makes the rest simple. A subscriber needs one number to continue. A user interface can list and then stream with nothing missed. A receiver never sees an answer before its question. MongoDB makes two transactions that touch the counter run one after the other, so the numbers follow commit order without gaps from failed transactions.

**Cost.** Writes in one workspace happen one at a time. A busy workspace is limited by the time of one small transaction. Heartbeats that only renew a lease and run log entries do not use the counter. We have not measured the limit. The service's tests will, and the result belongs in this record.

A receiver that is slow for one workspace delays its own later events there. It does not delay other workspaces.

**Alternatives.** An order for each work item allows more writes at once, but a subscriber would need a position for each work item, and events about departments and agents would have no place in it. Timestamps cannot give an order that is safe to continue from.

**What would change it.** A real workspace needs more writes than one counter allows. We could then split the order by root work item in a new API version.
