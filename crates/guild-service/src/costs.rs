//! Who may see what work cost: owners and admins of the workspace, and whoever owns the agents that caused it.
//!
//! A stored work item or run keeps its spend apart in [`Costly`]. That cannot be put into an answer as it is,
//! and what comes out of it shows no spend unless the code says that the reader may see it.

use std::{
	collections::BTreeSet,
	ops::{Deref, DerefMut},
};

use guild_contract::{
	common::*,
	event::{Event, EventBody, RunSummary},
	org::Role,
	work::{Run, SpendSource, WorkItem},
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{
	cx::{Cx, Who},
	docs::*,
	fault::Fault,
	store::Query,
};

pub trait Costs: Clone {
	fn used(&mut self) -> &mut Used;
	/// What follows from the whole spend, whether it shows or not.
	fn complete(&mut self, _spend: u64) {}
}

impl Costs for WorkItem {
	fn used(&mut self) -> &mut Used {
		&mut self.usage
	}
}

impl Costs for Run {
	fn used(&mut self) -> &mut Used {
		&mut self.usage
	}

	fn complete(&mut self, spend: u64) {
		if spend > 0 && self.spend_source == SpendSource::Unknown {
			self.spend_source = SpendSource::Holder;
		}
	}
}

#[derive(Clone)]
pub struct Costly<T> {
	/// Its `spend_micros` is always absent.
	bare: T,
	pub spend: u64,
}

impl<T: Costs> Costly<T> {
	/// Without its spend.
	pub fn bare(self) -> T {
		self.bare
	}

	pub fn shown(mut self, with_spend: bool) -> T {
		self.bare.complete(self.spend);
		self.bare.used().spend_micros = with_spend.then_some(self.spend);
		self.bare
	}
}

impl<T: Costs> From<T> for Costly<T> {
	fn from(mut bare: T) -> Self {
		let spend = bare.used().spend_micros.take().unwrap_or_default();
		Self { bare, spend }
	}
}

impl<T> Deref for Costly<T> {
	type Target = T;

	fn deref(&self) -> &T {
		&self.bare
	}
}

impl<T> DerefMut for Costly<T> {
	fn deref_mut(&mut self) -> &mut T {
		&mut self.bare
	}
}

/// For the database, where the spend is a part of the whole as it always was.
pub fn serialize<T: Costs + Serialize, S: Serializer>(value: &Costly<T>, serializer: S) -> Result<S::Ok, S::Error> {
	value.clone().shown(true).serialize(serializer)
}

pub fn deserialize<'de, T: Costs + Deserialize<'de>, D: Deserializer<'de>>(
	deserializer: D,
) -> Result<Costly<T>, D::Error> {
	T::deserialize(deserializer).map(Costly::from)
}

/// Whose spend a reader may see.
pub enum Purse {
	Everyones,
	/// Of these agents and people.
	Of(BTreeSet<String>),
}

impl Purse {
	pub fn sees(&self, spender: &str) -> bool {
		match self {
			Self::Everyones => true,
			Self::Of(own) => own.contains(spender),
		}
	}

	/// A total shows only if every part of it does. Nobody can say whose it is if `spenders` is not known.
	pub fn sees_all(&self, spenders: Option<&BTreeSet<String>>) -> bool {
		match self {
			Self::Everyones => true,
			Self::Of(own) => spenders.is_some_and(|spenders| !spenders.is_empty() && spenders.is_subset(own)),
		}
	}

	pub fn clear(&self, event: &mut Event) {
		clear(event, |spender| self.sees(spender));
	}
}

/// Takes the spend that the reader may not see out of the event.
pub fn clear(event: &mut Event, sees: impl Fn(&str) -> bool) {
	if let Some(run) = run_in(&mut event.body)
		&& !sees(party_id(&run.holder))
	{
		run.usage.spend_micros = None;
	}
}

fn run_in(body: &mut EventBody) -> Option<&mut RunSummary> {
	match body {
		EventBody::WorkItemMoved(e) => e.run.as_mut(),
		EventBody::RunProgressedEvent(e) => Some(&mut e.run),
		_ => None,
	}
}

impl Cx<'_> {
	pub async fn purse(&mut self, who: &Who) -> Result<Purse, Fault> {
		let Who::Member(member) = who else { return Ok(Purse::Of(self.own_ids(who).await?)) };
		if member.role >= Role::Admin {
			return Ok(Purse::Everyones);
		}
		let agents: Vec<AgentDoc> = self.tx.find(Query::default().is("owner", member.id.as_str())).await?;
		let own = agents.into_iter().map(|doc| doc.agent.id.to_string());
		Ok(Purse::Of(own.chain([member.id.to_string()]).collect()))
	}

	/// The run as this caller may read it.
	pub async fn shown_run(&mut self, who: &Who, run: Costly<Run>) -> Result<Run, Fault> {
		let sees = self.purse(who).await?.sees(party_id(&run.holder));
		Ok(run.shown(sees))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_total_shows_only_if_every_part_does() {
		let set = |ids: &[&str]| ids.iter().map(ToString::to_string).collect::<BTreeSet<_>>();
		let own = Purse::Of(set(&["a", "b"]));
		assert!(own.sees_all(Some(&set(&["a"]))) && own.sees_all(Some(&set(&["a", "b"]))));
		assert!(!own.sees_all(Some(&set(&["a", "c"]))));
		assert!(!own.sees_all(Some(&set(&[]))), "nothing is a number too");
		assert!(!own.sees_all(None));
		assert!(Purse::Everyones.sees_all(None));
	}
}
