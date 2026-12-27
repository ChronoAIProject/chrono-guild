use std::time::Duration;

use guild_contract::{common::Sequence, event::Event, ids::StreamId, request::Received, work::LogEntry};
use serde::de::DeserializeOwned;

use crate::Error;

/// More than Guild ever sends for one event.
const LONGEST: usize = 4 << 20;

/// What an open stream brings.
#[derive(Clone, Debug, PartialEq)]
pub enum Heard {
	/// An event with a type that is newer than this crate is `Unknown`. Skip it, and count its position.
	Event(Received<Event>),
	/// Events after your position are gone, because of their age or after a restore of Guild's database. Read the
	/// state you need again now. The stream goes on after this position, so nothing newer is missed.
	ReadAgain { from: Sequence },
	/// Nothing happened, and the stream is alive. Guild says so every 15 seconds.
	Alive,
}

/// How long to wait before the next stream. Keep one for each stream that you keep open. It has no clock either, so
/// sleep for as long as it says.
#[derive(Clone, Debug, Default)]
pub struct Reconnect {
	failed: u32,
}

impl Reconnect {
	const SHORTEST: Duration = Duration::from_secs(1);
	const LONGEST: Duration = Duration::from_secs(30);

	/// After a stream that Guild had opened, whatever ended it. That is normal, and it can happen every minute. So
	/// the next one is opened at once, and the waiting time starts from the beginning. `passed` is the time since
	/// you asked for the stream. If it was less than a second, wait for the rest of it.
	pub fn ended(&mut self, passed: Duration) -> Duration {
		self.failed = 0;
		Self::SHORTEST.saturating_sub(passed)
	}

	/// After a try that brought no stream, after a stream that [another process took](Error::replaced), and if you
	/// could not store what a stream brought. It is 1 second at first, then twice as long each time, and 30 seconds
	/// at most. `told` is what [`Error::repeat`] says. The wait is never shorter than that.
	pub fn failed(&mut self, told: Option<Duration>) -> Duration {
		let wait = Self::SHORTEST * (1 << self.failed.min(5));
		self.failed = self.failed.saturating_add(1);
		wait.min(Self::LONGEST).max(told.unwrap_or_default())
	}
}

/// An open event stream. If [`Events::next`] brings nothing for 45 seconds, drop it and open another one.
/// This crate has no clock, so put `next` into your own timeout. A `next` that was dropped loses nothing.
#[derive(Debug)]
pub struct Events {
	messages: Messages,
	stream_id: Option<StreamId>,
	/// Comes before anything from the stream.
	first: Option<Heard>,
}

impl Events {
	pub(crate) fn new(response: reqwest::Response) -> Self {
		let id = response.headers().get("stream-id").and_then(|id| id.to_str().ok());
		let stream_id = id.and_then(|id| StreamId::try_from(id.to_owned()).ok());
		Self { messages: Messages::new(response), stream_id, first: None }
	}

	pub(crate) fn read_again(self, from: Sequence) -> Self {
		Self { first: Some(Heard::ReadAgain { from }), ..self }
	}

	/// Only the stream of a runtime has one. Send it with every acknowledgement.
	pub fn stream_id(&self) -> Option<&StreamId> {
		self.stream_id.as_ref()
	}

	/// None when Guild closed the stream. That is normal. [`Reconnect::ended`] says when to open another one. The
	/// stream of a runtime goes on after the last acknowledgement. For one workspace, set `after` to the `sequence`
	/// of the last event that you got.
	pub async fn next(&mut self) -> Result<Option<Heard>, Error> {
		if let Some(first) = self.first.take() {
			return Ok(Some(first));
		}
		Ok(self.messages.next().await?.map(|event| event.map_or(Heard::Alive, Heard::Event)))
	}
}

/// The open log of a run. If [`LogEntries::next`] brings nothing for 45 seconds, drop it and open another
/// one after the last entry.
#[derive(Debug)]
pub struct LogEntries(Messages);

impl LogEntries {
	pub(crate) fn new(response: reqwest::Response) -> Self {
		Self(Messages::new(response))
	}

	/// The next entry, or `Some(None)` when nothing happened and the stream is alive. None when the run has
	/// ended or Guild closed the stream. `getRun` says which.
	pub async fn next(&mut self) -> Result<Option<Option<LogEntry>>, Error> {
		self.0.next().await
	}
}

#[derive(Debug)]
struct Messages {
	response: reqwest::Response,
	buffer: Vec<u8>,
}

impl Messages {
	fn new(response: reqwest::Response) -> Self {
		Self { response, buffer: vec![] }
	}

	/// The inner value is None for a comment.
	async fn next<T: DeserializeOwned>(&mut self) -> Result<Option<Option<T>>, Error> {
		loop {
			if let Some(message) = take(&mut self.buffer)? {
				return Ok(Some(message));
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
fn take<T: DeserializeOwned>(buffer: &mut Vec<u8>) -> Result<Option<Option<T>>, Error> {
	let Some(end) = buffer.windows(2).position(|pair| pair == b"\n\n") else { return Ok(None) };
	let message: Vec<u8> = buffer.drain(..end + 2).collect();
	let data = message.split(|byte| *byte == b'\n').find_map(|line| line.strip_prefix(b"data: "));
	let data = data.map(serde_json::from_slice).transpose();
	data.map(Some).map_err(|source| Error::Unreadable { source, request_id: None })
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn only_what_failed_makes_the_next_wait_longer() {
		let second = Duration::from_secs(1);
		let mut reconnect = Reconnect::default();
		let mut fails = |times| (0..times).map(|_| reconnect.failed(None).as_secs()).collect::<Vec<_>>();
		assert_eq!(fails(8), [1, 2, 4, 8, 16, 30, 30, 30]);
		assert_eq!(reconnect.failed(Some(45 * second)), 45 * second, "Guild asked for more");
		assert_eq!(reconnect.failed(Some(5 * second)), 30 * second);
		for _ in 0..10 {
			assert_eq!(reconnect.ended(60 * second), Duration::ZERO);
			assert_eq!(reconnect.ended(second / 4), second * 3 / 4, "never more than one in a second");
		}
		assert_eq!(reconnect.failed(None), second);
		assert_eq!(Reconnect { failed: u32::MAX }.failed(None), 30 * second);
	}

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
			let event: Received<Event> = Received::Unknown(serde_json::json!({ "type": "new.type" }));
			assert_eq!(heard, [None, Some(event), None], "chunks of {size}");
			assert!(buffer.is_empty());
		}
	}
}
