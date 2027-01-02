use guild_contract::{
	ask::StopReason,
	error::{Conflict, ErrorCode, FieldError, Problem},
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::docs::word;

const DOCS: &str = "https://spec.chrono-ai.fun/coordination/v1/errors";

/// In bytes, and more than any text of ours. What the caller sent can be in it, and the answer has it twice.
pub const MOST_SAID: usize = 300;

fn short(mut text: String) -> String {
	if text.len() > MOST_SAID {
		text.truncate(text.floor_char_boundary(MOST_SAID));
		text.push('…');
	}
	text
}

#[derive(Debug)]
pub enum Fault {
	Refused(Box<Refusal>),
	/// Another transaction changed the same data first. Run the whole transaction again.
	Conflict,
	/// The database did not answer. Another try can reach a new primary.
	Unreachable,
	/// NyxID must say this first. Learn it outside the transaction, and run the transaction again.
	Membership(std::collections::BTreeSet<crate::memberships::Check>),
	/// The same, but if NyxID does not answer, the transaction goes on without it. See [`crate::cx::Cx::asks`].
	Wish(std::collections::BTreeSet<crate::memberships::Check>),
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
	pub conflict: Option<Conflict>,
	pub limit: Option<StopReason>,
	pub approvable_on_page: Option<bool>,
	pub run_ended: bool,
}

impl Fault {
	pub fn internal(error: impl std::fmt::Display) -> Self {
		Self::Internal(error.to_string())
	}

	pub fn conflict(self, conflict: Conflict) -> Self {
		match self {
			Self::Refused(mut refusal) => {
				refusal.conflict = Some(conflict);
				Self::Refused(refusal)
			}
			other => other,
		}
	}

	/// Names the status or state that does not allow the request.
	pub fn is(self, status: impl Serialize) -> Self {
		self.conflict(Conflict { status: Some(word(status)), ..Default::default() })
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
		let (field, message) = (short(field.into()), short(message.into()));
		let detail = if field.is_empty() { message.clone() } else { format!("{field}: {message}") };
		let error = FieldError { field, message };
		Self::Refused(Box::new(Refusal {
			code: ErrorCode::InvalidRequest,
			detail,
			errors: vec![error],
			conflict: None,
			limit: None,
			approvable_on_page: None,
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
		conflict: None,
		limit: None,
		approvable_on_page: None,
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

impl Fault {
	/// For a program that said for whom it calls neither a runtime nor an agent. It is the same whether the
	/// workspace exists or not.
	pub fn of_unnamed(mut self) -> Self {
		if let Self::Refused(refusal) = &mut self
			&& refusal.code == ErrorCode::NotFound
		{
			refusal.detail.push_str(" A runtime names itself or its agent with `Acting-As`.");
		}
		self
	}
}

/// What the clients of the drafts read in place of `conflict`. These drafts are served until 28 February 2027.
fn as_in_the_drafts(code: ErrorCode, conflict: &Conflict) -> Value {
	match code {
		ErrorCode::InvalidState if conflict.stopped => json!("stopped"),
		ErrorCode::InvalidState | ErrorCode::StaleFence => json!(conflict.status),
		ErrorCode::RevisionMismatch => json!(conflict.revision),
		ErrorCode::AlreadyAnswered => json!(conflict.answer),
		ErrorCode::NotClaimable => {
			let mut current = json!({ "status": conflict.status, "holds": conflict.holds });
			if let Some(resets_at) = conflict.resets_at {
				current["resets_at"] = json!(resets_at);
			}
			current
		}
		_ => json!(conflict),
	}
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
			current: self.conflict.as_ref().map(|conflict| as_in_the_drafts(code, conflict)),
			conflict: self.conflict,
			limit: self.limit,
			approvable_on_page: self.approvable_on_page,
			run_ended: self.run_ended,
		}
	}
}

#[cfg(test)]
mod tests {
	use guild_contract::{ask::Answer, common::Sequence, work::Hold};

	use super::*;

	#[test]
	fn clients_of_the_drafts_read_what_they_know() {
		let now = guild_contract::common::Timestamp(jiff::Timestamp::UNIX_EPOCH);
		let at = |n| Some(Sequence::new(n).unwrap());
		let answer = Answer::Question { text: "Yes".into(), note: None };
		let empty = Conflict::default;
		let named = |status: &str| Conflict { status: Some(status.into()), ..empty() };
		let held = Conflict { holds: vec![Hold::Limit], ..named("queued") };
		for (code, conflict, current) in [
			(ErrorCode::InvalidState, named("completed"), json!("completed")),
			(ErrorCode::InvalidState, Conflict { stopped: true, ..empty() }, json!("stopped")),
			(ErrorCode::StaleFence, named("expired"), json!("expired")),
			(ErrorCode::NotClaimable, named("working"), json!({ "status": "working", "holds": [] })),
			(
				ErrorCode::NotClaimable,
				Conflict { resets_at: Some(now), ..held },
				json!({ "status": "queued", "holds": ["limit"], "resets_at": "1970-01-01T00:00:00Z" }),
			),
			(
				ErrorCode::AlreadyAnswered,
				Conflict { answer: Some(answer), ..named("answered") },
				json!({ "kind": "question", "text": "Yes" }),
			),
			(ErrorCode::AlreadyAnswered, named("canceled"), json!(null)),
			(
				ErrorCode::EventsGone,
				Conflict { oldest: at(2), newest: at(9), ..empty() },
				json!({ "oldest": at(2), "newest": at(9) }),
			),
		] {
			let problem = refuse(code, "").conflict(conflict.clone());
			let Fault::Refused(refusal) = problem else { unreachable!() };
			let problem = refusal.problem("one");
			assert_eq!((problem.current, problem.conflict), (Some(current), Some(conflict)), "{code:?}");
		}
	}
}
