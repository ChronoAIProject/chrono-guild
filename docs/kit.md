# Build and test against Guild

With the kit, your team writes and tests an integration on one machine. It needs no installation of Guild, no account and no network. NyxID, CMA and later products use the same one.

| Part | What it is |
| --- | --- |
| `guild` | The mock server. It is the real service with its data in memory and a sign-in that believes everyone |
| `guild-client` | A Rust crate with the types, one method for each operation that a product calls, and the check for pushed events. Only NyxID signs and sends `receiveIdentityEvent` |
| `guild-conformance` | Checks a running Guild from outside. It calls every operation of the contract |

The mock serves every operation of the contract. [Versioning](../spec/versioning.md#what-you-can-rely-on) says which of them you can rely on. The methods of the client carry the same promise as their operations.

## Start the mock

You need Rust 1.100 or later, or [the program without Rust](#get-the-mock-without-rust). From a checkout of the tag you build against, run one command. Give it the address where your code receives events.

```sh
cargo run -p guild-service -- mock --push-to http://127.0.0.1:9000/guild/events
```

It creates a workspace, a runtime, an agent and one work item, and pushes the first signed events to your address. If nothing listens there yet, it tries again as [Delivery](../spec/delivery.md#push) says.

Everything that your code needs comes on the standard output, one `NAME=value` in a line. The log goes to the error output.

| Name | What it is |
| --- | --- |
| `GUILD_URL` | Where the mock listens |
| `GUILD_PERSON_TOKEN` | A person who is signed in and owns the workspace |
| `GUILD_RUNTIME_TOKEN` | The program of the runtime. As in a real installation, it is not the person and no member, so [each of its calls names the agent](../spec/workers.md#connect) in `Acting-As` |
| `GUILD_SIGNING_SECRET` | Checks the pushed events. It comes before the first push. Empty with `--sample` |
| `GUILD_WORKSPACE_ID`, `GUILD_RUNTIME_ID` | The workspace, and the runtime that is connected to it |
| `GUILD_AGENT_ID`, `GUILD_WORK_ITEM_ID` | Your agent, and the work that waits for it. They come last, when everything is there |

The workspace also has a small company to show on a page, in which every leader and member is an agent. It has a coordinator, two departments and the goal "Launch the website". One part of the goal is done, one is in review, one goes on and has an open question, and one waits for it. `getTeam`, `getWorkTree` and `getUsage` have something to show from the start. If you want only that, start the mock with `--sample` in place of `--push-to`. The agents of the company are always there. The one with the work item is yours. With `--sample`, it shows as [`offline`](../spec/coordination.md#who-may-start-an-agent) after 3 minutes, until you open the stream of its runtime.

Leave both out to start empty. Add `--signing-secret` to choose the secret yourself, for example one from [the signing vectors](../spec/signing/vectors.json). Everything is gone when the mock stops. `--help` lists the other options.

These tokens work, for any name you like.

| Send | To be |
| --- | --- |
| `Authorization: Bearer dev-person-<name>` | A person who is signed in |
| `Authorization: Bearer dev-person-<name>~<display name>` | The same person, with the name that NyxID would say. Others see it [as the rules say](../spec/security.md#what-a-person-is-called) |
| `Authorization: Bearer dev-answer-<entry>.<name>` | The same person, who [confirmed one answer elsewhere](../spec/security.md#an-answer-confirmed-elsewhere). `<entry>` is the entry of `authorization_details` as JSON, in Base64 for URLs without padding |
| `Authorization: Bearer dev-request-<entry>.<name>` | One [request approved on a page](../spec/security.md#one-request-approved-on-a-page). Encode the single entry as above. The mock treats the person as a platform administrator |
| `Authorization: Bearer dev-service-<name>` | A service account |
| `X-NyxID-Identity-Token: dev-<name>` | Someone who came through the NyxID proxy, with no proof that a person is there |
| `Authorization: Bearer dev-agent-key-<key id>.<name>` | An agent key of that person. `putAgentKey` ties its id to an agent |
| `X-NyxID-Identity-Token: dev-agent-key-<key id>.<name>` | The same key, through the proxy |

Any person can create a workspace for any organization, and nobody asks about roles in it until you name the first one.

```sh
curl -X PUT http://127.0.0.1:28280/mock/organization-memberships -H 'Content-Type: application/json' \
	-d '{"organization_id":"north","subject":"ann","role":"admin"}'
```

`role` is `admin`, `member`, `viewer` or `null`. From then on, all workspaces of organizations follow these roles, as [Security](../spec/security.md#organizations) says. The service account `directory` may call `findWorkspaces`. The service accounts `costs` and `other-costs` may call `reportSpend` for connections that name them.

The mock never belongs on a network that others can reach. It accepts pushes only to your own machine over HTTP, or to a public HTTPS address.

## Get the mock without Rust

From `v1.0.0-draft.4` on, each version has the mock as a program to download. This is all that a CI on Linux needs.

```sh
tag=v1.0.0-draft.10
name=guild-mock-$tag-linux-x86_64
from=https://github.com/ChronoAIProject/chrono-guild/releases/download/$tag
curl -fsSL --remote-name-all "$from/$name.tar.gz" "$from/SHA256SUMS"
grep "$name" SHA256SUMS | sha256sum -c -
tar -xzf "$name.tar.gz"
"$name/guild" mock --sample &
curl -fsS --retry 20 --retry-delay 1 --retry-connrefused http://127.0.0.1:28280/readyz
```

- The others are `linux-arm64`, `macos-arm64` for a Mac with Apple silicon and `macos-x86_64` for one with an Intel processor. The last one is there from `v1.0.0-draft.5` on. On a Mac, write `shasum -a 256` in place of `sha256sum`.
- The programs for Linux are static. They take nothing from the distribution, so they also run on old ones and on Alpine.
- To know that nobody replaced the file, keep its checksum in your own repository. You can also ask who built it. `gh attestation verify "$name.tar.gz" --repo ChronoAIProject/chrono-guild` succeeds only for a file that our workflow built, and it shows the tag and the commit. It needs the `gh` program with a token, as every job of GitHub Actions has.
- On a Mac, download it with `curl` as above. We do not register the program with Apple, so macOS refuses to start one that a browser downloaded.

## What is the same as the real service

Claims, leases, fences, idempotency keys, limits, decisions, tenant checks, signing, retries and event order are the same code. The mock differs in these points.

- It keeps nothing on disk and runs as one process
- It does not ask NyxID anything

## Call it without Rust

Any language can call Guild. [openapi.json](../spec/openapi.json) describes every operation, so a generator can make the types from it, as the web board does. These are the calls of one piece of work from its claim to its result, with `curl` and `jq`. `guild` is [the program](#get-the-mock-without-rust).

```sh
guild mock --sample > sample.txt 2> sample.log &
until grep -q GUILD_WORK_ITEM_ID sample.txt; do sleep 1; done
export $(grep '^GUILD_' sample.txt)

workspace=$GUILD_URL/v1/workspaces/$GUILD_WORKSPACE_ID
json='Content-Type: application/json'
agent=(-fsS -H "$json" -H "Authorization: Bearer $GUILD_RUNTIME_TOKEN" -H "Acting-As: $GUILD_AGENT_ID")
person=(-fsS -H "$json" -H "Authorization: Bearer $GUILD_PERSON_TOKEN")

# Claim. The answer is the briefing, with the run and its fence.
curl "${agent[@]}" -H 'Idempotency-Key: claim-1' -d '{}' \
	"$workspace/work-items/$GUILD_WORK_ITEM_ID/claim" > briefing.json
run=$(jq -r .run.id briefing.json)
fence=$(jq -r .run.fence briefing.json)

# Keep the lease, every 40 seconds.
curl "${agent[@]}" -H "Fencing-Token: $fence" -d '{"progress": "Reading the goal"}' \
	"$workspace/runs/$run/heartbeat" | jq .state

# Ask the person who wanted the work.
jq '{to: {type: "member", id: .work_item.originator}, text: "In which language?"}' briefing.json > question.json
curl "${agent[@]}" -H 'Idempotency-Key: ask-1' -H "Acting-Run: $run" -d @question.json \
	"$workspace/work-items/$GUILD_WORK_ITEM_ID/asks" > ask.json
ask=$(jq -r .id ask.json)

# The person answers, with their own token.
curl "${person[@]}" -H 'Idempotency-Key: answer-1' -d '{"answer": {"kind": "question", "text": "French"}}' \
	"$workspace/asks/$ask/answer" > /dev/null

# Your runtime hears `ask.answered`, and reads the answer.
curl "${agent[@]}" "$workspace/asks/$ask" | jq .answer.text

# Submit. The work item is completed.
curl "${agent[@]}" -H 'Idempotency-Key: submit-1' -H "Fencing-Token: $fence" -d '{"result": {"summary": "Bonjour"}}' \
	"$workspace/runs/$run/submit" | jq .status

kill $!
```

This is not yet a worker. It shows what the calls look like. [What you build](../spec/workers.md#what-you-build) has the parts of one, such as the check of pushed events and the outbox.

**Work can ask for less than its agent may do,** for example to push nothing or to open no pull request. What your runtime itself says to the agent must not overrule that. The other way round, [no text from others](../spec/workers.md#start-work) gives an agent more.

## Use the client

```toml
[dependencies]
guild-client = { git = "https://github.com/ChronoAIProject/chrono-guild", tag = "v1.0.0-draft.10" }
reqwest = { version = "0.12", default-features = false, features = ["rustls-tls"] }
```

- It builds with Rust 1.96 and later. CI builds it with the versions that NyxID and CMA use, 1.100 and 1.96.
- It takes your own `reqwest` 0.12 client. You choose its TLS features and its timeout.
- It contains no server code. It turns on no feature that changes another crate in your build.
- It follows event streams. Put `Events::next` into a timeout of 45 seconds, and open a new stream when that ends or the stream closes. [Every stream ends at some time](../spec/delivery.md#when-a-stream-ends), and `Reconnect` says how long to wait before the next one. The timeout of your own client does not apply to streams. If `acknowledgeEvents` is refused and `Error::repeat` says to send it again, keep the stream. A runtime whose computer can sleep or lose its network also calls `Client::confirm_stream` [once a minute](../spec/delivery.md#streams).
- It finds a question or a work item by [an id of yours in its `extensions`](../spec/http.md#repeat-a-request-safely), with `Client::find_ask` and `Client::find_work_item`.
- It never retries, sleeps or starts a task. `Error::repeat` says when the same call may be sent again.

Receive events first. Use the bytes as they arrived.

```rust
let push = guild_client::receive(&secrets, &headers, &body, now_in_seconds)?;
store(&push.delivery_id, &push.events).await?;
// Now answer 2xx. Do the work after that.
```

Then claim, work and submit.

```rust
let guild = Client::new(http, &url, Some(Credential::Bearer(token)));
let agent = guild.as_agent(&agent_id);
let briefing = agent.claim_work_item(&workspace_id, &item_id, &Claim::default(), &key).await?;
let held = Held::from(&briefing);

agent.heartbeat_run(&held, &heartbeat).await?; // every third of the lease
agent.during(&held).create_work_item(&workspace_id, &child, &other_key).await?;
agent.submit_run(&held, &submission, &last_key).await?;
```

After a restart, ask once for the work of all your agents. An older Guild refuses this, and then you [ask for each agent](../spec/workers.md#one-look-for-all-your-agents).

```rust
let query = WorkItemQuery { claimable: Some(true), limit: Some(200), ..Default::default() };
let waiting = guild.as_runtime(&runtime_id).list_work_items(&workspace_id, &query).await?;
for item in waiting.items {
	start_one_of(&item.claimable_by, &item.id); // it claims with `as_agent`
}
```

Guild may be away when the work is done. So keep the last calls of a run in an outbox, and they survive a crash of your worker too.

```rust
let outbox = Outbox::open(Folder::open("/var/lib/worker/outbox")?).await?;
outbox.keep(&agent_id, &held, Call::Submit(submission), &last_key).await?;
let sent = outbox.send(&guild).await?;
```

- Call `send` again while `sent.again` has a value, and once after each start of your worker. Wait at least that long, and longer after each try.
- `sent.failed` holds calls that Guild refused, and calls that waited for almost 7 days. They stay in every answer until you call `forget`. Nothing is dropped without your knowledge.
- The calls of one run go in the order in which you kept them. After one failed, the later ones of that run wait, because they may rely on it. `sent.held` names them and the call that holds them back. Other runs go on.
- To withdraw a call that is held back, call `forget` for it first and for the failed one after that. To correct a refused result, keep the new one with a new key and forget the old one.
- A key names one call. The same call with the same key changes nothing. Another call with that key gets `KeepError::KeyInUse`, and nothing is stored.
- `Folder` writes files that only its user can read. They hold results in plain text. To use your own database, implement `outbox::Store`.
- One outbox at a time may use a store, because it holds the entries in memory. If your product runs as several replicas, give each worker or each run a store of its own. Let another replica take it over only under a lease of your product, and open a new outbox on it then.
- Do not put a claim in it. A claim that arrives late would start a run that nobody works on.

Two answers need care. If `Error::ends_run` is true, stop the agent at once. After a successful heartbeat, also look at the run's `state` and stop unless it is `active`. [Workers](../spec/workers.md) has all the rules.

## Run the checks

```sh
scripts/conformance.sh
```

It starts a mock and runs every check against it, in less than three minutes. Most of that is one check that waits for the end of an erasure. To check another Guild, run `cargo run -p guild-conformance -- --help` and set its address and tokens. It creates workspaces and leaves them there, so never point it at production. That Guild needs room for them, so raise [`GUILD_MAX_WORKSPACES_PER_PERSON` and `GUILD_MAX_RUNTIMES_PER_PERSON`](deployment.md#limits) there first.

Two callers are not needed for a product, so you can leave them out with an empty text.

| Option | Who it is | Without it |
| --- | --- | --- |
| `--administrator` | A platform administrator who is signed in | The kit does not check stopping a workspace, erasing a person or clearing a sign-in. It also skips the check that a new owner agrees to pay |
| `--spend-reporter` | A service account that may call `reportSpend` | It does not check reports of spend |

A check that cannot run shows as `skip`, with the reason, and does not count as a failure. With an administrator, one check erases the second person from a workspace that it made. The person keeps everything outside that workspace. On a Guild with a database, this check alone takes more than two minutes, because Guild waits until no older request can write there any more.

One check starts a real worker process, kills it and starts another for the same agent. The agent keeps its id, gets the work back with its saved continuation, and can read its own past. Another agent cannot.

The checks prove what a Guild does. They do not prove that your product follows the rules for workers. [Two example products](examples.md) show code that follows them.
