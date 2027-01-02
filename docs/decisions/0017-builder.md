# 0017. Build each workflow in a separate process outside Guild

An author can supply both the outline and the program. Guild must know which
proofs ran and which bytes came from the checked program. Trusting a workspace
machine would require trusting its operator, tool versions and reports, or doing
the whole build again. Running compilers inside Guild would put them beside
stored work and credentials. Only the finished module belongs in the
[execution engine](0014-program-engine.md), which limits each call.

Use one [builder image](../deployment.md#workflow-builder) for the service and
[offline trials](../contract-builder.md#try-a-workflow-offline). Pin the prover,
compiler, library and adapter. The image build proves and compiles the shared
orders, state encoding and wire format once. The judge imports the proof data
and links the compiled library from the read-only image. The history rules use
types from the generated outline, so the judge proves them with each program.
Two workers can check private lemmas independently. Both crates require a
complete proof report and a check against the functions in their source.

Importing the library changes the order in which Verus declares types and
functions to the solver. When we replayed the same goal about dependencies in
the [confirmation example](../../contracts/builder/tests/confirm/contract.rs),
the solver instantiated more quantified formulas and used more resource units.

Compile each workflow twice in fresh directories, compare bytes and replay
the examples. The full source commit identifies the build. Record the registry
digest separately when deploying an image.

The service runs as PID 1 in its own container. Only it accepts connections and
holds the TLS private key. It disables process dumps before reading any requests.
Each request starts a fresh judge with an empty environment, no inherited
connection and a private report descriptor. The judge disables dumps too,
checks the source, runs the tools and evaluates their reports. This prevents
same-user tools from opening the service or judge's environment or memory through
the process filesystem. No secret may be in a file.

The judge installs a seccomp allowlist before reading the pair. Every tool
inherits it across execution. Unlisted calls, including x32 calls on amd64,
return an error. The list excludes sockets, tracing, cross-process memory access,
signals, namespace creation, mounts, keyrings, BPF and asynchronous I/O rings.
The original clone call has a mask for thread and subprocess flags. The newer
call takes an indirect argument that the filter cannot check. Returning
`ENOSYS` lets the standard library use the original call. The linker path is
absolute so the compiler can start it without a socket pair.

Each container accepts one build at a time for up to 90 seconds. In five
trials with two arm64 processors and 3 GiB of memory, Write a text takes
2.2 to 2.6 seconds and the largest built-in workflow takes 13.7 to 15.8
seconds. [Measure all five workflows](../deployment.md#workflow-builder)
on the target machine. A busy instance returns 503 immediately. With only one
build, PID 1 can end and reap every other process, even one that changed its
session. It empties the temporary directories and removes message queues
before serving and after each build, including on disconnect or SIGTERM.
Losing PID 1 ends the container's processes.
Restart discards temporary storage or cleans it before another request.

## What remains

This design needs neither Landlock nor a writable control group. A tool can
read every file the image user can read and can write throughout the temporary
directories. Keep the tool tree immutable and mount no other data. A tool can
consume resources between samples. The container memory limit is the final
bound. A kernel kill without readable evidence of an out-of-memory event is
a tool fault. A flaw in the compiler or prover could still yield a wrong
module or proof. Comparing two builds catches variation. Both can make the same error.

Revisit this choice if per-build filesystems and kernel accounting become
available everywhere, or if the service needs concurrent builds in one instance.
