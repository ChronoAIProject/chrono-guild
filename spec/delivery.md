# Event delivery

Guild stores a change and its events in one database transaction. An event exists if and only if the change happened. A separate sender delivers it, so a crash after the commit delays an event and never loses it.

## The event

Events are [CloudEvents 1.0](https://github.com/cloudevents/spec) in the JSON format. The schemas are in [events/](events/) and the list is in [Event types](reference/events.md).

```json
{
	"specversion": "1.0",
	"id": "evt_01kd2yq6v8w3x5z7a9b1c2d3e5",
	"source": "/v1/workspaces/wsp_01kd2yq6v8w3x5z7a9b1c2d3e4",
	"type": "work_item.offered",
	"subject": "wrk_01kd2yq6v8w3x5z7a9b1c2d3e6",
	"time": "2026-12-22T10:00:00.123Z",
	"datacontenttype": "application/json",
	"dataschema": "https://spec.chrono-ai.fun/coordination/v1/events/work_item.offered.json",
	"workspaceid": "wsp_01kd2yq6v8w3x5z7a9b1c2d3e4",
	"sequence": "0000000000000000042",
	"actortype": "member",
	"actorid": "mem_01kd2yq6v8w3x5z7a9b1c2d3e7",
	"data": {
		"work_item": {
			"id": "wrk_01kd2yq6v8w3x5z7a9b1c2d3e6",
			"key": "OPS-42",
			"revision": 3,
			"status": "queued",
			"root_id": "wrk_01kd2yq6v8w3x5z7a9b1c2d3e6",
			"assignee": { "type": "agent", "id": "agt_01kd2yq6v8w3x5z7a9b1c2d3e8" },
			"originator": "mem_01kd2yq6v8w3x5z7a9b1c2d3e7",
			"priority": "normal"
		},
		"candidates": [{ "type": "agent", "id": "agt_01kd2yq6v8w3x5z7a9b1c2d3e8" }],
		"offer": 1
	}
}
```

An event says what changed and holds ids and states. It never holds titles, goals, comments, results or progress text beyond the one short `progress` field of `run.progressed`. Read the resource for its content. `dataschema` is [a name and not a link](versioning.md#events).

`subject` is the id of what the event is about.

| Events | `subject` |
| --- | --- |
| `work_item.*`, `run.*`, `guidance.*`, `comment.*`, `artifact.*` | The work item |
| `ask.*` | The work item. For a question to the coordinator, which has none, the ask |
| `limit.reached` | What the limit belongs to. That is a work item, such as the root of a tree, or a department or the workspace |
| `connection.updated` | The runtime |
| `workspace.*`, `department.*`, `project.*`, `member.*`, `agent.*`, `trigger.*` | The workspace, department, project, member, agent or trigger |

## Guarantees

- **At least once.** The same event can arrive again. Its `id` stays the same.
- **Ordered within a workspace.** `sequence` rises in commit order. One subscriber receives one workspace's events in that order. There is no order between workspaces.
- **To each runtime what it may see.** A runtime gets the events about the work of its agents, about what they asked and were asked, and about the agents themselves. With the scope `workspace_read`, it gets those of the whole workspace. [Workers](workers.md#connect) has the exact rule. They come as they happen, also while a run goes on. So a runtime never has to ask Guild again and again whether something has changed.
- **Gaps are normal.** A subscriber gets only the events it may see, so the numbers it receives can skip. A gap does not mean loss.
- **Replay.** Guild keeps every event for one year, except `run.progressed`, which it keeps for at least 30 days. A subscriber can go back to any position in that year. [Deleted events](#deleted-events) says what happens with an older one.

Two events can describe the same resource before you process the first. Compare `revision` and read the resource for its current state.

## Deleted events

Guild deletes an event when it is one year old. A connected runtime that has not received it keeps it longer, also while its delivery is suspended.

One type goes sooner. `run.progressed` says how far a run was at some moment, and the run itself has its last progress. Guild keeps it for at least 30 days, and for a connected runtime until it has received it. After that it can be missing between two others, and nobody gets an error for it. No other type goes before its year is over.

Whoever asks for events after a position that is too old gets `events_gone` with status 410. So nobody misses an event of another type without knowing it.

The same answer comes after a restore of Guild's database from a backup, for a position from the time since that backup. Guild no longer knows what happened then. A position from before the backup still works.

`conflict` holds two positions:

| Field | Meaning |
| --- | --- |
| `newest` | The position of the newest event |
| `oldest` | The earliest position from which every later event is still there, except old `run.progressed` |

Open the stream after `newest`. Then read the current state of what you follow. In this order you miss nothing. The Rust client does the first step by itself and says `Heard::ReadAgain` before the first event. A list has nothing to go on with, so it fails and `Error::events_gone` has the positions.

When a connected runtime holds events back for more than a year, the admins get one `events_held` entry in their inbox. They can repair the runtime, skip the events with `seekConnection`, or disconnect it with `removeConnection`. A runtime that is no longer connected holds nothing back. It still hears of its disconnection, but not of the events that are too old.

## Push

Guild sends a `POST` to the runtime's URL with a JSON array of 1 to 100 events, up to 1 MiB. All events in one request come from one workspace.

```http
POST /guild/events HTTP/1.1
Content-Type: application/cloudevents-batch+json
webhook-id: dlv_01kd2yq6v8w3x5z7a9b1c2d3e4
webhook-timestamp: 1797940800
webhook-signature: v1,<base64>
```

Answer any `2xx` within 10 seconds after you have stored the batch. Do the work later.

Guild sends one batch at a time for each runtime and workspace. The next batch waits for the answer to this one. That is what keeps the order. A slow or failing receiver for one workspace does not delay another workspace.

Any other answer, a redirect or a timeout is a failure. Guild sends the same batch again with the same `webhook-id` and the same body. The waits are 1, 2, 4, 8, 16, 32, 64, 128 and then 300 seconds, each with up to 20 percent added at random. `Retry-After` on `429` or `503` is respected up to one hour.

Before every attempt, Guild checks the connection and its scopes again. If the runtime may no longer see an event in the batch, Guild drops the batch and builds a new one with a new `webhook-id`. The ids of the events stay the same.

When a workspace disconnects a runtime, Guild still sends what came before, up to and including the `connection.updated` that records it. Guild checks these events against the scopes from just before the disconnection. So the runtime learns that its runs were revoked. Guild tries these last batches for 24 hours. A narrowed scope works in the same way for the events that revoke runs.

After 24 hours of failures the connection becomes `suspended` and the workspace admins are told. Guild then sends nothing more by itself, also when your receiver works again. No event is lost, however long it takes. `resumeConnection` continues from the same position. An admin can call it, and so can the runtime. So a runtime with `push` delivery that was away for a day looks at `delivery_state` when it starts. `seekConnection` moves the position back to replay or forward to skip. To replay everything, send `0000000000000000000`, which is before the first event.

A single failure and the retry after it cause no event. Only connecting, disconnecting, new scopes, suspension and resumption send `connection.updated`. Read the connection to see whether Guild is retrying.

### Verify the signature

The scheme is [Standard Webhooks](https://www.standardwebhooks.com/) with a shared secret, so existing libraries work.

1. Take the secret, remove `whsec_` and decode the rest as standard base64. The result is the key.
2. Join `webhook-id`, `.`, `webhook-timestamp`, `.` and the raw request body. Use the bytes you received, before any JSON parsing.
3. Compute HMAC-SHA256 and encode it as standard base64.
4. Split `webhook-signature` at spaces. Accept if any entry that starts with `v1,` equals your value. Compare in constant time. Ignore other versions.
5. Refuse a timestamp more than 300 seconds from your clock.

If the check fails, answer `401` and store nothing. For Guild that is a failure like any other, so the batch comes again.

Each retry has a new timestamp and signature. Test your code against [signing/vectors.json](signing/vectors.json).

`rotateRuntimeSecret` returns a new secret. For 24 hours, or the overlap you choose, each request carries one signature for each secret. At most five secrets count at once. Add the new secret on your side before you remove the old one. After a leak, choose an overlap of zero.

The runtime's owner can change its address or its kind of delivery with `updateRuntime`. A change from `stream` to `push` returns a new secret. A change of `principal` or `delivery` closes the open stream.

### Addresses

The URL must be HTTPS on port 443 or 8443. Only [the mock](../docs/kit.md#start-the-mock) also takes HTTP, to your own machine. Guild resolves the name, refuses any private, loopback, link-local or reserved address, and connects to the address it checked. It never follows a redirect.

## Streams

Streams are server-sent events. Each has an `id`, an `event` with the type, and a `data` line with one event. In `streamEvents`, the `id` is the event's `sequence`. In `streamRuntimeEvents` it is the event's own `id`, and `Last-Event-ID` has no effect there.

| Stream | For | Starts |
| --- | --- | --- |
| `streamRuntimeEvents` | A runtime with `stream` delivery. Covers every connected workspace | After each workspace's acknowledged position |
| `streamEvents` | User interfaces. Covers one workspace | After `Last-Event-ID`, else after `after`, else now |
| `streamRunLog` | Watching one run | After `Last-Event-ID`, else at the start |

A runtime calls `acknowledgeEvents` after it stores events. One call for each workspace with the highest `sequence` is enough. Without it, the next stream repeats everything since the last acknowledgement. Send the stream's id with it, from the `Stream-Id` response header. A second stream for the same runtime closes the first, and so does `seekConnection`. An acknowledgement from a closed stream is refused, so a late one cannot cancel a replay. [Two processes](#two-processes-of-one-runtime) of a runtime take the stream from each other. After `429` or `503`, keep the stream and [send the position again](workers.md#start-work).

Lists of events and log entries return `through` and `more`. Send `through` as `after` to continue. It can move forward even when `items` is empty, because you may not see every event.

**A history for people.** `listEvents` with `order=newest` reads backwards. Send `through` as `before` to continue. Both the list and `streamEvents` take these filters, and all that you send must fit.

| Filter | Finds |
| --- | --- |
| `work_item_id` | Events about one work item |
| `root_id` | Events about a root and all work below it |
| `agent_id` | What this agent did, events about its work, runs, asks and messages, and [comments that name it](workers.md#find-the-comments-that-are-for-you) |
| `type` | One type of event |

Events hold no titles. The list adds `work_items` with the key, title and root of the work that the events on the page are about, as they are now. Work that you may not read is left out there. A filter never shows an event that you would not see without it.

A page of a filtered history can be empty and still have `more`. Continue until `more` is false. Events are kept for a year, so the history ends there. `run.progressed` is [kept for less](#deleted-events).

A user interface should list first and stream second. Every list has `as_of`. Start the stream with `after` set to that value and nothing is missed.

Guild sends a comment line as soon as a stream is open, and then every 15 seconds to keep proxies from closing an idle one. If 45 seconds pass without a byte, the stream is broken. Close it and [open the next one](#when-a-stream-ends).

Keep the stream of a runtime open for as long as its agents can work. After 3 minutes without one, they show as [`offline`](coordination.md#who-may-start-an-agent) to whoever chooses an agent. Only an agent that comes with a key of its own does not.

**Say that the stream arrives.** A computer that falls asleep or loses its network does not close its stream, and Guild can take it for open for a long time. A runtime that can go away like this calls `confirmStream` with the `Stream-Id`, right after it opened the stream and then once a minute.

- This is optional. Guild expects it only for a stream that was confirmed at least once. Nothing changes for any other
- Guild closes such a stream when nothing has confirmed it for 3 minutes. An acknowledgement confirms it too. The agents show as `offline` at the same time. An outage of Guild itself closes no stream, and the 3 minutes start again after it
- `409 invalid_state` means that the stream is closed. `conflict.status` says [why](#two-processes-of-one-runtime). Only the open stream can be confirmed, so an old process cannot keep the stream of a new one alive
- After any other refusal, keep the stream and try again a minute later. An older Guild answers `404`, and the stream stays open as before
- It takes nothing from the limits that your other requests share
- Measure the minute by the time of day. The clock that programs use for waiting can stand still while a computer sleeps

### When a stream ends

Every stream ends at some time, and that is no error. Guild closes it when the caller's token expires or their access ends, and when it restarts. It also closes a stream when the part of Guild that serves it can no longer check who reads it, and another part can. An assertion from the NyxID proxy expires soon, so a stream that came through the proxy can end every minute, again and again.

- **Open the next one at once,** also if the last one was short. Open at most one in a second
- **Nothing is missed if you say where to go on.** With `streamEvents`, send the `sequence` of the last event that you got, as `Last-Event-ID` or as `after`. If no event came, send the same position as before. Without one, the stream starts now, and what happened in between is not in it. The stream of a runtime goes on after your last acknowledgement by itself
- **Wait only after a try that brought no stream.** Begin with one second, and wait twice as long after each further one, up to 30 seconds. Never wait less than `Retry-After` says. `identity_unavailable` is such a try too. It reached a part of Guild that cannot check you now, and a later one can reach another part. Do the same if you cannot store what a stream brings, because the next one brings it again at once
- **After a stream that was open, begin with one second again.** If you do not, the wait only grows, and in the end you hear of everything half a minute late
- **For the stream of a runtime, first ask why it ended.** The next section says how

### Two processes of one runtime

A runtime has one stream. If somebody starts its program twice, or an old process is still there after an update, each new stream closes the other one. This does not happen with `streamEvents`.

- **Ask why it closed before you open the next one**, with `confirmStream` for the stream that closed. It gets `409 invalid_state`. In `conflict`, `status` is `replaced` when a newer stream of this runtime is open, and `closed` when none is. `204` means that Guild still takes your stream for open, so only the line broke. After `closed` and after `204`, open the next one at once. Do the same if you get no answer
- **After `replaced`, another process works for this runtime.** That holds if you have opened no newer stream yourself. If you have, `replaced` can mean your own, for example in the answer to a late `acknowledgeEvents`. The older process should stop, or tell whoever runs it
- **If it goes on, it waits as after a try that brought no stream,** and longer each time. Otherwise the two take the stream from each other every second. Both hear of the same questions, and both can pay for an answer

If opening a stream gets `503`, a part of Guild has as many open streams as it takes. Another part can have room, so try again after `Retry-After`. The last places are for `streamRuntimeEvents`, so that open pages do not keep an agent from its events.

## How fast

The target from commit to the first byte sent is 250 ms at the 95th percentile and 1 second at the 99th, with a healthy receiver and no batch already waiting for an answer. The receiver's own time is not included. On one laptop, with two replicas and one new work item about every 50 ms, 600 events reached the receiver within 14 ms at the 95th percentile and 15 ms at the 99th. That counts from the start of each transaction to the arrival, so it includes the commit. It has not been measured on real infrastructure or under load. The measurement is part of the service's tests and can be repeated.

If the shared cache between replicas is down, Guild learns of new events from the database instead. The target does not apply then, and nothing is lost.

If the database is down, no change is stored, so no new event can arise. Push waits, and events from before the outage are sent afterwards. An open stream stays open, with its comment every 15 seconds, and goes on after the outage.

Guild normally sends events as soon as it hears of them. In case a signal was lost, it checks for missed pushes every 15 seconds and wakes streams every 5 seconds to look for events. A replica that cannot hear signals from the shared cache wakes its streams every second.
