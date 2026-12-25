use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ask::StopReason;

macro_rules! errors {
	($($variant:ident $code:literal $status:literal $retry:literal $meaning:literal;)*) => {
		#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
		#[serde(rename_all = "snake_case")]
		pub enum ErrorCode {
			$($variant,)*
		}

		impl ErrorCode {
			pub const ALL: &[Self] = &[$(Self::$variant,)*];

			pub fn as_str(self) -> &'static str {
				match self { $(Self::$variant => $code,)* }
			}

			pub fn status(self) -> u16 {
				match self { $(Self::$variant => $status,)* }
			}

			pub fn retry(self) -> &'static str {
				match self { $(Self::$variant => $retry,)* }
			}

			pub fn meaning(self) -> &'static str {
				match self { $(Self::$variant => $meaning,)* }
			}
		}
	};
}

errors! {
	InvalidRequest "invalid_request" 400 "After a fix" "The body, a parameter or a header is malformed or out of range. `errors` lists each field.";
	Unauthenticated "unauthenticated" 401 "With a new token" "The token is missing, expired or not meant for this service.";
	SignatureInvalid "signature_invalid" 401 "After a fix" "A webhook's signature or timestamp did not verify.";
	Forbidden "forbidden" 403 "No" "The caller can see the resource and may not do this.";
	PersonRequired "person_required" 403 "Signed in as a person" "Only a signed-in person may do this. An agent key or service account may not.";
	NotFound "not_found" 404 "No" "It does not exist, or it belongs to a tenant the caller cannot see. The two look the same.";
	InvalidState "invalid_state" 409 "After reading again" "The status does not allow this. `current` holds the status. It is `stopped` if a platform administrator stopped the workspace.";
	NotClaimable "not_claimable" 409 "On the next offer" "Someone else holds it, it is on hold, or the caller is not a candidate. `current` lists the holds.";
	StaleFence "stale_fence" 409 "Never" "The run is over. Stop work and discard the result. A repeated claim gets this when its run has ended.";
	IdempotencyConflict "idempotency_conflict" 409 "With a new key" "The key was already used for a different request.";
	IdempotencyInFlight "idempotency_in_flight" 409 "After `Retry-After`" "The first request with this key has not finished.";
	DependencyCycle "dependency_cycle" 409 "No" "The blocker would make a work item wait for itself.";
	OpenChildren "open_children" 409 "After they close" "A work item cannot be submitted while a child is open.";
	NotIndependent "not_independent" 409 "With another reviewer" "The same agent or person would do the work, or part of it, and review it.";
	AlreadyAnswered "already_answered" 409 "No" "Another answer was accepted first. `current` holds it.";
	LimitReached "limit_reached" 409 "After a person decides" "A limit refused this. `limit` names it.";
	AlreadyExists "already_exists" 409 "No" "A unique value, such as a workspace key prefix, is taken.";
	EventsGone "events_gone" 410 "From `current.newest`" "Events after this position were deleted because of their age. Read the current state, then go on from `current.newest`. `current.oldest` is the earliest position that still works.";
	RevisionMismatch "revision_mismatch" 412 "After reading again" "The resource changed since the revision in `If-Match`.";
	PayloadTooLarge "payload_too_large" 413 "After a fix" "The body is over 1 MiB, or a bounded field is over its limit.";
	PreconditionRequired "precondition_required" 428 "With the header" "`Idempotency-Key`, `If-Match`, `Fencing-Token` or `Acting-Run` is required and absent.";
	RateLimited "rate_limited" 429 "After `Retry-After`" "Too many requests. `limit` names the limit that was met.";
	Internal "internal" 500 "With the same key" "Guild failed. The same `Idempotency-Key` is safe to send again.";
	IdentityUnavailable "identity_unavailable" 503 "After `Retry-After`" "NyxID did not answer, and Guild will not decide on old sign-in data.";
	Unavailable "unavailable" 503 "After `Retry-After`" "Guild is draining, cannot reach its database or has too much to do.";
}

impl JsonSchema for ErrorCode {
	fn schema_name() -> Cow<'static, str> {
		"ErrorCode".into()
	}

	fn json_schema(_: &mut SchemaGenerator) -> Schema {
		let codes: Vec<_> = Self::ALL.iter().map(|c| c.as_str()).collect();
		json_schema!({ "type": "string", "enum": codes })
	}
}

/// An RFC 9457 problem document, sent as `application/problem+json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Problem {
	/// A stable URI for the code.
	#[serde(rename = "type")]
	pub kind: String,
	pub title: String,
	pub status: u16,
	/// For a developer. Never contains secrets or another tenant's data.
	pub detail: String,
	pub code: ErrorCode,
	pub request_id: String,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub errors: Vec<FieldError>,
	/// The state that caused a conflict.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub current: Option<Value>,
	/// Which limit refused this.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub limit: Option<StopReason>,
	/// True only when the run that the caller named is over, because this refusal ended it or because it had
	/// ended before. The agent must stop at once. Without the field the run goes on, whatever `limit` says.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub run_ended: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FieldError {
	/// A JSON Pointer into the body, or a parameter or header name.
	pub field: String,
	pub message: String,
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_wire_name_and_the_listed_name_agree() {
		for code in ErrorCode::ALL {
			assert_eq!(serde_json::to_value(code).unwrap(), code.as_str());
		}
	}
}
