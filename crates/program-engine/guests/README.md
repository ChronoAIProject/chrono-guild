# Replay a program

Enable the `code` feature on `program-engine` to use JavaScript or TypeScript.
Ordinary builds use the two checked-in Wasm files. The contract API needs neither guest.
The service has no dependency on this crate.

```rust
use program_engine::{Data, Engine, Entry, Language, Limits, Outcome, Program};
let engine = Engine::new()?;
let p = Program::with_tools(Language::Js, "return await tools.read(input)", &["read"])?;
let input = Data::parse(b"42")?;
let first = engine.replay(&p, &input, &[], Limits::CODE)?;
let Outcome::Waiting(asks) = first.outcome else { unreachable!() };
assert_eq!(asks[0].name, "read");
let history = [Entry::Ask(asks[0].clone()), Entry::Answer(1, Ok(Data::parse(b"7")?))];
let last = engine.replay(&p, &input, &history, Limits::CODE)?;
assert_eq!(last.outcome, Outcome::Done(Data::parse(b"7")?));
```

## Record one answer at a time

The host chooses and records the order of answers. Append one answer or rejection,
replay from the beginning until idle, then record all new requests in order before
appending another answer. Check authority for each request, including a direct
`request(name, args)`. Record requests before dispatch. On recovery, send a
recorded request only if the host's journal proves it was never sent.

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

Save the original program and ordered input, then **save each replay with its
own code identity and the history length before appending its new requests**.
On recovery, compare the input first, then check each saved prefix with its
own limits and identity.

In this sketch `charged_replay` charges the full fuel limit on any error.

```rust
let input = Data::parse(raw)?;
ensure!(input == saved_input);
for saved in checkpoints {
    let id = engine.code_id(&p, saved.id.limits);
    let prefix = history.get(..saved.len).ok_or(BadHistory)?;
    let current = charged_replay(&p, &input, prefix, id.limits)?;
    ensure!(current.agrees_with(&id, &saved.replay, &saved.id));
}
let id = engine.code_id(&p, limits);
loop {
    let r = charged_replay(&p, &input, &history, id.limits)?;
    save_replay(history.len(), &id, &r)?;
    let Outcome::Waiting(asks) = r.outcome else { break r.outcome };
    append_asks(&mut history, asks)?;
    dispatch_authorized_unsent(&r.open)?;
    append_one_checked_answer(&mut history)?;
}
```

The ABI, profile, language and hashes of source, prelude and ordered bindings
must match. Each replay must fit its fuel limit. Compare fuel exactly when
the engine identities match.

Every replay reports the outcome, fuel spent (`steps`), number of requests
issued, all unanswered numbers in request order (`open`) and the log. A turn
that ends, including one that exceeds a limit, hands out no new requests.
Its requests still count toward `issued` and `open`. Recording one in the
history gives a mismatch at the first such entry.

## Source and data

The source is the body of a strict async function. Only an explicit `return`
supplies a result. Falling through or returning `undefined` gives JSON null.
Inside a result, a request or a log line, `undefined` follows `JSON.stringify`:
an object field is left out and a list element becomes null. Functions,
symbols, big integers, nonfinite numbers, getters and cycles are refused.
A returned promise is awaited. A body that finishes with unanswered requests
or cannot settle with no open requests gives `Failed(Fault::Unsettled)`.
For example, a final bare `request('a', 0)` fails and gives the host nothing
to dispatch. Dispatch only the requests in `Waiting`.

While the body is pending, an unanswered request can still let it finish
cleanup or handle a rejection. The host receives those requests first.
The body's own failure takes precedence. Otherwise an unhandled rejection
is reported when the body finishes or no requests remain open.

The engine cannot know whether a promise will be used later. What counts
is whether a request is still unanswered when the body finishes. For example,
`request('a', {}); return await request('b', {})` succeeds if the host answers
`a` and then `b`. Answering `b` first leaves `a` open and gives `Unsettled`.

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

Use `Data::parse(bytes)` on bounded JSON before converting it to a map.
`Data::new(&value)` accepts an existing `serde_json::Value`, which has already
lost any duplicate keys. `Data` stores compact JSON in property order. Clones
share the text. Use `as_str()` for that text, `len()` for its UTF-8 byte count
and `to_json()` to expand it into a tree. Histories contain ordinary JSON
values. Equality compares the compact text, including property order.
`Serialize` writes negative zero as `-0.0`, so use `as_str()` when comparing
or hashing saved text.
When a request differs from its history entry, the engine compares the
arguments in RFC 8785 form, including UTF-16 key order.

A duplicate key, invalid JSON or a number outside ±(2^53 − 1) gives
`Error::InvalidJson`. More than 64 nested objects and arrays gives
`Error::Depth`. Count the whole answer, including any rejection envelope.
If service text falls outside this domain, use the original text as a JSON
string in place of the parsed value. Build the complete envelope again and
check its depth and byte count before recording it. In a program,
`JSON.parse` throws a catchable `SyntaxError` on duplicate keys or numbers
outside the range.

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
lowest matching request number wins. A helper that throws or rejects while
the program runs gives a program fault at the nearest call in the program.

A history mismatch, invalid host data or limits, failure while loading the
prelude, a broken module or a host allocation failure returns `Err`.
**Charge the full replay fuel limit for every `Err`.** Keep host allocation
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

With this guest and no prelude, `let i=0; while(i<10000) i++; return i`
takes fewer than 20 million units. Changing the loop body changes the cost.

The host must set a transport byte limit before reading or deserializing a history.
Replay checks the entry cap and the two separate 4 MiB budgets after decoding.
Answers and rejections count as the compact JSON the program receives, including
quotes and escapes. Requests count the UTF-8 name and compact JSON arguments.
Use `Data::len()` before appending. An answer over the individual limit gives
`Error::AnswerSize`. An aggregate over 4 MiB gives `Error::TotalAnswerSize`.
The compact history lives in host memory outside the 64 MiB instance.

Use the same bounded blocking pool as for [contracts](../../../docs/decisions/0014-program-engine.md).
Each replay starts with a new store. The engine shares only compiled modules.
Leave `depth` at its default because lowering it translates the interpreter
again on every replay. Any lower caller limit applies. A permitted input size
gives no guarantee that processing fits the fuel budget.

## Rebuild

The release builder for both guests is x86-64 Linux with the repository Rust
toolchain, Python 3.9 or later, curl, tar with xz, patch and shasum. Run from the repository root.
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

Both builds finish with [accurate metering](meter.py). It gives dispatch
cases separate fuel charges. Run `python3 scripts/test_meter.py` with Node
installed to compare a small module before and after this step.

When updating either guest, review the [notices](NOTICES.txt), [hashes](SHA256SUMS)
and [fixture counts](../tests/code_replay.rs). Distribute the notices with binaries
that include the guests, together with the host and Rust library licences.
Run both builds of the fixtures on each supported architecture.

### Closing an iterator

Leaving a loop early calls the iterator's `return` method if it has one.
A `for await` loop waits for that call, including any request it makes.
If the body failed, its failure takes precedence. Otherwise the caller can
catch a failed close. A synchronous loop does not await a returned promise.

When `next()` reports `done: true`, a loop ends without calling `return`.
On an empty iterator, `reduce` without an initial value throws a `TypeError`
without calling `return`. A failed `next` also ends iteration. In `flatMap`,
a failed inner step leaves only the outer iterator to close.

[check.sh](check.sh) compares these sites in QuickJS 2026-06-04. The first
two columns give line numbers in the original and patched `quickjs.c`.
With a pending failure, `JS_IteratorClose` takes `TRUE` and restores the
failure and its position. Otherwise it takes `FALSE` and the caller checks
for a negative result. A dash marks a removed call.

| Upstream | Guest | Receiver | Pending | Reason |
| --- | --- | --- | --- | --- |
| 16917 | 16936 | `enumobj` | Yes | Spreading elements failed. |
| 19046 | 19080 | `sp[-1]` | No | The bytecode closes a synchronous iterator on normal control flow. |
| 20563 | 20602 | `sp[-1]` | Yes | A synchronous loop or assignment threw. |
| 40704 | 40760 | `iter` | Yes | `Object.fromEntries` failed to read or store an entry. |
| 41317 | 41309 | `iter` | Yes | Collecting a value into an array failed. |
| 41686 | 41678 | `enum_obj` | Yes | `Array.from` failed to map or store a value. |
| 43683 | 43686 | `it->iter` | No | `Iterator.concat` closes its active source. |
| 43916 | 43912 | `this_val` | Yes | Creating an iterator helper failed. |
| 43961 | 43957 | `this_val` | No | `every` found a false predicate. |
| 43991 | 43987 | `this_val` | No | `find` found a match. |
| 44047 | 44043 | `this_val` | No | `some` found a match. |
| 44068 | 44064 | `this_val` | Yes | An iterator predicate or callback failed. |
| 44132 | 44128 | `this_val` | Yes | The reducer was invalid or threw. |
| 44390 | 44265 | `it->inner` | No | Leaving `flatMap` closes a live inner iterator first. |
| 44393 | - | `it->inner` | No | A failed inner step or close ends the inner iterator. |
| 44409 | - | `it->inner` | No | The inner iterator ended normally. |
| 44469 | 44419 | `it->obj` | No | A helper received `return` or `take` reached its limit. |
| 44486 | 44438 | `it->obj` | Yes | A helper failed and must close its source. |
| 47122 | 47074 | `iter` | Yes | `Math.sumPrecise` received a non-number. |
| 51643 | 51600 | `iter` | Yes | A collection constructor failed to add an entry. |
| 52220 | 52177 | `iter` | Yes | `groupBy` failed to compute a key or exceeded the index limit. |
| 52572 | 52529 | `iter` | No | `isDisjointFrom` found a shared key. |
| 52670 | 52628 | `iter` | No | `isSupersetOf` found a missing key. |
| 53811 | 53796 | `iter` | Yes | A promise combinator failed to resolve or attach a handler. |
| 53941 | 53926 | `iter` | Yes | `Promise.race` failed to resolve or attach a handler. |
| 54247 | 54241 | `func_data[0]` | Yes | The async adapter is forwarding a rejected value. |
| 54289 | 54283 | `s->sync_iter` | No | The adapter closes before reporting a missing `throw` method. |
| 54321 | 54315 | `s->sync_iter` | Yes | The adapter failed to wrap a value in a promise. |

The guest uses the same close operation for the five helper methods.
Their separate lookups at 44264, 44300, 44343, 44425 and 44455 now share
the call at guest line 44419. The lookups for `concat` and the inner
iterator of `flatMap` also use `JS_IteratorClose`.

Two other lookups forward `return` to a wrapped iterator. `Iterator.from`
looks it up on `it->wrapped_iter` at 43503 (guest 43495). The async adapter
looks it up on `s->sync_iter` at 54279 (guest 54273). The check compares
both forwarding paths with the original source.

#### Bytecode

`OP_iterator_close` handles synchronous destructuring, jumps and returns.
`OP_iterator_call` dispatches `yield*` to the delegate at `sp[-4]`.
A missing `throw` leads to a call to `return` with no argument. The
delegate's failure takes precedence over the missing-method error.
An async close checks that the awaited result is an object.

| Upstream | Guest | Receiver | Pending | Operation |
| --- | --- | --- | --- | --- |
| 19092 | 19126 | `sp[-4]` | No | Check the method lookup and both calls in `OP_iterator_call`. |
| 26648 | 26706 | `iterator` | No | Destructuring closes an unfinished iterator. |
| 27963 | 27980 | `sp[-4]` | No | Forward `return(value)` and check the result. |
| 27984 | 28001 | `sp[-4]` | No | Forward `throw(value)` if available. |
| 27996 | 28013 | `sp[-4]` | No | Close and check the result before reporting a missing `throw`. |
| 28251 | 28290 | `iterator` | No | Close on a synchronous jump. |
| 28310 | 28250 | `iterator` | No | Look up `return`, call it if present, await and check. |
| 28327 | 28359 | `iterator` | No | Close on a synchronous return. |
| 28766 | - | `iterator` | No | Exhaustion only drops the iterator record. |
| - | 28288 | `iterator` | No | Await the close on a jump out of an async loop. |
| - | 28355 | `iterator` | No | Await the close on return from an async loop. |
| - | 28822 | `iterator` | Yes | Await the close, then rethrow the original failure. |
