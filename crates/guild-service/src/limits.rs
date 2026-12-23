//! How much one caller and the whole deployment may use. The defaults are here and nowhere else.

use guild_contract::{ask::StopReason, operation::Access};
use guild_valkey::{Count, Rate};

use crate::{app::App, auth::Caller, fault::Fault};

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
}

pub const DEFAULTS: Limits = Limits {
	in_workspace: Rate { per_second: 50, burst: 200 },
	person: Rate { per_second: 100, burst: 400 },
	product: Rate { per_second: 1_000, burst: 2_000 },
	deployment: Rate { per_second: 2_000, burst: 4_000 },
	webhook: Rate { per_second: 1, burst: 60 },
};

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

pub fn too_many(limit: StopReason, wait: std::time::Duration) -> Fault {
	metrics::counter!("guild_limited_total", "limit" => crate::docs::word(limit)).increment(1);
	Fault::Limited { limit, wait, why: said(limit) }
}

impl App {
	/// Counts one signed-in request.
	pub async fn count_request(&self, caller: &Caller, workspace: &str, access: Access) -> Result<(), Fault> {
		let limits = &self.limits;
		let who = caller.agent_key.as_ref().map_or(&caller.subject, |key| &key.owner);
		let everywhere = if caller.product { limits.product } else { limits.person };
		let (here, person) = ([caller.subject.as_str(), workspace], [who.as_str()]);
		let mut counts = vec![
			(StopReason::RequestsPerWorkspace, count("rate", &here, limits.in_workspace)),
			(StopReason::RequestsPerCaller, count("rate-caller", &person, everywhere)),
		];
		// A worker that cannot report would lose its run because of what others send.
		if access != Access::Holder {
			counts.push((StopReason::RequestsPerDeployment, count("rate-all", &[], limits.deployment)));
		}
		self.take(&counts).await
	}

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
		for (name, rate) in [
			("GUILD_RATE", DEFAULTS.in_workspace),
			("GUILD_PERSON_RATE", DEFAULTS.person),
			("GUILD_PRODUCT_RATE", DEFAULTS.product),
			("GUILD_TOTAL_RATE", DEFAULTS.deployment),
		] {
			let row = format!("| `{name}_PER_SECOND`, `{name}_BURST` | {} and {} |", rate.per_second, rate.burst);
			assert!(page.contains(&row), "{row}");
		}
	}
}
