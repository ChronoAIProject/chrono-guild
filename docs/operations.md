# Running Guild

This page is for people who build, deploy and operate Guild. What it describes is built and tested, on one machine and with a stand-in for NyxID where nothing else is said. [Status](status.md) lists what has not run on real infrastructure.

## What it needs

| Part | Requirement |
| --- | --- |
| MongoDB | Version 8.0 or later, as a replica set, because Guild uses transactions, bulk writes and change streams. The user needs `readWrite` on Guild's own database and nothing else. The connection string names that database. Guild runs no command that needs rights on the cluster. If a replica dies in the middle of a commit, MongoDB ends that transaction only after `transactionLifetimeLimitSeconds`. The default is 60. MongoDB looks every 30 seconds then, so what the transaction wrote can stay locked for a minute and a half |
| Valkey | Version 8.0, one shard with cluster mode off. Google Memorystore is supported. TLS, where Guild trusts the certificate authority that a setting gives. A user name and password. The user needs no administrative command. The memory policy `volatile-lru` fits, because every key has a TTL. Nothing needs to be on its disk |
| Guild | Two or more replicas of one image, for amd64 |
| A key for encryption | A symmetric key in Google Cloud KMS, or master keys from the environment. [Encryption at rest](#encryption-at-rest) says what it does |
| NyxID | Issuer, audience and key address. The id of Guild's own service in NyxID. The list of clients whose tokens count, which of them are for people, and the list of service accounts. A confidential OAuth client for token checks. A shared secret for its events. The role that marks a platform administrator |
| Network | Outgoing HTTPS for push. Long-lived streams through the load balancer |

## Who holds what

| Data | MongoDB | Valkey |
| --- | --- | --- |
| Work items, runs, fences, leases, asks | Authority | Never |
| Events, delivery positions, frozen batches | Authority | Never |
| Members, connections, scopes | Authority | Never |
| NyxID's answers | Never. NyxID is the authority | Copy for at most 60 seconds |
| Clears that have not finished | Authority | Never |
| Signing secrets, idempotency results | Encrypted | Never |
| Sessions of the web board, with their NyxID tokens | Encrypted. The key is a hash of the cookie | Never |
| Invitation links | Authority. Only a hash of the token | Never |
| Titles, goals, messages, comments, results and names | Encrypted, as a part of their documents | Never |
| Data keys | Wrapped | Never |
| Rate limit counters | Never | Authority. Losing them allows one extra burst |

## Keys

Every key is `guild:<environment>:v1:<use>:{<slot>}:<rest>`. The part in braces picks the hash slot. `v1` rises when a value's shape changes, so old and new replicas never read each other's format. Every key has a TTL.

Keys and values never hold tokens, secrets, titles, goals, comments or results. Where a token must be a key, its SHA-256 is used.

## Encryption at rest

Guild encrypts every document that can hold text from people or agents, signing secrets, and the answers that it keeps for repeated requests. It does this with a data key. The key provider wraps the data key, and MongoDB holds it only in that form.

| Provider | Where the outside key is |
| --- | --- |
| `local` | In `GUILD_MASTER_KEYS`. This is the default, for development, tests and small installations |
| `gcp-kms` | In Google Cloud KMS. Guild never sees it |

**Calls to the key service.** A replica unwraps each data key once, when it starts or finds a new one. Requests cause no calls. A new data key is made every 30 days, and one more call wraps it. So there are about 12 data keys a year, and each start of a replica makes one call for each.

**A new data key.** Each replica looks for data keys every 15 seconds. The first one that finds the newest key too old stores a new one under the next number. If two do this at once, MongoDB takes one, and the other replica uses that. The new key starts 10 minutes later, so every replica has it by then. A replica that meets an unknown key loads it at once. Older data keys stay and open what they sealed.

**When the key service is away.** Replicas that run go on with the keys they hold, for as long as they run. Two things stop. A new replica does not become ready, so do not restart or scale during such an outage. And no new data key is made, so the current one serves longer. Everything catches up by itself.

**Losing the outside key** loses the text of all work, and everything else that is sealed. No replica starts without it. Protect the key against deletion, and test a restore of a backup together with the key. [Deployment](deployment.md#protect-the-key) says how.

**The format.** A value is `v2.<data key>.<nonce>.<body>`. The version, the data key, the collection, the record, the field and the purpose are authenticated with it. Builds from before the data keys sealed with a master key directly, as `<version>.<nonce>.<body>`. Guild still reads that form, and [the deployment page](deployment.md#change-the-key-provider-or-the-key) says how to leave it.

**Whole documents.** A stored document has `_id`, the search fields in `i`, and its body. The body is JSON in `b`, or sealed in `s` with the data key that `k` names. `s` is the nonce of 12 bytes and then the sealed bytes. The words `body v1`, the data key, the collection and `_id` are authenticated with it. So a reader of the database sees ids, states, times and who works with whom, and no text. Collections without text stay as they are, such as `outages` and `data_keys`. The only text in `replays` and `board_sessions` is sealed already.

**Look at one document.** `guild show --kind work_items --key <_id> --by <who looks>` prints it. It takes the settings of `guild keys`. It first writes an audit record that the admins of the workspace can see. The name in `--by` is not checked, so limit who can run the command.

**Sealing again.** After a change of provider, key or format, a background job seals the older values again. It takes 25 at a time in one transaction, so it can stop at any moment. For whole documents it reads each collection once from end to end, in steps of 1,000, and then notes in `sealing` that it is done. It also wraps the older data keys again. `guild_older_keys_needed` is 0 when nothing needs an older key, and the log says `no stored value needs an older key`. If a value cannot be opened, the log names its record and the metric stays at 1.

## Rate limits

One Lua script applies all limits that a request counts toward and reads the time from Valkey, so all replicas share one exact count and clock differences do not matter. If one of them is full, the request uses up none. There is a key for the caller in the workspace, for the caller over all workspaces, for the whole deployment, and for a trigger. A key lives as long as its limit needs to refill. [Deployment](deployment.md#limits) has the settings and defaults.

## Caches

| Cached | Limit | Cleared by |
| --- | --- | --- |
| NyxID: token, session, consent and user status | 30 seconds, never past the token's expiry | A NyxID event for the user, `clearIdentity` |
| NyxID: organization membership and role | 60 seconds, and 10 seconds for no role | A NyxID event for the member or the organization, `clearIdentity` |
| NyxID: a refused token or agent key | 30 seconds, on the replica that asked | Any NyxID event, any `clearIdentity` |
| NyxID: signing keys | 60 seconds | A NyxID event, `clearIdentity`, or a token that names an unknown key |

Guild's own roles, scopes and settings are not cached. Each request reads them from MongoDB in the same snapshot as its data, so a change counts for the next request on every replica.

An assertion from the NyxID proxy is checked on every request and never cached. It proves who the subject is and carries its own short expiry.

No refusal of Guild's own is cached. One of NyxID is only in the memory of the replica that asked, because it gives nobody anything. An unknown key id makes a replica ask for the keys again, at most every 5 seconds.

### How a clear works

Each user, each organization and NyxID as a whole has a generation in Valkey. A generation is a random value of 128 bits. A clear writes a new one. A replica that finds none also writes a new one. So a generation that Valkey lost never comes back with its old value, whatever the clocks do. Only equality matters, not order.

1. **Read.** A cached entry carries the generations it was stored under. It counts only if they equal the current ones.
2. **Fill.** Before asking NyxID, a replica notes the generations, and it stores the answer under those. So an answer from before a clear can never count after it. A script also refuses to store it if the user's or organization's generation has changed. Then the replica asks NyxID once more and uses that answer without storing it. The generation for NyxID as a whole is in another hash slot, so only the read checks it.
   An entry's time limit counts from step 2's start, before the question to NyxID. It is a moment on Valkey's own clock, so a command that arrives late adds no time. The question has a limit of 5 seconds. So a slow answer never gets extra time, and even a clear that a failover lost cannot make an entry live longer than its limit.
3. **Clear.** A new generation makes every older entry useless at once, on every replica.

Permission facts have no copy in a replica's memory, so there is nothing else to clear. Parsed signing keys do stay in memory. Each request compares their generation, which it reads together with the token's entry.

Token entries use the SHA-256 of the token as the key. A user's entries and generation share one hash slot, and so do an organization's.

### Where clears come from

- **NyxID.** `receiveIdentityEvent` checks the signature, clears Valkey, stores the clear in MongoDB and answers. Every replica looks for unfinished clears in MongoDB once a second and does them in Valkey, 100 at a time. This is not split by shards and needs no lock in Valkey. So a replica that lost only its own way to Valkey cannot hold up a clear. A late event only clears again, and a repeated one changes nothing. An event of an unknown kind clears everything and is counted, because nobody knows what it is about. Unknown fields are ignored. Guild never reads a role or status from an event.
  When all tokens of a person were ended, or the person was disabled, the same transaction deletes their sessions on the web board.
- **An operator.** `clearIdentity` takes the same path and writes an audit record.

### When NyxID or Valkey is down

- **NyxID is down.** Entries are used until their limit. After that, Guild answers `identity_unavailable`.
- **An outage of NyxID** is one record in MongoDB that all replicas share. It starts when questions have failed on some replica for 10 seconds with no answer to any. It ends at the first answer after that. While NyxID is silent for one replica, every replica asks once a second. So the outage also ends when nobody calls. While it is open, Guild does not end leases, does not end unclaimed offers and does not escalate asks. When it ends, offers and asks wait longer by its length, and each active run gets one full lease from that moment. A run that already got one and has sent no heartbeat since gets no other.
- **Only one replica does not reach NyxID.** That is no outage, and leases end as always. The replica answers `identity_unavailable` to calls whose sign-in it does not remember, and its `/readyz` says `degraded`. A caller that tries again can reach another replica. After 30 seconds without an answer, `/readyz` says `503`, so [the others take its calls](#readiness). If it does not end by itself, look at the network of that replica, or replace it.
- **NyxID no longer knows Guild's client,** for example because someone made a new secret for it or turned it off. NyxID then answers each question about a token with `invalid_client`, and Guild takes this for an outage of NyxID. No run ends, and callers get `identity_unavailable`. `/readyz` says `degraded`, and each replica logs one error that names the two settings. When they are right again, work goes on by itself. An older NyxID gives such a client the same answer as for a token that has ended. So when a token is refused, the replica also asks whether NyxID still knows the client, at most once in 5 seconds. If the client changes within 5 seconds after such a question, sign-ins with an older NyxID can get `unauthenticated` until the next one. [Change the client without an outage](deployment.md#the-secret-of-guilds-client-in-nyxid).
- **Valkey is down.** Each request that needs a NyxID fact asks NyxID. Requests with the same question share one call, and each replica caps its calls at once. Guild's own facts come from MongoDB.
- **Valkey comes back.** It may hold data from before the outage. So Guild first writes a new generation for everything, applies the clears that are waiting, and only then uses the cache again.

Operations that need a signed-in person never use these caches.

### When MongoDB is down

Every request gets `unavailable`. Work pauses, goes on by itself when MongoDB is back, and each result is stored once. You need to do nothing for that. [A check](check-a-deployment.md#an-outage-of-mongodb) shows it. The rest of this section is [decision 10](decisions/0010-database-outage.md).

- **Leases, offers and asks.** The outage goes into the same record as one of NyxID, with the same rules. MongoDB holds the time at which any replica last reached it. If that is more than 10 seconds old, the next replica records the outage. Outages that overlap, or lie less than 10 seconds apart, become one. No replica ends a lease or an offer before it has read the record in the same transaction. The log says `an outage was recorded`. If no replica runs for more than 10 seconds, that counts as an outage too.
- **Heartbeats.** They get `unavailable`. A worker stands still when its lease ends by its own clock. After the outage each run has one more lease, so the next heartbeat succeeds and the worker goes on.
- **Claims, results, comments and every other change.** They get `unavailable`. The outcome of a call that was running when the outage began is unknown. The caller keeps each call and sends it again with the same key, which is safe either way.
- **Rights.** Sign-ins are checked with NyxID as always. An event from NyxID clears Valkey at once and gets `503`, so that NyxID repeats it. Rights in Guild cannot change during the outage. To stop a runtime at that time, disable its subject in NyxID.
- **One replica alone has lost MongoDB.** It answers `503` at `/readyz`, so the others take its traffic.
- **After a restore from a backup.** Follow [these steps](#restore-a-backup).

Work items, runs and asks are not cached. They change often, and a wrong status misleads people. We will add a cache only for a read that measurements show to be hot.

## Several replicas

**Wake-ups.** After a commit, the replica publishes the workspace id and nothing else. The replica that holds the workspace's shard reads the new events from MongoDB and sends them. If no other replica holds the shard at that moment, or nobody else heard it, the replica that wrote does this itself. Every 15 seconds, and after each reconnect, a replica also looks at everything in its share. A lost message delays an event and cannot lose it.

**Stream fan-out.** After a commit, each replica hears that a workspace has something new. It reads the new events once from MongoDB and gives them to all its own streams for that workspace. It keeps the last 256 in memory. A stream that is further behind reads for itself. If no signals arrive, because Valkey is away, a replica with open streams looks once a second. It also looks every 5 seconds in any case, because a replica that has lost Valkey alone cannot tell the others. What a replica has just stored it gives to its streams from memory. [Decision 10](decisions/0010-database-outage.md) says why the events do not go through Valkey.

**One stream for each runtime.** MongoDB holds the id of the runtime's current stream. A new stream replaces the id and tells every replica, and the one that has the older stream closes it. An acknowledgement counts only with the current id, whatever Valkey does. If two are open for a moment, the runtime gets repeats, which it must accept anyway.

**Rights of open streams.** Nothing is sent on a check that is older than 4 seconds. The check asks who the caller is, with the remembered sign-in, and reads their rights from MongoDB. An event that can change rights leads to a new check before anything after it is sent. While MongoDB or NyxID is away, a stream stays open and sends nothing. If only this replica does not reach NyxID, the stream [ends](#readiness).

**A stopping replica** closes its streams after the [stop delay](deployment.md#start-stop-and-update), and each client opens another one elsewhere. One person can have 100 open streams on a replica, together with their agent keys, and all callers together [as many as `GUILD_MAX_STREAMS` says](deployment.md#limits). A stream whose reader takes nothing [ends too](deployment.md#limits).

**Long queues.** A request looks at up to 100 work items of a queue in its own transaction. The background work looks at the rest in steps of 100, for example after an agent became full or its runtime was disconnected. Until then such work can still look as if it were on offer. A claim checks it again, so nobody gets more than their limits allow.

The same holds when a work item closes for which many others wait. The request tells up to 100 of them, or fewer if they are large, and the background work tells the rest within seconds. Until then the closed one still counts as open for them, so none of them looks as if it were on offer.

**Memory of one change.** A request or a step of the background work holds about 4 MiB of what it read, however much it goes through, and reads again what it needs once more. What it has to store goes to MongoDB at the end. If that is more than 4 MiB, a part goes earlier, within the same transaction. Nobody sees it before the end.

**Background work.** Work is split into 64 shards. A replica holds a shard through a key with a TTL of 15 seconds, renews it every 5 and releases it on shutdown. After a crash, the others take over within 20 seconds. A replica that does not know what it holds does everything. A replica that is asked to stop gives its shards back after the stop delay. It still announces the events of the requests that it finishes, and it waits for its running pushes before it ends.

**Work that waits for a time.** A replica looks for what is due in its share, and for what will be due within the next 5 seconds. So it knows when to look again, and an idle replica asks MongoDB for little. What a commit makes due earlier, the replica learns from its own commit or from the signal of another replica. If a signal is lost, the work waits for the next look, up to 5 seconds, and nothing is lost. A replica that hears no signals looks four times a second. These looks read without a transaction. Each step checks again in its own transaction what is still due.

All that is due in one workspace goes in one step, up to 100 offers, waits, questions or deadlines at a time. So the timed work of the other workspaces starts in time, also beside a queue with thousands of offers that nobody takes. If one of the 100 cannot go on, each of them goes alone, and only that one waits.

| Work | What makes it correct in MongoDB |
| --- | --- |
| Send push batches | The batch is stored before the first attempt. Each attempt is claimed in the connection for 12 seconds, which is longer than an attempt may take. So two replicas never send one batch at the same time, with or without Valkey. After a crash, another replica repeats the batch with the same `webhook-id` |
| End expired leases | An update that matches the fence and an expiry in the past. It stops during an [outage](#when-mongodb-is-down) of MongoDB or NyxID |
| Fire schedules | One transaction moves the trigger to its next time and creates the work item. So each time fires once, however many replicas try. NyxID says first whether the originator still has their role, in a workspace of an organization |
| Tell the work that waits for a closed work item | The closed one holds how far the others have heard. A step moves that and tells them in one transaction |
| Repeat offers and end unclaimed ones | An update that matches the offer number. Ending them stops during such an outage |
| Pauses, start times, deadlines, escalations | An update that matches the state it expects. Escalations stop during such an outage |

## What is deleted by age

Each replica looks through its share at its start and then once an hour. When it takes over a part from another replica, or a look failed, it looks there again within seconds. It deletes in steps of 200, so it can stop at any moment.

| Data | Deleted |
| --- | --- |
| Events of the type `run.progressed` | After 30 days, or later if a connected runtime still has to receive them |
| All other events | After 365 days, or later if a connected runtime still has to receive them |
| Audit records | After 365 days |
| Stored answers for repeated requests | After 7 days |

`kept` holds for each workspace the position up to which all of its events are gone, and the numbers that a restore passed over. Do not delete it. Without it, a reader with such a position would miss events and not hear of it.

A runtime that is connected and does not take its events keeps them for ever. `guild_connections_holding_events` shows how many connections do this with events that are over a year old, and the admins of the workspace get an inbox entry. `removeConnection` ends it. Its audit record names the field `acknowledged` when it let go of such events.

## Withdraw a builder image

If a builder produced faulty modules, use the same database and key settings as for `guild erasures`. Run `guild builder withdraw <image-id>` with the full 40 hexadecimal digits of the commit used to build the image. The command prints the ID and says whether it just withdrew the image or it was already withdrawn. Run `guild builder list` to print the withdrawn IDs, one per line. An empty list prints nothing.

Every replica checks the withdrawal in the transaction that approves or starts a version built from files. A withdrawal that commits first blocks the request. Runs that started earlier can finish. Built-in workflows are unaffected. Withdrawal is permanent. A replacement needs a new build and approval.

Keep the output of `guild builder list` outside the database after every withdrawal. The erasure list does not include withdrawals.

## Restore a backup

A backup is older than some erasures, so a restored database knows people again who were erased. Keep a list of the erasures outside the database, and apply it before the database serves. The same command gives every workspace [new event numbers](#event-numbers-after-a-restore), so run it after every restore, also if nobody was ever erased.

Back up the whole database. Include `contract_versions` with their build details, `builder` with the withdrawn images, `build_turns` with each owner's last turn and those of their workspaces, and `contract_grants` with one offer per version and recipient. The turn records and offers use the same sealing keys as the versions.

1. **Every day, and after each erasure**, run `guild erasures export --file <file>` and store the file apart from the database. The command replaces an older file only when the new list is whole. The list has one JSON object for each erasure, with ids and times. The last line has their number, a digest and the time. It has no names and no text, so it needs no protection beyond that of a log. Each list has every erasure that was ever made here, so you need only the newest. `guild_erasure_list_age_seconds` says how old it is. Guild knows only that the command wrote it, and not whether it is still where you store it.
2. **Stop every replica that uses the database which you replace**, and start none before step 7. A replica that runs would go on writing into a database that changes under it. Then **restore the database**, together with access to the key that wraps its data keys. If others use the cluster too, restore into a separate one, because a restore in place also sets their data back.
3. **Run `guild erasures apply --file <file>`** with the settings for the database and the keys. Without `--file`, it reads the list from the standard input. It refuses a list that was cut off or changed, that an older version of Guild wrote, or that is older than the backup, and then it has changed nothing. Otherwise it raises the event numbers of every workspace, repeats each erasure, and ends when all are done. If it stops halfway, run it again. Until every workspace has new numbers and each erasure has at least begun, no replica starts, and the message says what is missing. Running it twice does no harm.

   If the backup is newer than every list, as it can be after a restore to a point in time, write a list from the restored database with `guild erasures export` and apply that. Then erase again whoever was erased after the backup, because no list has them.

4. **Read what it printed.** `workspaces with raised event numbers:` has to be the number of all workspaces. With 0, the database is empty. If the person was the only owner in the backup, the member with the highest role becomes an owner, and the command names them. If a workspace has no active member left, it says so.
5. **Check image withdrawals on every restore.** Compare `guild builder list` with the saved list. Run `guild builder withdraw <image-id>` for each missing ID. Keep any additional withdrawals in the backup.
6. If you restored into a separate cluster, stop the replicas that still use the old one. Then let Guild use the new one, or copy Guild's database back with `mongodump` and `mongorestore --drop`.
7. Empty Valkey or change `GUILD_ENVIRONMENT`, so that nothing from before the restore stays there. Then start the replicas.
8. The database does not have what a product registered after the backup. If a product keeps its own list of runtimes, connections or agents, let it register them again.

[Practise a restore](practise-a-restore.md) goes through all of this with made-up people on your own machine. [Test a restore](deployment.md#test-a-restore) does it with a real backup, without harm to the live service.

**A restored database must not serve before the list was applied.** Guild cannot see that a database comes from a backup, so nothing stops you if you forget `apply`. [How long backups live](deployment.md#backups) is up to the database service. Keep the list of erasures for longer than that.

### Event numbers after a restore

Receivers remember which event had which number. A restored database does not know the last of them, and would give their numbers to other events. So `apply` raises the number of each workspace to the microseconds since 1970. That is above every number that the workspace ever gave out, also when the same backup is restored several times. The numbers stay in order, with one gap, and [a gap is normal](../spec/delivery.md#guarantees).

- A receiver goes on with the next event. It has nothing to do.
- A reader that comes back with a position from the lost time gets [`events_gone`](../spec/delivery.md#deleted-events), so it reads the current state again.
- A reader with a position from before the backup misses nothing and is told nothing.

The `offer` in `work_item.offered` goes on with the same numbers from then on. A receiver may pass over an offer whose number it knows, and after a restore it knows some that the database does not have. Without this, work that was on offer could wait until Guild has repeated the offer often enough.

The command uses the clock of the machine that it runs on, so check that this clock is right.

### Erasures that are not done

`guild_erasures_open` shows the erasures that are not done. Each replica looks for new ones every 5 seconds, and once a second while one is open. A replica that finds an error tries again after 10 seconds. An erasure looks at everything a second time after two minutes, because a transaction that began before it can still store something until then. If a work item has more than 2 MiB of records, [they go in parts](decisions/0008-erase-a-person.md), so an erasure needs little memory however much a person wrote. After a restart it goes on with what is left.

## Stop a workspace

For abuse, or for cost that nobody in the workspace ends. [The rules](../spec/security.md#stop-a-workspace) say what stops and what still works.

1. Find the id of the workspace. If you know a person in it, for example the one who pays for an agent, `findPersonRecords` lists the ids of all their workspaces. Its people see the id in the address of the web board.
2. Call `stopWorkspace` with a `reason`. **Every member of the workspace reads it, so name no person and no suspicion in it.** The same call with another reason replaces the text.
3. Runs end with their next heartbeat, and the last ones with their lease, at most 15 minutes later. `listStoppedWorkspaces` lists every workspace that is stopped, with the time and the reason.
4. Call `resumeWorkspace` when it is over. The queue is on offer again, and whoever has to answer something hears of it.

Both calls need a platform administrator who is signed in as a person. `listOperatorAudit` shows who did what.

**A stop holds only once every replica knows it.** A replica of a version without `stopWorkspace` goes on giving out work, and can drop the stop when it changes the workspace. So stop nothing while an update runs. Before you go back to such a version, end every stop, and disconnect the runtimes of a workspace that must stay quiet.

## Erase a person

1. Call `findPersonRecords` with the person's NyxID subject id. It lists each workspace, and `needs` says what to do there first.
2. With `removal`, ask an owner of the workspace to remove the person with `removeMember`. If the workspace belongs to this person and has several other owners, the call [names the next one](../spec/security.md#who-a-workspace-belongs-to). Someone who can still sign in can also leave by themselves. If no owner can sign in to NyxID any more, go on as with `new_owner`.
3. With `new_owner`, ask the people in the workspace who takes it over, and name that member in `new_owner`. They must be able to sign in to NyxID. If nobody there can, enable one of them in NyxID first.
4. With `whole_workspace`, nobody else is there. Set `erase_workspace` if all its work may go.
5. Call `createErasure` for each workspace, and wait until `getErasure` says `done`.
6. Call `findPersonRecords` again. The list is empty.

The person [stays out](../spec/security.md#erase-a-person) of a workspace of their organization until an admin adds them again, which is possible once the erasure is `done`.

Start no erasure while an update runs. A replica of an older version knows neither `new_owner` nor who has to stay out. If it lets the person in, their erasure waits and the log says so. Then remove them, and erase the new record too.

## Erase someone who is in no workspace

An erasure always belongs to a workspace. Someone can have records outside every workspace, for example a runtime that they created and never connected or an offer to copy a workflow. The step that erases records outside a workspace also removes these offers. `findPersonRecords` does not list them. To erase such a person, an administrator does this:

1. Create a workspace for this purpose, or use an earlier one, with `createWorkspace`.
2. Add the person with `putMember` and their NyxID subject id. Use a display name that says nothing about them.
3. Remove them with `removeMember`, and call `createErasure` for them there.
4. Wait until `getErasure` says `done`.

A backup from before step 2 does not know this erasure, so `guild erasures apply` cannot repeat it. Keep the request, apart from the database, until every backup from before it is gone. After a restore in that time, do the four steps again.

The same risk applies to someone who received an offer, later joined a workspace and was erased there. A backup from between the offer and the membership can restore the offer. Keep the request and repeat these steps after restoring such a backup.

## When Valkey is slow, down or empty

A command may take 100 ms, and a rate limit check 50 ms. After 5 failures in 10 seconds, the replica stops calling Valkey and tries once every 2 seconds until it answers. Rate limit checks have such a pause of their own. So late checks do not hold up wake-ups, and the other way round. The replica also makes a new connection, because an old one can go silent while Valkey is well. Each use then has a fallback.

| Use | Fallback | What people notice |
| --- | --- | --- |
| Rate limits | Each replica that lost Valkey enforces the limit divided by the configured highest number of replicas. Limiting never stops. The others go on with the shared count, so a caller who reaches both kinds can get up to the limit times one plus the share of replicas that lost it. This also happens for a single request when Valkey needs more than 50 ms for it. A caller can never get more than twice the limit, unless the burst is smaller than the number of replicas | Some callers get `rate_limited` early |
| Caches | Ask NyxID, with one question at a time for each key in a replica | Slower answers |
| Wake-ups | The replica that wrote also sends. The 15-second check continues | Nothing for push |
| Streams | Each replica looks for new events once a second. An older stream of a runtime closes within 15 seconds, because it looks by itself | Events arrive up to a second later, and some twice. Up to 5 seconds later while only the replica that stored them is without Valkey, and for a moment after Valkey returns |
| Background work | Every replica does everything, and looks four times a second. The MongoDB conditions above decide | More database load |

If Valkey is empty after a restart, caches fill again, shards are taken again and each rate limit allows one extra burst. After any reconnect, a replica checks MongoDB at once for events it may have missed.

## Readiness

`/healthz` says that the process runs. `/readyz` answers `200` with `ready` or `degraded`, or `503`.

- MongoDB does not answer, or the replica is stopping: `503`.
- The data keys are not loaded: `503`. This happens only at the start. The log has one plain reason, such as `the sign-in to the key service failed`. It never has the name of a key or the words of the provider. The replica tries again every second.
- NyxID refuses Guild's own client from the start, for example because of a wrong secret: `503`. The log has one error that names the two settings. The replica asks again every 5 seconds and becomes ready when they are right. Until then it does not count as a replica that runs, so if there is no other one, no run ends.
- NyxID refuses the client later: `200` with `degraded`, as when NyxID does not answer.
- NyxID does not answer: `200` with `degraded`.
- NyxID has not answered a new replica yet: `503`, for as long as it answers another one. So if new replicas do not reach NyxID, an update stops at the first one, and the old ones go on working. If nobody gets an answer, the new replica says `200` with `degraded` after 10 to 15 seconds. The line `NyxID does not answer` in its log says why.
- NyxID has not answered this replica for 30 seconds, and in the last 10 seconds it answered another one that takes calls: `503`, so the others take its calls. The log says once that `another replica reaches NyxID and this one does not`. The first answer from NyxID ends this, and then the log says `this replica takes new calls again`. Until then, every answer of this replica has `Connection: close`, so a caller that keeps its connections opens the next one, and that can lead to another replica. Runs go on. After a minute at most, the replica cannot check who reads a stream, so nothing arrives there any more. It ends such a stream within 15 seconds. The runtime [opens the next one](../spec/delivery.md#when-a-stream-ends), gets it from another replica and misses nothing.
- NyxID answers no replica, or only one replica runs: `200` with `degraded`, however long it lasts. So an outage of NyxID takes no replica away. If the last replica that reached NyxID stops, the others say `200` again about 10 seconds after its last answer.
- Many callers wait for the replica: `200`. A replica that has much to do still works, and the others could not take its callers as well.
- Valkey does not answer three questions in a row: `200` with `degraded`, also if NyxID does not answer this replica. Every replica loses Valkey at the same moment, so `503` would turn a slow service into none.
- At start, a replica waits up to 30 seconds for Valkey and then becomes ready as `degraded`. Wrong settings, such as a missing address, stop it at once.

## When someone reports a problem

**Ask for the `X-Request-Id`.** Every answer has one, and a failure also has it in its body as `request_id`. In a browser, the network view of the developer tools shows both. Search the log for the id:

- The line `request` has the operation, the status and how long it took.
- `a request failed` and `the database does not answer` have the same id, and the first one gives the reason.
- `listAudit` shows it for each change to members, agents, connections and limits, and for each such change that Guild refused.

Without an id, ask for the time, the workspace and the [`code`](../spec/reference/errors.md) of the failure. The `detail` beside it says in words what is wrong.

| What people say | What it can be | Where to look |
| --- | --- | --- |
| "Everybody is signed out" | NyxID refuses the tokens, for example because the [name of NyxID](deployment.md#the-name-of-nyxid-in-its-tokens), the audience or the list of clients does not fit any more | `guild_identity_checks_total` with `refused` rises. Compare the settings of both sides with [the NyxID guide](../spec/integrations/nyxid.md#as-the-identity-provider) |
| "I am signed out", and others are not | Their session in NyxID ended, someone disabled them there, or they took back their consent | NyxID. Guild asks it again after 30 seconds at the latest |
| "It says try again", with `identity_unavailable` | NyxID does not answer, or no longer knows Guild's client. No run ends meanwhile | `/readyz` says `degraded`. In the log, the line `NyxID does not answer` says in `why` which of the two it is, or what went wrong on the way: no address for its name, no connection, no secure connection, a lost connection, an answer that came too late or one with a wrong status. If `/readyz` says `ready`, look at `guild_limited_total` with `questions_to_nyxid` |
| "It says try again", with `unavailable` | Guild does not reach MongoDB, or has too much to do | `/readyz` answers 503 without MongoDB. If it does not, `guild_queue_seconds` shows how long callers [wait for a place](deployment.md#connections-to-mongodb). If only one caller gets it, `guild_limited_total` with `unread_answers` says that they leave [too many answers unread](deployment.md#limits) |
| "Too many requests" | A limit | `limit` in the answer names it, and [Limits](deployment.md#limits) says what it is for. If `detail` says that the address sent too many wrong sign-ins, and many people hear this, [`GUILD_ADDRESS_POSITION`](deployment.md#check-the-address-position) can be too small |
| "I cannot find my workspace" | They are no member, or not in its organization. Guild says `not_found` for everything that a caller may not see | `listMembers` as an admin of the workspace. For an organization, see if both clients in NyxID have the [setting for organizations](../spec/integrations/nyxid.md#organization-membership) |
| "My agent gets no work" | The work waits for something else, or the agent cannot start | `holds` in `getWorkItem` says what the work waits for. If it is `limit`, `used_up_limit` says [which one and whose](../spec/coordination.md#limits). `listAgents` with `may_start_for` names in `obstacles` [what is in the way of the agent](../spec/coordination.md#who-may-start-an-agent) |
| "My agent is offline" | Nobody has the stream of its runtime open, or the receiver takes no pushes. If it has a key of its own, nothing comes with that either | `listConnections` shows if delivery is `suspended`. For pushes, look for `a push was not accepted` in the log. After a repair, call `resumeConnection` |
| "The agent worked, and then someone else got the work" | No heartbeat arrived in time, so the lease ended | `listWorkItemHistory` shows `lease_expired`. `guild_requests_total` for `heartbeatRun` shows if Guild refused heartbeats. If not, look at the machine of the agent |
| "Something is missing", or "it was there yesterday" | Someone archived or erased it. Guild deletes only [three kinds of data](#what-is-deleted-by-age) by their age | `listAudit` says who did it. A platform administrator sees erasures with `listErasures` |

## Metrics

`guild serve` offers them at `/metrics` on a port of their own. None has a workspace, an agent or a person as a label.

| Metric | Shows |
| --- | --- |
| `guild_requests_total`, by operation and status, and `guild_request_seconds`, by operation | Traffic, failures and speed. Status 429 counts the refusals of the rate limit |
| `guild_queue_seconds` | How long callers wait until the replica has room for them. [Connections to MongoDB](deployment.md#connections-to-mongodb) says what to do when it rises |
| `guild_valkey_up` | Whether this replica is using Valkey. Late rate limit checks alone do not change it |
| `guild_valkey_errors_total` | Calls to Valkey that failed |
| `guild_limited_total`, by limit | Which limit on requests, open streams, wrong agent keys, wrong sign-ins on the web board or [open questions to NyxID](deployment.md#limits) refuses how often. `unread_answers` and `all_unread_answers` are for [answers that nobody has read yet](deployment.md#limits), of one caller and of everyone. `reader_takes_nothing` counts the connections that ended because of it |
| `guild_valkey_fallback_total`, by use | How often a rate limit was checked without Valkey. If it keeps rising while `guild_valkey_up` is 1, the replica has too little processor time or the way to Valkey takes too long |
| `guild_cache_requests_total`, by cache and result | Hits and misses of remembered sign-ins |
| `guild_identity_checks_total`, by result | Questions about tokens. `silent` means that NyxID did not answer, or that it no longer knows Guild's client. The log says which |
| `guild_membership_questions_total`, by result | Questions about who belongs to an organization. `unapproved` means that NyxID does not allow them to Guild's client |
| `guild_board_sign_ins_total`, by result | Sign-ins on the web board. `refused` rises when the settings of its NyxID client are wrong |
| `guild_identity_events_unknown_total` | Events from NyxID of a kind that this version does not know. Each one clears everything, so update Guild when it rises |
| `guild_identity_clear_seconds` | How long a clear took from the order to this replica |
| `guild_key_service_calls_total`, by call and result | Calls to the cloud key service |
| `guild_older_keys_needed` | 1 while a stored value or data key needs a key other than the current one |
| `guild_shards_held` | How background work is split |
| `guild_commit_to_send_seconds` | The [delivery target](../spec/delivery.md#how-fast) for pushes. Only the first attempt of a batch counts |
| `guild_pushes_total`, by result | Attempts to push. `refused` means that the receiver answered with something other than 2xx, and `no_answer` that it did not answer in 10 seconds or could not be reached. For each of them the log says `a push was not accepted`, with the ids of the workspace and the runtime |
| `guild_commit_to_stream_seconds` | The same for streams. Events from before a stream opened count too, so look at it together with reconnects |
| `guild_open_streams` | Open streams on this replica. It takes no more than `GUILD_MAX_STREAMS` |
| `guild_unread_bytes` | Answers on this replica that their readers have not taken yet. It is near 0 almost always. Over `GUILD_MAX_UNREAD_MIB`, the replica refuses new requests |
| `guild_events_deleted_total` | Events that were deleted because of their age |
| `guild_connections_holding_events` | Connected runtimes that keep events from being deleted, in this replica's share of the workspaces at its last look |
| `guild_erasures_open` | Erasures that are not done, in all workspaces |
| `guild_erasure_list_age_seconds` | How long ago `guild erasures export` last wrote [the whole list](#restore-a-backup). Before the first one, it counts from the first start |

### Alerts

[`alerts.yaml`](alerts.yaml) has them ready as rules for Prometheus. Many other services read the same format. Each installation needs a `job` label of its own, and the metrics have to be read every 30 seconds or more often. The limits are first values, so adjust them after two weeks of real use.

Two things need alerts that no metric of Guild can give:

- **From outside.** `<url>/readyz` is not 200 for 2 minutes. Let a service ask that does not run beside Guild. It still works when everything around Guild is gone.
- **Around Guild.** A replica restarts or runs out of memory, or the disk of MongoDB is 75 % full. The service that runs them has these numbers. With a cloud key, [Protect the key](deployment.md#protect-the-key) has one more.

| Alert | What it means | What to do |
| --- | --- | --- |
| `GuildGivesNoNumbers` | No replica runs, or nothing reads the metrics | Call `<url>/readyz`. If it answers, look at what reads port 9090 |
| `GuildFailsRequests` | More than 1 of 100 requests get a 5xx. `/healthz` and `/readyz` do not count | In the log, the lines with `request` have the operation, the status and the `request_id`. `the database does not answer` and `a request failed` give a reason |
| `GuildHearsNothingFromNyxID` | Nobody new can sign in, and [no run ends](#when-nyxid-or-valkey-is-down). Or only one replica does not reach NyxID, and [the others take its calls](#readiness) | The log says if NyxID refuses Guild's own client. If it does not, look at NyxID and the way to it. If the log has `another replica reaches NyxID and this one does not`, look at the network of that replica, or replace it |
| `GuildRefusesSignIns` | For 5 minutes, NyxID refused more tokens than it accepted, and more than 10 a minute | If everybody is affected, compare the settings of both sides with [the NyxID guide](../spec/integrations/nyxid.md#as-the-identity-provider). If not, a program keeps using a token that has ended |
| `GuildWithoutValkey` | Guild works on, and [asks MongoDB and NyxID more often](#when-valkey-is-slow-down-or-empty) | Look at Valkey and the way to it |
| `GuildSharesDoNotAddUp` | The replicas together do not hold the 64 shares of the background work once each. A replica is cut off from Valkey or hangs, or nobody reads its metrics. The work goes on | Compare `guild_shards_held` and `guild_valkey_up` of the replicas. Each one that runs has to be there |
| `GuildCallersWait` | The replicas have too little room | [Connections to MongoDB](deployment.md#connections-to-mongodb) |
| `GuildPushesLate` | Events leave more than a second late, which misses the [target](../spec/delivery.md#how-fast) | Look at the processor time of the replicas and at the speed of MongoDB |
| `GuildPushesNotAccepted` | A receiver has not taken its events for an hour. No event is lost | Find `a push was not accepted` in the log and tell whoever runs that runtime. After 24 hours Guild [suspends the connection](../spec/delivery.md#push) and tells the admins of the workspace. **Then the alert ends, although nothing is repaired** |
| `GuildBoardRefusesSignIns` | People cannot sign in on the web board | Check the board's client in NyxID, its secret and its addresses. The log has the reason |
| `GuildRefusesEventsOfNyxID` | An event did not have the right signature. Guild then hears of a change in NyxID up to 30 seconds late | Compare `GUILD_NYXID_EVENT_SECRET` with the secret in NyxID. A stranger who tries the address raises it too |
| `GuildKeyServiceFails` | A call to the cloud key service failed. Running replicas go on, and a new one may not start | Look at the key, the permissions of Guild's identity and the state of the service |
| `GuildErasureStaysOpen` | An erasure is not done after an hour | Find it with `listErasures`. If the person is a member again, the log says that it waits for that |
| `GuildErasureListIsOld` | `guild erasures export` has not ended well for more than 26 hours. After a restore from a backup, people who were erased since the last list would come back | Look at what runs the command every day, and run it by hand. After a restore it is normal until the next list |
| `GuildKeepsOldEvents` | A runtime has not taken its events for so long that they cannot be deleted after a year | The log names the runtime. Its owner repairs or disconnects it |
