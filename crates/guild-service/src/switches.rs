//! Who switched an agent or a trigger off, and who can switch it on again.
//!
//! Each of them keeps their own say. If an admin switches off what its owner has switched off already, it is on
//! again only after both have taken it back.

use guild_contract::{
	common::{OffReason, SwitchedOff},
	org::{Member, Owner},
	runtime::{Agent, AgentOwner},
};
use guild_rules::switches::{self, Caller, Reason, Reasons, Switched};

use crate::{
	cx::Cx,
	docs::{AgentDoc, TriggerDoc},
	fault::Fault,
	memberships::rule,
	org::forbidden,
};

/// All that keeps it off. The first one is what everyone sees.
#[derive(Clone, Default, PartialEq)]
pub struct Offs(Vec<SwitchedOff>);

/// The workspace has a new owner who has not agreed yet to pay for this agent.
pub fn waits_for_owner(agent: &Agent) -> bool {
	agent.switched_off.as_ref().is_some_and(|off| off.reason == OffReason::NewOwner)
}

/// The same in `guild_rules`, where it is decided whose say it is.
fn rule_of(reason: OffReason) -> Reason {
	match reason {
		OffReason::NewOwner => Reason::NewOwner,
		OffReason::Admin => Reason::Admin,
		OffReason::Owner => Reason::Owner,
		OffReason::OriginatorGone => Reason::OriginatorGone,
		OffReason::Unknown => Reason::Other,
	}
}

pub fn agent_of(owner: &AgentOwner) -> Switched {
	match owner {
		AgentOwner::Member(_) => Switched::AgentOfPerson,
		AgentOwner::Workspace => Switched::AgentOfWorkspace,
	}
}

fn not_theirs(first: Option<Reason>) -> &'static str {
	match first {
		Some(Reason::NewOwner) => "The workspace has a new owner, and only they can switch on its agents again.",
		Some(Reason::Admin) => "An admin switched this off, so only an admin can switch it on again.",
		_ => "The person whose it is switched this off, so only they can switch it on again.",
	}
}

impl Cx<'_> {
	/// As whom this member changes an agent or a trigger. None if they may not.
	pub fn changes_as(&self, member: &Member, theirs: bool) -> Option<Caller> {
		let pays = matches!(&self.workspace().workspace.owner, Owner::Person(owner) if *owner == member.subject);
		switches::caller(rule(member.role), theirs, pays)
	}
}

impl Offs {
	fn new(shown: Option<&SwitchedOff>, others: &[SwitchedOff]) -> Self {
		Self(shown.into_iter().chain(others).cloned().collect())
	}

	pub fn of(doc: &AgentDoc) -> Self {
		Self::new(doc.agent.switched_off.as_ref(), &doc.also_off)
	}

	pub fn of_trigger(doc: &TriggerDoc) -> Self {
		Self::new(doc.trigger.switched_off.as_ref(), &doc.also_off)
	}

	pub fn is_empty(&self) -> bool {
		self.0.is_empty()
	}

	pub fn reasons(&self) -> Reasons {
		let has = |wanted| self.0.iter().any(|off| rule_of(off.reason) == wanted);
		Reasons {
			new_owner: has(Reason::NewOwner),
			admin: has(Reason::Admin),
			owner: has(Reason::Owner),
			originator_gone: has(Reason::OriginatorGone),
			other: has(Reason::Other),
		}
	}

	/// Keeps it off for exactly these. `said` makes the record of one that is new.
	fn set(&mut self, to: Reasons, said: impl Fn(OffReason) -> SwitchedOff) {
		let now = self.reasons();
		self.0.retain(|off| switches::has(to, rule_of(off.reason)));
		// Guild never gives `Unknown`.
		let all = [OffReason::NewOwner, OffReason::Admin, OffReason::Owner, OffReason::OriginatorGone];
		let new = |reason: &OffReason| switches::has(to, rule_of(*reason)) && !switches::has(now, rule_of(*reason));
		self.0.extend(all.into_iter().filter(new).map(said));
		self.0.sort_by_key(|off| switches::turn(rule_of(off.reason)));
	}

	/// To say the same once more changes nothing.
	pub fn add(&mut self, off: SwitchedOff) {
		self.set(switches::add(self.reasons(), rule_of(off.reason)), |reason| SwitchedOff { reason, ..off.clone() });
	}

	/// This person switches it on or off. Refused if it is the turn of someone else. After it was switched on, the
	/// reasons that are left still keep it off.
	pub fn switch(
		&mut self,
		on: bool,
		what: Switched,
		by: Caller,
		said: impl Fn(OffReason) -> SwitchedOff,
	) -> Result<(), Fault> {
		let now = self.reasons();
		let to = if on { switches::switch_on(what, by, now) } else { Some(switches::switch_off(by, now)) };
		self.set(to.ok_or_else(|| forbidden(not_theirs(switches::first(now))))?, said);
		Ok(())
	}

	/// The runtime registers the agent for this owner. Whether that changes who has to agree.
	pub fn register(
		&mut self,
		was: Option<Switched>,
		is: Switched,
		unasked: bool,
		said: impl Fn(OffReason) -> SwitchedOff,
	) -> bool {
		let now = self.reasons();
		let to = switches::register(was, is, unasked, now);
		self.set(to, said);
		to != now
	}

	/// The one that everyone sees, and the others.
	pub fn split(mut self) -> (Option<SwitchedOff>, Vec<SwitchedOff>) {
		let first = switches::first(self.reasons());
		let at = self.0.iter().position(|off| Some(rule_of(off.reason)) == first);
		(at.map(|at| self.0.remove(at)), self.0)
	}
}

#[cfg(test)]
mod tests {
	use guild_contract::{common::Timestamp, org::Role};

	use super::*;
	use crate::memberships::can_work;

	const ALL: [OffReason; 5] =
		[OffReason::NewOwner, OffReason::Admin, OffReason::Owner, OffReason::OriginatorGone, OffReason::Unknown];

	fn off(reason: OffReason) -> SwitchedOff {
		SwitchedOff { reason, by: None, at: Timestamp(jiff::Timestamp::UNIX_EPOCH) }
	}

	/// The checks of a role elsewhere compare roles of the contract.
	#[test]
	fn the_rules_sort_roles_as_the_contract_does() {
		let all = [Role::Viewer, Role::Member, Role::Admin, Role::Owner];
		for one in all {
			assert_eq!(can_work(Some(one)), one >= Role::Member, "{one:?}");
			for other in all {
				let level = |role| guild_rules::roles::level(rule(role));
				assert_eq!(level(one).cmp(&level(other)), one.cmp(&other), "{one:?} and {other:?}");
			}
		}
	}

	#[test]
	fn what_is_stored_keeps_the_order_in_which_it_is_taken_back() {
		for first in ALL {
			for (second, third) in ALL.into_iter().flat_map(|second| ALL.map(|third| (second, third))) {
				let mut offs = Offs::new(Some(&off(first)), &[]);
				offs.add(off(second));
				offs.add(off(third));
				let place = |off: &SwitchedOff| ALL.iter().position(|reason| *reason == off.reason).unwrap();
				let (shown, others) = offs.split();
				let places: Vec<_> = shown.iter().chain(&others).map(place).collect();
				assert!(places.is_sorted_by(|one, next| one < next), "{places:?}");
			}
		}
	}
}
