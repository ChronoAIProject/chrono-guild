# Add a proof

Read [decision 13](decisions/0013-verus.md) for what the checks cover.
Use Linux or macOS on x86-64 or Arm64 with rustup, curl, shasum, unzip, and Python 3.

1. Move a decision with no I/O into [guild-rules](../crates/guild-rules/src/lib.rs). Call it from the service.
   Keep one Rust body. Leave database reads, time sources, and error messages with the caller.
2. Follow the [Verus attribute guide](https://verus-lang.github.io/verus/guide/exec_attr.html).
   Put the result you expect in `ensures`. Use `requires` only for facts the caller supplies.
   Explain where each fact comes from. Reviewers must check the calls themselves.
3. Add a boundary test to [rules.rs](../crates/guild-rules/tests/rules.rs) and test the service through its public calls.
4. Run `scripts/verify.sh` at the root. It checks the pinned archive before unpacking it and removes the tools on exit.
   CI includes this job in `rust`. Every function in the crate needs a proof. No proof skips are allowed.

## Check that the proof fails

In a scratch copy, break the Rust body while keeping the contract. Run the same check.
Look for a failed postcondition or arithmetic check. A compiler or download error proves nothing.
Restore the body, run the check again, and record both results in the pull request.

For the first rules, Verus rejected each of these changes separately with a failed postcondition.

| Rule | Change to the Rust body |
| --- | --- |
| Claim | Allow a candidate to claim an item outside the queue |
| Next fence | Return the previous fence |
| Run call | Accept a lower fence, or accept the exact grace deadline |
| Silence | Start at 10 seconds, or include 3600 seconds |
| Extra lease | Add a millisecond, reverse the prior outage check, or return zero time |

The unchanged functions passed. Removing a proof annotation failed the coverage check.
