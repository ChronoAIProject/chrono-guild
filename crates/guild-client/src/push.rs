use guild_contract::{
	event::Event,
	request::Received,
	signing::{ID_HEADER, SIGNATURE_HEADER, Secret, SigningError, TIMESTAMP_HEADER, verify},
};
use reqwest::header::HeaderMap;

/// A batch that Guild signed. Store it, answer `2xx`, and only then act on it. Rule W2.
#[derive(Debug)]
pub struct Push {
	/// Stays the same when Guild sends the batch again.
	pub delivery_id: String,
	/// In workspace order. An event with a type that is newer than this crate is `Unknown`. Ignore it.
	pub events: Vec<Received<Event>>,
}

#[derive(Debug, thiserror::Error)]
pub enum PushError {
	/// Answer `401`.
	#[error(transparent)]
	Signature(#[from] SigningError),
	/// Answer `400`.
	#[error("the body is not a list of events: {0}")]
	Body(#[from] serde_json::Error),
}

/// Checks the signature and reads the events. `body` must be the bytes as they arrived. `now` is in
/// seconds since 1970. Pass both secrets while one replaces the other.
pub fn receive(secrets: &[Secret], headers: &HeaderMap, body: &[u8], now: i64) -> Result<Push, PushError> {
	let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok()).unwrap_or_default();
	let delivery_id = header(ID_HEADER);
	verify(secrets, delivery_id, header(TIMESTAMP_HEADER), header(SIGNATURE_HEADER), body, now)?;
	Ok(Push { delivery_id: delivery_id.to_owned(), events: serde_json::from_slice(body)? })
}
