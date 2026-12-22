# Status

Last changed on 22 December 2026. Nothing is called done here unless it has run.

| Part | State |
| --- | --- |
| A. Specification | Draft `1.0.0-draft.2` |
| [Kit](kit.md) for NyxID and CMA: Rust client, mock server, conformance checks | Core set done. All checks pass against the mock |
| B. Service, core set | In progress. The rules run on MongoDB with two replicas, and tests kill replicas and change the primary during work. Valkey and the NyxID sign-in are not built, so there is no `guild serve` yet |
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
- Until Valkey splits the background work, every replica looks at every connection four times a second, and two replicas can send the same batch.
- Old events are never deleted yet.
