# 9. Store documents as JSON beside the fields we search

**Decision.** A stored document has three parts: its key in `_id`, the fields that queries use in `i`, and the whole record as JSON text in `b`. One small store in the service offers four actions inside a transaction: get, find, put and commit. It runs on MongoDB, or in memory for the mock.

**Why.** Records carry data that belongs to products, such as `extensions` and `output`. As text, a name with a dot or a dollar sign and a long number come back exactly as they were sent. The same rules run in the mock and in the service, so what a product tests against is what it gets.

**Writes wait until the commit.** A transaction keeps its writes in memory, and its own reads see them. The commit sends them all in one request. We first sent each write on its own. A replica that died in between left the workspace locked until MongoDB ended the transaction, which takes 60 seconds by default. A test that kills a replica showed this. Now a lock lasts for one round trip, except for a request that [has lost once](0004-workspace-order.md).

**Two transactions must notice each other.** MongoDB refuses the second of two transactions that write the same document. It does not notice when each one reads what the other one writes. Two workers could each report a cost that keeps the total under a limit, while both together pass it. So every transaction that writes a member, an agent, a work item or an ask also writes its workspace document. The store does this by the kind of document, and no handler can forget it. A test fails without it.

**Cost.** Nobody can search the JSON text in a database tool by a field that is not in `i`. A new query needs a new field there. Each document records the version of its fields in `v`. Every replica looks for documents with an older version at its start and every 15 seconds, and writes them again. So a list can miss old records for the first moments after an upgrade. The commit uses a bulk write that needs MongoDB 8.0.

**What would change it.** A need for reports straight from the database. We would then send the events to a store made for reports.
