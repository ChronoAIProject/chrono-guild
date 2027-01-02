//! Who is calling.

use std::net::IpAddr;

use axum::http::HeaderMap;
#[cfg(feature = "mock")]
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use guild_contract::{
	common::{breaks_a_line, name_problem},
	confirmation::{Confirmation, ConfirmedAnswer, ConfirmedBy, ConfirmedRequest},
	error::ErrorCode,
	org::MyOrganization,
};
#[cfg(feature = "mock")]
use nyxid_client::IDENTITY_HEADER;
use nyxid_client::{AgentKey, bearer};

use crate::{
	fault::{Fault, refuse},
	limits::Counts,
	memberships::Memberships,
	nyxid::NyxId,
};

const LONGEST_NAME: usize = 100;

/// An approval never makes the caller a signed-in person for any other call.
#[derive(Clone, Debug)]
pub enum Approved {
	Answer(ConfirmedAnswer),
	Request(ConfirmedRequest),
}

impl Approved {
	pub fn confirmation(&self) -> Confirmation {
		match self {
			Self::Answer(answer) => answer.confirmation(),
			Self::Request(request) => Confirmation { by: ConfirmedBy::Page, id: request.confirmation_id.clone() },
		}
	}
}

#[derive(Clone, Debug)]
pub struct Caller {
	pub subject: String,
	pub app: Option<String>,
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
	/// A token for this call only. `person_present` remains false.
	pub confirmed: Option<Approved>,
}

impl Caller {
	pub fn approved_request(&self) -> Option<&ConfirmedRequest> {
		match &self.confirmed {
			Some(Approved::Request(request)) => Some(request),
			_ => None,
		}
	}

	pub fn approved_answer(&self) -> Option<&ConfirmedAnswer> {
		match &self.confirmed {
			Some(Approved::Answer(answer)) => Some(answer),
			_ => None,
		}
	}

	/// Its subject is that of nobody, so nothing can take the key for its owner.
	pub fn with_key(key: AgentKey, expires: Option<i64>) -> Self {
		let subject = format!("agent-key/{}", key.id);
		Self {
			subject,
			app: None,
			name: Called::Nothing,
			person_present: false,
			operator: false,
			product: false,
			expires,
			agent_key: Some(key),
			confirmed: None,
		}
	}

	/// Whose limits the caller uses up. The agent keys of a person share with them.
	pub fn counts_for(&self) -> &str {
		self.agent_key.as_ref().map_or(&self.subject, |key| &key.owner)
	}

	/// The same for what takes memory of this replica. A product acts for many people, so each of its agent keys
	/// counts for itself.
	pub fn shares_as(&self) -> &str {
		if self.product { &self.subject } else { self.counts_for() }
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

/// What NyxID says of a person to show it to them.
pub struct Profile {
	pub name: Option<String>,
	/// None if NyxID does not tell this client.
	pub organizations: Option<Vec<MyOrganization>>,
}

/// What Guild keeps of a name that NyxID says, as one line. None if nothing is left of it.
pub fn display_name(said: &str) -> Option<String> {
	let line = said.replace(breaks_a_line, " ");
	let name: String = line.trim().chars().take(LONGEST_NAME).collect();
	name_problem(&name).is_none().then_some(name)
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
	/// `Authorization: Bearer dev-answer-<entry>.<subject>` is a token for one answer that this person confirmed.
	/// `dev-request-<entry>.<subject>` works the same way for one request approved on a page.
	/// The entry of its `authorization_details` is there as base64url of the JSON.
	#[cfg(feature = "mock")]
	Development(Box<Memberships>),
}

impl Identity {
	/// See [`NyxId::verify`].
	pub async fn verify(
		&self,
		headers: &HeaderMap,
		from: Option<IpAddr>,
		changes: bool,
		counts: Option<&Counts<'_>>,
	) -> Result<Caller, Fault> {
		match self {
			Self::NyxId(nyxid) => nyxid.verify(headers, from, changes, counts).await,
			Self::Nobody => Err(refuse(ErrorCode::Unauthenticated, "This process serves no requests.")),
			#[cfg(feature = "mock")]
			Self::Development(_) => {
				let caller = development(headers)?;
				if let Some(counts) = counts {
					counts.request(&caller).await?;
				}
				Ok(caller)
			}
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
	pub async fn name(&self, headers: &HeaderMap) -> Option<Named> {
		self.nyxid()?.named(bearer(headers).ok()??).await
	}

	/// Of a signed-in person, by their own token.
	pub async fn profile(&self, headers: &HeaderMap) -> Result<Option<Profile>, Fault> {
		match self {
			Self::NyxId(nyxid) => match bearer(headers) {
				Ok(Some(token)) => nyxid.profile(token).await,
				_ => Ok(None),
			},
			Self::Nobody => Ok(None),
			#[cfg(feature = "mock")]
			Self::Development(memberships) => {
				let Caller { subject, name, .. } = development(headers)?;
				let all = memberships.pretended(&subject).into_iter();
				let all = all.map(|(id, role)| MyOrganization { name: Some(format!("Organization {id}")), id, role });
				let organizations = Some(all.collect());
				let name = match name {
					Called::By(named) => named.name,
					_ => subject,
				};
				Ok(Some(Profile { name: Some(name), organizations }))
			}
		}
	}

	/// Whether NyxID knows Guild's own client, as far as this replica needs it to take calls.
	pub fn client_counts(&self) -> bool {
		self.nyxid().is_none_or(NyxId::client_counts)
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
	let assertion = match text(IDENTITY_HEADER) {
		Some(token) => {
			let subject = token.strip_prefix("dev-").filter(|s| !s.is_empty());
			Some(subject.ok_or_else(|| unauthenticated("The assertion is not `dev-<subject>`."))?)
		}
		None => None,
	};
	let agent_key = |text: &str| {
		let (id, owner) = text.strip_prefix("agent-key-")?.split_once('.')?;
		Some(AgentKey::new(id, owner))
	};
	let asserted_key = assertion.and_then(agent_key);
	let Some(authorization) = text("authorization") else {
		if let Some(key) = asserted_key {
			return Ok(Caller::with_key(key, None));
		}
		let subject = assertion.ok_or_else(|| unauthenticated("No NyxID token was sent."))?;
		return Ok(Caller {
			subject: subject.to_owned(),
			app: None,
			name: Called::Nothing,
			person_present: false,
			operator: false,
			product: false,
			expires: None,
			agent_key: None,
			confirmed: None,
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
	let setup = token.strip_prefix("dev-request-");
	let confirmed = setup.or_else(|| token.strip_prefix("dev-answer-")).map(|text| {
		let read = || {
			let (entry, subject) = text.split_once('.')?;
			let details = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(entry).ok()?).ok()?;
			let approved = if setup.is_some() {
				Approved::Request(ConfirmedRequest::read(vec![details]).ok()?)
			} else {
				Approved::Answer(ConfirmedAnswer::read(vec![details]).ok()??)
			};
			Some((subject, approved))
		};
		read().ok_or_else(|| unauthenticated("The token needs one known entry and a subject."))
	});
	let confirmed = confirmed.transpose()?;
	let (subject, person_present) = match (token.strip_prefix("dev-person-"), token.strip_prefix("dev-service-")) {
		(Some(subject), _) => (subject, true),
		(_, Some(subject)) => (subject, false),
		_ => (confirmed.as_ref().map_or("", |(subject, _)| subject), false),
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
		app: None,
		name: Called::by(name, jiff::Timestamp::now().as_millisecond()),
		person_present,
		operator: person_present || setup.is_some(),
		product: !person_present && confirmed.is_none(),
		expires: None,
		agent_key: None,
		confirmed: confirmed.map(|(_, answer)| answer),
	})
}
