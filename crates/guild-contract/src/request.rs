//! Reads request bodies. Types that also appear in responses accept unknown fields, because clients
//! must. A request may not contain any, so the server reads every body through this module.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::{common::Sequence, event::Event, ids::WorkspaceId};

#[derive(Debug, thiserror::Error)]
pub enum BadBody {
	#[error("{0}")]
	Malformed(#[from] serde_json::Error),
	#[error("{0} is not a field of this request")]
	Unknown(String),
	#[error("{0} cannot be null")]
	Null(String),
}

pub fn parse<T: DeserializeOwned + Serialize>(body: &[u8]) -> Result<T, BadBody> {
	let sent: Value = serde_json::from_slice(body)?;
	let parsed: T = serde_json::from_slice(body)?;
	match dropped(&sent, &serde_json::to_value(&parsed)?, "") {
		Some(pointer) => Err(BadBody::Unknown(pointer)),
		None => Ok(parsed),
	}
}

/// Also refuses a null that would change nothing, so that a caller who means to clear a field is told.
pub fn parse_patch<T: DeserializeOwned + Serialize + PartialEq>(body: &[u8]) -> Result<T, BadBody> {
	let parsed: T = parse(body)?;
	let sent: Value = serde_json::from_slice(body)?;
	for (name, value) in sent.as_object().into_iter().flatten() {
		if value.is_null() {
			let mut without = sent.clone();
			without.as_object_mut().expect("the body is an object").remove(name);
			if serde_json::from_value::<T>(without)? == parsed {
				return Err(BadBody::Null(format!("/{name}")));
			}
		}
	}
	Ok(parsed)
}

/// Finds a field that was sent and that the typed value did not keep. Empty values may be left out.
fn dropped(sent: &Value, kept: &Value, at: &str) -> Option<String> {
	match (sent, kept) {
		(Value::Object(sent), Value::Object(kept)) => sent.iter().find_map(|(name, value)| {
			let pointer = format!("{at}/{}", name.replace('~', "~0").replace('/', "~1"));
			match kept.get(name) {
				Some(kept) => dropped(value, kept, &pointer),
				None => (!is_empty(value)).then_some(pointer),
			}
		}),
		(Value::Array(sent), Value::Array(kept)) => {
			sent.iter().zip(kept).enumerate().find_map(|(i, (sent, kept))| dropped(sent, kept, &format!("{at}/{i}")))
		}
		_ => None,
	}
}

fn is_empty(value: &Value) -> bool {
	match value {
		Value::Null => true,
		Value::Array(items) => items.is_empty(),
		Value::Object(fields) => fields.is_empty(),
		_ => false,
	}
}

/// What a client reads from a server that may be newer. One unknown event does not spoil a batch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Received<T> {
	Known(Box<T>),
	Unknown(Value),
}

impl Received<Event> {
	/// What to acknowledge once you have dealt with it. An unknown event has a position too. None if it names none.
	pub fn position(&self) -> Option<(WorkspaceId, Sequence)> {
		match self {
			Self::Known(event) => Some((event.workspaceid.clone(), event.sequence)),
			Self::Unknown(event) => {
				let text = |name: &str| event[name].as_str().map(str::to_owned);
				Some((text("workspaceid")?.try_into().ok()?, text("sequence")?.try_into().ok()?))
			}
		}
	}
}
