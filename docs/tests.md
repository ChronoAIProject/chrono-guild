# What the tests prove

Each row is a promise of the service with the condition under which its test passes. If you change how one of them works, extend its test. [AGENTS.md](../AGENTS.md#choose-a-test) says how to choose one.

`tests/replicas.rs` and `tests/failover.rs` in the service prove the rows about claims, crashes and repeated delivery, on real processes. `tests/valkey.rs` proves those about the shared limit, the lost replica and Valkey stopping. The conformance checks also run there, with every request going to the other replica than the one before.

They use a real MongoDB and a real Valkey. Those marked with a star run at least two replicas.

| Test | Passes when |
| --- | --- |
| Claim race * | Many workers claim one work item through both replicas and exactly one gets it |
| Crash, lease and fence * | A worker dies, another finishes, and every later write by the first is refused |
| Crash between commit and send | The event still arrives |
| Large step against small writes * | An agent with 300 queued work items claims one, while the other replica writes 20 times a second |
| Silent database | Requests end within 14 seconds, and readiness fails within 4 |
| Repeated delivery | A receiver that answers late gets the same `webhook-id` and body again |
| Same agent, new executor * | The executor of an agent is killed and replaced. The same agent id gets the work and the last continuation, and can read its own past. Another agent cannot |
| Agent moved to another runtime | It keeps its id, history and open work. The old runtime is refused |
| Replay | A subscriber goes back and gets the same events in the same order |
| Tenants | Every operation on another tenant's id looks the same as on an id that does not exist |
| Shared rate limit * | Calls through both replicas together get exactly the limit. When Valkey is slow, each call above it is one that a replica allowed from its own share |
| Script in Valkey for the shared rate limit | On 5,000 random requests that count toward one to four limits, it lets in, refuses, names the wait and stores exactly as the [proven rule](decisions/0013-verus.md) says |
| Events between replicas * | A write through one replica reaches a stream on the other |
| Same agent, old run * | An old run of an agent that has claimed again cannot create a child, ask, withdraw an ask, comment, add an artifact or change a blocker |
| An agent with its owner's identity * | It cannot answer an ask put to the owner, or switch itself on |
| Token of another app * | A valid NyxID access token issued to a client that is not listed is refused. So are one with no `client_id`, a refresh token, and an assertion made for another service |
| Agent that calls by itself | A person registers it with its key in one step, and it appears in no list of runtimes. Members register their own and give it no more than `work_perform`. Work for it is refused until something came with its key and again 3 minutes after the last time, on each replica. A question can wait. A trigger's work goes to somebody else. It stays the same agent after an older version changed it, and when it gets a runtime. With its key and the id of the workspace, it finds itself and its owner |
| Key of an agent | The agent says that it is unused, works, belongs to someone else or has ended, on each replica and live. A key that has ended never works again |
| Something that is not a person | A delegated token, a service account's token, a runner's token, an agent key and an assertion are each refused for every operation that needs a person. This holds whether the assertion names a listed app, an unlisted app or no app |
| Something new from a later version | The Rust client reads every answer and every event with a new field, a new word or a higher number in each place where [the rules](../spec/versioning.md#what-a-client-does-with-something-new) allow one. The runner still tells an agent that its part has ended |
| Answer that a person confirmed in a chat | It counts for each kind of ask, and the audit says how it was confirmed. Another ask, another body, an earlier or later revision, an expired or withdrawn token, an agent beside it, a second entry and an unknown field are each refused. So is a person who lost the role for it |
| The same answer sent six times at once * | One answer. Each repeat gets it again, also with a new token for the same confirmation |
| Token for one answer | It is refused for every other operation of the contract |
| [Set-up approved on a page](../spec/security.md#one-request-approved-on-a-page) * | The four requests in the guide set the coordinator and limits, create two departments with leaders and schedule daily work. A stale revision, a different workspace, a higher ceiling, a shorter period or a null limit leaves the workspace unchanged. A repeat returns the first answer without undoing later changes. Only `person_required` says whether a page can help |
| Agent key | A tied key acts as its agent only, also when the proxy names it. An untied one is refused and never counts as its owner. After a rotation the agent keeps its id and its past |
| A stopped child | The parent's agent cannot close it, replace it or resume it |
| Work done in parts | Whoever did a child cannot review the parent |
| [Commands](runner.md#let-an-agent-run-your-commands-and-nothing-else) * | Only a listed command runs. Its report identifies the checkout and counts raw output before the log hides secrets. Inputs stay in variables. The runner reports exit codes, signals and timeouts, ends children on loss of work, starts over after a crash and passes asks to a person. A model can return the same values. The holder of the accepted run tells the two apart |
| [Review of a part](runner.md#what-an-agent-is-asked) * | Naming the worker as reviewer creates no part. A missing or private reviewer gets an explanation. The lead sees the same open review in `look` and the next briefing. The briefing shows `reviews: []` for a child without a review and omits `reviews` for a blocker whose asks the lead cannot read. After one change request the same worker submits again and the lead sees who approved the second run. With `reviewer` set to `me`, a person accepts the first run after a stop. An agent that cannot read a blocker's runs sees the result and a note without a claim of acceptance |
| Review notes * | `give_work` names the reviewer and warns if the same reviewer already has the review. It still creates the check. It explains why the original worker cannot take the check. It shows nonempty details in order, even for unknown codes, and omits `notes` when none remain. If a note lacks `detail`, the lead hears how to find the part. Repeating the call with the fields in a different order creates no second part |
| [Saved input on a part](runner.md#pass-saved-material-to-a-part) * | Only agents with the same owner get a copy by default. The lead can share it with another owner or hold it back. A person and a department get no copy by default. A second split keeps the source or the notice, and a lead cannot pass on what it never got. The briefing and `look` show the copy apart from the goal. The member cannot read the parent. A lookup without an answer creates no part. After a lost create response, a repeat with reordered fields reads nothing and returns the first answer for the one part. A supplied input is refused. A saved input of 65,536 bytes fits |
| Assignee that goes away | The leader or a person is told |
| Work for a role | Whoever has the role gets it, also two departments below, and nobody else can claim it. The leader is asked at once if nobody can take it, and not if they are only busy. The ask ends as soon as somebody below can take it |
| Check of a work item by whoever worked on it | It is refused by name, and left out of an offer. Somebody who gets a part of the work after the offer cannot claim the check either |
| Review by a role | Somebody with the role gets it who did none of the work, and of several the one with the least to do. Whoever sent the work back gets it again. If nobody with the role can review, the leader does, and a new leader gets only those reviews |
| Question to a person that goes through a lead | The nearest of four leads that can answer gets it. The person gets it when that one passes it on, is late or is gone, and at once if none can answer or the period is used up. The coordinator, a leader and whoever got the work from this person ask them directly |
| Disconnected runtime | It receives the events that revoke its runs, and nothing after them |
| Repeated claim after the run ended * | It answers `stale_fence` and starts nothing |
| Message in a running turn * | The creator of a root, the holder of a parent and a neighbour each reach a worker that holds a run on the other replica, and the worker answers. Both runs go on with the same fence |
| Message to a busy requester * | It arrives in the run that the agent has on another work item |
| Message with no run to take it | Without `restart` or `creator_ref`, it starts nobody and is in the next briefing. It is there again if the worker dies before `takeGuidance` |
| Message to a creator outside a run * | An agent with no run creates a root with `creator_ref`. The worker's message reaches its runtime at once, with the reference and no `run_id`. The agent takes it with no fence, and it is in no later briefing. Another agent of the same runtime cannot take it |
| Creator that answers its person * | The root completes, fails, is canceled, is rejected and waits. Each event carries the reference. The example worker continues that conversation once for each event, also when the event arrives twice, and starts no other one |
| Who sees `creator_ref` | Only the runtime that set it, in reads, lists, pushes and streams. A person, an admin and a runtime with `workspace_read` do not, and nobody does after the agent moved |
| Two agents that wake each other through new roots * | They stop at `max_follow_ups`, which is 25 when nobody set it, also when one turn creates several roots at once through both replicas. `max_messages` goes on counting over the line. A person is told once, and a root without `follows_id` starts a new line |
| False `follows_id` | A work item that another agent created, or that does not exist, is refused in the same way |
| Message to someone who is not beside, above or below | It looks the same as for a work item that does not exist |
| Two agents that answer each other for ever | They stop at `max_messages`, both runs go on, and a person is told once |
| Agent that asks without end | It has at most 20 open questions on a work item and stops at `max_asks` over the line, also through both replicas at once. Its run goes on, people are told once, and people can still ask |
| Long list for a caller who may see little | Each call ends after a bounded number of records. Following `next_cursor` gives everything once |
| Work that an agent gave away | Its creator gets every move and each new assignee. Without `creator_ref` they start nobody |
| Comment | People and the holder add it, and people also after the end. It starts nobody, and the next briefing has the latest 50 |
| Long discussion | Words find each comment that has them once, in both orders, also when pages between are empty. A list begins at a known comment in both directions, and one of another work item is as unknown as one that nobody wrote. The number of comments is right for those from before an update, and whoever cannot read them does not get it |
| Comment that names an agent | The agent finds it with its own id through both replicas, in the list and live, and nobody is started. Only an agent that can read the work can be named. For every other id, the refusal is the same |
| Agent that takes part in a conversation | It reads the open work and comments without a run. The others hear it live, and nobody is started. It cannot name itself. When it is off, removed or no longer in the named department, or the work is closed, it is refused. Comment 61 of an agent in an hour and comment 201 of all are refused with the time when there is room again, also if they arrive at two replicas at once |
| Artifact during the work | Only the holder and people add it, and nobody after the end |
| Work item that is full | Comment 10,001 and artifact 1,001 are refused by the name of their limit, also when the artifact comes with a result. The run goes on |
| List of very large records | A page ends after about 2 MiB, in both orders, and following `next_cursor` gives everything once. A tree of them and the names in a list of events are complete |
| Very large results behind one work item | The briefing stays small and says which results are not whole. The worker reads those in full, and nothing else of that work |
| Workspace that goes to another owner | Its own agents stop at once, and their work and questions go back. Only the new owner switches them on. Until then, one that comes later is off too, a question to it is refused and a review goes to a person. Each cost stays with whom it belonged to when the run began |
| Agent or trigger that is switched off | Only whoever did it switches it on again: its owner, an admin or the new owner of the workspace. If two did it, both must. To register the agent again changes nothing |
| Agent that only gives work | Nobody can choose it, and the refusal names the field. What it had goes to a leader or a person, and its run goes on. It still creates work and hears how that ends |
| Question to an agent that is paused or switched off * | It is refused, and an open one goes to a person at once, also if both happen at the same moment through both replicas. A review goes to a person. An answer that the agent had begun counts once, if nobody was faster and it still has the right to answer |
| Agent of a `viewer` | Its run ends without an attempt, its work waits, its questions go to a person and nobody can choose it. It goes on when its owner is a `member` again. If the role in the organization is too low, the run ends with the lease, also without an attempt. Silence of NyxID is never taken for such a role. While NyxID is slow, only the leases that need its answer end later |
| Escalation contact with a lower role | Someone else takes the place and gets the open questions |
| Names and addresses | A name of two lines or without anything to see is refused, and so is an address that a browser would run. What is stored from before can be read, and be sent again unchanged |
| Who appoints admins | An admin manages everyone below, can step down and leave, and cannot make or remove an admin |
| Whoever leaves | Everyone but the last owner can go, with any role here and in NyxID, also with none there and while NyxID does not answer. What an admin switched off stays off when they come back |
| [Erasing text](../spec/security.md#erase-a-person) from a large work item * | The replica removes text in batches. If it stops between batches, other replicas finish the erasure and keep what other people wrote during it |
| Runtime that does no work | Without `work_perform` and `workspace_read`, it is refused the directory and sees only its own agents |
| Claim that names no agent | A program is refused, also with the identity of a person |
| Change to a project | Only admins, its lead and the person who created it can make one. An agent that leads it changes the description only. Each is on record |
| Deleted trigger | It fires no more, its webhook is unknown, and its work stays. A workspace that had 200 can add one |
| Issue at GitHub, told of eight times at once * | One work item, through both replicas. Each repeat gets the first answer, also 3 days later. After 7 days it is too old |
| Issue of a stranger | It waits in the backlog, and nobody is asked. It starts once another person puts the label on it, and not for a label from its author or a program. The hundred and first is left out |
| Issue that is closed at GitHub | Its work item is canceled if nobody ever had it. Otherwise the work goes on |
| Message with another signature, or about something else | It is refused, or left out with the reason. Guild keeps nothing of it, and no log has its text |
| Several changes to one work item at once | One with the newest revision wins, through both replicas, and each field is on record |
| Agent that raises a limit it was given | Refused. Only a signed-in person raises or removes a limit |
| Blockers in a loop, also through a parent and its children, and two halves at once * | Refused |
| Hand-off | The next holder reads the note. Hand-offs count over the whole tree. At the limit the run ends, its report is kept and a person decides |
| Inbox | A question, new work, a mention, the end of watched work, a passed `due_at` and a used-up limit reach the right person once. A mention leads to its comment. An answered question archives itself. Whoever left sees nothing |
| Audit | Each change of access and each refusal is on record. Only admins read it |
| Review | The reviewer sends work back with feedback and accepts it later. It stops at `max_revisions`. `createWorkItem` explains automatic review and repeats the original notes. For `review_open`, only open checks assigned to or held by the same agent or member count toward the limit. An open review ask takes precedence |
| Separate checks | Queries for checks without a role read only the fields that a review note needs. `reviewer` names the active run holder. Without an active run, Guild names the submitting agent only if known and the check is `in_review` or `completed`. Otherwise it names the assignee, if any |
| [Review history](../spec/workers.md#two-ways-to-get-a-review) | `getWorkItem` and briefings show up to 20 reviews per item, oldest first. Hidden checks count toward the read limit. If a count or byte limit cuts either read, Guild omits `reviews` for items with no visible match. It also omits the field if the caller cannot read the item's asks, and throughout the workspace until all asks and work items have their search fields. Only `[]` means no visible reviews |
| [Time taken](../spec/coordination.md#finished-tasks) | The first claim survives a handoff, a review and a restart. Reports count only tasks without children and give no partial averages during an upgrade or above the range limit |
| Reviewer who is gone or late | The escalation contact reviews. If they did the work too, a person decides |
| Department with room for one * | Three workers claim three of its work items through both replicas and one gets a run. The others are offered when it ends, when the limit rises, or when the work moves away |
| Limit on the runs of a period * | 20 claims at once through both replicas start exactly 5 runs. New replicas and an emptied Valkey know the count. Work goes on by itself when there is room |
| Limit on the spend of a period | Only the run that reports too much ends. A person can let one work item go on |
| Work that a limit holds | It names the limit, whose it is, its numbers and when there is room, and the refusal of a claim names the same. A caller who may not read limits learns only that there is one. A higher limit lets the work go on by itself |
| Cost that nobody reported | A work item counts its runs and asks of unknown cost, and the usage report has the same number. The first spend takes it down, also long after the run. Work from before the count has none, also after new runs |
| Department with agents of several owners | Each gets only offers that its `access` allows for the originator and for whoever gave the work. A named reviewer gets no part of what they review |
| Worker of a department who goes away * | Someone else in the department goes on. If nobody can, a person decides |
| Offer that nobody takes | It repeats, reaches a candidate that has room, and then reaches a person |
| Pause that ends when a child fails * | The parent is offered once for each failure in its run, also when two children fail at once and when the clocks of the replicas differ by minutes. The other children go on |
| Work that goes in circles, by short pauses, long pauses and questions between agents | It stops at `max_returns`, and other work continues |
| Revoked and downgraded in NyxID, with the event * | Both replicas refuse within 5 seconds |
| The same with the event lost * | Both replicas refuse within the limit |
| Slow answer against a clear * | An answer from before the clear is never stored, whichever arrives first |
| Clear while Valkey restarts * | After the restart, neither replica uses an entry from before the clear |
| Clear while one replica has lost Valkey * | The other replica stops using the entry within 5 seconds, also when the first one received the event |
| Generation lost while an entry still lives * | The entry is not used again |
| Slow answer from NyxID * | The entry ends at its limit, counted from the question |
| One replica without Valkey * | A caller who uses both replicas gets at most twice the limit |
| Repeated and out-of-order NyxID events * | The result is what NyxID says now |
| NyxID down | Entries end at their limit, person-only operations are refused, no run is lost, and no offer or ask times out. A dead worker still expires when NyxID fails again and again |
| Withdrawn permission * | The next request is refused, on both replicas |
| Lost replica * | A replica dies while it holds background work, and the other continues it |
| A known text in every field * | It is in no collection, in nothing that was sent to Valkey and in no log. The same search finds it in a database that is not sealed |
| Sealing a database that has data * | Work goes on, a replica crashes in the middle, and at the end nothing is stored as plain text |
| Copy of the database with another key | No replica starts. With the right key everything can be read |
| Valkey stopped, emptied and restarted during work * | No work and no event is lost or doubled, and limits still apply |
| The first hour with the mock | The calls that [the kit](kit.md#call-it-without-rust) shows with `curl` run as they are written there, and the work is completed. The first push comes after the secret that checks it. A call of the sample's program that names no agent is refused |
| Time from commit to send * | The target in [Event delivery](../spec/delivery.md#how-fast) is measured |
| Write rate of one workspace * | The number is measured and written into [decision 4](decisions/0004-workspace-order.md) |

A plain `cargo test` skips the measurements in the last two rows, so run [`tests/measure.rs`](../crates/guild-service/tests/measure.rs) with `cargo test --release -p guild-service --test measure -- --ignored --nocapture`.

`tests/streams.rs` proves the rows about replay, events between replicas and withdrawn permission for open streams. `tests/runtimes.rs` proves those about an agent that moves. `tests/own_ids.rs` proves that an `external_id` names one thing, also when many requests come at once. `tests/creators.rs` proves those about `creator_ref`, `follows_id` and work that an agent gave away. `tests/messages.rs` proves those about messages. `tests/asks.rs` proves those about asks, and `tests/pauses.rs` those about pauses and work that goes in circles. `tests/products.rs` proves that an example product continues a conversation once for each event, also when all events come again, for work that waits and completes.

## Executable test scripts

When a test writes a script, a process started by another test can inherit the open file.
Linux then refuses to run the script with `Text file busy`. The builder, runner and sample tests
use a [helper](../scripts/test_script.rs) that pipes the script to `tee`. Only `tee` opens the new file
for writing. Once it exits, the helper makes the file executable and moves it into place.

## WebAssembly contracts

See [Build a contract](contract-builder.md) for source checks and proofs.
To test rollback with a second server, set `GUILD_TEST_PREVIOUS` to a directory containing the
`guild` binary with the previous search fields for contract versions. With the test stores running,
run `cargo test -p guild-service --test contract_runs either_server_can_save -- --ignored`.
Both servers save versions in one database. The older server rewrites a version before the new
server starts again and finds all the waiting versions.

The `builds` tests use two servers and a builder that answers over mutual TLS.
Set `GUILD_TEST_BUILD_READER` to the directory with a `guild` binary that reads build
records to exercise rollback with that binary. Otherwise the test uses a server with builds off.
To try the [real builder](deployment.md#workflow-builder), start it and set
`GUILD_TEST_BUILDER_URL`, `GUILD_TEST_BUILDER_CA`, `GUILD_TEST_BUILDER_CERT` and
`GUILD_TEST_BUILDER_KEY` to the corresponding client settings. Run
`cargo test -p guild-service --test contracts closed_builder_can_build -- --ignored`.

The [contract runtime](decisions/0014-program-engine.md) has its own tests. They need no service or database.
Run these commands at the repository root with the pinned Rust toolchain.

```sh
rustup target add wasm32-unknown-unknown
crates/program-engine/tests/fixtures/build.sh
cargo test --locked -p program-engine
cargo test --locked --release -p program-engine -- --nocapture
```

CI rebuilds the [Rust guest](../crates/program-engine/tests/fixtures/adapter.rs) on Linux amd64 and macOS arm64
and compares every byte with the checked-in module.
[The fold](../crates/program-engine/tests/fold.rs) checks its SHA-256, every state and order, and the exact fuel.
Starting takes 25 units. Each of 60 successes takes 44, for a total of 2,665. One unit short must stop the call.
[The other tests](../crates/program-engine/tests/program_runtime.rs) check invalid modules, traps, bounds and concurrent calls.
The release run also exercises the full fuel budget.

## JavaScript and TypeScript replay

The [guest guide](../crates/program-engine/guests/README.md) gives the build and test commands for the optional
`code` feature. The [replay suite](../crates/program-engine/tests/code_replay.rs) checks history prefixes,
out-of-order answers, the first difference, isolation, limits, original source positions and fuel.
It verifies the log and open request numbers even after a fault, and counts the full size of a cut result.
In release it also replays all 51 prefixes of a run with 50 serial answers.
The same CI job checks guest hashes and runs the contract tests with the feature off and on.
