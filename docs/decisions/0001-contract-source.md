# 1. Generate the contract from Rust types with schemars

**Decision.** The types, operations, events, errors, limits and state table live in `crates/guild-contract`. A program in that crate writes `spec/`. CI fails if the files differ.

**Why.** The server and the Rust client use the same types, so the spec cannot describe something else. utoipa is a common way to generate a contract from Rust code. We use another tool, because Guild publishes JSON Schemas for events as well as an OpenAPI document. schemars makes both from one definition in JSON Schema 2020-12, which is what OpenAPI 3.1 uses. utoipa describes OpenAPI only, so events would need a second description.

**Cost.** We own about 250 lines that build the OpenAPI document from a table of operations. The server must prove that it serves each operation in the table. That test comes with the service.

**What would change it.** utoipa gains plain JSON Schema output, or the generator grows past what one person can read in a sitting.
