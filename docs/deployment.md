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

The deployment platform must already serve a pinned image. For a first switch from another repository, add `"previous_repository":"ghcr.io/<owner>/<package>"` to the target and remove it after the switch. Keep the old digest for manual recovery. Automation writes only attested Guild images.

A push to `main` that changes more than documentation publishes `main-<12 hex digits>` after CI passes. Staging applies its digest and checks the running commit, readiness, contract version and unauthenticated `/v1/me`. A failed update restores and checks the previous verified Guild digest. To release, push a `v*` tag on the same commit and approve the production job. It takes the digest from the successful `staging sha256:…` job in Actions. Keep that run available. An empty production environment does nothing.

To roll back by hand, pause deployments and wait for active updates to finish. In the deployment platform set only the service image to `ghcr.io/chronoaiproject/chrono-guild@sha256:<digest>` from a known good staging job. Check that `/readyz` reports `ready` and [`X-Guild-Version`](../spec/http.md#headers) matches that commit three times in a row. Check that `/v1/me` without a token returns 401. Land a revert or fix on `main` before resuming.

## What must exist first

- **MongoDB 8.0 or later** as a replica set, with a user that has `readWrite` on Guild's own database. Guild makes its collections and indexes at the start. Set `transactionLifetimeLimitSeconds` to 10 if you can.
- **Valkey 8.0** with TLS, a user name and password, one shard and cluster mode off. The memory policy is `volatile-lru`. It needs no disk.
- **In NyxID**, a service for Guild, and a confidential client with which Guild asks about tokens. Each program that signs people in, such as a web board, needs a client of its own. [The NyxID guide](../spec/integrations/nyxid.md#as-the-identity-provider) has the steps.
- **Outgoing HTTPS** to NyxID and to the addresses that receive pushes.

## Settings

All settings are environment variables. Guild stops at once with a message if a required one is missing or wrong. A change needs a restart.

### Secrets

| Name | Required | Value |
| --- | --- | --- |
| `GUILD_MONGODB_URL` | Yes | The connection string, with the user, the password and the database name in its path |
| `GUILD_VALKEY_PASSWORD` | If Valkey asks for one | |
| `GUILD_MASTER_KEYS` | Yes | `<version>:<32 random bytes in Base64>`. Make the bytes with `openssl rand -base64 32`. They encrypt the signing secrets in MongoDB, so losing them means a new secret for every runtime |
| `GUILD_NYXID_CLIENT_SECRET` | Yes | The secret of the confidential client |
| `GUILD_NYXID_EVENT_SECRET` | No | Signs the events that NyxID sends. Without it, Guild accepts none and relies on its time limits |

### Everything else

| Name | Required | Value |
| --- | --- | --- |
| `GUILD_VALKEY_URL` | Yes | `rediss://<host>:<port>` |
| `GUILD_VALKEY_USER` | No | The user name |
| `GUILD_VALKEY_CA` | With a private certificate authority | Its certificate, as PEM text or as the path of a file |
| `GUILD_ENVIRONMENT` | Yes, in practice | A short name that is part of every key in Valkey. The default is `development` |
| `GUILD_NYXID_URL` | Yes | Where NyxID answers, over HTTPS |
| `GUILD_NYXID_ISSUER` | No | `iss` of NyxID's tokens. The default is `GUILD_NYXID_URL` |
| `GUILD_NYXID_AUDIENCE` | No | `aud` of NyxID's access tokens. The default is the issuer |
| `GUILD_NYXID_SERVICE_ID` | Yes | The id of Guild's service in NyxID |
| `GUILD_NYXID_ASSERTION_AUDIENCE` | Yes | `aud` of the assertion that NyxID's proxy adds, as set for Guild's service. It must differ from `GUILD_NYXID_SERVICE_ID` |
| `GUILD_NYXID_CLIENT_ID` | Yes | The id of the confidential client |
| `GUILD_NYXID_CLIENTS` | To let people sign in | Ids of the clients whose access tokens count, separated by commas |
| `GUILD_NYXID_PEOPLE_CLIENTS` | To let people make changes | Those of them that only a person in a browser can use. They must allow the authorization code flow only |
| `GUILD_NYXID_SERVICE_ACCOUNTS` | For products | Ids of the service accounts whose tokens count, separated by commas |
| `GUILD_NYXID_OPERATOR_ROLE` | No | The NyxID role of a platform administrator. Without it there is none, and nobody can register a public runtime |
| `GUILD_MAX_REPLICAS` | No | The most replicas that ever run. The default is 3. A replica that loses Valkey allows its share of the rate limit |
| `GUILD_RATE_PER_SECOND`, `GUILD_RATE_BURST` | No | The limit for each caller in each workspace. The defaults are 50 and 200 |
| `GUILD_MONGODB_DATABASE` | No | The database, if the connection string does not name it |
| `GUILD_LISTEN`, `GUILD_METRICS_LISTEN` | No | The defaults are `0.0.0.0:8080` and `0.0.0.0:9090` |
| `GUILD_LOG` | No | The log level. The default is `info`. Logs go to standard output as one JSON object per line, with the text in `message`. Successful health and readiness checks appear only at `debug` |

## Ports and health

| Port | Path | Use |
| --- | --- | --- |
| 8080 | `/v1/…` | The API. Put TLS in front of it |
| 8080 | `/healthz` | Liveness. It answers `204` while the program runs |
| 8080 | `/readyz` | Readiness. It answers `503` when MongoDB does not answer |
| 9090 | `/metrics` | Prometheus. Keep it off the public network |

A start can take 30 seconds when Valkey does not answer, so give the start that long before a liveness check counts. Use `/healthz` if the platform has only one path.

## Resources

| | Request | Limit |
| --- | --- | --- |
| Memory | 192 MiB | 512 MiB |
| Processor | 0.1 core | 1 core |

One replica used about 115 MiB, both idle and with 64 callers at once. At 100 writes a second it used a third of a core. This was measured on a laptop with `tests/measure.rs`. Large workspaces and long lists of events were not part of it, so watch the first weeks.

## Start, stop and update

- **Stop.** On `SIGTERM`, a replica takes no new connections, finishes what it has begun and gives its background work to the others. Keep sending traffic away from it for a few seconds before the signal, and allow 20 seconds after it.
- **Update.** Replace one replica at a time.
- **New master key.** Put the new key first and keep the old one, as in `2:<new>,1:<old>`. New secrets use the first key. Keep the old key as long as a secret was made with it.
- **New password for MongoDB or Valkey.** Change the setting and restart one replica at a time, while the old one still works.

## After the first start

1. `/readyz` answers `{"status":"ready"}`. `degraded` means that Valkey or NyxID does not answer.
2. A person signs in through a client from `GUILD_NYXID_PEOPLE_CLIENTS` and creates a workspace.
3. If every token is refused with `unauthenticated`, check the id and secret of the confidential client first, then the issuer and the audience.
