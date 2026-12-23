//! Who is calling.

use axum::http::HeaderMap;
use guild_contract::error::ErrorCode;

use crate::{
	fault::{Fault, refuse},
	nyxid::NyxId,
};

pub const ASSERTION_HEADER: &str = "x-nyxid-identity-token";

#[derive(Clone, Debug)]
pub struct Caller {
	pub subject: String,
	/// What NyxID calls the person. Known only for someone who is signed in on the web board.
	pub name: Option<String>,
	/// The token came from a client that only people use, and NyxID confirmed it for this request.
	pub person_present: bool,
	/// A platform administrator.
	pub operator: bool,
	/// When the first of the caller's tokens expires, in seconds since 1970.
	pub expires: Option<i64>,
}

pub enum Identity {
	NyxId(Box<NyxId>),
	/// Lets nobody in. For commands that work on the database and serve no request.
	Nobody,
	/// Believes any subject. For the local mock and for tests. The image does not contain it.
	///
	/// Every signed-in person is a platform administrator here.
	/// `Authorization: Bearer dev-person-<subject>` is a signed-in person,
	/// `Authorization: Bearer dev-service-<subject>` is a service account, and
	/// `X-NyxID-Identity-Token: dev-<subject>` is what the NyxID proxy would add.
	#[cfg(feature = "mock")]
	Development,
}

impl Identity {
	pub async fn verify(&self, headers: &HeaderMap, changes: bool) -> Result<Caller, Fault> {
		match self {
			Self::NyxId(nyxid) => nyxid.verify(headers, changes).await,
			Self::Nobody => Err(refuse(ErrorCode::Unauthenticated, "This process serves no requests.")),
			#[cfg(feature = "mock")]
			Self::Development => development(headers),
		}
	}

	pub fn nyxid(&self) -> Option<&NyxId> {
		match self {
			Self::NyxId(nyxid) => Some(nyxid),
			Self::Nobody => None,
			#[cfg(feature = "mock")]
			Self::Development => None,
		}
	}

	/// Whether NyxID answered the last question.
	pub fn answers(&self) -> bool {
		self.nyxid().is_none_or(NyxId::answers)
	}
}

#[cfg(feature = "mock")]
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
		return Ok(Caller {
			subject: subject.to_owned(),
			name: None,
			person_present: false,
			operator: false,
			expires: None,
		});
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
	Ok(Caller { subject: subject.to_owned(), name: None, person_present, operator: person_present, expires: None })
}
