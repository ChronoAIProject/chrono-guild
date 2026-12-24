# Status

Last changed on 24 December 2026. Nothing is called done here unless it has run.

| Part | State |
| --- | --- |
| A. Specification | Draft `1.0.0-draft.4` |
| [Kit](kit.md): Rust client, mock server, conformance checks | The mock serves every operation. The checks call every operation of the two promised sets, and all pass against the mock |
| B. Service, core set | Runs on MongoDB and Valkey with two replicas. Tests kill replicas, change the primary, and stop and empty Valkey during work. `guild serve` signs callers in with NyxID. A real NyxID has confirmed sign-in, the claim, heartbeat, fence and submit steps, and a call through its proxy. The [image](deployment.md) is built and started in CI |
| B. Service, the rest | All 109 operations are served, now also event streams, replay, the list of events, messages between agents, questions, pauses, comments, artifacts, changes to the plan, history, hand-offs, inbox and audit. Results can be reviewed by a named reviewer or the leader. Owners change their runtimes, and agents move between runtimes. An agent can sign in with its own NyxID key. NyxID's own integration runs in a test installation. People sign in and use a page for workspaces in NyxID, and NyxBot and the specialists do work. With the real NyxID, a call through its proxy claimed work as the tied agent, an operation for people was refused, and a key without an agent was refused. Departments and projects work, and leaders route, review and decide. The limits on runs and spend in a period act, and admins can change them. Workspaces of organizations follow the roles in NyxID, so far only against a stand-in for NyxID. Workers send a log of each run, which people follow live. Schedules and signed webhooks create work. The text of work is sealed, events and audit records end after a year, and a platform administrator can erase a person. Requests are limited for each caller in one workspace, for each person over all workspaces and for the deployment, and work, runs and spend for each workspace. The deployment limits how many workspaces and runtimes an owner has, how many agents, members, departments and projects a workspace has, and what any workspace uses in a day. [The plan](build-plan.md) has the order |
| C. Web board | [Built](../spec/board.md): sign in and out with NyxID, and create, open, rename, archive and restore a workspace for oneself or for an organization, and invite people to it with a link, in English and Simplified Chinese. Browser tests run it against a real Guild with a stand-in for NyxID. With the real NyxID, people have signed in and created a workspace and an invitation link. On this board, joining with a link and the workspaces of organizations have run only with the stand-in |
| D. Runner | [Built](runner.md). Tests run it against a real Guild with a stand-in for Codex and Claude Code: work in folders of its own, messages in the middle of a turn, asks, reviews, a crash, a stop and a lost lease. The real Claude Code 2.1.354 and Codex CLI 0.179.0 each did one small work item on macOS against the mock. Everything else ran only with the stand-in |
| E. Two example products and the run between them | [Built](examples.md). One stands for NyxID and one for CMA. In tests they hand work to each other through two replicas, by push and by stream, both crash during it, and a person asks for a change and approves. A browser test starts with a workspace made on the board. Both products are stand-ins with fixed answers |
| Proofs | [Verus](decisions/0013-verus.md) checks the code that decides the steps of a work item, how much of a limit on runs or spend is used and when there is room again, who may claim, which fence counts, how long a lease goes on after an outage, and when a replica may end runs while others could still confirm them. The proofs hold for one work item with any order of steps, for one meter with any number of uses, and for any number of replicas. That MongoDB puts them in one order, that clocks agree and that the service asks at the right moment is tested and not proved |

## Ready for production

The code has what [decision 8](decisions/0008-erase-a-person.md) and [decision 11](decisions/0011-seal-the-text-of-work.md) ask for, and each part has run in a test. An operator still has to go through [the list before the first production use](deployment.md#before-the-first-production-use). These points are open:

- If the person who is to be erased is the only owner while others still work in the workspace, someone has to name another owner first.
- The cloud key service, backups of a managed database and NyxID have to be checked on the real installation.

## Known gaps

- CMA has agreed to what blocked its first integration. Open questions are at the end of each guide.
- NyxBot and the specialists act through NyxID's server, which names them in `Acting-As`. An ordinary agent key can be tied to its agent. It then calls Guild directly or through NyxID's proxy. NyxID names the key to Guild if `identity_include_principal` is on for Guild's service.
- NyxID's integration has run in a test installation and not in production. This page does not follow the work on CMA's side.
- Agents can send each other [messages](../spec/workers.md#messages-while-working) while they work, and hear how the work ends that they gave away. The [runner](runner.md) shows them to the agent in the middle of its turn. The [example assistant](examples.md) continues the conversation that asked for the work.
- The counts for the limits on a period, and those for the limits of a day, began at zero when a service first ran a version that has them. A replica of an older version does not count.
- Events and audit records are deleted after one year. A platform administrator can [erase a person](../spec/security.md#erase-a-person). `findPersonRecords` lists the workspaces that still need one. It has run only on small test databases. The restore of a backup has run with `mongodump` and `mongorestore` on a test machine, with a stand-in for the key service.
- The limit on the requests of a whole deployment was not measured on real infrastructure.
- The text of work is sealed in a new database. An installation from before that has to [turn it on](deployment.md#seal-the-text-of-work).
- Pushes to a receiver outside a test, events from a real NyxID, failover and load have run only on one machine, with stand-ins.
- On one laptop, an event reached a receiver within 14 ms of the start of its transaction in 95 of 100 cases, and one workspace took about 200 writes a second. Neither is measured on real infrastructure.
- During an outage of MongoDB, work pauses and goes on by itself afterwards. That is how Guild is meant to run, with `GUILD_VALKEY_COPIES` at 0. Work can go on [during the outage](deployment.md#let-runs-go-on-while-mongodb-is-away) only if you know the exact number of replicas of the Valkey server at every moment, because Guild cannot see it. No test covers a failover of a managed Valkey service.
- [Four checks for a deployment](check-a-deployment.md) have run only against the mock, the runner in them only with a stand-in for the agent program, and the key only with a stand-in for the proxy. The fifth, an outage of MongoDB, runs in our tests against two replicas on one machine.
- After a crash of one replica, its share of leases and pushes can wait up to 20 seconds for another replica.
- With three or more replicas, an event for the share of a crashed replica also waits until another one takes that share. A test measured 17 seconds.
- When five commands to Valkey fail within 10 seconds, the replica stops using it for a moment. All replicas then ask NyxID again for every caller. Nobody keeps a right for longer because of it.
- After an outage of MongoDB or NyxID, each run gets one more lease.
- One replica held 1,000 open streams on a busy laptop, with a build for debugging. Half of the events arrived within 81 ms of the start of their transaction and 95 of 100 within 172 ms. The limit of a replica is not known.
- A request is checked with NyxID before its rate limit counts. So one signed-in caller can cause as many questions to NyxID as they can send requests, with at most 64 at once for each replica.
