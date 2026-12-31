//! Answers that wait for their readers. They stay in the memory of this replica until the reader has taken them. So
//! each caller can leave only so much unread, and all together too. See [`crate::connections`] for a reader that
//! takes nothing at all.

use std::{
	sync::{Arc, Mutex},
	time::Duration,
};

use axum::body::Bytes;
use guild_contract::operation::{Access, Method, Operation, Output};

use crate::{
	auth::Caller,
	cx::Call,
	fault::{Fault, unavailable},
	limits::{Tally, count_refusal},
};

/// The part of the room that one person can use, together with their agent keys, as one in so many. By default, it is
/// about four of the largest pages.
const FOR_PERSON: usize = 8;
/// The same for a service account of a product, which acts for many people.
const FOR_PRODUCT: usize = 2;
/// Nobody knows before the work how large its answer gets. So a caller begins something only while this part of their
/// share is free, as one in so many. By default, the largest page fits into it.
const TO_BEGIN: usize = 4;
/// How long a reader may take nothing. In front of a slow one there can be a proxy that takes a lot at once and
/// then nothing for a while.
pub const LONGEST: Duration = Duration::from_secs(300);

pub struct Unread {
	/// In bytes, for everyone on this replica.
	most: usize,
	now: Arc<Mutex<Tally>>,
}

/// How often a request can use the whole room, or the whole share of its caller. None if it needs no room, because
/// without it a replica, a run or a stream ends, or somebody keeps access who should have none. All of those have a
/// small answer.
fn times(operation: &Operation) -> Option<usize> {
	match operation.access {
		// Health checks, and calls of others that may never come again.
		Access::Public | Access::Signed => None,
		Access::Operator if operation.method != Method::Get => None,
		_ if matches!(operation.output, Output::NoContent) => None,
		_ if ["heartbeatRun", "acknowledgeEvents"].contains(&operation.id) => None,
		// What a run has done must get in. The answer can have the whole work item, so this has an end too.
		Access::Holder => Some(2),
		_ => Some(1),
	}
}

/// Whose room is used up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Full {
	Caller,
	Replica,
}

impl Full {
	pub fn refuse(self) -> Fault {
		let (limit, why) = match self {
			Self::Caller => ("unread_answers", "This caller has too many answers that nobody has read yet."),
			Self::Replica => ("all_unread_answers", "This replica has too many answers that nobody has read yet."),
		};
		count_refusal(limit);
		unavailable(why)
	}
}

/// The text of an answer. It counts for its caller until the connection has sent it or has ended.
struct Kept {
	text: String,
	who: String,
	now: Arc<Mutex<Tally>>,
}

impl AsRef<[u8]> for Kept {
	fn as_ref(&self) -> &[u8] {
		self.text.as_bytes()
	}
}

impl Drop for Kept {
	fn drop(&mut self) {
		metrics::gauge!("guild_unread_bytes").decrement(self.text.len() as f64);
		self.now.lock().expect("no holder panics").remove(&self.who, self.text.len());
	}
}

impl Unread {
	pub fn new(mebibytes: u32) -> Self {
		Self { most: (mebibytes as usize) << 20, now: Arc::default() }
	}

	/// Whether this replica takes another request at all. For the time before it knows who asks.
	pub fn takes(&self, operation: &Operation) -> Result<(), Full> {
		let Some(times) = times(operation) else { return Ok(()) };
		let full = self.now.lock().expect("no holder panics").all >= times * self.most;
		if full { Err(Full::Replica) } else { Ok(()) }
	}

	fn share(&self, caller: &Caller) -> usize {
		self.most / if caller.product && caller.agent_key.is_none() { FOR_PRODUCT } else { FOR_PERSON }
	}

	/// Whether this caller can begin something here.
	pub fn may_begin(&self, call: &Call) -> Result<(), Full> {
		self.has_room(call, self.share(&call.caller) / TO_BEGIN)
	}

	/// Whether this caller can leave so many bytes more here. An answer always fits if it is their only one.
	pub fn has_room(&self, call: &Call, bytes: usize) -> Result<(), Full> {
		self.takes(call.operation)?;
		let Some(times) = times(call.operation) else { return Ok(()) };
		let own = self.now.lock().expect("no holder panics").of(call.caller.shares_as());
		let full = own > 0 && own + bytes > times * self.share(&call.caller);
		if full { Err(Full::Caller) } else { Ok(()) }
	}

	pub fn keep(&self, caller: &Caller, mut text: String) -> Bytes {
		// While it was written, it took more room than it needs.
		text.shrink_to_fit();
		let who = caller.shares_as().to_owned();
		self.now.lock().expect("no holder panics").add(&who, text.len());
		metrics::gauge!("guild_unread_bytes").increment(text.len() as f64);
		Bytes::from_owner(Kept { text, who, now: self.now.clone() })
	}
}

#[cfg(test)]
mod tests {
	use std::collections::BTreeSet;

	use guild_contract::operation::OPERATIONS;

	use super::*;

	/// Whoever adds an operation sees here whether it goes on while a replica is full.
	#[test]
	fn what_keeps_others_going_needs_no_room() {
		let with = |wanted: Option<usize>| -> BTreeSet<&str> {
			OPERATIONS.iter().filter(|operation| times(operation) == wanted).map(|operation| operation.id).collect()
		};
		let always = [
			// The replica, NyxID and webhooks.
			"getHealth",
			"getReadiness",
			"receiveHook",
			"receiveIdentityEvent",
			// Runs and streams that are open.
			"acknowledgeEvents",
			"confirmStream",
			"heartbeatRun",
			// Platform administrators.
			"clearIdentity",
			"createErasure",
			"findPersonRecords",
			"resumeWorkspace",
			"stopWorkspace",
			// Their answers have no body.
			"archiveAgent",
			"deleteTrigger",
			"removeAgentKey",
			"removeConnection",
			"removeMember",
			"revokeContractApproval",
			"revokeInvitation",
			"unwatchWorkItem",
			"watchWorkItem",
		];
		assert_eq!(with(None), BTreeSet::from(always));
		let reports = ["appendRunLog", "failRun", "handOffRun", "pauseRun", "releaseRun", "submitRun"];
		assert_eq!(with(Some(2)), BTreeSet::from(reports));
	}
}
