# 3. Deliver from Guild's own event log

**Decision.** Guild sends its own signed push and streams from its own event log. It does not publish to a message broker in v1.

**Why.**

- Publishing is a separate step after the MongoDB commit, so Guild needs an outbox and a sender anyway. A broker would add a hop and not remove a part.
- Guild promises order for each workspace and replay from any position. Brokers keep messages for a limited time.
- A runtime sees only events that its scopes allow. That filter needs Guild's data.
- User interfaces and laptops need streams.

**Cost.** Guild has its own signed push sender. It checks the address that is dialled, and shows a secret once.

**What would change it.** Consumers that already use a broker want Guild events. A small runtime can then receive Guild push and publish it, with no change in Guild.
