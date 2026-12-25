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

/// Connections that stay free for readiness, for work that is due and for the feeds.
const APART: usize = 2;
/// Heartbeats have places of their own, because a run without them ends and its work is done again. They also use
/// the connections above.
const FOR_BEATS: usize = 2;

pub struct Gate {
	places: Semaphore,
	beats: Semaphore,
}

/// Dropping it lets the next one in.
pub type Entry<'a> = Option<SemaphorePermit<'a>>;

impl Gate {
	pub fn new(connections: usize) -> Self {
		let places = connections.saturating_sub(APART).max(1);
		Self { places: Semaphore::new(places), beats: Semaphore::new(FOR_BEATS) }
	}

	/// First come, first served. A heartbeat takes whatever is free first.
	pub async fn enter(&self, call: &Call) -> Result<Entry<'_>, Fault> {
		// That this replica can work must show also while many wait.
		if call.operation.access == Access::Public {
			return Ok(None);
		}
		let came = Instant::now();
		let place = async {
			if call.operation.id != "heartbeatRun" {
				return self.places.acquire().await;
			}
			tokio::select! {
				place = self.places.acquire() => place,
				place = self.beats.acquire() => place,
			}
		};
		// A stream reads again and again, long after it was asked for.
		let since = if matches!(call.operation.output, Output::Stream(_)) { came } else { call.received.into() };
		let place = timeout_at(since + LONGEST_TRY, place).await;
		metrics::histogram!("guild_queue_seconds").record(came.elapsed());
		let place = place.map_err(|_| unavailable("Too many requests are waiting. Try again."))?;
		place.map(Some).map_err(Fault::internal)
	}
}
