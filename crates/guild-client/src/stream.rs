use guild_contract::{common::Sequence, event::Event, ids::StreamId, request::Received};

use crate::Error;

/// More than Guild ever sends for one event.
const LONGEST: usize = 4 << 20;

/// What an open stream brings.
#[derive(Clone, Debug, PartialEq)]
pub enum Heard {
	/// An event with a type that is newer than this crate is `Unknown`. Skip it, and count its position.
	Event(Received<Event>),
	/// Guild has deleted events that you have not seen, because of their age. Read the state you need again
	/// now. The stream goes on after this position, so nothing newer is missed.
	ReadAgain { from: Sequence },
	/// Nothing happened, and the stream is alive. Guild says so every 15 seconds.
	Alive,
}

/// An open event stream. If [`Events::next`] brings nothing for 45 seconds, drop it and open another one.
/// This crate has no clock, so put `next` into your own timeout. A `next` that was dropped loses nothing.
#[derive(Debug)]
pub struct Events {
	response: reqwest::Response,
	stream_id: Option<StreamId>,
	buffer: Vec<u8>,
	/// Comes before anything from the stream.
	first: Option<Heard>,
}

impl Events {
	pub(crate) fn new(response: reqwest::Response) -> Self {
		let id = response.headers().get("stream-id").and_then(|id| id.to_str().ok());
		let stream_id = id.and_then(|id| StreamId::try_from(id.to_owned()).ok());
		Self { response, stream_id, buffer: vec![], first: None }
	}

	pub(crate) fn read_again(self, from: Sequence) -> Self {
		Self { first: Some(Heard::ReadAgain { from }), ..self }
	}

	/// Only the stream of a runtime has one. Send it with every acknowledgement.
	pub fn stream_id(&self) -> Option<&StreamId> {
		self.stream_id.as_ref()
	}

	/// None when Guild closed the stream. Open another one, and it goes on after the last
	/// acknowledgement.
	pub async fn next(&mut self) -> Result<Option<Heard>, Error> {
		if let Some(first) = self.first.take() {
			return Ok(Some(first));
		}
		loop {
			if let Some(heard) = take(&mut self.buffer)? {
				return Ok(Some(heard));
			}
			if self.buffer.len() > LONGEST {
				return Err(Error::Request("the stream sent an event without an end".into()));
			}
			match self.response.chunk().await.map_err(Error::NoAnswer)? {
				Some(chunk) => self.buffer.extend_from_slice(&chunk),
				None => return Ok(None),
			}
		}
	}
}

/// Takes the first whole message out of the buffer.
fn take(buffer: &mut Vec<u8>) -> Result<Option<Heard>, Error> {
	let Some(end) = buffer.windows(2).position(|pair| pair == b"\n\n") else { return Ok(None) };
	let message: Vec<u8> = buffer.drain(..end + 2).collect();
	let data = message.split(|byte| *byte == b'\n').find_map(|line| line.strip_prefix(b"data: "));
	let Some(data) = data else { return Ok(Some(Heard::Alive)) };
	let event = serde_json::from_slice(data).map_err(|source| Error::Unreadable { source, request_id: None })?;
	Ok(Some(Heard::Event(event)))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn messages_are_found_wherever_the_chunks_end() {
		let text = b": open\n\nid: 7\nevent: new.type\ndata: {\"type\":\"new.type\"}\n\n: open\n\n";
		for size in 1..text.len() {
			let (mut buffer, mut heard) = (vec![], vec![]);
			for chunk in text.chunks(size) {
				buffer.extend_from_slice(chunk);
				while let Some(message) = take(&mut buffer).unwrap() {
					heard.push(message);
				}
			}
			let event = Received::Unknown(serde_json::json!({ "type": "new.type" }));
			assert_eq!(heard, [Heard::Alive, Heard::Event(event), Heard::Alive], "chunks of {size}");
			assert!(buffer.is_empty());
		}
	}
}
