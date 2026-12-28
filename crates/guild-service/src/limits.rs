//! How much one caller and the whole deployment may use. The defaults are here and nowhere else.

use std::collections::HashMap;

use guild_contract::{
	ask::StopReason,
	common::WorkspaceLimits,
	operation::{Access, Operation},
};
use guild_valkey::{Count, Rate};

use crate::{
	app::App,
	auth::Caller,
	cx::Cx,
	docs::OwnerDoc,
	fault::Fault,
	store::{Doc, Query},
	work::at_limit,
};

const DAY_SECONDS: u32 = 86_400;
/// Longer than any transaction.
const OWNER_MS: i64 = 3_600_000;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
	/// One caller in one workspace.
	pub in_workspace: Rate,
	/// A person over all workspaces, together with their agent keys.
	pub person: Rate,
	/// A service account of a product over all workspaces. It acts for many people.
	pub product: Rate,
	/// Everyone together.
	pub deployment: Rate,
	/// The sender of one webhook.
	pub webhook: Rate,
	/// Open streams of everyone on one replica. Each takes about 40 KB of its memory.
	pub streams: u32,
	/// Answers of everyone on one replica that nobody has read yet, in MiB of its memory.
	pub unread_mib: u32,
	/// Active workspaces that a person owns.
	pub workspaces_per_person: u32,
	pub workspaces_per_organization: u32,
	/// Active private runtimes that a person owns.
	pub runtimes_per_person: u32,
	/// Agents of a workspace that are not archived.
	pub agents_per_workspace: u32,
	/// People who are in a workspace.
	pub members_per_workspace: u32,
	/// Active ones.
	pub departments_per_workspace: u32,
	pub projects_per_workspace: u32,
	/// Work without a parent is refused when so many work items of a workspace are queued.
	pub queued_work_items: u32,
	/// What any workspace may do in 24 hours, whatever its own limits say.
	pub runs_per_day: u32,
	/// In whole units of the workspace's `spend_unit`.
	pub spend_per_day: u32,
}

pub const DEFAULTS: Limits = Limits {
	in_workspace: Rate { per_second: 50, burst: 200 },
	person: Rate { per_second: 100, burst: 400 },
	product: Rate { per_second: 1_000, burst: 2_000 },
	deployment: Rate { per_second: 2_000, burst: 4_000 },
	webhook: Rate { per_second: 1, burst: 60 },
	streams: 5_000,
	unread_mib: 64,
	workspaces_per_person: 20,
	workspaces_per_organization: 100,
	runtimes_per_person: 50,
	agents_per_workspace: 1_000,
	members_per_workspace: 1_000,
	departments_per_workspace: 200,
	projects_per_workspace: 1_000,
	queued_work_items: 5_000,
	runs_per_day: 5_000,
	spend_per_day: 1_000,
};

impl Limits {
	pub fn spend_micros_per_day(&self) -> u64 {
		u64::from(self.spend_per_day) * 1_000_000
	}

	/// Refuses limits of a workspace that promise more than the deployment gives in that period.
	pub fn check(&self, wanted: &WorkspaceLimits) -> Result<(), Fault> {
		let period = wanted.period_seconds.or(WorkspaceLimits::DEFAULTS.period_seconds).unwrap_or(DAY_SECONDS);
		let ceilings = &wanted.ceilings;
		for (field, value, daily) in [
			("max_runs_per_period", ceilings.max_runs_per_period.map(u64::from), u64::from(self.runs_per_day)),
			("max_spend_micros_per_period", ceilings.max_spend_micros_per_period, self.spend_micros_per_day()),
		] {
			let most = u128::from(daily) * u128::from(period.max(DAY_SECONDS)) / u128::from(DAY_SECONDS);
			if value.is_some_and(|value| u128::from(value) > most) {
				let why = format!("is over what this deployment allows a workspace in this period, which is {most}");
				return Err(Fault::field(format!("/limits/{field}"), why));
			}
		}
		Ok(())
	}
}

impl Cx<'_> {
	/// Refuses one more if this owner has as many as they may.
	pub async fn room_for_another<D: Doc>(&mut self, owner: &str, most: u32, limit: StopReason) -> Result<(), Fault> {
		self.one_at_a_time::<D>(owner).await?;
		if self.tx.count::<D>(Query::default().is("owner", owner)).await? < u64::from(most) {
			return Ok(());
		}
		let why = match limit {
			StopReason::WorkspacesPerOwner => "active workspaces that this owner may have",
			_ => "active private runtimes that this person may have",
		};
		Err(Fault::Refused(at_limit(&format!("These are all {most} {why}. Archive one first."), limit)))
	}

	/// Of two requests that add something of this kind for the same owner at once, one tries again and sees the other.
	pub async fn one_at_a_time<D: Doc>(&mut self, owner: &str) -> Result<(), Fault> {
		let key = crate::erasure::by(&format!("{}/{owner}", D::NAME));
		let writes = self.tx.get::<OwnerDoc>(&key).await?.map_or(0, |doc| doc.writes);
		self.tx.put(&OwnerDoc { key, writes: writes + 1, expires_ms: self.now_ms() + OWNER_MS }).await
	}

	/// Refuses one more if the loaded workspace has as many as it may. Two that come at once cannot both take
	/// the last place, because whoever stores one also writes the workspace.
	pub async fn room_here<D: Doc>(&mut self, limit: StopReason) -> Result<(), Fault> {
		const { assert!(D::TOGETHER) };
		let limits = &self.app.limits;
		let (most, what, how) = match limit {
			StopReason::AgentsPerWorkspace => (limits.agents_per_workspace, "agents", "Archive one"),
			StopReason::MembersPerWorkspace => (limits.members_per_workspace, "members", "Remove one"),
			StopReason::DepartmentsPerWorkspace => {
				(limits.departments_per_workspace, "active departments", "Archive one")
			}
			StopReason::QueuedWorkItems => {
				(limits.queued_work_items, "queued work items", "Finish, cancel or shelve one")
			}
			_ => (limits.projects_per_workspace, "active projects", "Archive one"),
		};
		let counts = if limit == StopReason::QueuedWorkItems { "queued" } else { "active" };
		let here = Query::default().is(counts, self.workspace_id().as_str()).limit(most as usize);
		if self.tx.count::<D>(here).await? < u64::from(most) {
			return Ok(());
		}
		let why = format!("These are all {most} {what} that this workspace may have. {how} first.");
		Err(Fault::Refused(at_limit(&why, limit)))
	}
}

/// What a refused caller reads.
fn said(limit: StopReason) -> &'static str {
	match limit {
		StopReason::RequestsPerWorkspace => "This caller sent too many requests to one workspace.",
		StopReason::RequestsPerCaller => "This caller sent too many requests over all workspaces.",
		StopReason::RequestsPerDeployment => "This deployment gets more requests than it takes from everyone together.",
		StopReason::RequestsPerTrigger => "This webhook got too many messages.",
		StopReason::OpenStreams => "This caller has too many open streams.",
		_ => "Too many requests.",
	}
}

pub fn count_refusal(limit: impl Into<metrics::SharedString>) {
	metrics::counter!("guild_limited_total", "limit" => limit.into()).increment(1);
}

/// How much of something each caller has on this replica, and all together.
#[derive(Default)]
pub struct Tally {
	pub all: usize,
	callers: HashMap<String, usize>,
}

impl Tally {
	pub fn of(&self, who: &str) -> usize {
		self.callers.get(who).copied().unwrap_or_default()
	}

	pub fn add(&mut self, who: &str, more: usize) {
		self.all += more;
		*self.callers.entry(who.to_owned()).or_default() += more;
	}

	pub fn remove(&mut self, who: &str, less: usize) {
		self.all -= less;
		if let Some(has) = self.callers.get_mut(who) {
			*has -= less;
			if *has == 0 {
				self.callers.remove(who);
			}
		}
	}
}

pub fn too_many(limit: StopReason, wait: std::time::Duration) -> Fault {
	count_refusal(crate::docs::word(limit));
	Fault::Limited { limit, wait, why: said(limit) }
}

/// Where a request counts.
pub struct Counts<'a> {
	pub app: &'a App,
	/// Empty for a request about none.
	pub workspace: &'a str,
	pub operation: &'a Operation,
}

impl Counts<'_> {
	/// Counts it for this caller, or refuses it.
	pub async fn request(&self, caller: &Caller) -> Result<(), Fault> {
		let Self { app, workspace, operation } = self;
		let limits = &app.limits;
		if operation.id == "confirmStream" {
			// It takes nothing from the limits that work needs.
			let own = [caller.subject.as_str(), operation.id];
			return app.take(&[(StopReason::RequestsPerCaller, count("rate", &own, limits.in_workspace))]).await;
		}
		let everywhere = if caller.product { limits.product } else { limits.person };
		let (here, person) = ([caller.subject.as_str(), workspace], [caller.counts_for()]);
		let mut counts = vec![
			(StopReason::RequestsPerWorkspace, count("rate", &here, limits.in_workspace)),
			(StopReason::RequestsPerCaller, count("rate-caller", &person, everywhere)),
		];
		// What others send must not take a run from its worker, nor the events from a runtime.
		let follows = matches!(operation.id, "streamRuntimeEvents" | "acknowledgeEvents");
		if operation.access != Access::Holder && !follows {
			counts.push((StopReason::RequestsPerDeployment, count("rate-all", &[], limits.deployment)));
		}
		app.take(&counts).await
	}
}

impl App {
	/// Counts one message of a webhook.
	pub async fn count_message(&self, trigger: &str) -> Result<(), Fault> {
		self.take(&[
			(StopReason::RequestsPerTrigger, count("rate", &[trigger], self.limits.webhook)),
			(StopReason::RequestsPerDeployment, count("rate-all", &[], self.limits.deployment)),
		])
		.await
	}

	async fn take(&self, counts: &[(StopReason, Count<'_>)]) -> Result<(), Fault> {
		let asked: Vec<_> = counts.iter().map(|(_, count)| *count).collect();
		self.limiter.take(&asked).await.map_err(|full| too_many(counts[full.which].0, full.wait))
	}
}

fn count<'a>(name: &'static str, of: &'a [&'a str], rate: Rate) -> Count<'a> {
	Count { name, of, rate }
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The page for operators repeats the numbers, and nothing else in the repository does.
	#[test]
	fn the_page_has_the_defaults() {
		let page = include_str!("../../../docs/deployment.md");
		let row = format!("One person can have {} questions to NyxID open at once", crate::nyxid::room::PLACES);
		assert!(page.contains(&row), "{row}");
		for (name, rate) in [
			("GUILD_RATE", DEFAULTS.in_workspace),
			("GUILD_PERSON_RATE", DEFAULTS.person),
			("GUILD_PRODUCT_RATE", DEFAULTS.product),
			("GUILD_TOTAL_RATE", DEFAULTS.deployment),
		] {
			let row = format!("| `{name}_PER_SECOND`, `{name}_BURST` | {} and {} |", rate.per_second, rate.burst);
			assert!(page.contains(&row), "{row}");
		}
		for (name, most) in [
			("STREAMS", DEFAULTS.streams),
			("UNREAD_MIB", DEFAULTS.unread_mib),
			("WORKSPACES_PER_PERSON", DEFAULTS.workspaces_per_person),
			("WORKSPACES_PER_ORGANIZATION", DEFAULTS.workspaces_per_organization),
			("RUNTIMES_PER_PERSON", DEFAULTS.runtimes_per_person),
			("AGENTS_PER_WORKSPACE", DEFAULTS.agents_per_workspace),
			("MEMBERS_PER_WORKSPACE", DEFAULTS.members_per_workspace),
			("DEPARTMENTS_PER_WORKSPACE", DEFAULTS.departments_per_workspace),
			("PROJECTS_PER_WORKSPACE", DEFAULTS.projects_per_workspace),
			("QUEUED_WORK_ITEMS", DEFAULTS.queued_work_items),
			("RUNS_PER_DAY", DEFAULTS.runs_per_day),
			("SPEND_PER_DAY", DEFAULTS.spend_per_day),
		] {
			let row = format!("| `GUILD_MAX_{name}` | {most} |");
			assert!(page.contains(&row), "{row}");
		}
	}

	#[test]
	fn a_workspace_may_ask_for_as_much_as_the_days_of_its_period_give() {
		let limits = Limits { runs_per_day: 10, spend_per_day: u32::MAX, ..DEFAULTS };
		let refused = |runs, spend, period_seconds| {
			let ceilings = guild_contract::common::Limits {
				max_runs_per_period: runs,
				max_spend_micros_per_period: spend,
				..Default::default()
			};
			limits.check(&WorkspaceLimits { ceilings, period_seconds }).is_err()
		};
		assert!(!refused(None, None, None));
		assert!(!refused(Some(10), None, None) && refused(Some(11), None, None));
		assert!(!refused(Some(10), None, Some(60)) && refused(Some(11), None, Some(60)));
		assert!(!refused(Some(20), None, Some(2 * DAY_SECONDS)) && refused(Some(21), None, Some(2 * DAY_SECONDS)));
		assert!(!refused(None, Some(u64::MAX), Some(u32::MAX)));
	}
}
