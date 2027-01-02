# Decision records

Each record says what was decided, why, and what would change it. For number 16, the identity provider must offer the choice at sign-in. All other decisions are accepted and built, except two parts of number 10. Part 2 was built and taken out again, and part 4 was decided against.

A record describes the time of the decision. Words such as "today" mean that time. The [specification](../../spec/README.md) says how Guild works now.

1. [Generate the contract from Rust types with schemars](0001-contract-source.md)
2. [Keep claims and leases in Guild's own database](0002-own-claims.md)
3. [Deliver from Guild's own event log](0003-own-delivery.md)
4. [One total order for each workspace](0004-workspace-order.md)
5. [Require proof of a person for some operations](0005-person-present.md)
6. [Require Valkey beside MongoDB](0006-valkey.md)
7. [One lasting identity for each agent](0007-lasting-agents.md)
8. [Erase a person's data](0008-erase-a-person.md)
9. [Store documents as JSON beside the fields we search](0009-stored-documents.md)
10. [Lose no work while MongoDB is away](0010-database-outage.md)
11. [Seal the text of work](0011-seal-the-text-of-work.md)
12. [Take spend from a trusted reporter](0012-spend-from-a-reporter.md)
13. [Check work, limits, leases, events, switches and roles with Verus](0013-verus.md)
14. [Run contracts with Wasmi](0014-program-engine.md)
15. [Share the contract rules and wire format](0015-contract-kit.md)
16. [Let a person give an app access to their workspaces](0016-apps.md)
17. [Build workflows outside Guild](0017-builder.md)
