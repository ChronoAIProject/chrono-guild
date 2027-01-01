use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
	ask::{Answer, StopReason},
	common::{Revision, Sequence, Timestamp},
	work::{Hold, UsedUpLimit},
};

macro_rules! errors {
	($($variant:ident $code:literal $status:literal $retry:literal $meaning:literal;)*) => {
		#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
		#[serde(rename_all = "snake_case")]
		pub enum ErrorCode {
			$($variant,)*
			/// Reads a code that is newer than this build. Go by the HTTP status. Guild never sends it.
			#[serde(other)]
			Unknown,
		}

		impl ErrorCode {
			pub const ALL: &[Self] = &[$(Self::$variant,)*];

			pub fn as_str(self) -> &'static str {
				match self { $(Self::$variant => $code,)* Self::Unknown => "unknown" }
			}

			pub fn status(self) -> u16 {
				match self { $(Self::$variant => $status,)* Self::Unknown => 500 }
			}

			pub fn retry(self) -> &'static str {
				match self { $(Self::$variant => $retry,)* Self::Unknown => "As its HTTP status says" }
			}

			pub fn meaning(self) -> &'static str {
				match self { $(Self::$variant => $meaning,)* Self::Unknown => "This build does not know the code." }
			}
		}
	};
}

errors! {
	InvalidRequest "invalid_request" 400 "After a fix" "The body, a parameter or a header is malformed or out of range. `errors` lists each field.";
	Unauthenticated "unauthenticated" 401 "With a new token" "The token is missing, expired or not meant for this service.";
	SignatureInvalid "signature_invalid" 401 "After a fix" "A webhook's signature or timestamp did not verify.";
	Forbidden "forbidden" 403 "No" "The caller can see the resource and may not do this.";
	PersonRequired "person_required" 403 "Signed in as a person or with the required approval" "This request needs a person. When `approvable_on_page` is true, a page can approve the operation within the limits in its description.";
	NotFound "not_found" 404 "No" "It does not exist, or it belongs to a tenant the caller cannot see. The two look the same.";
	InvalidState "invalid_state" 409 "After reading again" "The state of something does not allow this. `conflict.status` has the state, if there is one. `conflict.stopped` is true if a platform administrator stopped the workspace.";
	NotClaimable "not_claimable" 409 "On the next offer" "Someone else holds it, it is on hold, or the caller is not a candidate. `conflict` has its `status` and its `holds`.";
	StaleFence "stale_fence" 409 "Never" "The run is over. Stop work and discard the result. A repeated claim gets this when its run has ended.";
	IdempotencyConflict "idempotency_conflict" 409 "With a new key" "The key was already used for a different request.";
	IdempotencyInFlight "idempotency_in_flight" 409 "After `Retry-After`" "The first request with this key has not finished.";
	DependencyCycle "dependency_cycle" 409 "No" "The blocker would make a work item wait for itself.";
	OpenChildren "open_children" 409 "After they close" "A work item cannot be submitted while a child is open.";
	NotIndependent "not_independent" 409 "With another reviewer" "The same agent or person would do the work, or part of it, and review it.";
	AlreadyAnswered "already_answered" 409 "No" "Another answer was accepted first, or the ask was withdrawn. `conflict` has the ask's `status` and the `answer`, if there is one.";
	LimitReached "limit_reached" 409 "When there is room. A person can make it" "A limit refused this. `limit` names it.";
	AlreadyExists "already_exists" 409 "No" "A unique value, such as a workspace key prefix, is taken.";
	EventsGone "events_gone" 410 "From `conflict.newest`" "Events after this position are gone. They were deleted because of their age, or a database that was restored from a backup does not have them. Read the current state, then go on from `conflict.newest`. `conflict.oldest` is the earliest position that still works.";
	RevisionMismatch "revision_mismatch" 412 "After reading again" "The resource changed since the revision in `If-Match`. `conflict.revision` is the one that it has now.";
	PayloadTooLarge "payload_too_large" 413 "After a fix" "The body is over 1 MiB, or a bounded field is over its limit.";
	RangeTooLarge "range_too_large" 422 "With fewer days or one id" "More than 10,000 closed work items without children match the report. Guild returns no partial figures.";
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
	/// What stands in the way, for a program to act on.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub conflict: Option<Conflict>,
	/// The same as the drafts before `1.0.0-draft.9` know it, in a form of its own for each code. Guild sends it
	/// to their clients until 28 February 2027, and it is not in the contract. Read `conflict`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(skip)]
	pub current: Option<Value>,
	/// Which limit refused this.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub limit: Option<StopReason>,
	/// Only for `person_required`. True if a page can approve this operation within what its description allows.
	/// False if it cannot, or if the approved request exceeds what a page can approve.
	/// Older servers omit this field. Then go by `x-guild-request` in OpenAPI.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub approvable_on_page: Option<bool>,
	/// True only when the run that the caller named is over, because this refusal ended it or because it had
	/// ended before, or when the fence was not the one of that run. The agent must stop at once. Without the field the run goes on, whatever `limit` says.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub run_ended: bool,
}

/// What Guild saw when it refused. Only the fields that fit the case are there.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Conflict {
	/// The `status` or `state` that does not allow this, in the words of that field. It is the one of what the path
	/// names, or of something else that `detail` names, such as the parent. For an agent that is asked something it
	/// is `paused`, also when the agent is switched off, as in `may_start`. For a stream it is `replaced` when a
	/// newer stream of the same runtime is open, which can be your own, and `closed` when none is.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub status: Option<String>,
	/// True if a platform administrator stopped the workspace. The same request works after the stop.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub stopped: bool,
	/// The revision that the resource has now.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub revision: Option<Revision>,
	/// Why the work item is not on offer. Absent if nothing holds it.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub holds: Vec<Hold>,
	/// When the limit in `limit` has room again. Absent if Guild cannot tell. There can be room again all the same.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub resets_at: Option<Timestamp>,
	/// The limit in `limit` with its numbers, and whose it is, as in the work item. Present for a limit on a period, a
	/// day, the spend of a root or the comments of an hour, if the caller may read it. A runtime without `workspace_read` may not.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub used_up_limit: Option<UsedUpLimit>,
	/// The answer that was accepted. Absent if the ask was withdrawn.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub answer: Option<Answer>,
	/// The earliest position from which every later event is still there, except old `run.progressed`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub oldest: Option<Sequence>,
	/// The position of the newest event. Go on from here after you have read the current state.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub newest: Option<Sequence>,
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
