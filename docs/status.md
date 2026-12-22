# Status

Last changed on 22 December 2026. Nothing is called done here unless it has run.

| Part | State |
| --- | --- |
| A. Specification | Draft `1.0.0-draft.2` |
| [Kit](kit.md) for NyxID and CMA: Rust client, mock server, conformance checks | Core set done. All checks pass against the mock |
| B. Service, core set | In progress. The rules run on MongoDB with two replicas, and tests kill replicas, change the primary, and stop and empty Valkey during work. `guild serve` signs callers in with NyxID, tested against a stand-in for NyxID. The [image](deployment.md) is built and started in CI |
| B. Service, the rest | Not started |
| C. Web board | Not started |
| D. Runner | Not started |
| E. Two example products and the run between them | Not started |

## Known gaps

- NyxID and CMA have not reviewed their guides. The questions that block them are at the end of each guide.
- NyxBot and the specialists act through NyxID's server, which names them in `Acting-As`. An ordinary agent key can be tied to its agent.
- The integrations in NyxID and CMA are not built.
- Erasing a person's data is not decided and not built. Decision 8 has the proposal.
- Nothing has run against a real NyxID yet.
- On one laptop, an event reached a receiver within 7 ms in 95 of 100 cases, and one workspace took about 200 writes a second. Neither is measured on real infrastructure.
- After a crash of one replica, its share of leases and pushes can wait up to 20 seconds for another replica.
- After an outage of MongoDB, every lease that ran out during it ends at once, so healthy workers lose their runs. [Decision 10](decisions/0010-database-outage.md) has the fix, which is not built yet.
- Old events are never deleted yet.
- A request is checked with NyxID before its rate limit counts. So one signed-in caller can cause as many questions to NyxID as they can send requests, with at most 64 at once for each replica.
