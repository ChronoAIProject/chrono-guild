# Deploying Guild

This page is for whoever runs Guild. [Running Guild](operations.md) explains how it behaves and what to watch.

## The image

```sh
docker build --platform linux/amd64 --build-arg GUILD_COMMIT="$(git rev-parse HEAD)" -t chrono-guild:local .
```

The image holds one program and starts `guild serve`. It runs as user and group 65532, needs no writable disk and no added rights. It is built without the mock, so no setting can turn on the development sign-in. `scripts/image.sh` builds it and checks all of this.

Run the same image two times or more. Every replica does the same job, and none needs a fixed name or a disk.

## Deploying from GitHub Actions

Forks run checks only. To publish your own builds, use an independent repository. Change the repository and image names in both workflows and [release.py](../.github/scripts/release.py), and the source label in the Dockerfile. Allow Actions to publish to GHCR and make the package public.

Restrict the `staging` environment to the `main` branch. Restrict `production` to protected `v*` tags and require reviewers. Give each environment its own account with the `proxy` scope and three environment secrets, never repository secrets.

- `GUILD_DEPLOY_CLIENT_ID` and `GUILD_DEPLOY_CLIENT_SECRET` are the account's client credentials.
- `GUILD_DEPLOY_TARGET` is one line of JSON. Use the full apps collection URL through the proxy and the public base URL, both HTTPS without credentials, query or fragment.

```json
{"apps_url":"<apps collection URL>","org_id":"<organization>","app":"<app>","service":"<service>","public_url":"<public base URL>"}
```

Set the first Guild image by hand in the deployment platform. Automation replaces only a pinned image from this repository, and writes only attested ones.

A push to `main` that changes more than documentation publishes `main-<12 hex digits>` after CI passes. Staging applies its digest and checks the running commit, readiness, contract version and unauthenticated `/v1/me`. A failed update restores and checks the previous verified Guild digest.

**To release to production:**

1. Choose a commit of `main` whose whole `ci` run was successful, including its `staging sha256:…` job. Keep that run available, because the release takes the image digest from it.
2. Push the tag `v` and the version in the `openapi.json` of that commit, such as `v1.0.0`. The service and the contract have [one number](../spec/versioning.md#one-version-number).
3. Approve the `production` job of the Release workflow. It checks that the tag names this version. It checks the staging job and the image again, refuses a commit older than the one that runs, and then makes the same checks as staging.

**To rehearse a release**, start the Release workflow by hand on a `v` tag and approve it. A draft tag will do:

```sh
gh workflow run release.yml --ref <tag>
```

- **A run by hand is always a rehearsal.** It has no input that turns it into a release. The names of the run and of the job say so before you approve.
- **It makes every check of a release up to the change**, with the account and the target of production, and changes nothing. It leaves out the change itself and the way back. Staging makes the change with the same script after each push to `main`.
- **It fails if a check fails or a secret is missing**, and says which.
- **It does not hold up a release**, even while it waits for approval.
- **The tag must have this version of the workflow.** Those up to `v1.0.0-draft.5` are too old.

**Turn production on** once its environment has the three secrets. Set the variable `GUILD_PRODUCTION` of the repository to `on`. It has to be a variable of the repository and not of the environment. Until then, a tag asks for no approval and deploys nothing.

**What each tag brings, also without production.** The Downloads workflow builds [the mock](kit.md#get-the-mock-without-rust) and [the runner](runner.md#get-the-runner), signs them and publishes them. A draft becomes a prerelease. Then it gives the image of the commit the version as a second name, such as `ghcr.io/chronoaiproject/chrono-guild:1.0.0`. It waits for no approval, and a rejected release takes nothing back. The tag must be the version of its commit. To try the build before you push the tag, start that workflow by hand. It then publishes nothing.

**If production is approved much later:**

- The approval takes the image of the tag, even if `main` has moved on. It refuses if production already runs a newer commit.
- A job waits for at most 30 days, and a run can be started again only in the first 30 days. After that, release the next version, such as `v1.0.1`, or install this one by hand as below. The old tag stays as it is.

**If the tag is older than your production,** you need no other tag. Set the image of that version by hand as [the first one](#deploying-from-github-actions), with the digest of `ghcr.io/chronoaiproject/chrono-guild:1.0.0` for `v1.0.0`. Then start the Release workflow by hand on the tag and approve it. It is a rehearsal, so it changes nothing, but it finds this image there and makes the same checks as after a release. Turn production on for the next version. Its tag then brings the image.

Staging and production wait in groups of their own, so a release that waits for approval does not hold up staging. It does hold up later releases. Reject it if you no longer want it. An environment without any of the three secrets does nothing.

To roll back by hand, first look in the [changelog](../CHANGELOG.md) how far you can go back from the version that runs, and what to do before. Then pause deployments and wait for active updates to finish. In the deployment platform set only the service image to `ghcr.io/chronoaiproject/chrono-guild@sha256:<digest>` from a known good staging job. Check that `/readyz` reports `ready` and [`X-Guild-Version`](../spec/http.md#headers) matches that commit three times in a row. Check that `/v1/me` without a token returns 401. Land a revert or fix on `main` before resuming.

## What must exist first

- **MongoDB 8.0 or later** as a replica set, with a user that has `readWrite` on Guild's own database. Guild makes its collections and indexes at the start. Guild works with the default of 60 for `transactionLifetimeLimitSeconds`. After a crash of a replica, MongoDB keeps what that replica was writing locked for up to one and a half times this long. Changes in the same workspace then get `503` and work when they are repeated. Other workspaces go on. A lower limit makes this wait shorter. It holds for the whole cluster, so leave it alone if other services use the cluster.
- **Valkey 8.0** with TLS, a user name and password, one shard and cluster mode off. The memory policy is `volatile-lru`. It needs no disk.
- **NyxID 0.81.0 or later.** An older one does not know the scope `org_memberships:read`, so nobody could sign in on the web board. It also cannot tell Guild which agent calls, or who belongs to an organization.
- **In NyxID**, a service for Guild, and a confidential client with which Guild asks about tokens. Each program that signs people in, such as a web board, needs a client of its own. For [agents that sign in with their own key](../spec/integrations/nyxid.md#claims-that-keep-an-agent-itself), list Guild's confidential client in the service's `introspection_client_ids`, and the clients that sign people in in its `developer_app_ids`. [The NyxID guide](../spec/integrations/nyxid.md#as-the-identity-provider) has the steps.
- **For the web board**, a NyxID client of its own. It allows the authorization code flow only, the scopes `openid`, `profile` and `org_memberships:read`, and the redirect address `https://<board>/auth/callback`. It can be a public client, because Guild uses PKCE.
  - **Add `org_memberships:read` to an existing client before you deploy a version that asks for it.** NyxID refuses a sign-in that asks for a scope which the client may not have, so without it nobody can sign in on the board.
  - **Turn on the same [setting for organizations](../spec/integrations/nyxid.md#organization-membership)** for this client as for the confidential one. Without it, NyxID names no organization and can leave some out.
  - Whoever signed in before the scope was there sees their organizations after they sign out and in again.
- **Outgoing HTTPS** to NyxID and to the addresses that receive pushes.

## Settings

All settings are environment variables. Guild stops at once with a message if a required one is missing or wrong. A change needs a restart.

### Secrets

| Name | Required | Value |
| --- | --- | --- |
| `GUILD_MONGODB_URL` | Yes | The connection string, with the user, the password and the database name in its path. `maxPoolSize` in it sets [how many connections](#connections-to-mongodb) a replica opens |
| `GUILD_VALKEY_PASSWORD` | If Valkey asks for one | |
| `GUILD_MASTER_KEYS` | With the `local` key provider, and until another one has taken over | `<version>:<32 random bytes in Base64>`. Make the bytes with `openssl rand -base64 32`. Losing them means a new signing secret for every runtime |
| `GUILD_NYXID_CLIENT_SECRET` | Yes | The secret of the confidential client |
| `GUILD_BOARD_CLIENT_SECRET` | If the client of the web board is a confidential one | Its secret |
| `GUILD_NYXID_EVENT_SECRET` | No | Signs the events that NyxID sends. Without it, Guild accepts none and relies on its time limits |

### Everything else

| Name | Required | Value |
| --- | --- | --- |
| `GUILD_VALKEY_URL` | Yes | `rediss://<host>:<port>` |
| `GUILD_VALKEY_USER` | No | The user name |
| `GUILD_VALKEY_CA` | With a private certificate authority | Its certificate, as PEM text or as the path of a file. It can hold several, so that you can [change the authority](#the-certificate-authority-of-valkey) |
| `GUILD_ENVIRONMENT` | Yes, in practice | A short name that is part of every key in Valkey. The default is `development` |
| `GUILD_KEY_PROVIDER` | No | `local`, which is the default, or `gcp-kms`. [Encryption at rest](operations.md#encryption-at-rest) explains both |
| `GUILD_KMS_KEY` | With `gcp-kms` | `projects/<project>/locations/<location>/keyRings/<ring>/cryptoKeys/<key>`, a symmetric key |
| `GUILD_KMS_KEY_PREVIOUS` | While one key replaces another | The other key, which then only opens |
| `GUILD_KEY_TAKE_OVER` | For one step of a change | `true` lets the current key take over |
| `GUILD_KMS_ENDPOINT` | No | Another address of the key service |
| `GUILD_NYXID_URL` | Yes | Where NyxID answers, over HTTPS |
| `GUILD_NYXID_ISSUER` | No | `iss` of NyxID's tokens. The default is `GUILD_NYXID_URL`. If your NyxID has [several names](#the-name-of-nyxid-in-its-tokens), separate them by commas |
| `GUILD_NYXID_AUDIENCE` | No | `aud` of NyxID's access tokens, also separated by commas. The default is every issuer |
| `GUILD_NYXID_SERVICE_ID` | Yes | The id of Guild's service in NyxID |
| `GUILD_NYXID_ASSERTION_AUDIENCE` | Yes | `aud` of the assertion that NyxID's proxy adds, as set for Guild's service. It must differ from `GUILD_NYXID_SERVICE_ID` |
| `GUILD_NYXID_CLIENT_ID` | Yes | The id of the confidential client |
| `GUILD_NYXID_CLIENTS` | To let people sign in | Ids of the clients whose access tokens count, separated by commas. Include the [client of the runner](#let-people-run-agents-on-their-own-machines) |
| `GUILD_NYXID_PEOPLE_CLIENTS` | To let people make changes | Those of them that sign people in to a product with pages. They must allow the authorization code flow only, and the product keeps to [the rules for a person's token](../spec/security.md#what-proves-that-a-person-is-there) |
| `GUILD_NYXID_REQUEST_CLIENTS` | No | Clients in `GUILD_NYXID_CLIENTS` for which NyxID confirms [one exact request approved on a page](../spec/security.md#one-request-approved-on-a-page). Empty by default. The list for answers gives no such permission. Set this only when every replica and the approval page are ready |
| `GUILD_NYXID_CONFIRMING_CLIENTS` | No | Those of the clients for which NyxID signs [a single answer that a person confirmed elsewhere](../spec/security.md#an-answer-confirmed-elsewhere), such as in a private chat. Without it, no such answer counts. List a client only if NyxID itself sees the confirmation |
| `GUILD_NYXID_SERVICE_ACCOUNTS` | For products | Ids of the service accounts whose tokens count, separated by commas |
| `GUILD_NYXID_DIRECTORY_ACCOUNTS` | No | Those of the service accounts that may ask in which workspaces a named person can work, such as the one of NyxID. [Security](../spec/security.md#find-a-persons-workspaces) has the rules |
| `GUILD_NYXID_SPEND_REPORTERS` | No | Those of the service accounts that may report what the runs of others cost. Each works only for connections that name it. [Security](../spec/security.md#who-reports-what-work-cost) has the rules |
| `GUILD_NYXID_RUNTIME_APPS` | No | App ids that may act as runtimes when the signed identity names the app. Separate them by commas. The list is empty by default and independent of `GUILD_NYXID_CLIENTS` |
| `GUILD_NYXID_OPERATOR_ROLE` | No | The NyxID role of a platform administrator. Without it there is none, and nobody can register a public runtime |
| `GUILD_BOARD_URL` | For the web board | Where people open it, such as `https://guild.example`. It must lead to this service, with no path. Without it, Guild serves the API only |
| `GUILD_BOARD_CLIENT_ID` | With `GUILD_BOARD_URL` | The client of the web board. `GUILD_NYXID_CLIENTS` and `GUILD_NYXID_PEOPLE_CLIENTS` must name it too |
| `GUILD_BOARD_FILES` | No | The folder with the built pages. The image sets it |
| `GUILD_SEAL_TEXT` | For one step of an update | `true` lets Guild seal work, messages and names in a database from before it could. [Seal the text of work](#seal-the-text-of-work) has the steps |
| `GUILD_CONTRACTS` | No | Off by default, including in the mock. Enable [contracts](../spec/contracts.md) only after every replica supports runs. Finish or cancel all runs before disabling contracts or rolling back |
| `GUILD_CONTRACT_BUILDS` | No | Off by default. Requires `GUILD_CONTRACTS`. Enable the [workflow builder](#workflow-builder) after upgrading every reader |
| `GUILD_BUILDER_URL` | With builds | HTTPS origin including the port, normally 8443. Omit the path, credentials, query and fragment |
| `GUILD_BUILDER_CA` | With builds | File with the dedicated PEM authority certificates for both sides |
| `GUILD_BUILDER_CERT` | With builds | File with Guild's PEM client certificate followed by intermediates |
| `GUILD_BUILDER_KEY` | With builds | File with the matching PEM private key. Make it readable only by Guild |
| `GUILD_REVIEWED_CONTRACTS` | No | Off by default, including in the mock. With `GUILD_CONTRACTS` on, upgrade every server and runner first, then set this to `true` on every server. This enables the [version 2 workflow](contracts/chrono-harness-engineering.md) and other outlines with `reviewed`. Turn it off again to hide them from the catalog and refuse new versions and starts. Keep contracts enabled until all such runs finish or are canceled. [Before rolling back](../CHANGELOG.md#120), restore earlier approvals or revoke them. |
| `GUILD_WORK_STATS` | No | [Work reports](#work-reports) are off until you set this to `true`. The mock defaults to `true` |
| `GUILD_MAX_REPLICAS` | No | The most replicas that ever run. The default is 3. A replica that loses Valkey allows its share of the rate limit |
| `GUILD_ADDRESS_POSITION` | No | Where the address of a caller stands in `X-Forwarded-For`, counted from the end. Without it, Guild does not limit [wrong agent keys and wrong sign-ins on the web board](#limits) |
| `GUILD_STOP_DELAY_SECONDS` | No | Seconds from `SIGTERM` until a replica closes its streams and hands over background work, from 0 to 8. At 0 it stops taking requests at once. The default is 5, or 0 in the mock. See [Start, stop and update](#start-stop-and-update) |
| `GUILD_MONGODB_DATABASE` | No | The database, if the connection string does not name it |
| `GUILD_LISTEN`, `GUILD_METRICS_LISTEN` | No | The defaults are `0.0.0.0:8080` and `0.0.0.0:9090` |
| `GUILD_LOG` | No | The log level. The default is `info`. Logs go to standard output as one JSON object per line, with the text in `message`. Successful health and readiness checks appear only at `debug` |

Upgrade every replica to a version that reads [workflow build records and offers](../spec/contracts.md#after-submission) before enabling builds anywhere. Finish any key change before the upgrade. Start no key change until every replica can read build turns and offers. An older server can report sealing complete without checking those records. Older writers can drop the image ID on a rewrite. If it is missing, publish the files again and approve the new build. Guild rebuilds the search fields for earlier saves. Any enabled replica can take submissions saved on any other replica. Sharing remains unavailable.

To return to the reader version, disable builds everywhere and finish or cancel runs of authored versions. The reader still enforces [image withdrawals](operations.md#withdraw-a-builder-image). Go back further only if no authored builds, build turns or offers remain. Finish or cancel all contract runs and turn off `GUILD_CONTRACTS` on every replica first.

To package a built-in contract, copy the builder’s four files to `contracts/built-in/<key>/{outline.json,contract.rs,contract.wasm,version.json}` and rebuild the service. Use 1 to 64 lowercase ASCII letters, digits, hyphens or underscores for the key. The build checks the files against the record. Keep the same catalog on every replica. A workspace copies the module when it adopts the version, so updating the catalog leaves existing runs on their original module. Each call has a limit of 25 million fuel units.

### Let people run agents on their own machines

`guild-runner sign-in` signs a person in with a client of its own. Register it in NyxID once for each installation of Guild:

- a public client, so without a secret, with the authorization code flow and PKCE
- the redirect address `http://127.0.0.1/callback`. NyxID accepts it with every port, and the runner takes a free one
- the scopes `openid`, `profile` and `offline_access`

Put its id in `GUILD_NYXID_CLIENTS` and never in `GUILD_NYXID_PEOPLE_CLIENTS`. The runner renews its sign-in when nobody is there, so its token must not prove that a person is. Then tell people the address of Guild, the address of NyxID and this id. [The guide of the runner](runner.md#run-it-as-yourself) starts with these three.

If the runner uses the NyxID proxy as its address for Guild, also put its client id in `GUILD_NYXID_RUNTIME_APPS`. A runner that calls Guild directly needs no entry there.

### Choose which apps may run agents

To include the [app id in signed identities](../spec/integrations/nyxid.md#access-for-an-app), follow these steps in order.

1. Set `GUILD_NYXID_RUNTIME_APPS` on every Guild replica. Include the client id of each product that needs to act as a runtime through the proxy. The list starts empty.
2. Upgrade every identity provider server to a version that supports `identity_include_client`.
3. Turn on `identity_include_principal` and then `identity_include_client` for Guild's service. Both are off by default. `identity_include_client` has no effect while `identity_include_principal` is off.

Check that every identity provider server sends `client_id` in the assertion for a person using an app. Once both sides are live, an unlisted product stops acting as a runtime through the proxy. A listed app still needs the runtime's principal and the right connection scopes. The list has no effect on requests that name no app.

At startup each replica logs how many distinct apps it lists. When it refuses an app as a runtime, it logs the app id and the operation with `GUILD_NYXID_RUNTIME_APPS`. A signed-in admin can still seek or resume delivery on the same request.

## Limits

Guild refuses a request that goes over one of these limits, with `429`, the name of the limit and the time to wait. The defaults fit a small deployment. Each limit has a number of requests a second and a number that may come at once.

| Limit | Names | Defaults |
| --- | --- | --- |
| One caller in one workspace | `GUILD_RATE_PER_SECOND`, `GUILD_RATE_BURST` | 50 and 200 |
| One person over all workspaces, together with their agent keys | `GUILD_PERSON_RATE_PER_SECOND`, `GUILD_PERSON_RATE_BURST` | 100 and 400 |
| One of the `GUILD_NYXID_SERVICE_ACCOUNTS` over all workspaces | `GUILD_PRODUCT_RATE_PER_SECOND`, `GUILD_PRODUCT_RATE_BURST` | 1000 and 2000 |
| Everyone together | `GUILD_TOTAL_RATE_PER_SECOND`, `GUILD_TOTAL_RATE_BURST` | 2000 and 4000 |

- **A request counts before Guild asks NyxID about it**, and also if NyxID then refuses the sign-in. So whoever is over a limit costs NyxID nothing. A refused token or agent key stays refused for 30 seconds on the replica that asked. During that time its requests cause no question and use up nobody's limit.
- **A product has a limit of its own**, because one service account acts for many people.
- **The total never stops a running worker.** Reports about a run, such as `heartbeatRun` and `submitRun`, do not count toward it. Otherwise a rush of others could end good runs. `streamRuntimeEvents`, `acknowledgeEvents` and `confirmStream` do not count either, so runtimes still hear their events.
- **One address may send each replica 60 agent keys that NyxID does not accept**, and then one a second. A replica keeps the addresses only in its memory, so with two replicas it is 120 keys and then two a second. NyxID has to be asked about each key that a replica does not know, so this protects NyxID. Keys that count take no room, and people with a token never wait. After too many wrong keys, an agent at that address whose key is new to the replica waits too. The same numbers hold, apart from these, for people who come back from NyxID to the web board with a sign-in that does not count.
  Guild can only do this if `GUILD_ADDRESS_POSITION` says where the address of the caller is. It is 0 if callers reach Guild without a proxy. Otherwise count the addresses in `X-Forwarded-For` from the end up to the caller's. One proxy that adds the address of its caller makes it 1. Some load balancers also add their own address, and then it is 2. With a content delivery network in front of such a load balancer, it is 3. With a number that is too small, callers share the room of a proxy. With one that is too large, a caller can choose their address. They also can if they can go around one of the proxies.
- **One person can have 8 questions to NyxID open at once on each replica.** Guild asks NyxID before every change that a person makes, and about each sign-in that it does not remember. One more request of the same person waits for up to 5 seconds and then gets `503` with `Retry-After`. A replica has 32 places for questions about people, so one person always leaves room for others. If several people take all of them, the next one gets the same answer after 2 seconds. The agent keys of one owner have 8 places too, out of another 32, and take none from the owner. An agent key that is new to the replica has 8 for itself.
  The service accounts in `GUILD_NYXID_SERVICE_ACCOUNTS` have no such limit, and neither have the questions that Guild asks in its own name, such as who belongs to an organization. No setting changes these numbers. `guild_limited_total` counts the refusals as `questions_to_nyxid`.
- **Set the total by what your database can take.** The default was not measured on real infrastructure. `guild_limited_total` shows which limit refuses how often.

Open streams have a limit too, because each one takes memory of its replica. One person can have 100 on each replica, together with their agent keys. Each agent key of a service account in `GUILD_NYXID_SERVICE_ACCOUNTS` has 100 of its own. All callers together have the limit below. Over it, whoever opens a stream gets `503` with `Retry-After`, and another replica may have room. All other requests go on. The last tenth is for the streams of runtimes, so that open pages cannot keep an agent from its events.

| Limit | Name | Default |
| --- | --- | --- |
| Open streams of everyone on one replica | `GUILD_MAX_STREAMS` | 5000 |

If `guild_open_streams` comes near this number, run one more replica. A higher number needs [more memory](#resources).

An answer stays in the memory of its replica until its reader has taken it, so what nobody has read yet has a limit too. One person can leave an eighth of the number below on each replica, together with their agent keys. A service account in `GUILD_NYXID_SERVICE_ACCOUNTS` can leave half of it, and each of its agent keys an eighth. When there is no room for another large answer, the next request of the same caller gets `503` with `Retry-After` before Guild does its work, and all others go on. One answer alone always fits. An event stream stays open and waits until there is room. These always go on:

- Health checks, heartbeats, and what the readers of streams acknowledge.
- Signed calls, such as those of NyxID and of webhooks.
- What a platform administrator changes, and every request whose answer has no body, for example to remove a member.

The reports of a run, such as `submitRun`, have as much room again. So a worker can hand in its result while everything else waits.

| Limit | Name | Default |
| --- | --- | --- |
| Answers of everyone on one replica that nobody has read yet, in MiB | `GUILD_MAX_UNREAD_MIB` | 64 |

A connection ends when its reader takes nothing for 5 minutes while something waits for it. A slow reader that keeps reading gets everything, and a stream on which nothing happens stays open. No setting changes this time. If a proxy stands in front of Guild, it is the reader.

The next limits are on what people keep and use. A refusal is `409 limit_reached` and names the limit.

| Limit | Name | Default |
| --- | --- | --- |
| Active workspaces that one person owns | `GUILD_MAX_WORKSPACES_PER_PERSON` | 20 |
| Active workspaces that one organization owns | `GUILD_MAX_WORKSPACES_PER_ORGANIZATION` | 100 |
| Active private runtimes that one person owns | `GUILD_MAX_RUNTIMES_PER_PERSON` | 50 |
| Agents of one workspace that are not archived | `GUILD_MAX_AGENTS_PER_WORKSPACE` | 1000 |
| Members of one workspace | `GUILD_MAX_MEMBERS_PER_WORKSPACE` | 1000 |
| Active departments of one workspace | `GUILD_MAX_DEPARTMENTS_PER_WORKSPACE` | 200 |
| Active projects of one workspace | `GUILD_MAX_PROJECTS_PER_WORKSPACE` | 1000 |
| Queued work items of one workspace, before new work without a parent is refused | `GUILD_MAX_QUEUED_WORK_ITEMS` | 5000 |
| Runs of one workspace in 24 hours | `GUILD_MAX_RUNS_PER_DAY` | 5000 |
| Reported spend of one workspace in 24 hours, in whole units of its `spend_unit` | `GUILD_MAX_SPEND_PER_DAY` | 1000 |

- **What is there already stays.** Whoever has more than the limit keeps everything and only cannot add more. Archiving one, or removing a member, makes room for another.
- **An organization with more people than `GUILD_MAX_MEMBERS_PER_WORKSPACE`** can fill a workspace that is open to all of them. Raise the limit, or set such a workspace to `invite_only`.
- **The two limits for a day stand above the workspace's own.** Nobody in the workspace can raise them or go on past them. [Coordination](../spec/coordination.md#limits) says what happens when one is used up.
- **After you raise a limit for a day**, work that is held goes on within 10 minutes. A change to the limits of the workspace makes Guild look at once.
- **`guild mock` has none of the limits per person, organization or workspace** unless you set one, because one test person often stands for many.

## Connections to MongoDB

A replica opens at most 24 connections for its work, and two more that watch the server. `maxPoolSize` in the connection string sets another number than 24. Give the database room for 26 connections times the replicas that run at the same time, and count one more replica for an update. For example, three replicas need room for 104. The other members of the replica set see only the two that watch.

**Callers wait for a place.** Three quarters of the connections are for callers, one for each. The other callers wait before they have read or locked anything, first come, first served. A caller that has no place after 10 seconds gets `503` with `Retry-After`. So a crowd makes answers slower, and does not make the replica do less. These do not wait with the others:

- Heartbeats have two places of their own. A crowd does not cost a worker its run.
- Event streams, and what their readers acknowledge, have places of their own, six with 24 connections. An agent hears about its work also while a crowd waits.
- `/readyz` stays at `200`. A replica that has much to do still works, and the others could not take its callers as well.
- Pushes, and work that is due, such as an ended lease, go on.

**If callers wait**, `guild_queue_seconds` rises. Look at what is used up first:

- The primary has little processor time left: more connections or replicas make it worse. Give the database more of it.
- The replica uses its whole processor limit: add a replica.
- Neither: answers of the database take long, for example because it is far away. Raise `maxPoolSize`.

**Do not go below 10.** With less, callers wait although nothing is used up.

## Ports and health

| Port | Path | Use |
| --- | --- | --- |
| 8080 | `/v1/…` | The API. Put TLS in front of it |
| 8080 | `/`, `/auth/…` | The web board, if it is on. Everything that is no other path here is a page of it |
| 8080 | `/healthz` | Liveness. It answers `204` while the program runs |
| 8080 | `/readyz` | Readiness. It answers `503` when MongoDB does not answer, when the replica is stopping, and at the start until the data keys are loaded and NyxID has said that it knows Guild's client. It stays at `503` if NyxID refuses that client. If NyxID does not answer, a new replica [waits](operations.md#readiness) for as long as another one gets answers. It also answers `503` when NyxID has not answered this replica for 30 seconds [and answers another one](operations.md#readiness) |
| 9090 | `/metrics` | Prometheus. Keep it off the public network |

An event stream is one long response. Many load balancers end every response after some time, often a few minutes. The runtime then opens its stream again and misses nothing. Let responses take an hour if you can, so that this is rare.

A start can take 30 seconds when Valkey does not answer, so give the start that long before a liveness check counts. Use `/healthz` if the platform has only one path. It still answers `204` during a stop, so such a platform can send requests to a stopping replica until that one ends.

## Resources

| | Request | Limit |
| --- | --- | --- |
| Memory | 256 MiB | 512 MiB |
| Processor | 0.1 core | 1 core |

A replica that serves many runtimes uses up to about 250 MiB, and each open stream adds about 40 KB. So the 5,000 streams that a replica takes by default fit into 512 MiB. Add 40 MiB to the limit for each further 1,000 in `GUILD_MAX_STREAMS`, and as much as you add to `GUILD_MAX_UNREAD_MIB`. At 100 writes a second a replica used a third of a core. All of this was measured on a laptop. Large workspaces and long lists of events were not part of it, so watch the first weeks.

### Room in MongoDB

These figures are an estimate. They come from a test on a laptop, in which ten agents did 1,000 work items, up to 12 at a time. It ran twice with almost the same result. Each work item had a goal of 600 characters, two criteria, a comment of 300 and a result of 1,000, and needed one run with three heartbeats. The text was sealed, and sealed text does not become smaller on the disk.

| Per 1,000 finished work items | Documents | On the disk, with indexes | Deleted |
| --- | --- | --- | --- |
| Stored answers for repeated requests | 4,000 | 16 MB | After 7 days |
| Events | 5,000 | 8 MB | After 365 days |
| Work items, runs, history, comments and totals | 7,000 | 14 MB | Never by age |

So an installation that finishes 1,000 work items a day needs about 8 GB after a year. Longer texts, more comments and more tries need more. The oplog and the backups come on top. Compare the figures with your own after two weeks.

Valkey used 2 MB in the same test, and 1,000 finished work items added nothing to it. It holds sign-ins, limits and shares of the background work, and each key ends by itself. How much that is depends on how many people and agents call at the same time.

## Start, stop and update

- **Stop.** On `SIGTERM`, `/readyz` answers `503` at once. Every answer carries `Connection: close` so the caller can reach another replica next time. After `GUILD_STOP_DELAY_SECONDS` the replica closes its streams, refuses new streams with `503` and `Retry-After`, and hands over background work.
- **Requests during a stop.** With a positive delay the replica still answers requests on open and new connections until 12 seconds after the signal. At 0 it stops taking requests at once and finishes those already under way. The replica keeps the last 2 seconds for reads and changes already in progress. A request that comes too late to start a change or exchange a sign-in code gets `503` with `Retry-After` before the replica does either. If the database does not answer a commit in time, [repeat the request with the same key](../spec/http.md#repeat-a-request-safely).
- **Allow 20 seconds after the signal.** The replica cuts off a caller that goes silent in the middle of a request after 13 seconds. If your platform waits before it sends the signal and counts that wait too, allow that much more.
- **Choose the delay.** Give the load balancer time to stop sending requests before streams reconnect. Some platforms take a replica out when they send the signal, which needs a second or two. Others only watch `/readyz`. They need the time between two checks, times the failures that they wait for, plus the time that a check may take. With a check every 2 seconds that may take 1 second, and one failure, the default of 5 is enough. If your platform needs more than 8 seconds, take the replica out of the load balancer before the signal.
- **Update.** Replace one replica at a time.
- **New master key.** Put the new key first and keep the old one, as in `2:<new>,1:<old>`. Then follow the steps below.
- **New password, secret or certificate.** [Change one](#change-a-password-a-secret-or-a-certificate) has the steps for each.

## Change a password, a secret or a certificate

Guild reads its settings when it starts. So each change needs a restart, one replica at a time.

| What | Can the old one still work meanwhile? | What people notice |
| --- | --- | --- |
| [A password](#a-password-of-mongodb-or-valkey) of MongoDB or Valkey | Yes, if you keep it | Nothing |
| The secret of [Guild's client](#the-secret-of-guilds-client-in-nyxid) in NyxID | No, so use a second client | Nothing |
| The secret of [the web board's client](#the-secret-of-the-web-boards-client) in NyxID | No | For a short time, nobody can sign in on the board, and some people get `401` |
| The secret of [NyxID's events](#the-secret-of-nyxids-events) | No | For a short time, access that someone withdraws in NyxID ends later |
| The [certificate authority of Valkey](#the-certificate-authority-of-valkey) | Yes, if Guild knows both | Nothing |
| The [name of NyxID](#the-name-of-nyxid-in-its-tokens) in its tokens | Yes, if Guild knows both | Nothing |

### A password of MongoDB or Valkey

Change the setting and restart one replica at a time, while the old password still works. Then remove the old one.

### The secret of Guild's client in NyxID

**Do not make a new secret for the client that Guild uses.** NyxID drops the old secret as soon as it makes a new one. Guild then [stands still](operations.md#when-nyxid-or-valkey-is-down) until a replica has the new one. No run ends, but nobody can sign in. Change the client instead:

1. Make a second confidential client with the same settings, and add it wherever [the NyxID guide](../spec/integrations/nyxid.md#as-the-identity-provider) names the first.
2. Change `GUILD_NYXID_CLIENT_ID` and `GUILD_NYXID_CLIENT_SECRET` together, and restart one replica at a time.
3. If NyxID sends its events through the first client, set their address on the second one, and give Guild [the new secret](#the-secret-of-nyxids-events) of the events. A client that you remove sends none.
4. Remove the first client when no replica uses it.

### The secret of the web board's client

Here, change the secret and keep the client. The sessions on the board belong to the client that began them. With a second client, everybody has to sign in again when their access token ends.

NyxID drops the old secret at once. Until Guild has the new one, nobody can sign in on the board. People who are signed in go on until their access token ends, and then can get `401`. **No session is lost.** They go on in the same session as soon as Guild has the new secret.

1. Choose a quiet time, and prepare the change of the setting.
2. Make the new secret in NyxID, set `GUILD_BOARD_CLIENT_SECRET` and restart one replica at a time.
3. Sign in on the board. If it says that Guild may not accept the sign-in, look for `NyxID refuses the client of the board` in the log. `/readyz` does not show this fault.

A public client has no secret, so there is nothing to change.

### The secret of NyxID's events

NyxID makes a new secret each time someone sets the address for its events, also if the address stays the same. It shows the secret once and signs with it from then on. A replica with the old one answers these events with `401`.

1. Prepare the change of the setting. Then set the address in NyxID again, as a platform administrator. NyxID writes the secret into a new file:

	```sh
	nyxid admin oauth-client <client id> \
		--identity-event-url https://<guild>/v1/identity/events \
		--identity-event-secret-file <new file>
	```

2. Set `GUILD_NYXID_EVENT_SECRET` to the content of the file and restart one replica at a time.
3. Disable a test person in NyxID. Their next request gets `401` within 5 seconds, and not only after 30.

Until step 2 is done, access that someone withdraws in NyxID ends at the [time limits](../spec/security.md#when-access-is-withdrawn) for a lost event. An event that one replica accepts counts for all of them. NyxID repeats a refused event for 24 hours, so Guild gets those of the time between. NyxID drops the events that still waited when you set the address, and the time limits hold for them too. The alert `GuildRefusesEventsOfNyxID` can arrive meanwhile.

### The name of NyxID in its tokens

Each token names the NyxID that signed it. When a NyxID moves to another address, some of its clients can get tokens with the new name while others still get the old one. Guild accepts both.

1. Put both names into `GUILD_NYXID_ISSUER`, separated by a comma. If you set `GUILD_NYXID_AUDIENCE`, add the new name there too. Restart one replica at a time.
2. Only then let clients get the new name in NyxID. A Guild that does not know it answers their tokens with `401`.
3. Take the old name out when no client, service or service account gets it any more and their last tokens have ended.

People and agents stay who they are, and nobody signs in again. The names are for one NyxID only. Guild takes the public keys from `GUILD_NYXID_URL` alone, so a token of another NyxID never counts.

**Before you go back to a version before `1.0.0-draft.10`,** leave one name in each setting. Such a version takes the whole list for one name and refuses every token. `/readyz` does not show that, so send a `GET /v1/me` with a token afterwards.

### The certificate authority of Valkey

`GUILD_VALKEY_CA` takes several certificates, one after the other in the same PEM. So Guild can trust the old authority and the new one while Valkey changes.

1. Set it to both certificates and restart one replica at a time.
2. Give Valkey its certificate from the new authority. Guild connects again by itself.
3. Set it to the new certificate alone and restart one replica at a time.

**After each step, `guild_valkey_up` is 1 on every replica.** A replica that does not trust the certificate of Valkey shows 0, and its log says that Valkey does not answer. It [works on without Valkey](operations.md#when-nyxid-or-valkey-is-down), so nobody else tells you.

## Google Cloud KMS

Guild needs the right to encrypt and decrypt with one key, and nothing else. The role `roles/cloudkms.cryptoKeyEncrypterDecrypter` on that key has it.

Guild signs in with Application Default Credentials. The identity of the workload and a file named by `GOOGLE_APPLICATION_CREDENTIALS` both work. The identity of the workload is the better choice when no other service shares it. If it is not there yet when a container starts, Guild tries again until it is.

## Change the key provider or the key

These steps move Guild from master keys to KMS, from one KMS key to another, or from one master key to another. They need no downtime. Do not combine the first two, because replicas with the earlier settings cannot open what the new key seals.

1. **Make the new key known.** Set it as the current one and keep the older one. For KMS, that is `GUILD_KEY_PROVIDER` and `GUILD_KMS_KEY`, and `GUILD_MASTER_KEYS` or `GUILD_KMS_KEY_PREVIOUS` stays or is added. Restart all replicas. They go on sealing as before. A replica also tries the new key once, and does not become ready if it does not work.
2. **Let it take over.** Set `GUILD_KEY_TAKE_OVER` to `true` and restart all replicas. After 10 minutes Guild seals with the new key, and then it seals the older values again.
3. **Check.** Run `guild keys` with the same settings, or look at `guild_older_keys_needed`. The command ends with 0 when the older key is not needed. The metric is then 0.
4. **Remove** the older key and `GUILD_KEY_TAKE_OVER`, and only after the check said so. As a safeguard, a replica does not become ready when it cannot unwrap a data key, or when older values exist and there is no master key at all.

After step 2 you can go back to the settings of step 1, but not to earlier ones. A new installation needs none of this.

An installation with master keys from before data keys existed goes on with the older format until step 2. For it, step 1 is the update of the image alone if you want to stay with master keys.

## Work reports

Leave `GUILD_WORK_STATS` unset while older versions can write to the database. When every writer records timing, set it to `true` and restart the replicas. `getWorkStats` returns `503 unavailable` until enabled and until Guild has read the runs and child links of all older items in that workspace. Other requests can go on. Before you go back, turn the report off on every replica. Repeat these steps when you upgrade again.

## Seal the text of work

A new database is sealed from its first document. One from an earlier version is not, until you say so. The log then has the line `work, messages and names are stored as plain text`. These steps need no downtime.

1. **Update** every replica to a version that has `GUILD_SEAL_TEXT`, and leave it unset. The new version reads both forms and writes plain text, so that older replicas can read it.
2. **Turn it on.** Set `GUILD_SEAL_TEXT` to `true` and restart all replicas. Sealing starts 10 minutes later. Then a background job seals what is stored. An installation with master keys from before data keys existed must first finish the steps above.
3. **Check.** Run `guild keys`. It says `sealed with the current key` when every document is. The log has the line `every stored document is sealed with the current key`.
4. **Remove** the setting. The database remembers.

After step 2 no replica of a version before step 1 can run on this database, and there is no way back to plain text. Backups from before still hold plain text until they end.

## Before the first production use

Go through these seven parts from top to bottom. Go through them again after a change of the database, the key or the Valkey service.

**Set up a test installation first,** with parts 1 to 6. It has stores and NyxID clients of its own and the same settings otherwise. Part 6 cuts it off from its stores, so do that part nowhere else. Then do parts 1 to 5 for the real installation, and part 7 at the end.

`<url>` is the public address of Guild. `$TOKEN` is an access token of a signed-in person. A row is done when all its checks gave the result.

### 1. The stores and the key

| # | Do | Check now | Check when Guild runs |
| --- | --- | --- | --- |
| 1 | Use MongoDB 8.0 or later as a replica set, with a database for Guild alone. The cluster can be shared. Leave `maxPoolSize` out of the connection string, or at [10 or more](#connections-to-mongodb) | In `mongosh`, `db.version()` starts with 8 or more, and `db.hello().setName` has a value. The cluster has room for 26 connections from each replica that runs during an update, or for `maxPoolSize` and two more. Its disk has [room for the work](#room-in-mongodb) | |
| 2 | Give Guild's user `readWrite` on Guild's database and nothing else | As that user, `db.runCommand({connectionStatus: 1}).authInfo.authenticatedUserRoles` lists that one role | |
| 3 | Leave `transactionLifetimeLimitSeconds` at its default of 60 if other services use the cluster, because it holds for all of them. In a cluster for Guild alone, 10 makes the wait after a crash shorter | As an administrator, `db.adminCommand({getParameter: 1, transactionLifetimeLimitSeconds: 1})` shows 60, or 10 in a cluster for Guild alone. At 60, the changes in a workspace can wait up to a minute and a half if a replica crashes while it stores something there. Nothing is lost, and other workspaces go on | |
| 4 | Know how long the [backups](#backups) live. Turn on restores to a point in time, if the service has them | The number of days is written down for the oldest backup, also of monthly, yearly and other copies. The settings of the service show restores to a point in time | The list of erasures is kept for longer than that number of days |
| 5 | Use Valkey 8.0 with TLS and a password, one shard, cluster mode off and the memory policy `volatile-lru` | The settings of the service show it | `guild_valkey_up` is 1 on every replica |
| 6 | Make a key in Google Cloud KMS. Give the workload an identity of its own that can only encrypt and decrypt with this key | The key's list of permissions has Guild with `roles/cloudkms.cryptoKeyEncrypterDecrypter` and nobody else with a role that can use it | `guild keys` ends with 0 and says `sealed with the current key` |
| 7 | [Protect the key](#protect-the-key) | The key shows 120 days until destruction, the project has a lien, and a test call that disables a version of a **test** key raises the alert | |

### 2. NyxID

| # | Do | Check now | Check when Guild runs |
| --- | --- | --- | --- |
| 8 | Set up Guild in NyxID with [the NyxID guide](../spec/integrations/nyxid.md#as-the-identity-provider) | `identity_include_principal` is on for Guild's service. Without it, Guild refuses every call that comes only with the assertion of NyxID's proxy. If NyxID limits how much one address may ask, it leaves out the address of Guild, because Guild asks for all its callers from there | `curl -H "Authorization: Bearer $TOKEN" <url>/v1/me` shows the person with `person_present` true. The same call without a token answers 401 |
| 9 | Turn on the [setting for organizations](../spec/integrations/nyxid.md#organization-membership) for both clients | | The log has no line `NyxID does not tell this client who belongs to an organization`, and an admin of an organization can create a workspace for it |
| 10 | Let NyxID [send its events](#the-secret-of-nyxids-events), with `GUILD_NYXID_EVENT_SECRET` | | Disable a test person in NyxID. Their next request gets 401 within 5 seconds, and not only after 30 |
| 11 | Name the platform administrators with `GUILD_NYXID_OPERATOR_ROLE` | | `listOperatorAudit` answers 200 for one of them and 403 for everyone else |

### 3. The settings and what runs Guild

| # | Do | Check now | Check when Guild runs |
| --- | --- | --- | --- |
| 12 | Set `GUILD_ENVIRONMENT` to a name that no other installation uses | It is not `development`, and no other installation on the same Valkey has it | |
| 13 | Set `GUILD_KEY_PROVIDER` to `gcp-kms`, and `GUILD_KMS_KEY` to the key of row 6 | | Row 6 passes |
| 14 | Run two replicas or more, and set `GUILD_MAX_REPLICAS` to the most that ever run, also during an update | | `guild_shards_held` of all replicas adds up to 64, and no more replicas run during an update than the setting says |
| 15 | Allow 20 seconds after `SIGTERM`, use `/readyz` for readiness and `/healthz` for liveness, set the [delay](#start-stop-and-update) to fit the readiness check, and replace one replica at a time | | Do an update while someone calls `<url>/v1/me` once a second. Every answer is 200 |
| 16 | Keep port 9090 off the public network, and TLS in front of port 8080 | | `<url>/metrics` does not show the metrics, and `http://` leads to `https://` or to nothing |
| 17 | Allow outgoing HTTPS to NyxID, the key service and the receivers of pushes on ports 443 and 8443 | | `/readyz` says `ready`, and a push to a test receiver on the internet arrives |
| 18 | Set the [limits](#limits) to what your database can take | | `guild_limited_total` with the limit `requests_per_deployment` stays at 0 in normal use |
| 19 | Set [`GUILD_ADDRESS_POSITION`](#limits) to fit what stands in front of Guild | Send a request with `X-Forwarded-For: 203.0.113.7` to a program that shows the headers it gets, behind the same proxies. The number is where your own public address stands, counted from the end | [Send many wrong agent keys](#check-the-address-position) |

### 4. The first start

| # | Do | Check |
| --- | --- | --- |
| 20 | [Set the first image by hand](#deploying-from-github-actions) and start it | [After the first start](#after-the-first-start) gives the named results |
| 21 | Do the checks in the last column of parts 1 to 3 | Each gives its result |

### 5. While nobody uses it yet

| # | Do | Check |
| --- | --- | --- |
| 22 | [Seal the text](#seal-the-text-of-work), if the database is older than sealing | The log has no line `work, messages and names are stored as plain text` |
| 23 | Store `guild erasures export` daily and `guild builder list` after each withdrawal, apart from the database | The saved withdrawals include every withdrawn image. The newest erasure list is less than a day old, and the number in its last line is the number of erasures in `listErasures`. `guild_erasure_list_age_seconds` is below 86400 |
| 24 | [Test a restore](#test-a-restore) | Each of its steps gave the named result. What was lost and the time it took are written down and within the target |
| 25 | Set up the [alerts](operations.md#alerts), also the one from outside | Each one has somebody who gets it. A test message reaches them |

### 6. On the test installation only

| # | Do | Check |
| --- | --- | --- |
| 26 | [Check the deployment](check-a-deployment.md) | The script ends with 0. Its [part with a key](check-a-deployment.md#an-agent-with-a-key-of-its-own) passes through NyxID's proxy |
| 27 | [Cut Guild off from MongoDB](check-a-deployment.md#an-outage-of-mongodb) for longer than a lease while an agent works | `scripts/check_deployment.py outage` ends with 0. The work stood still, went on by itself, and each result is stored once |
| 28 | Stop Valkey for three minutes. Then stop every replica for eight | `GuildWithoutValkey` arrives, and then `GuildGivesNoNumbers` and the alert from outside |

### 7. The first release by tag

| # | Do | Check |
| --- | --- | --- |
| 29 | Limit the GitHub environments. `staging` takes only `main`. `production` takes only `v*` tags, needs a reviewer and has secrets of its own | The settings of the repository show it, and a tag on a test repository waits for approval |
| 30 | Practise [a rollback by hand](#deploying-from-github-actions) | The earlier image runs, `/readyz` says `ready`, and the later one is back afterwards |

The next parts explain some of the rows.

### Check the address position

Send many requests to `<url>/v1/me`, each with another made-up agent key and another made-up `X-Forwarded-For`. Each replica counts by itself, so send well over 60 for each of them, at least 10 at a time and within a few seconds. With two or three replicas, 300 are enough.

- About 60 for each replica get 401, and the others get 429. If all of them get 401, the number is too large, or there were too few requests.
- Right after that, the same request from another network still gets 401.
- A signed-in person at the refused address gets 200.

### Backups

- **They belong to the database service,** which makes and deletes them on its own schedule. Guild does neither.
- **A backup from before an erasure still knows the person until that backup ends.** In the live database, an [erasure](operations.md#erase-a-person) is complete within 30 days. If you want the same for the backups, shorten the schedule of your service. That holds for everything in the cluster.
- **Store the list of erasures every day,** apart from the database and for longer than the oldest backup. `guild erasures export --file <file>` writes it, and leaves the older file alone if it fails.
- **Save the output of `guild builder list`** outside the database after every withdrawal. Keep it for longer than the oldest backup.
- **Names and text in a backup are sealed,** so reading them needs the outside key too. Ids, states and times stay readable, and so does everything in a backup from before you [sealed the text](#seal-the-text-of-work).

### Test a restore

Do this before the first use and then every few months. If you have never done it, [practise it on your own machine](practise-a-restore.md) first. [Restore a backup](operations.md#restore-a-backup) has the steps for a real one.

**The target** is to lose at most 1 hour of data and to serve again within 4 hours. Restores to a point in time give the first number, so look that they are switched on. This test has to show both.

To see that a restore forgets someone, put a test person into a workspace, wait for the next backup, [erase them](operations.md#erase-a-person), and store the list of erasures. Then restore that backup.

1. Restore the newest backup into an **empty, separate** database or cluster.
2. **Start no replica on it.** `guild serve` would send pushes to real products, fire schedules and end leases a second time. The commands below start nothing.
3. Give a shell the settings for the restored database and for the key. These are `GUILD_MONGODB_URL`, `GUILD_KEY_PROVIDER`, and `GUILD_KMS_KEY` or `GUILD_MASTER_KEYS`. **Check that the address is not the one of the live database.** Check the name of the database too. The commands take an empty database for a new one and report no mistake. Steps 4 and 6 show that the data is there.
4. Run `guild erasures apply --file <file>`. It opens every data key first, so it fails if the key does not fit the backup. It says `workspaces with raised event numbers:` and their number, which is 0 if the database is empty. It ends with `erasures repeated:` and their number, and with the time of the list. A list with no erasures still tests the key and the numbers.
5. Run `guild keys`. It must say `sealed with the current key`. Compare `guild builder list` with the saved withdrawals and [reapply missing withdrawals](operations.md#restore-a-backup).
6. Take the `_id` of a work item from the restored database and run `guild show --kind work_items --key <_id> --by <your name>`. It must print the title as readable text.
7. Run `guild show --kind members --key <workspace>/<subject> --by <your name>` for the test person that you erased. It must find nothing.
8. Note how long all this took, and how far back the newest moment is that you could have restored. That is how long you are away and what you lose in a real restore. Compare both with the target. Then delete the copy.

With the image, the commands look like this. `restore.env` holds the settings. The user 65532 must be able to read the list.

```sh
docker run --rm --env-file restore.env -v "$PWD/list:/list:ro" <image> erasures apply --file /list
docker run --rm --env-file restore.env <image> keys
docker run --rm --env-file restore.env <image> builder list
```

**With a cloud key, run the commands as a workload that has Guild's own identity.** Nobody else may use the key.

### Protect the key

Whoever destroys the key destroys the text of all work, also in every backup.

- **Set how long a destroyed version can still be saved when you create the key.** The [default is 30 days, the most is 120, and it cannot change later](https://docs.cloud.google.com/kms/docs/create-key). Take 120.
- **Guild's identity can only encrypt and decrypt.** Nobody who runs Guild every day needs `roles/cloudkms.admin` or the role of a project owner. Those can destroy a version.
- **Let the organization guard it.** The policy [`constraints/cloudkms.disableBeforeDestroy`](https://docs.cloud.google.com/kms/docs/control-key-destruction) allows only a disabled version to be destroyed. Guild notices a disabled version at its next start, so the mistake shows while it can be undone.
- **Never disable or destroy an older version.** Rotation makes a new version and does not wrap the older data keys again. So Guild and its backups still need every version that ever wrapped one.
- **Protect the project too.** When a project is deleted, its keys go with it. A lien on the project stops that.
- **Alert** on each call that disables or destroys a version, and on `guild_key_service_calls_total` with a failure.
- **With master keys,** keep a second copy of `GUILD_MASTER_KEYS` apart from the database and its backups. Keep each older key until the last backup that needs it has ended.

### Try it

[Check a deployment](check-a-deployment.md) tests failed work, the runner, the view of a viewer, an agent with a key of its own and an outage of MongoDB against your own installation.

## After the first start

1. `/readyz` answers with the `status` `ready` on each replica, and its `version` is the one that you installed. `degraded` means that Valkey or NyxID does not answer.
2. A person signs in through a client from `GUILD_NYXID_PEOPLE_CLIENTS` and creates a workspace.
3. If `/readyz` stays at 503 and the log says that NyxID refuses Guild's own client, check the id and secret of the confidential client. If Guild is ready and refuses every token with `unauthenticated`, check the issuer and the audience. The log says `wrong issuer` or `wrong audience`, and then a [name of NyxID](#the-name-of-nyxid-in-its-tokens) is missing.

## Workflow builder

Deploy the [closed builder](decisions/0017-builder.md) separately. Update it before
upgrading servers that accept a new outline field. Set the four `GUILD_BUILDER_*`
settings above and enable `GUILD_CONTRACT_BUILDS`. Guild checks the URL, certificates
and private key at startup. The builder can be offline at startup.
Guild holds one place across all replicas. The builder accepts one build at a time.

On enabled replicas, `/metrics` reports the number of waiting versions in
`guild_contract_builds_waiting` and their oldest age in `guild_contract_builds_oldest_seconds`.
These gauges include archived workspaces and exclude the current claim. Read them once
across replicas. Sum `guild_contract_builds_total` by `outcome` across replicas.
The outcomes are `built`, `refused`, `too_long`, `too_much_memory` and `tool_fault`.
The histogram `guild_contract_build_seconds` measures time since acceptance.
For a stopped build, match the attempt ID in the warning with the builder log.

Use one dedicated Linux container
with its own PID namespace, two CPUs and 3 GiB of memory. Use the normal
container seccomp profile, drop all capabilities and set no new privileges.
Run the entry point directly as 56419:56419, PID 1. Do not add an init
process, sidecars in its PID namespace, host directories or other secrets.

Reserve this user and group for the builder. Linux counts tasks, including
threads, across the host for each real user ID. Run one copy on a host, or
give each copy a user namespace that maps 56419 to a host user ID of its own.

Use `ghcr.io/chronoaiproject/chrono-guild-builder:main-<first 12 commit digits>`
on amd64 or arm64. Pin the published digest for deployment. For a local build
run `scripts/builder-image.sh`. It builds and checks the native image. The only
build argument is `GUILD_COMMIT`, with no default. Use the full 40 hex digits
from `git rev-parse HEAD`. The service refuses to start without this identity.

### Certificates and settings

Use a dedicated authority. Keep the signing key and the client key off the
builder. For a local test issue short-lived certificates in a private folder.
Replace the DNS name with the one the client will check.

```sh
umask 077
mkdir -p private certs
openssl req -x509 -newkey rsa:3072 -nodes -days 30 -subj /CN=builder-ca \
  -addext basicConstraints=critical,CA:TRUE -addext subjectKeyIdentifier=hash \
  -addext keyUsage=critical,keyCertSign,cRLSign -keyout private/ca.key -out certs/ca.pem
for side in server client; do
  openssl req -newkey rsa:3072 -nodes -subj "/CN=$side" \
    -keyout "private/$side.key" -out "private/$side.csr"
  echo "extendedKeyUsage=${side}Auth" >private/ext
  echo authorityKeyIdentifier=keyid:always >>private/ext
  if [ "$side" = server ]; then echo subjectAltName=DNS:builder.example.org >>private/ext; fi
  openssl x509 -req -in "private/$side.csr" -days 7 -extfile private/ext \
    -CA certs/ca.pem -CAkey private/ca.key -CAcreateserial -out "private/$side.pem"
done
cp private/server.pem certs/
chmod 755 certs
chmod 644 certs/ca.pem certs/server.pem
```

The three required inputs have no defaults. Mount only the two public
certificates read-only. Inject the private key through the platform's secret
environment mechanism. Restart to reload changed credentials.

| Input | Example | Purpose |
| --- | --- | --- |
| `/certs/ca.pem` | `certs/ca.pem` | PEM roots for client certificates |
| `/certs/server.pem` | `certs/server.pem` | Server PEM certificate followed by intermediates |
| `BUILDER_KEY` | Contents of `private/server.key` | PEM private key matching the server certificate |

The default command is `serve`. A local example follows. Block outbound
connections at the network boundary. Permit inbound TCP 8443 only from Guild.
Keep plaintext port 9090 private to the health and metrics collectors.

```sh
BUILDER_KEY="$(cat private/server.key)" docker run --rm --read-only --cap-drop ALL \
  --security-opt no-new-privileges --cpus 2 --memory 3g --tmpfs /tmp:size=512m \
  -v "$PWD/certs:/certs:ro" -e BUILDER_KEY -p 127.0.0.1:8443:8443 -p 127.0.0.1:9090:9090 \
  chrono-guild-builder:local serve
```

The kernel must allow a second seccomp filter, disabling dumps, process limits
and reading process status under `/proc`. A read-only root is recommended.
With a writable root the image user must still have no write access to the
program, libraries or tools. The service checks these paths at startup. Only
`/tmp` and `/dev/shm` are scratch space. Use disposable filesystems. The
service ends all other processes in the container, empties both directories
and removes queues in `/dev/mqueue` at startup and after every build.
On SIGTERM it stops accepting requests, cancels the build, cleans up and
exits with status 0. A crash loses the connection and all in-flight work.
Restart the whole container and wait for readiness.

### Limits and checks

| Limit | Value |
| --- | --- |
| Simultaneous builds | 1, HTTP 503 when busy |
| TLS handshake, request headers and request body | 5 seconds each |
| JSON request body | 600 KiB including escaping |
| Outline and Rust source | 32 KiB and 64 KiB of UTF-8 |
| Wall time | 90 seconds from acceptance, also stop on disconnect |
| Memory | 2 GiB summed resident memory including PID 1 |
| Temporary storage | 512 MiB across both directories, 512 MiB per file |
| Tasks | 64 including threads for the user, or a lower inherited hard limit |
| Core dumps | Disabled |
| Report and module | 256 KiB for the final JSON line including both IDs and newline, plus up to 1 MiB of module bytes before Base64 |

Task count, memory and free space are sampled about every 5 ms. Shared pages can count
more than once. Short peaks can be missed. A rise in the kernel's out-of-memory
kill counter during a build also counts as excess memory. Without that counter
an unexplained tool exit is a tool fault. The kernel decides which process
to stop. The image check verifies the judge's memory kill preference and
the service response. An engine allocation failure on the host is a tool
fault. No control group delegation is needed.

On port 9090, `GET /alive` checks the listener. `GET /ready` returns 503
until the small example builds in the restricted child and the TLS listener
is bound. A failed startup build stops the service. `GET /metrics` reports
completed builds by outcome, cumulative elapsed seconds and the highest
sampled memory in bytes since startup. Logs contain the attempt identifier,
outcome, milliseconds and peak bytes. Metrics reset on restart.

On 8443 use mutual TLS and HTTP/1.1. Send `POST /v1/builds` with a JSON
object containing three strings. Use `attempt_id` for 1 to 128 ASCII letters,
digits, hyphens or underscores, `outline` for the JSON text and `source` for
the Rust text. The [private protocol](../crates/guild-contract/src/builder.rs) is in
`guild_contract::builder`. Read the response even if sending the body fails.
A busy builder can send 503 before reading any of the body.

| HTTP status | Meaning |
| --- | --- |
| 100 | Continue sending the body when using `Expect: 100-continue`. |
| 200 | The builder accepted the request. Read both lines for the result. |
| 400 | Bad request, invalid JSON or invalid attempt ID |
| 404 | Unknown path |
| 405 | Wrong method |
| 408 | Request body timed out |
| 413 | Request body exceeds 600 KiB |
| 414 | Request URI too long |
| 415 | Missing or incorrect JSON content type |
| 422 | JSON fields do not match the request |
| 431 | Request headers too large |
| 503 | The builder is busy, or the readiness check is still waiting |

The server can close a failed handshake or an idle connection without
sending an HTTP status. A 200 response has two newline-delimited JSON
objects. The first acknowledges the attempt immediately. The second
gives the outcome and, where available, the [trial result](contract-builder.md#try-a-workflow-offline).
For example, a tool fault gives these two lines.

```json
{"accepted":true,"attempt_id":"example-1","image_id":"0123456789abcdef0123456789abcdef01234567"}
{"attempt_id":"example-1","image_id":"0123456789abcdef0123456789abcdef01234567","outcome":"tool_fault"}
```

| Outcome | Meaning |
| --- | --- |
| `built` | The module is available. Read `record.proven` to see whether every promise was proven. For each unproven promise, read its `reason`. |
| `refused` | Read the located problems in `refusal.problems`. |
| `too_long` | The build reached the time limit. Show the author the advice in `message`. |
| `too_much_memory` | The build reached the memory limit or the kernel reported a memory kill. |
| `tool_fault` | The builder could not complete a check or return a complete result. |

Treat any unknown outcome as an incomplete build. Do not log request or response bodies.

Run `measure` instead of `serve` to build each of the five packaged workflows
five times without credentials or network. Each line gives the outcome,
total milliseconds and milliseconds spent on source checks, proof, translation
and examples. The total also includes process startup and cleanup. The line
reports sampled resident bytes, temporary bytes, process count and the module
SHA-256. On failure, `measure` prints only the outcome, such as `outcome=refused`, and moves to the next workflow.
It exits with an error after the last workflow if any build fails.

```sh
docker run --rm --pull=never --network none --read-only --cap-drop ALL --security-opt no-new-privileges --cpus 2 --memory 3g --tmpfs /tmp:size=512m chrono-guild-builder:local measure
```
