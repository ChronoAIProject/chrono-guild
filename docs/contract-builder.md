# Build a contract

The builder runs only on sources of this repository. Building other sources needs a runner without network access, read-only tools, resource limits and a throwaway disk. This command has no such isolation. It does not publish, approve or start a contract.

## Try the example

Start in the repository root with rustup, Python 3.9 or later, curl, shasum and unzip. Set up Rust 1.100.1, its WebAssembly target and Verus 0.2026.12.20.7c69201 once. The [installer](../scripts/verify.sh) checks the archive digest and keeps the whole release, including the solver, together.

```sh
rustup target add wasm32-unknown-unknown
scripts/verify.sh --install-verus target/contract-tools
cargo build --locked -p contract-builder
```

The following build works offline. The arguments are the trusted library directory, a contract directory containing exactly two regular files, and a new output directory. The library is part of the toolchain. Never take its path or contents from the author.

```sh
export VERUS="$PWD/target/contract-tools/tools/verus"
target/debug/contract-builder contracts/builder/tests/library \
    contracts/builder/tests/small target/read-a-draft
```

Use the [test library](../contracts/builder/tests/library) only with the example. Supply the repository's reviewed `kit.rs` and `trace.rs` for a real build. They supply the types, operations and run model. The builder hashes their contents into the library version.

Read `version.json` for the [wire version](../crates/guild-contract/src/contracts.rs), including the original sources, hashes, proof results and examples. Local builds use version 1 and the system actor. A successful build also writes `target/read-a-draft/contract.wasm` in this example. A refusal exits with a failure status and gives one-based locations in `problems`. If there is no valid outline, the record has only the refusal state, proof flag and problems.

## Write the two files

- [outline.json](../contracts/builder/tests/small/outline.json) is a UTF-8 `Outline`, at most 32 KiB. Both files together take at most 96 KiB. Hash the original UTF-8 bytes of the outline first and the Rust source second, preserving whitespace and line endings. Prefix each file with its own byte count as an unsigned 8-byte big-endian integer. Record the SHA-256 digest in lowercase hexadecimal. File hashes are also recorded separately.
- [contract.rs](../contracts/builder/tests/small/contract.rs) defines `start(n: Needs)` and `next(n: Needs, s: State, e: Event)`. Each returns `Turn<State>`. Use the imports, proof attributes and proof blocks in the example. The [parser](../crates/contract-builder/src/syntax.rs) accepts functions, local bindings, construction, matching, conditions, arithmetic, vector operations and the listed kit calls. It also parses the contents of proof forms. The contract has no manifest, dependencies, build script, extra modules or author macros.
- The [generated outline](../contracts/builder/outline.rs) supplies `State { phase, rounds }`. State, role, step, command and choice numbers start at 1. The phases Planning, Building, Checking, Repairing, Deciding, Merging, Asking, Done and Stopped take their names from matching state names. Checking carries a Gate. Deciding and Merging each carry an OrderNo. Other names produce a numbered variant such as `State3`. Text, URLs and commits reach the program as hidden values.
- Define the specifications `initial(n, turn)` and `reacts(n, state, event, turn)`. The generated wrappers must prove these relations for the executable functions. The single `model()` connects them to the outline's input, output, command, role and choice checks.
- Put `// promise id Explanation` on a line of its own at column one. Use a distinct identifier of up to 64 lower-case letters, digits and underscores, and up to 300 characters of explanation. Write a public proof function with that name and an `ensures` clause. It can take no arguments, a trace, or a trace and an integer turn index. The builder checks that the proof is callable on every valid history and turn. An unmatched promise stays unproved. A version needs at least one promise and proofs of all its promises for `proven` to be true.

## Read the module interface

The [engine](decisions/0014-program-engine.md) writes little-endian 64-bit words into the exported memory at the address from `input()`. Pass the byte length to `start` or `next`. The return value packs the byte length in the upper 32 bits and the address in the lower 32. The module has no imports.

Use a count followed by the elements for every list. Numbers are unsigned unless marked otherwise. A flag is 0 or 1. An optional order number is 0 for none. All other order numbers start at 1 and increase across turns.

| Part | Words in order |
| --- | --- |
| Start input | List of need values in outline order |
| Next input | Same list, previous state without its length, event |
| Result | Number of state words, state, list of orders |
| State | Rounds used, round limit, phase number, phase data |
| Phase data | Checking has a batch and three marks. Deciding and Merging each have a subject order number. Other phases have no data |
| Batch | Subject, optional check, first review, optional second review |
| Mark | 0 pending, 1 no, 2 pass or 3 yes followed by a principal number |
| Value | 0 hidden, 1 and a signed integer, 2 and a flag, or 3 and a choice number |
| Event | Answered order number, total orders issued before delivery, answer |
| Answer | 1 and a list of work values, 2 and a subject and pass flag, 3 and a subject, approval flag and principal, 4 and a choice and principal, or 5 for failure |
| Order | 1 and a step, role and list of dependencies, 2 and a step and subject, 3 and a step, role and subject, 4 and a step and role, or 5 and a done flag and optional result order |

See [the example host](../crates/contract-builder/src/examples.rs) for the call loop. Reuse the state words exactly. Never give a program text or an external identity as a number.

## What the checks establish

Verus runs with `--no-cheating` on the logical crate. The [coverage check](../scripts/check_proofs.py) requires a complete successful report and checks each executable function and proof by name. Rust compiles that same source with unsafe code forbidden. Only the separate [adapter](../contracts/builder/adapter.rs) assigns export names. Two fresh builds must agree byte for byte and the [engine](decisions/0014-program-engine.md) must load the result.

The engine runs the module for each example. Answers follow issue order. Work supplies sample values, checks pass, reviews approve and decisions choose the first option. The second run asks for changes on the first review. A contract without a review gets just the first graph.

Reviewers still need to compare the formal claims to the explanation. Verus does not check the adapter, compiler or engine. Examples exercise particular histories. The host must validate each turn, enforce limits, authenticate actors and bind answers to real results.

Run the ordinary tests without Verus, or include the verification group after setup.

```sh
cargo test --locked -p contract-builder
cargo test --locked -p contract-builder --lib -- --include-ignored --test-threads 1 --nocapture
```
