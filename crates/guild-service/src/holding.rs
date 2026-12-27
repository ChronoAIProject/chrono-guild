//! Which limit keeps queued work from starting, for those who read it.

use std::collections::{BTreeMap, BTreeSet};

use guild_contract::{ask::StopReason, common::*, ids::*, work::*};
use guild_rules::spend;

use crate::{
	cx::{Cx, Who},
	docs::*,
	fault::Fault,
	meters::{UsedUp, has_period_limit},
	views::reads_all,
	work::{LimitOf, passes},
};

impl Cx<'_> {
	/// The limits that hold these work items, as the caller may read them.
	pub async fn used_up_limits(
		&mut self,
		who: &Who,
		docs: impl IntoIterator<Item = &ItemDoc>,
	) -> Result<BTreeMap<WorkItemId, UsedUpLimit>, Fault> {
		if !reads_all(who) {
			return Ok(BTreeMap::new());
		}
		let docs: Vec<&ItemDoc> = docs.into_iter().collect();
		let found = self.holding(&docs).await?;
		Ok(found.into_iter().filter_map(|(id, used)| Some((id, used.shown(who)?))).collect())
	}

	/// For each of these work items that a limit holds, the one that lasts longest. A claim is refused with the same one.
	/// It takes one read for each level above them and a few for all of them together, however many they are.
	pub async fn holding(&mut self, docs: &[&ItemDoc]) -> Result<BTreeMap<WorkItemId, UsedUp>, Fault> {
		let held: Vec<&ItemDoc> = docs.iter().filter(|doc| doc.item.holds.contains(&Hold::Limit)).copied().collect();
		let mut found = BTreeMap::new();
		if held.is_empty() {
			return Ok(found);
		}
		self.load_above(&held).await?;
		let spent = self.spend_of_trees(held.iter().map(|doc| doc.item.root_id.clone()).collect()).await?;
		for doc in held {
			let spent = spent.get(&doc.item.root_id).copied().unwrap_or_default();
			// The spend of a root never gets less, so no other limit lasts longer.
			let used = match self.root_used_up(doc, spent).await? {
				Some(root) => Some(root),
				None => self.used_up(Some(doc)).await?,
			};
			found.extend(used.map(|used| (doc.item.id.clone(), used)));
		}
		Ok(found)
	}

	/// The limit on the spend of its whole tree, if this is as much.
	pub async fn root_used_up(&mut self, doc: &ItemDoc, spent: u64) -> Result<Option<UsedUp>, Fault> {
		let all = self.all_limits(&doc.item).await?;
		let all = all.into_iter().filter_map(|(of, limits)| Some((limits.max_spend_micros_per_root?, of)));
		let Some((most, of)) = all.min_by_key(|(most, _)| *most) else { return Ok(None) };
		let root = self.other_root(doc).await?;
		let root = root.as_ref().unwrap_or(doc);
		let yes = root.yes.get(&word(StopReason::SpendPerRoot)).and_then(|yes| yes.get(root.item.id.as_str()));
		let passes = passes(root, StopReason::SpendPerRoot);
		if !spend::root_is_spent(spent, most, yes.map(|yes| yes.used), passes) {
			return Ok(None);
		}
		let (department_id, work_item_id) = match of {
			LimitOf::Workspace => (None, None),
			LimitOf::Department(id) => (Some(id), None),
			LimitOf::WorkItem(id) => (None, Some(id)),
		};
		let used = Some(spent.min(HIGHEST));
		let reason = StopReason::SpendPerRoot;
		let limit =
			UsedUpLimit { reason, department_id, work_item_id, agent_id: None, limit: most, used, resets_at: None };
		Ok(Some(UsedUp { limit, until_ms: None }))
	}

	/// Reads at once everything above these work items that can have a limit, one level after the other.
	async fn load_above(&mut self, docs: &[&ItemDoc]) -> Result<(), Fault> {
		let workspace = self.workspace_id();
		let (mut departments, mut limited) = (BTreeSet::new(), BTreeSet::new());
		let mut above = |doc: &ItemDoc| {
			departments.extend(doc.item.department_id.clone());
			limited.extend(has_period_limit(&doc.item).then(|| doc.item.id.to_string()));
			doc.item.parent_id.clone().or_else(|| doc.first_id.clone())
		};
		let mut level: BTreeSet<WorkItemId> = docs.iter().filter_map(|doc| above(doc)).collect();
		let mut known = BTreeSet::new();
		while !level.is_empty() {
			let keys = level.iter().map(|id| within(&workspace, id));
			self.tx.load::<ItemDoc>(keys).await?;
			let mut next = BTreeSet::new();
			for id in &level {
				next.extend(above(&self.item(id).await?));
			}
			known.append(&mut level);
			level = next.difference(&known).cloned().collect();
		}
		self.tx.load::<DepartmentDoc>(departments.iter().map(|id| within(&workspace, id))).await?;
		self.load_meters_of(departments.iter().map(ToString::to_string).chain(limited)).await
	}
}
