# Work on Chrono Guild

Guild coordinates work between people and agents in a workspace.
Products run the agents and call Guild to claim work, hand it on, and report results.
Guild keeps one current holder for each assignment and records what happened in order.

## Find the right place

Start with [how work moves](spec/README.md). Pick the part you want to change.

| Change | Where to start |
| --- | --- |
| Types, HTTP operations, events, and work states | [guild-contract](crates/guild-contract/src/) |
| Workflow orders, frames, gates, and history proofs | [guild-contract-kit](crates/guild-contract-kit/src/) |
| Check a contract and build its module | [contract-builder](crates/contract-builder/src/) |
| Add or update a built-in contract | [contracts/built-in/](contracts/built-in/) and [the guide](docs/contract-builder.md#add-a-built-in-contract) |
| Handlers, storage, background work, and the mock | [guild-service](crates/guild-service/src/) |
| Shared counters, caches, and wake-ups | [guild-valkey](crates/guild-valkey/src/) |
| Rust calls, delivery, and retries | [guild-client](crates/guild-client/src/) |
| Checks against a running server | [guild-conformance](crates/guild-conformance/src/) |
| Running an agent on its owner's machine | [guild-runner](crates/guild-runner/src/) |
| Sample products that work together | [guild-examples](crates/guild-examples/src/) |
| Rules for callers and the generated contract | [spec/](spec/) |
| Guides, operations, and decisions | [docs/](docs/) |
| Board and browser tests | [web/](web/) |
| Client builds outside the workspace on supported Rust versions | [compat/](compat/) |
| Local checks and CI entry points | [scripts/](scripts/) |
| A new version and its tag | [Release a version](docs/releasing.md) |

## Check a fresh clone

Install Git, rustup, a C compiler and linker, OpenSSL with `-addext`, curl, and Docker with Compose.
Start Docker. Use a POSIX shell at the repository root.
rustup reads [rust-toolchain.toml](rust-toolchain.toml) and installs Rust, rustfmt, and Clippy.
If a nested build reports incompatible crates, check that child processes use the same Rust version.
Rebuild in a clean target directory after correcting it.
For the docs use Python 3.9 or later. For the board see the [Node setup](README.md#if-you-work-on-guild).

If another checkout runs here, first set a distinct `COMPOSE_PROJECT_NAME` and choose unused ports for
`GUILD_TEST_MONGODB_PORT`, `GUILD_TEST_VALKEY_PORT`, and `GUILD_TEST_CONFORMANCE_PORT`.
Use the same settings for every step, including cleanup.

Run these parts in order. Times vary with the machine and the build cache.
On an Apple silicon Mac the first lint took about 7 minutes including waits for the compiler.
These times are for a second run with dependencies built, excluding time in the build queue.

```sh
scripts/rules                  # check crate dependencies, formatting, Clippy, and generated files
scripts/prove                  # prove the rules and check that planted mistakes fail
scripts/check.sh suites        # about 11 min for the tests once compiled
scripts/check.sh units         # 46 s, run unit and documentation tests
scripts/conformance.sh         # 77 s, build and call a fresh mock
python3 scripts/check_docs.py  # under a second, check Markdown links and contract names
python3 scripts/check_contract.py  # under a second, find what the newest version has and this contract lacks
```

Use [rules](scripts/rules) and [prove](scripts/prove) on Linux x86-64 or an Apple silicon Mac.
See [the proof guide](docs/proofs.md) for the reports and the checks available on other platforms.
[check.sh](scripts/check.sh) with no arguments runs lint, suites and units.
Each part prints `all checks passed` on success.
[conformance.sh](scripts/conformance.sh) starts and stops its own mock.

The suites make a local certificate and start the [disposable stores](compose.yaml).
MongoDB 8 runs as a single-member replica set on port 28200. Valkey 8 uses TLS on port 28201.
To start the stores alone, allow about 6 seconds with the images on hand.

```sh
scripts/dev-tls.sh && docker compose up -d --wait
```

If MongoDB exits with code 137, check whether Docker killed it for lack of memory.
If so, raise the MongoDB memory limit in a local [Compose override](https://docs.docker.com/compose/how-tos/multiple-compose-files/merge/).
We used 5 GiB for the full suite.

The stores stay up between runs. Use `docker compose down` when done. This discards their data.

## Keep these rules

- [MongoDB is the only authority](docs/decisions/0006-valkey.md). Keep work and events safe even if Valkey loses all its data.
- Local locks only order requests on one replica. Keep the [transaction rules](docs/decisions/0004-workspace-order.md).
  When taking several locks, follow [http.rs](crates/guild-service/src/http.rs) and [turns.rs](crates/guild-service/src/turns.rs).
  Take the locks you need in order, starting with the heartbeat, then the workspace, then the runs.
- [Check the run and fence](spec/workers.md#hold-the-lease) in the transaction that makes the change.
  Use `Fencing-Token` on run calls and `Acting-Run` for work done on a run's behalf. Keep the [run log exception](spec/workers.md#run-log).
- [Make repeats safe](spec/http.md#repeat-a-request-safely). Replay the stored answer for the same caller, workspace, key, and request.
  Reject reuse for a different request. A repeated claim for an ended run gets `stale_fence`.
- Check [which requests count](spec/http.md#sizes-and-rates) in [limits.rs](crates/guild-service/src/limits.rs).
  A caller has a limit per workspace. People and products have separate rates across workspaces.
  Reports by a run holder are exempt from the deployment total, and so is a runtime that opens its stream or acknowledges.
- [Keep changes additive](spec/versioning.md). Allow extra response fields and unknown events.
  Read new values of extensible enums as `Unknown`. Treat an unknown work status as open.
- Leave a new request field out when it is absent, with `skip_serializing_if`.
  An older Guild refuses a field that it does not know, also with the value `null`.
- [Let old and new replicas run together](docs/decisions/0011-seal-the-text-of-work.md).
  Deploy readers for both formats before enabling writes in a new format.
- [Version search fields](docs/decisions/0009-stored-documents.md) so replicas can rebuild them for old documents.
- [Seal text](docs/decisions/0011-seal-the-text-of-work.md) from people and agents. Keep it out of search fields and Valkey.
  Keep [secrets and text](spec/security.md#secrets) out of logs, traces, metrics, and errors.

## Make a change

Look for the crate under `crates/`. File names refer to its `src/` directory.

### Add an operation

1. In `guild-contract`, add the types and an entry in `operation.rs`. Set access, repeat rules, responses, and errors.
2. In `guild-service`, write the handler beside related calls and register it in `http.rs`.
3. Add the call in `guild-client/src/lib.rs`, and a check in `guild-conformance/src/checks.rs` for the rules that any server must meet.
   A test in each of the two crates fails until both are there. Test success, refused access, and repeats.

### Add a stored field

1. In `guild-service/src/docs.rs`, give old documents a safe default. Test reading one without the field.
2. Check the document's sealing policy and what [erasure](spec/security.md#erase-a-person) must remove.
   If people or agents write the field, the suite `erasure` fails until its test fills it. Then it checks that the text goes.
   For a person's data, check `findPersonRecords` in `erasure.rs`, including workspaces the person left.
3. If a query needs the field, add it to the index in `docs.rs`. Raise that kind's version, such as `ITEMS_VERSION`.
   Check that `reindex.rs` visits the kind. Test a query after the rebuild.

### Add an event

1. Add the payload and its entry in `events!` in `guild-contract/src/event.rs`.
2. Store the event with the change through `Cx::emit` in `guild-service/src/cx.rs`.
   Check who can see it in `events.rs` and whether it changes rights.
3. Test [order and delivery](spec/delivery.md), including a caller who cannot see the event.

### Add a setting

1. Add the flag, environment name, default, and validation in `guild-service/src/settings.rs`.
   Hide secret values in help and errors.
2. Pass it to the relevant command. Test the default and an invalid value.
3. Document it in [deployment.md](docs/deployment.md). Change [compose.yaml](compose.yaml) if local stores need it.
   For request rates and bursts, update `LimitSettings` in `settings.rs`, `DEFAULTS` in `limits.rs`, and the [settings table](docs/deployment.md#limits).

### Record a decision

1. Check [the index](docs/decisions/README.md) and open pull requests for the next free number.
2. Add `docs/decisions/NNNN-short-name.md`. State the decision, why, the cost, and what would change it.
3. Link the record from the index and the guide it affects.

## Choose a test

- Test a pure rule beside the code. Test the wire format in `crates/guild-contract/tests/contract.rs`.
- For the service, see [what the tests prove](docs/tests.md).
  Extend the closest suite in [guild-service/tests](crates/guild-service/tests/).
  Follow `replicas.rs` and use `Guild::start(2)` to start two processes on one database. The proxy alternates requests.
  Race claims through both and check the stored result.
- For faults, follow `outage.rs` to cut a connection, or `failover.rs` to change the primary.
  Check what callers see both during the fault and after recovery.
- `commands.rs` counts how often a create, a claim, and a submit ask MongoDB. If yours adds one, read it with
  something else, for example with `Tx::load`. Otherwise raise the number and say why in the pull request.
  It also counts what an idle replica asks for. Look with `Store::look`, and add work that waits for a time to `Timed`.
- For a regression, run the new test on the old code first. Check that the intended assertion fails.
  Apply the fix and run the same test again. Include both results in the pull request.

## Send a pull request

1. For contract changes, run `scripts/check.sh --write lint`. This formats the code, regenerates the contract, and checks it.
   Review and commit the changes to [OpenAPI](spec/openapi.json), [events](spec/events/),
   [reference](spec/reference/), and [signing vectors](spec/signing/vectors.json) with the Rust source.
2. Describe changes callers or operators need to know in the newest part of the [changelog](CHANGELOG.md).
   If an older version cannot read what this one stores, for example because a field can now be absent,
   say so in the line **You can go back**.
   For a breaking change, follow [versioning](spec/versioning.md) and give migration steps.
   CI compares the contract with the newest tag and says which operation or field is missing.
   From `1.0.0` on, what is new raises the minor number of `CONTRACT_VERSION`, and nothing can go.
3. Use a short commit subject like `fix: reject a stale claim` or `docs: explain lease renewal`.
   Open against `main`. Say what changed, why, and what you ran.
4. Watch [CI](.github/workflows/ci.yml). The `rust` check collects lint, the split suites, units, and conformance.
   Compare the proof results for `guild-rules`, `guild-contract-kit` and the builder fixtures with `scripts/prove`.
   See [how to add a proof](docs/proofs.md).
   CI also checks the board in a browser, the runner on both architectures, client compatibility,
   docs, OpenAPI, deployment scripts, dependencies, secrets, and the service image.

## Report a security problem privately

Use GitHub's [Report a vulnerability](https://github.com/ChronoAIProject/chrono-guild/security/advisories/new).
Private reporting is enabled. Keep details out of public issues and pull requests.
