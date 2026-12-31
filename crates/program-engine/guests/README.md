# Replay a program

Enable the `code` feature on `program-engine` to use JavaScript or TypeScript.
Ordinary builds use the two checked-in Wasm files. The contract API needs neither guest.
The service has no dependency on this crate.

```rust
use program_engine::{Engine, Entry, Json, Language, Limits, Outcome, Program};
let engine = Engine::new()?;
let p = Program::with_tools(Language::Js, "return await tools.read(input)", &["read"])?;
let input = Json::from(42);
let first = engine.replay(&p, &input, &[], Limits::CODE)?;
let Outcome::Waiting(asks) = first.outcome else { unreachable!() };
assert_eq!(asks[0].name, "read");
let history = [Entry::Ask(asks[0].clone()), Entry::Answer(1, Ok(Json::from(7)))];
let last = engine.replay(&p, &input, &history, Limits::CODE)?;
assert_eq!(last.outcome, Outcome::Done(Json::from(7)));
```

## Record one answer at a time

The host chooses and records the order of answers. Append one answer or rejection,
replay from the beginning until idle, then record all new requests in order before
appending another answer. Check authority for each request, including a direct
`request(name, args)`. Record requests before dispatch and never dispatch a recorded
request again.

```js
return Promise.all([request('a', 0), request('b', 0).then(n => request('b', n))])
```

| Host action | New requests to record | Open numbers |
| --- | --- | --- |
| Start | 1. `a(0)`, 2. `b(0)` | 1, 2 |
| Answer 2 with 20 and replay | 3. `b(20)` | 1, 3 |
| Answer 1 with 10 and replay | None | 3 |
| Answer 3 with 30 and replay | None, the result is `[10,30]` | None |

Even if both answers arrive together, record request 3 before the answer to 1.
`Waiting` contains only new requests. An empty list means the host has already
recorded all open requests. A mismatch identifies the first differing history
entry, counting from one.

Save the original program, `engine.code_id(&p, limits)` and each `Replay`.
**The host must save and compare the input and bindings separately, preserving
JSON property order.** The code identity hashes the source and fixed prelude.
Each replay reports its outcome, fuel spent (`steps`), number of requests issued,
all unanswered numbers in request order (`open`) and the log, even on failure.
Use `Replay::agrees_with` to compare these fields. It compares fuel only for
matching engine identities. Contracts compare fuel whenever the meter matches.

## Source and data

The source is the body of a strict async function. Only an explicit `return`
supplies a result. Falling through or returning `undefined` gives JSON null.
A returned promise is awaited. A body that finishes with unanswered requests
or cannot settle with no open requests gives `Failed(Fault::Unsettled)`.
For example, a final bare `request('a', 0)` fails and gives the host nothing
to dispatch. Dispatch only the requests in `Waiting`.

Only erasable TypeScript is supported. Modules, dynamic code generation, clocks,
randomness, locale methods, weak references, shared memory and views that expose
floating-point bits are unavailable.

- `input` is the user's JSON value. The program sees it deeply frozen.
- `Program.bindings` is the host's JSON value. The prelude sees it deeply frozen.
  The engine removes the global before running the body. Capture the values
  needed by helper functions in closures.
- `Program.prelude` is fixed JavaScript supplied by the host.
  `Program::with_tools` uses [a fixed prelude](quickjs/tools.js) and puts
  exactly the names the host selects into `bindings.names`. No name becomes
  source text.

Use `parse_json` on bounded untrusted JSON before converting it to a map.
A map cannot represent duplicate keys. Result and request data must be finite
JSON with safe integers. Ordinary object traversal keeps ECMAScript key order.
Request comparison uses RFC 8785, including UTF-16 key order.

## Results and faults

`Done` carries a complete value. `Cut { prefix, full_bytes }` is also a success.
The encoder counts and validates the entire compact JSON under fuel. It returns
the longest UTF-8 prefix that fits, which can end inside a JSON token. For
example, `return "x".repeat(300000)` gives `full_bytes = 300002`.

Program faults, including resource exhaustion, give `Failed(Fault)`.
`Syntax` and `Uncaught` report a message of at most 500 UTF-8 bytes and one-based
lines and UTF-16 columns in the original source. For an uncaught rejection,
`answer` identifies the request whose rejection value was thrown. A new error
object has no match. Equal primitive rejections are indistinguishable, so the
lowest matching request number wins. Host errors such as bad history, oversized
input, prelude failures and broken modules return `Err`. Keep host allocation
failures out of history.

The only console method is `console.log`. Each call writes one line of compact
JSON arguments separated by spaces. Each newline counts toward `log_bytes`
and is left out of the returned strings. Overflow or a non-JSON argument ends
logging with `[truncated]` and later calls are ignored. The marker counts
toward both limits and can replace earlier lines to fit. If the marker itself
cannot fit, only complete earlier lines remain. Zero for either limit disables
logging. Treat source, data, logs, diagnostic messages and mismatch entries
as private.

## Bounds per replay

| Resource | Code limit |
| --- | --- |
| Fuel for stripping, prelude, program, jobs and encoding together | 2,000,000,000 |
| Instance memory, including the interpreter heap | 64 MiB |
| QuickJS heap and stack | 48 MiB and 128 KiB |
| WebAssembly stack | 1,024 frames and 2 MiB of values |
| Source and host prelude | 32 KiB and 64 KiB |
| Input, bindings, request name and arguments | 64 KiB each |
| Requests and history entries | 50 and 1,024 |
| Request names and arguments together | 4 MiB |
| One answer or rejection, and all answers together | 1 MiB and 4 MiB |
| Returned value or prefix | 256 KiB |
| Log, including line ends and truncation marker | 16 lines and 1,024 bytes |
| Nested JSON containers | 64 |

Fuel starts afresh on every replay, including the work of repeating earlier
requests and answers. The host must bound the sum of `Replay.steps` across
the whole run, including waits and continuations. For example, with a total
budget of 10 billion units, reserve up to 2 billion before each replay and
charge the amount actually spent.

With this guest and no prelude, a simple loop such as
`let s=0; for (let i=0;i<5000;i++) s+=i; return s` fits about 9,400 iterations
when the loop bound is raised. The interpreter charges fuel for each
instruction it executes. A different loop body can change that count.

The host must set a transport byte limit before reading or deserializing a history.
Replay checks the entry cap and the two separate 4 MiB budgets after decoding.
Answers and rejections count as the compact JSON the program receives, including
quotes and escapes. Requests count the UTF-8 name and compact JSON arguments.
Decoded requests live in host memory outside the 64 MiB instance. Up to 4 MiB
of request data per replay can occupy more space in decoded form.

Use the same bounded blocking pool as for [contracts](../../../docs/decisions/0014-program-engine.md).
Each replay starts with a new store. The engine shares only compiled modules.
Leave `depth` at its default because lowering it translates the interpreter
again on every replay. Any lower caller limit applies. A permitted input size
gives no guarantee that processing fits the fuel budget.

## Rebuild

The release builder for both guests is x86-64 Linux with the repository Rust
toolchain, curl, tar with xz, patch and shasum. Run from the repository root.
On arm64 macOS the check rebuilds QuickJS and verifies the same stripped guest
by hash. Native Rust builds on different hosts can order Wasm functions differently.
Both platforms run the same Wasm bytes and must agree on the fuel counts.

```sh
rustup target add wasm32-unknown-unknown
crates/program-engine/guests/check.sh
cargo test --locked -p program-engine --features code
cargo test --locked --release -p program-engine --features code
```

[QuickJS](quickjs/build.sh) verifies its upstream archive and Zig before extraction.
The [patch](quickjs/quickjs.patch) changes the built-ins, resource checks, diagnostics,
JSON parser and async script handling. The [adapter](quickjs/guest.c) runs jobs
and moves data through a bounded buffer. [The realm](quickjs/realm.js) loads first.
The [stripper](typescript/build.sh) has its own [lockfile](typescript/Cargo.lock).
Its adapter reads SWC node kinds to reject imports, and strips types at fixed UTF-16 width.
The host gives the unspent fuel to QuickJS after dropping the stripper.

When updating either guest, review the [notices](NOTICES.txt), [hashes](SHA256SUMS)
and [fixture counts](../tests/code_replay.rs). Distribute the notices with binaries
that include the guests, together with the host and Rust library licences.
Run both builds of the fixtures on each supported architecture.
