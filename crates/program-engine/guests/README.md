# Replay a program

Enable the `code` feature on `program-engine` to use JavaScript or TypeScript.
Ordinary builds use the two checked-in Wasm files. The contract API needs neither guest.
The service has no dependency on this crate.

```rust
use program_engine::{Engine, Entry, Json, Language, Limits, Outcome, Program};
let engine = Engine::new()?;
let (p, input) = Program::with_tools(Language::Js, "return await tools.read({})", &["read"])?;
let limits = Limits::CODE;
let first = engine.replay(&p, &input, &[], limits)?;
let Outcome::Waiting(asks) = first.value else { unreachable!() };
let history = [Entry::Ask(asks[0].clone()), Entry::Answer(1, Ok(Json::from(7)))];
let last = engine.replay(&p, &input, &history, limits)?;
assert_eq!(last.value, Outcome::Done(Json::from(7)));
```

The example uses a recorded answer. In a host, save the original program and input,
`engine.code_id(&p, limits)` and the fuel used for each replay. Append all new requests
in their original order before dispatch. Check authority for every request, including
a direct `request(name, args)`. Never dispatch a recorded request again.
Keep answers outside the history until the interpreter is idle. Append one answer or rejection,
replay the whole history and record newly issued requests before appending another answer.
An empty waiting list means all outstanding requests are already recorded.
A mismatch identifies the first differing entry, counting from one.

Each replay starts with a new store. The engine shares compiled modules only.
Use the same bounded blocking pool as for [contracts](../../../docs/decisions/0014-program-engine.md).
When checking history compare results and request order on every version.
For Code, compare fuel only for matching engine identities. Contracts compare
fuel whenever the meter matches. Keep host allocation failures out of history.

## Source and data

The interpreter runs strict `user.js`. It accepts top-level `await` and `return`, and
uses the last statement's completion value without an explicit return. It awaits
a promise and maps a final `undefined` to JSON null. Pending work without a request
and completion with unanswered requests both give `Stalled`.
Only erasable TypeScript is supported. Modules, dynamic code generation, clocks,
randomness, locale methods, weak references, shared memory and views that expose
floating-point bits are unavailable.

The host can supply its own fixed JavaScript in `Program.prelude`.
[The standard prelude](quickjs/tools.js) uses only names occurring literally
in the source. It reads them from the frozen `input.names` array. No name
becomes source text. Prelude and program errors have separate variants with
one-based lines and UTF-16 columns. Messages contain up to 500 UTF-8 bytes.
Treat messages, source, input, answers and mismatch entries as private.

Use `parse_json` on bounded untrusted JSON before converting it to a map.
A map cannot represent duplicate keys. Result and request data must be finite
JSON with safe integers. Ordinary object traversal keeps ECMAScript key order.
Request comparison uses RFC 8785, including UTF-16 key order.

## Bounds per replay

| Resource | Code limit |
| --- | --- |
| Fuel for stripping, prelude, program and jobs together | 250,000,000 |
| Instance memory, including the interpreter heap | 64 MiB |
| QuickJS heap and stack | 48 MiB and 128 KiB |
| WebAssembly stack | 1,024 frames and 2 MiB of values |
| Source and host prelude | 32 KiB and 64 KiB |
| Input and arguments per request | 64 KiB each |
| Requests and history entries | 50 and 1,024 |
| Recorded request names and arguments together | 4 MiB |
| One answer or rejection, and all answers together | 1 MiB and 4 MiB |
| Returned value | 256 KiB |
| Nested JSON containers | 64 |

The host must set a transport byte limit before reading or deserializing a history.
Replay checks the 1,024-entry cap and the two separate 4 MiB budgets only after
decoding. It measures compact JSON bytes. Any lower caller limit applies.
A permitted input size gives no guarantee that processing fits the fuel budget.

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
