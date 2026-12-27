//! Spend that a trusted service reports for a run or an ask that it does not hold.
//!
//! The connection of the runtime names the service, and a run keeps the one it was claimed with. So each cost
//! has one source, also when an admin names another service meanwhile.

use guild_contract::{
	ask::StopReason,
	common::*,
	error::ErrorCode,
	ids::AgentId,
	lifecycle::Cause,
	org::Owner,
	runtime::AgentOwner,
	usage::*,
	work::{RunState, SpendSource},
};
use guild_rules::spend;
use serde::{Deserialize, Serialize};

use crate::{
	cx::{Cx, Reply},
	docs::*,
	fault::{Fault, not_found, refuse},
	totals::Counted,
};

/// What one service has reported about one run or ask.
#[derive(Clone, Serialize, Deserialize)]
pub struct Bill {
	pub reporter: String,
	agent: AgentId,
	/// Whoever pays must be this owner.
	owner: AgentOwner,
	/// None before the first report.
	total: Option<u64>,
}

impl Bill {
	/// How much more this is, and whether it is the first report. An older total changes nothing.
	fn raise(&mut self, total: u64) -> (u64, bool) {
		let first = self.total.is_none();
		let (total, more) = spend::raise(self.total.unwrap_or_default(), total);
		self.total = Some(total);
		(more, first)
	}
}

/// Refuses spend from the holder if a service reports it, because they would believe that it counts.
pub fn no_spend_from_holder(has_reporter: bool, usage: Option<&Usage>) -> Result<(), Fault> {
	if has_reporter && usage.is_some_and(|usage| usage.spend_micros > 0) {
		return Err(Fault::field("/usage/spend_micros", "must be 0, because `spend_reporter` reports the spend"));
	}
	Ok(())
}

impl Cx<'_> {
	/// Who reports the spend of this agent from now on.
	pub async fn bill(&mut self, agent: &AgentId) -> Result<Option<Bill>, Fault> {
		let agent = self.agent(agent).await?.agent;
		let connection: Option<ConnectionDoc> = self.tx.get(&within(&self.workspace_id(), &agent.runtime_id)).await?;
		let Some(reporter) = connection.and_then(|doc| doc.connection.spend_reporter) else { return Ok(None) };
		let owner = match (&agent.owner, self.workspace().workspace.owner.clone()) {
			// The workspace can go to someone else before the report comes. Whoever has it now pays for this.
			(AgentOwner::Workspace, Owner::Person(subject)) => {
				let payer: Option<MemberDoc> = self.tx.get(&within(&self.workspace_id(), &subject)).await?;
				payer.map_or(AgentOwner::Workspace, |doc| AgentOwner::Member(doc.member.id))
			}
			_ => agent.owner,
		};
		Ok(Some(Bill { reporter, agent: agent.id, owner, total: None }))
	}

	/// The same, for a new run. It does not start if nobody would be believed about its spend.
	pub async fn bill_run(&mut self, holder: &Party) -> Result<Vec<Bill>, Fault> {
		let Party::Agent(agent) = holder else { return Ok(vec![]) };
		let bill = self.bill(agent).await?;
		if bill.as_ref().is_some_and(|bill| !self.app.spend_reporters.contains(&bill.reporter)) {
			let why = "The connection's `spend_reporter` is not trusted any more. An admin must change it first.";
			return Err(refuse(ErrorCode::Forbidden, why));
		}
		Ok(bill.into_iter().collect())
	}

	/// Whoever is asked now can have another reporter than whoever was asked before.
	pub async fn bill_ask(&mut self, doc: &mut AskDoc) -> Result<(), Fault> {
		let Party::Agent(agent) = &doc.ask.to else { return Ok(()) };
		let bill = self.bill(agent).await?;
		doc.ask.spend_reporter = bill.as_ref().map(|bill| bill.reporter.clone());
		let Some(bill) = bill else { return Ok(()) };
		// The service knows only the ask and the payer, so its total goes on.
		match doc.bills.iter_mut().find(|old| old.reporter == bill.reporter && old.owner == bill.owner) {
			Some(old) => old.agent = bill.agent,
			None => doc.bills.push(bill),
		}
		Ok(())
	}

	async fn find_bill(&mut self, bills: &[Bill], reporter: &str, payer: &str) -> Result<usize, Fault> {
		for (n, bill) in bills.iter().enumerate().filter(|(_, bill)| bill.reporter == reporter) {
			if self.owner_subject(&bill.owner).await?.as_deref() == Some(payer) {
				return Ok(n);
			}
		}
		Err(not_found())
	}

	async fn add_spend(
		&mut self,
		mut doc: Option<&mut ItemDoc>,
		by: &Party,
		(more, first): (u64, bool),
		counted: &mut Option<Counted>,
	) -> Result<(), Fault> {
		if let Some(doc) = &mut doc {
			doc.item.spend = plus(doc.item.spend, more);
			doc.note_spender(by);
		}
		let mut item = doc.map(|doc| &mut *doc.item);
		if first {
			self.cost_is_known(item.as_deref_mut(), by, counted).await?;
		}
		self.count_use(item, by, Usage { spend_micros: more, ..Usage::default() }, counted).await
	}
}

/// Every refusal is the same, so a service learns nothing about runs that are not its business.
pub async fn report_spend(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let caller = &cx.call().caller;
	if caller.agent_key.is_some() || !cx.app.spend_reporters.contains(&caller.subject) {
		return Err(not_found());
	}
	let reporter = caller.subject.clone();
	cx.load_workspace(cx.segment("workspace_id")).await?;
	let wanted: ReportSpend = cx.body()?;
	let total = match &wanted.on {
		SpendOn::Run(id) => {
			let mut run = cx.run(id).await?;
			let n = cx.find_bill(&run.bills, &reporter, &wanted.payer).await?;
			let news = run.bills[n].raise(wanted.spend_micros);
			let total = run.bills[n].total;
			if news != (0, false) {
				let by = Party::Agent(run.bills[n].agent.clone());
				let mut doc = cx.item(&run.run.work_item_id).await?;
				run.run.spend = plus(run.run.spend, news.0);
				run.run.spend_source = SpendSource::Reporter;
				cx.add_spend(Some(&mut doc), &by, news, &mut run.counted).await?;
				cx.tx.put(&run).await?;
				let is_spent = cx.spent(&doc).await?;
				if run.run.state != RunState::Active {
					if is_spent {
						cx.hold_tree(&mut doc).await?;
					}
					cx.tx.put(&doc).await?;
				} else {
					cx.tx.put(&doc).await?;
					let period = if news.0 > 0 { cx.period_spent(&doc).await? } else { None };
					if let Some(reason) = is_spent.then_some(StopReason::SpendPerRoot).or(period) {
						cx.end_run(&mut doc, RunState::Revoked, |_| {}).await?;
						cx.stop(&mut doc, Cause::LimitReached, reason, None).await?;
					}
				}
			}
			total
		}
		SpendOn::Ask(id) => {
			let mut ask = cx.ask(id).await?;
			let n = cx.find_bill(&ask.bills, &reporter, &wanted.payer).await?;
			let news = ask.bills[n].raise(wanted.spend_micros);
			let total = ask.bills[n].total;
			if news != (0, false) {
				let by = Party::Agent(ask.bills[n].agent.clone());
				let mut doc = match &ask.ask.work_item_id {
					Some(id) => Some(cx.item(id).await?),
					None => None,
				};
				cx.add_spend(doc.as_mut(), &by, news, &mut ask.counted).await?;
				if let Some(doc) = &mut doc {
					if cx.spent(doc).await? {
						cx.hold_tree(doc).await?;
					}
					cx.tx.put(doc).await?;
				}
				cx.tx.put(&ask).await?;
			}
			total
		}
	};
	Reply::json(200, &SpendReported { spend_micros: total.unwrap_or_default() })
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_total_never_goes_down() {
		let owner = AgentOwner::Workspace;
		let agent = AgentId::try_from("agt_00000000000000000000000001".to_owned()).unwrap();
		let mut bill = Bill { reporter: "costs".into(), agent, owner, total: None };
		assert_eq!(bill.raise(0), (0, true), "that it was free is news too");
		assert_eq!(bill.raise(0), (0, false));
		assert_eq!(bill.raise(7), (7, false));
		assert_eq!(bill.raise(5), (0, false));
		assert_eq!((bill.raise(9), bill.total), ((2, false), Some(9)));
	}
}
