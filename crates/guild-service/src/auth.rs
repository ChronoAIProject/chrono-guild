//! Who is calling.

use axum::http::HeaderMap;
use guild_contract::error::ErrorCode;

use crate::fault::{Fault, refuse};

pub const ASSERTION_HEADER: &str = "x-nyxid-identity-token";

#[derive(Clone, Debug)]
pub struct Caller {
	pub subject: String,
	/// The token came from a client that only people use, so a person is there.
	pub person_present: bool,
	/// A platform administrator.
	pub operator: bool,
}

pub enum Identity {
	/// Believes any subject. For the local mock and for tests, never for a deployment.
	///
	/// Every signed-in person is a platform administrator here.
	/// `Authorization: Bearer dev-person-<subject>` is a signed-in person,
	/// `Authorization: Bearer dev-service-<subject>` is a service account, and
	/// `X-NyxID-Identity-Token: dev-<subject>` is what the NyxID proxy would add.
	Development,
}

impl Identity {
	pub async fn verify(&self, headers: &HeaderMap) -> Result<Caller, Fault> {
		match self {
			Self::Development => development(headers),
		}
	}
}

fn development(headers: &HeaderMap) -> Result<Caller, Fault> {
	let unauthenticated = |why: &str| refuse(ErrorCode::Unauthenticated, why);
	let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
	let assertion = match text(ASSERTION_HEADER) {
		Some(token) => {
			let subject = token.strip_prefix("dev-").filter(|s| !s.is_empty());
			Some(subject.ok_or_else(|| unauthenticated("The assertion is not `dev-<subject>`."))?)
		}
		None => None,
	};
	let Some(authorization) = text("authorization") else {
		let subject = assertion.ok_or_else(|| unauthenticated("No NyxID token was sent."))?;
		return Ok(Caller { subject: subject.to_owned(), person_present: false, operator: false });
	};
	let token = authorization.strip_prefix("Bearer ").unwrap_or_default();
	let (subject, person_present) = match (token.strip_prefix("dev-person-"), token.strip_prefix("dev-service-")) {
		(Some(subject), _) => (subject, true),
		(_, Some(subject)) => (subject, false),
		_ => ("", false),
	};
	if subject.is_empty() {
		return Err(unauthenticated("The token is not `dev-person-<subject>` or `dev-service-<subject>`."));
	}
	if assertion.is_some_and(|other| other != subject) {
		return Err(unauthenticated("The two tokens name different subjects."));
	}
	Ok(Caller { subject: subject.to_owned(), person_present, operator: person_present })
}
