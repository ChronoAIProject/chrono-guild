//! Who switched an agent or a trigger off, and who can switch it on again.
//!
//! Each of them keeps their own say. If an admin switches off what its owner has switched off already, it is on
//! again only after both have taken it back.

use std::cmp::Reverse;

use guild_contract::{
	common::{OffReason, SwitchedOff},
	runtime::Agent,
};

use crate::{docs::AgentDoc, fault::Fault, org::forbidden};

/// All that keeps it off. The first one is what everyone sees.
#[derive(Clone, Default, PartialEq)]
pub struct Offs(Vec<SwitchedOff>);

/// The workspace has a new owner who has not agreed yet to pay for this agent.
pub fn waits_for_owner(agent: &Agent) -> bool {
	agent.switched_off.as_ref().is_some_and(|off| off.reason == OffReason::NewOwner)
}

/// Whose say counts more.
fn weight(reason: OffReason) -> u8 {
	match reason {
		OffReason::NewOwner => 3,
		OffReason::Admin => 2,
		OffReason::Owner => 1,
		OffReason::OriginatorGone | OffReason::Unknown => 0,
	}
}

fn not_theirs(reason: OffReason) -> &'static str {
	match reason {
		OffReason::NewOwner => "The workspace has a new owner, and only they can switch on its agents again.",
		OffReason::Admin => "An admin switched this off, so only an admin can switch it on again.",
		_ => "The person whose it is switched this off, so only they can switch it on again.",
	}
}

impl Offs {
	pub fn new(shown: Option<&SwitchedOff>, others: &[SwitchedOff]) -> Self {
		Self(shown.into_iter().chain(others).cloned().collect())
	}

	pub fn of(doc: &AgentDoc) -> Self {
		Self::new(doc.agent.switched_off.as_ref(), &doc.also_off)
	}

	pub fn is_empty(&self) -> bool {
		self.0.is_empty()
	}

	pub fn has(&self, reason: OffReason) -> bool {
		self.0.iter().any(|off| off.reason == reason)
	}

	/// To say the same once more changes nothing.
	pub fn add(&mut self, off: SwitchedOff) {
		if !self.has(off.reason) {
			self.0.push(off);
			self.0.sort_by_key(|off| Reverse(weight(off.reason)));
		}
	}

	pub fn remove(&mut self, reason: OffReason) {
		self.0.retain(|off| off.reason != reason);
	}

	/// Someone switches it on who can take back these. Refused if the first one is not theirs. What is left then
	/// keeps it off.
	pub fn lift(&mut self, can: impl Fn(OffReason) -> bool) -> Result<(), Fault> {
		if let Some(first) = self.0.first().filter(|first| !can(first.reason)) {
			return Err(forbidden(not_theirs(first.reason)));
		}
		self.0.retain(|off| !can(off.reason));
		Ok(())
	}

	/// The one that everyone sees, and the others.
	pub fn split(mut self) -> (Option<SwitchedOff>, Vec<SwitchedOff>) {
		if self.0.is_empty() {
			return (None, vec![]);
		}
		(Some(self.0.remove(0)), self.0)
	}
}
