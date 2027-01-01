# Status

Last changed on 1 January 2027. Nothing is called done here unless it has run.

| Part | State |
| --- | --- |
| [Specification](../spec/README.md) | Final, as version `1.1.0` of 1 January 2027, with 136 operations and 30 kinds of event. The new operations are for [contracts](../spec/contracts.md). It adds to `1.0.0` of 31 December 2026. [A later version of v1](../spec/versioning.md#changes-that-keep-v1) only adds to it |
| [Kit](kit.md): Rust client, mock server, conformance checks | The mock serves every operation. The checks call every operation of the contract. All pass against the mock, and against two replicas on MongoDB |
| Service | Serves every operation on MongoDB and Valkey. It runs [in production](#in-production) for first testers since 27 December 2026, and in a test installation. NyxID uses both. The [image](deployment.md) is built and started in CI |
| [Web board](../spec/board.md) | Built, in English and Simplified Chinese |
| [Runner](runner.md) for Codex and Claude Code | Built, for Linux and macOS |
| [Two example products](examples.md) | Built. One stands for NyxID and one for CMA |
| [Proofs](decisions/0013-verus.md) | Verus checks the code that decides the steps of a work item, how many requests a replica lets in without Valkey, the use of a limit in a period, how reports of spend add up, what a yes past a limit is worth, how far work can go past one, who may claim, which fence counts, when a run without a heartbeat ends, what counts as an outage, how far a runtime has come in its events, who switches an agent or a trigger on again, which role counts, and who gives and takes one |

## What our tests show

They run real processes of Guild with MongoDB and Valkey. Stand-ins take the place of NyxID, of the products and of the models.

- **The service.** Tests kill replicas, change the primary of MongoDB, and stop and empty Valkey during work. No work and no event is lost or done twice. [What the tests prove](tests.md) has the list.
- **The web board.** Browser tests go through each page on a computer and a phone.
- **The runner.** It works in folders of its own, takes messages in the middle of a turn, returns values, answers, reviews and passes questions on. It goes on after a crash, a stop and a lost lease. An [update](runner.md#update-the-runner) from the published runner of draft.9 keeps open work, sessions, settings and the sign-in, and so does the way back. CI tries both for each change.
- **The example products.** They hand work to each other through two replicas, by push and by stream. Both crash during it, and a person asks for a change and approves.
- **The proofs** hold for one work item with any order of steps, for one meter with any number of uses, and for one agent or trigger that people switch off and on in any order. That MongoDB puts the steps in one order, that clocks agree and that the service asks at the right moment is tested and not proved. Who may give or take a role is tested too.

## What has run with the real NyxID

This was in a test installation, behind a content delivery network and a load balancer.

- **People.** They sign in, create a workspace and make an invitation link on the web board. They use a page for workspaces in NyxID. A name from NyxID, and a change of it, arrives with their next request. When NyxID ended all sign-ins of a person, their session on the board was gone after 1.5 seconds.
- **Organizations.** Of two people of one organization, only its admin could create a workspace. The other one entered without an invitation where that is allowed. A lower role in NyxID counted within 4 seconds. Whoever had left stayed out until an admin added them again. In a workspace of an organization, an owner handed over and left, and the last owner was refused. A role that NyxID gave back counted after 0.4 and 2.2 seconds.
- **NyxID's own agents.** NyxBot and the specialists do work. From a chat, NyxBot sets up a workspace with its agents, a coordinator and a goal. Work that requires a value was refused for an agent that returns text only, and work with optional values was completed.
- **An agent with a key of its own** did a whole run directly and through the proxy, with a live stream. An operation for people was refused, and so was a key without an agent.
- **Two open sessions that talk.** On 27 December 2026, two people each had a session with an agent key of its own, one directly and one through the proxy. They wrote five comments on one work item. Each was heard within a second, and no run started. A comment after the end of the work was refused.
- **An agent that calls by itself.** A person registered it in one step. Its key was `unused`, and nobody could give it work while nothing listened for it. After its first call the key was `works`, and the agent did a whole work item. About a second after somebody deleted the key in NyxID, it was `refused` with the reason `ended`.
- **[An answer from a private chat](products-for-people.md#a-person-answers-in-a-chat).** On 28 December 2026, a real agent on a laptop asked, and a person answered in the chat. Once they wrote the answer with the code of the question. Once NyxBot prepared it, and they confirmed it with the code of that answer. A plain "yes" sent nothing, and a code that was used before was refused. Each time the agent went on with exactly the person's words.
- **The runner.** A person signed it in. It did a whole work item through the proxy, with a branch of its own, a kill in the middle and a stop. The proxy lets it through from NyxID 0.81.0 on.
- **Refusals.** Changed, unsigned, made-up and missing credentials were refused. With `GUILD_ADDRESS_POSITION` set, each replica let about 60 made-up keys from one address through and refused the rest. Another network and a signed-in person at the refused address were still served.
- **An update of Guild.** Someone called it once a second during the update, and every answer was right.
- **Single calls.** An agent passed a question on with `passAsk`. An administrator [named a new owner](../spec/security.md#erase-the-only-owner) while erasing the only one.

## What has run with the real GitHub

This was in the same test installation, on 27 December 2026. A private repository had a webhook with the settings of [the guide](github-issues.md).

- **An issue became work** when it had the label at the start and when it got the label later, and an agent answered. Once GitHub sent `labeled` before `opened`, and the issue still got one work item.
- **The issue of a program waited** in the backlog. After a change of its text, a person put the label on again, and the work started with the new text.
- **A closed issue** canceled the work item that waited in the backlog, and changed nothing where the work had ended. Reopened, it got a new one.
- **What was no work was left out,** with the right reason. A message that was sent again got the same answer. A form as content type and a wrong secret were refused.

## What has run with real models

CI runs none of this.

| | Claude Code | Codex CLI |
| --- | --- | --- |
| One small work item, on macOS against the mock | 2.1.354 | 0.179.0 |
| Work with a [list of values](products-for-people.md#read-values-from-a-result) | 2.1.358, with a small model. It gave a required number and a choice that it read in a file. When the number was nowhere, it gave up once, and once it asked the person who gave the work and used the answer. It made no value up | Not tested |
| [Skills](runner.md#give-an-agent-skills) of the agent's own | Not tested | Not tested |
| Work that is [cut off in the middle](runner.md#when-something-goes-wrong) | 2.1.358, with a small model. The runner was killed while Guild was out of reach, the lease ended while the runner stood still, and the program was killed. Each time the agent went on in its session and finished the work. In the first two cases it had a message before and one after, and knew both. Without a sign-in, the run failed and said why | 0.180.0, with a small model. The same. A run that went on in a session reported the tokens of the earlier run again. That is repaired. In a second try, two runs went on in one session, the second after the program was killed, and Guild counted what Codex had used |

A second test runs the real programs, Claude Code 2.1.358 and Codex CLI 0.180.0, with a stand-in for their models. It shows what they get of the personal settings, that both see the agent's skills, and which files the sandbox of Codex lets an agent change.

## In production

Guild runs there for first testers since 27 December 2026. `GET /readyz` there says [which version](../spec/http.md#which-version-answers) it is. This was checked in production.

- **People.** A person signed in on the web board and saw their workspaces. A call without a token was refused, and so was an ordinary person who asked for the audit list of the operator.
- **NyxID's own agents.** From a chat, NyxBot set up a workspace and gave a goal to a new specialist, and the result came back into the chat. In a second work item, an agent did the work, another person approved it, and it was completed. NyxID accepted every pushed event.
- **The text of work** is sealed with a key of the cloud key service. `guild keys` succeeded with no other key.
- **The list of erasures** was written for the first time.

From [the list before the first production use](deployment.md#before-the-first-production-use), the [test of a restore](deployment.md#test-a-restore) from a backup of the managed database is still to do.

## What nobody has tried yet

- **CMA.** It has agreed to what blocked its first integration. This page does not follow the work on its side.
- **On the web board with the real NyxID:** joining with a link, and the workspaces of organizations.
- **Events from the real NyxID,** except the end of all sign-ins of a person. The others came from a stand-in.
- **A real cloud installation under load.** Load, failover and pushes to a receiver ran on one machine only. On one laptop, an event reached a receiver within 14 ms of the start of its transaction in 95 of 100 cases, and one workspace took about 200 writes a second. No test covers a failover of a managed Valkey service.
- **A restore of a real installation.** On a test machine it has run with `mongodump` and `mongorestore`, with a stand-in for the key service, and over a separate database with a master key. [The practice on one machine](practise-a-restore.md) has run as written.
- **Erasures of large workspaces.** They ran on small test databases.
- **The [alerts](operations.md#alerts), [new secrets](deployment.md#change-a-password-a-secret-or-a-certificate)** and another certificate authority for Valkey on a real installation. They ran on one machine, with a stand-in for NyxID.
- **The whole Release workflow,** which updates a production installation. Its scripts have tests, and the one that deploys also runs after a push to `main`. A [rehearsal](deployment.md#deploying-from-github-actions) of it is built and has not run.
- **Most [checks for a deployment](check-a-deployment.md) on a deployed Guild.** The one with a key has passed there and through NyxID's proxy. The others ran against the mock or in our tests.
- **An erasure that refuses a new owner** because they can no longer sign in, with the real NyxID.

## Good to know

- **Limits on a period and on a day** began at zero when a service first ran a version that has them. A replica of an older version does not count.
- **The limits on wrong agent keys and on wrong sign-ins** on the web board are off until `GUILD_ADDRESS_POSITION` is set.
- **An installation from before the sealing of text** has to [turn it on](deployment.md#seal-the-text-of-work). A new one seals from the start.
- **After a crash of one replica,** its share of leases and pushes can wait up to 20 seconds for another replica. With three or more replicas, an event for that share also waits until another one takes it. A test measured 17 seconds.
- **After an outage of MongoDB or NyxID,** each run gets one more lease. During an outage of MongoDB, work pauses and goes on by itself afterwards. [Decision 10](decisions/0010-database-outage.md) says why.
- **When five commands to Valkey fail within 10 seconds,** the replica stops using it for a moment. All replicas then ask NyxID again for every caller. Nobody keeps a right for longer because of it.
- **Streams.** A replica takes 5,000 by default and refuses more. One replica held 1,000 on a busy laptop, with a build for debugging. Half of the events arrived within 81 ms of the start of their transaction and 95 of 100 within 172 ms. In a load test on a laptop, 10,000 pages asked two replicas for a stream. Each refused what was over its limit, stayed within its memory and went on with all other work.
- **An agent can show as `offline` late** if its runtime does not [confirm its stream](../spec/delivery.md#streams) and its computer sleeps or lost its network. Guild noticed that after 16 minutes in a test. `guild-runner` confirms its stream.
- **Questions to NyxID.** One person can have only [8](deployment.md#limits) open at once on each replica, but four people together can still fill the 32 places that a replica has for everyone. Others then wait for up to 2 seconds and get `503`.
