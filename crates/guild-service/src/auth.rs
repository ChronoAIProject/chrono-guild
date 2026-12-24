//! Who is calling.

use axum::http::HeaderMap;
use guild_contract::error::ErrorCode;

#[cfg(feature = "mock")]
use crate::nyxid::Belongs;
use crate::{
	fault::{Fault, refuse},
	memberships::Memberships,
	nyxid::{NyxId, Profile},
};

pub const ASSERTION_HEADER: &str = "x-nyxid-identity-token";
const LONGEST_NAME: usize = 100;

#[derive(Clone, Debug)]
pub struct Caller {
	pub subject: String,
	pub name: Called,
	/// The token came from a client that only people use, and NyxID confirmed it for this request.
	pub person_present: bool,
	/// A platform administrator.
	pub operator: bool,
	/// A service account that the deployment lists. A product acts through it for many people.
	pub product: bool,
	/// When the first of the caller's tokens expires, in seconds since 1970.
	pub expires: Option<i64>,
	/// The caller is an agent with a key of its own.
	pub agent_key: Option<AgentKey>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentKey {
	pub id: String,
	/// Whose key it is in NyxID.
	pub owner: String,
}

impl Caller {
	/// Its subject is that of nobody, so nothing can take the key for its owner.
	pub fn with_key(key: AgentKey, expires: Option<i64>) -> Self {
		let subject = format!("agent-key/{}", key.id);
		Self {
			subject,
			name: Called::Nothing,
			person_present: false,
			operator: false,
			product: false,
			expires,
			agent_key: Some(key),
		}
	}
}

/// What NyxID calls a person, and when it was asked, in milliseconds since 1970.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Named {
	pub name: String,
	pub asked_ms: i64,
}

/// What NyxID calls the caller. The name is only for people to read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Called {
	/// NyxID says no name, or it does not count for this caller.
	Nothing,
	/// The answer came from the cache, which holds no names.
	Unread,
	By(Named),
}

impl Called {
	pub fn by(name: Option<String>, asked_ms: i64) -> Self {
		name.map_or(Self::Nothing, |name| Self::By(Named { name, asked_ms }))
	}
}

/// What Guild keeps of a name that NyxID says. None if nothing is left of it.
pub fn display_name(said: &str) -> Option<String> {
	let name: String = said.trim().chars().take(LONGEST_NAME).collect();
	(!name.is_empty()).then_some(name)
}

pub enum Identity {
	NyxId(Box<NyxId>),
	/// Lets nobody in. For commands that work on the database and serve no request.
	Nobody,
	/// Believes any subject. For the local mock and for tests. The image does not contain it.
	///
	/// Every signed-in person is a platform administrator here.
	/// `Authorization: Bearer dev-person-<subject>` is a signed-in person. After a `~`, it says their name.
	/// `Authorization: Bearer dev-service-<subject>` is a service account,
	/// `Authorization: Bearer dev-agent-key-<key id>.<subject>` is an agent key of that person, and
	/// `X-NyxID-Identity-Token: dev-<subject>` is what the NyxID proxy would add. After `dev-agent-key-` it
	/// names an agent key in the same way.
	#[cfg(feature = "mock")]
	Development(Box<Memberships>),
}

impl Identity {
	pub async fn verify(&self, headers: &HeaderMap, changes: bool) -> Result<Caller, Fault> {
		match self {
			Self::NyxId(nyxid) => nyxid.verify(headers, changes).await,
			Self::Nobody => Err(refuse(ErrorCode::Unauthenticated, "This process serves no requests.")),
			#[cfg(feature = "mock")]
			Self::Development(_) => development(headers),
		}
	}

	pub fn nyxid(&self) -> Option<&NyxId> {
		match self {
			Self::NyxId(nyxid) => Some(nyxid),
			Self::Nobody => None,
			#[cfg(feature = "mock")]
			Self::Development(_) => None,
		}
	}

	/// None for commands that serve no request.
	pub fn memberships(&self) -> Option<&Memberships> {
		match self {
			Self::NyxId(nyxid) => Some(&nyxid.memberships),
			Self::Nobody => None,
			#[cfg(feature = "mock")]
			Self::Development(memberships) => Some(memberships),
		}
	}

	/// What NyxID calls the person now, by their own token. None also if it does not answer.
	pub async fn name(&self, headers: &HeaderMap, subject: &str) -> Option<Named> {
		self.nyxid()?.named(bearer(headers)?, subject).await
	}

	/// Of a signed-in person, by their own token.
	pub async fn profile(&self, headers: &HeaderMap, subject: &str) -> Result<Option<Profile>, Fault> {
		match self {
			Self::NyxId(nyxid) => match bearer(headers) {
				Some(token) => nyxid.profile(token, subject).await,
				None => Ok(None),
			},
			Self::Nobody => Ok(None),
			#[cfg(feature = "mock")]
			Self::Development(memberships) => {
				let all = memberships.pretended(subject).into_iter();
				let all =
					all.map(|(org_id, role)| Belongs { name: Some(format!("Organization {org_id}")), org_id, role });
				Ok(Some(Profile {
					sub: subject.to_owned(),
					name: match development(headers)?.name {
						Called::By(named) => Some(named.name),
						_ => Some(subject.to_owned()),
					},
					org_memberships: Some(all.collect()),
				}))
			}
		}
	}

	/// Whether NyxID answered the last question.
	pub fn answers(&self) -> bool {
		self.nyxid().is_none_or(NyxId::answers)
	}
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
	headers.get("authorization")?.to_str().ok()?.strip_prefix("Bearer ")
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
	let agent_key = |text: &str| {
		let (id, owner) = text.strip_prefix("agent-key-")?.split_once('.')?;
		Some(AgentKey { id: id.to_owned(), owner: owner.to_owned() })
	};
	let asserted_key = assertion.and_then(agent_key);
	let Some(authorization) = text("authorization") else {
		if let Some(key) = asserted_key {
			return Ok(Caller::with_key(key, None));
		}
		let subject = assertion.ok_or_else(|| unauthenticated("No NyxID token was sent."))?;
		return Ok(Caller {
			subject: subject.to_owned(),
			name: Called::Nothing,
			person_present: false,
			operator: false,
			product: false,
			expires: None,
			agent_key: None,
		});
	};
	let token = authorization.strip_prefix("Bearer ").unwrap_or_default();
	let key = token.strip_prefix("dev-").and_then(agent_key);
	if asserted_key.is_some() && asserted_key != key {
		return Err(unauthenticated("The two tokens name different callers."));
	}
	if let Some(key) = key {
		return Ok(Caller::with_key(key, None));
	}
	let (subject, person_present) = match (token.strip_prefix("dev-person-"), token.strip_prefix("dev-service-")) {
		(Some(subject), _) => (subject, true),
		(_, Some(subject)) => (subject, false),
		_ => ("", false),
	};
	let (subject, name) = match subject.split_once('~').filter(|_| person_present) {
		Some((subject, name)) => (subject, display_name(name)),
		None => (subject, None),
	};
	if subject.is_empty() {
		return Err(unauthenticated("The token is not `dev-person-<subject>` or `dev-service-<subject>`."));
	}
	if assertion.is_some_and(|other| other != subject) {
		return Err(unauthenticated("The two tokens name different subjects."));
	}
	Ok(Caller {
		subject: subject.to_owned(),
		name: Called::by(name, jiff::Timestamp::now().as_millisecond()),
		person_present,
		operator: person_present,
		product: !person_present,
		expires: None,
		agent_key: None,
	})
}
