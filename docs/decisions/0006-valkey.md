# 6. Require Valkey beside MongoDB

**Decision.** v1 requires MongoDB and Valkey.

MongoDB is the only authority. It holds work items, claims, leases, fences, idempotency results, events and the outbox. Valkey makes several replicas act as one service. It holds shared rate limits, caches, wake-ups, presence and the split of background work. Losing everything in Valkey loses no work and no event.

**Why.** Guild runs as several replicas from the first day. Without a shared layer, each replica has its own rate limit, so the real limit grows with the number of replicas. Each replica also repeats the same reads and competes for the same background work.

**The rule that keeps it safe.** A Valkey lock can save effort. It never makes a write correct. Every write that matters is a conditional write in MongoDB, and it would still be correct if every replica held every lock.

**Sign-in data can be cleared.** A time limit alone would leave old data in use, so every fact cached from NyxID has two ends. An event, a change in Guild or an operator clears it at once. A limit of 60 seconds or less ends it if the clear is lost. A clear writes a new random generation, and an answer from NyxID counts only if the generation is still the one from before the question. That stops a slow answer from bringing back what was just cleared.

**Service.** A Valkey server only for Guild, with TLS and authentication. Google Memorystore for Valkey is supported. Development and tests use the official Valkey container.

- We use only commands that Memorystore allows. It blocks most administrative commands, such as `CONFIG SET`.
- Code works with cluster mode on or off. Every script and multi-key call touches one hash slot.
- Guild signs in with a user name and password over TLS, and trusts the certificate authority that a setting gives. One shard with cluster mode off is enough.
- Nothing has to be kept on disk. A restart can empty it. The rule above already covers this, because MongoDB is the only authority.

**Client.** The `redis` crate, version 1, under BSD-3-Clause. One module, `guild-valkey`, holds the connection, every key name, every TTL and every script. No other code can reach Valkey.

**Cost.** One more service to run and pay for, and a second way for things to fail. [Running Guild](../operations.md) says what happens for each use when Valkey is slow, down or empty.

**What would change it.** Nothing planned.
