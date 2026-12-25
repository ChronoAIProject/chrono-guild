use guild_contract::{
	ask::StopReason,
	error::{ErrorCode, FieldError, Problem},
};
use serde::Serialize;
use serde_json::Value;

const DOCS: &str = "https://spec.chrono-ai.fun/coordination/v1/errors";

#[derive(Debug)]
pub enum Fault {
	Refused(Box<Refusal>),
	/// Another transaction changed the same data first. Run the whole transaction again.
	Conflict,
	/// The database did not answer. Another try can reach a new primary.
	Unreachable,
	/// NyxID must say this first. Learn it outside the transaction, and run the transaction again.
	Membership(std::collections::BTreeSet<crate::memberships::Check>),
	/// The same for whether these people can still sign in.
	People(std::collections::BTreeSet<String>),
	/// The same for what the caller is called.
	Name,
	/// Too many requests. This one may come again after the wait.
	Limited {
		limit: StopReason,
		wait: std::time::Duration,
		why: &'static str,
	},
	/// This replica has as many open streams as it takes. Another one may have room.
	Full,
	Internal(String),
}

#[derive(Debug)]
pub struct Refusal {
	pub code: ErrorCode,
	pub detail: String,
	pub errors: Vec<FieldError>,
	pub current: Option<Value>,
	pub limit: Option<StopReason>,
	pub run_ended: bool,
}

impl Fault {
	pub fn internal(error: impl std::fmt::Display) -> Self {
		Self::Internal(error.to_string())
	}

	pub fn current(self, value: impl Serialize) -> Self {
		match self {
			Self::Refused(mut refusal) => {
				refusal.current = serde_json::to_value(value).ok();
				Self::Refused(refusal)
			}
			other => other,
		}
	}

	/// The same about a part of the request that is below this place.
	pub fn under(self, place: &str) -> Self {
		match self {
			Self::Refused(mut refusal) if !refusal.errors.is_empty() => {
				refusal.detail = format!("{place}{}", refusal.detail);
				refusal.errors.iter_mut().for_each(|error| error.field.insert_str(0, place));
				Self::Refused(refusal)
			}
			other => other,
		}
	}

	pub fn field(field: impl Into<String>, message: impl Into<String>) -> Self {
		let message = message.into();
		let error = FieldError { field: field.into(), message: message.clone() };
		Self::Refused(Box::new(Refusal {
			code: ErrorCode::InvalidRequest,
			detail: format!("{}: {message}", error.field),
			errors: vec![error],
			current: None,
			limit: None,
			run_ended: false,
		}))
	}
}

pub fn refuse(code: ErrorCode, detail: impl Into<String>) -> Fault {
	let run_ended = code == ErrorCode::StaleFence;
	Fault::Refused(Box::new(Refusal {
		code,
		detail: detail.into(),
		errors: vec![],
		current: None,
		limit: None,
		run_ended,
	}))
}

/// The caller may send the same request again.
pub fn unavailable(detail: &str) -> Fault {
	refuse(ErrorCode::Unavailable, detail)
}

pub fn no_database() -> Fault {
	unavailable("The database does not answer.")
}

pub fn not_found() -> Fault {
	refuse(ErrorCode::NotFound, "Nothing you can see has this id.")
}

impl Refusal {
	pub fn problem(self, request_id: &str) -> Problem {
		let code = self.code;
		let meaning = code.meaning();
		Problem {
			kind: format!("{DOCS}#{}", code.as_str()),
			title: meaning.split_once(". ").map_or(meaning, |(first, _)| first).trim_end_matches('.').to_owned(),
			status: code.status(),
			detail: self.detail,
			code,
			request_id: request_id.to_owned(),
			errors: self.errors,
			current: self.current,
			limit: self.limit,
			run_ended: self.run_ended,
		}
	}
}
