# 14. Run contracts with Wasmi

**Decision.** A contract takes a sequence of words and returns its next state and orders.
Run it in [program-engine](../../crates/program-engine/src/lib.rs) with Wasmi 2.0.6.
The crate has no dependency on Guild. The service does not yet load contracts.

**Why.** A host may check a short transition once or repeat it for every event in a history.
Wasmi translates the module to interpreter instructions without generating native code.
We can validate each module before it enters the cache and put a fixed price on execution.
Translate eagerly so the first call pays the same fuel as every later call.

## What crosses the boundary

[Loading](../../crates/program-engine/src/module.rs) checks the size and section limits before translation. It checks exports after validation of the whole module.
Refuse all imports, an automatic start and any difference from these four exports.

| Export | Meaning |
| --- | --- |
| `memory` | One private 32-bit linear memory |
| `input() -> i32` | Address where the host writes the input |
| `start(i32) -> i64` | Start with this many bytes |
| `next(i32) -> i64` | Apply an event with this many bytes of input, including prior state |

The high 32 bits of a result give the byte count and the low 32 give the address.
Words are unsigned 64-bit integers in little-endian order. Both addresses and both lengths must be multiples of eight.
The host checks the full range before each copy. It must still check the meaning of every state and order against the outline before acting.

Cache up to eight validated modules per engine and at most 4 MiB of module bytes in total.
Key each entry by SHA-256 and frame limit. Evict the oldest entries until both limits hold.
Hosts that retain their own module handles should also cap them at 4 MiB in total.
One byte of module can take up to about 130 bytes in memory after translation, so a full cache can take about 520 MiB.
The process can grow beyond that, because loading one more module of the largest size needs up to about 160 MiB for a moment.
Wasmi sets the frame limit when it translates a module. Each call gets its own store, instance and fuel.
An async host shares one bounded pool across loads and calls. It takes a worker permit before dispatch to Tokio
and holds it until the blocking work ends, even if the caller stops waiting. A full queue refuses new work.

## What a call can spend

The [contract limits](../../crates/program-engine/src/limits.rs) cap a module at 1 MiB and input and output at 64 KiB each.
Translation has a bounded cost. A module can declare up to 1,000 types, 1,024 locals per function,
100,000 locals in all and 4,096 entries across all element segments.
Disable the multi-value proposal. Functions and blocks can return at most one value and loops take no parameters.
More block results increase both translated code size and execution work in ways that module size and fuel miss.

One instance has at most 16 MiB of memory and one table of at most 4,096 elements.
Growth beyond a policy or declared maximum traps. A request beyond the 32-bit address range
returns `-1` under WebAssembly rules before the limiter runs. Running out of fuel during growth
gives `Steps`. A host allocation failure during translation or execution gives `HostMemory` and stays out of program history.
The stack holds up to 1,024 frames and 2 MiB of values. A caller can lower the limits.
The input function and the chosen entry point share 250 million units of fuel without a refill.
Wasmi charges its default operator costs, including local initialization and bulk memory operations.

The host saves the engine release, [dependency versions and features](../../crates/program-engine/src/runtime.txt),
fuel schedule, limits profile, ABI, effective limits and module hash with the first entry.
Record fuel for each call. On a 64-bit host, check the module hash, ABI and returned words
at every step, including state and orders. Both runs must fit the recorded fuel budget.
Compare fuel counts whenever the metering schedule is unchanged, even across releases.
This lets the current engine check old histories without keeping old executables.

## Cost and upkeep

Validation and eager translation add work on a cache miss. Instantiation and copying cost time on every call.
Fuel measures guest execution. It gives no deadline for the host.
Reconsider the interpreter if sustained execution dominates the workload or if its limits can no longer bound a call.

Before changing a dependency or the meter, review the identity and rerun the
[fixture checks](../tests.md#webassembly-contracts). A new meter can change the counts.
A different state or order on the same inputs prevents an upgrade.
