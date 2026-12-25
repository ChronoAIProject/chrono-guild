//! How many callers a replica helps in the database at once. With more of them, each takes longer, meets more
//! others that change the same documents, and starts again. In the end less gets done. So the others wait here,
//! before they have read or locked anything.
//!
//! Only callers wait. What Guild has to do by itself, and what a transaction asks for while it is open, never
//! comes here. So nobody who has a place waits for another one.

use guild_contract::operation::{Access, Output};
use tokio::{
	sync::{Semaphore, SemaphorePermit},
	time::{Instant, timeout_at},
};

use crate::{
	cx::Call,
	fault::{Fault, unavailable},
	http::LONGEST_TRY,
};

/// Heartbeats have places of their own, because a run without them ends and its work is done again.
const FOR_BEATS: usize = 2;
/// So do streams, which check what they may send, and what their readers acknowledge before they read on. An agent
/// would otherwise hear of its work only after everyone who came before. More connections give them more places,
/// and these are the fewest.
const FOR_STREAMS: usize = 4;

pub struct Gate {
	places: Semaphore,
	beats: Semaphore,
	streams: Semaphore,
}

/// Dropping it lets the next one in.
pub type Entry<'a> = Option<SemaphorePermit<'a>>;

impl Gate {
	/// A quarter of the connections stays free for those with places of their own, for readiness, for pushes and
	/// for work that is due.
	pub fn new(connections: usize) -> Self {
		let apart = (connections / 4).max(2);
		Self {
			places: Semaphore::new(connections.saturating_sub(apart).max(1)),
			beats: Semaphore::new(FOR_BEATS),
			streams: Semaphore::new(apart.max(FOR_STREAMS)),
		}
	}

	/// First come, first served. Whoever has places of their own takes whatever is free first.
	pub async fn enter(&self, call: &Call) -> Result<Entry<'_>, Fault> {
		// That this replica can work must show also while many wait.
		if call.operation.access == Access::Public {
			return Ok(None);
		}
		let came = Instant::now();
		let streams = matches!(call.operation.output, Output::Stream(_));
		let own = match call.operation.id {
			"heartbeatRun" => Some(&self.beats),
			"acknowledgeEvents" | "confirmStream" => Some(&self.streams),
			_ => streams.then_some(&self.streams),
		};
		let place = async {
			let Some(own) = own else { return self.places.acquire().await };
			tokio::select! {
				place = self.places.acquire() => place,
				place = own.acquire() => place,
			}
		};
		// A stream reads again and again, long after it was asked for.
		let since = if streams { came } else { call.received.into() };
		let place = timeout_at(since + LONGEST_TRY, place).await;
		metrics::histogram!("guild_queue_seconds").record(came.elapsed());
		let place = place.map_err(|_| unavailable("Too many requests are waiting. Try again."))?;
		place.map(Some).map_err(Fault::internal)
	}
}
