<!-- Generated from crates/guild-contract by `cargo run -p guild-contract --features spec --bin spec`. Do not edit. -->

# Errors

Every failure is an RFC 9457 problem document with the media type `application/problem+json`. Branch on `code`. `title` and `detail` are for people and can change.

| `code` | Status | Meaning | Retry |
| --- | --- | --- | --- |
| `invalid_request` | 400 | The body, a parameter or a header is malformed or out of range. `errors` lists each field. | After a fix |
| `unauthenticated` | 401 | The token is missing, expired or not meant for this service. | With a new token |
| `signature_invalid` | 401 | A webhook's signature or timestamp did not verify. | After a fix |
| `forbidden` | 403 | The caller can see the resource and may not do this. | No |
| `person_required` | 403 | This request needs a person. When `approvable_on_page` is true, a page can approve the operation within the limits in its description. | Signed in as a person or with the required approval |
| `not_found` | 404 | It does not exist, or it belongs to a tenant the caller cannot see. The two look the same. | No |
| `invalid_state` | 409 | The state of something does not allow this. `conflict.status` has the state, if there is one. `conflict.stopped` is true if a platform administrator stopped the workspace. | After reading again |
| `not_claimable` | 409 | Someone else holds it, it is on hold, or the caller is not a candidate. `conflict` has its `status` and its `holds`. | On the next offer |
| `stale_fence` | 409 | The run is over. Stop work and discard the result. A repeated claim gets this when its run has ended. | Never |
| `idempotency_conflict` | 409 | The key was already used for a different request. | With a new key |
| `idempotency_in_flight` | 409 | The first request with this key has not finished. | After `Retry-After` |
| `dependency_cycle` | 409 | The blocker would make a work item wait for itself. | No |
| `open_children` | 409 | A work item cannot be submitted while a child is open. | After they close |
| `not_independent` | 409 | The same agent or person would do the work, or part of it, and review it. | With another reviewer |
| `already_answered` | 409 | Another answer was accepted first, or the ask was withdrawn. `conflict` has the ask's `status` and the `answer`, if there is one. | No |
| `limit_reached` | 409 | A limit refused this. `limit` names it. | When there is room. A person can make it |
| `already_exists` | 409 | A unique value, such as a workspace key prefix, is taken. | No |
| `events_gone` | 410 | Events after this position are gone. They were deleted because of their age, or a database that was restored from a backup does not have them. Read the current state, then go on from `conflict.newest`. `conflict.oldest` is the earliest position that still works. | From `conflict.newest` |
| `revision_mismatch` | 412 | The resource changed since the revision in `If-Match`. `conflict.revision` is the one that it has now. | After reading again |
| `payload_too_large` | 413 | The body is over 1 MiB, or a bounded field is over its limit. | After a fix |
| `range_too_large` | 422 | More than 10,000 closed work items without children match the report. Guild returns no partial figures. | With fewer days or one id |
| `precondition_required` | 428 | `Idempotency-Key`, `If-Match`, `Fencing-Token` or `Acting-Run` is required and absent. | With the header |
| `rate_limited` | 429 | Too many requests. `limit` names the limit that was met. | After `Retry-After` |
| `internal` | 500 | Guild failed. The same `Idempotency-Key` is safe to send again. | With the same key |
| `identity_unavailable` | 503 | NyxID did not answer, and Guild will not decide on old sign-in data. | After `Retry-After` |
| `unavailable` | 503 | Guild is draining, cannot reach its database or has too much to do. | After `Retry-After` |
