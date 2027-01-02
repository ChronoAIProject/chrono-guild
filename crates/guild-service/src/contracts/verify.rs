use base64::{Engine as _, prelude::BASE64_STANDARD as BASE64};
use guild_contract::{ask::StopReason, confirmation::body_digest, contracts::*};
use guild_contract_kit::{
	kit::{Event, Order, Outcome, Turn},
	validate::check_answer,
	wire,
};
use program_engine::{ContractId, Export, Run};
use serde_json::{Value, json};

use super::{history, runs, turn};
use crate::{
	cx::{Cx, Reply},
	docs::*,
	fault::{Fault, unavailable},
	store::Query,
};

#[derive(Default)]
struct Replay {
	orders: Vec<Order>,
	events: Vec<Event>,
	phase: Option<u32>,
	state: Vec<u8>,
	batch: usize,
	orders_before_turn: usize,
	// A call must be followed immediately by its turn or a recorded refusal.
	expected: Option<turn::CheckedAnswer>,
	stopped: bool,
	ended: bool,
}

impl Replay {
	fn accepts_turn(&mut self, doc: &ContractRunDoc, body: &Value) -> Option<()> {
		let (checked, got) = self.expected.take()?.ok()?;
		let state = body["state"].as_str()?;
		let orders = body["orders"].as_str()?;
		if state != BASE64.encode(&checked.state)
			|| orders != BASE64.encode(&checked.orders)
			|| doc.batches.get(self.batch)? != orders
		{
			return None;
		}
		let bytes = wire::encode_turn(&Turn {
			state: wire::decode_state_frame(&BASE64.decode(state).ok()?)?,
			orders: wire::decode_orders(&BASE64.decode(orders).ok()?)?,
		})?;
		let recorded = Run { value: bytes, steps: body["fuel"].as_u64()? };
		let original = ContractId {
			engine: doc.engine.clone(),
			module_sha256: history::bytes(&doc.module_sha256)?,
			limits: doc.limits,
		};
		let current = ContractId { engine: runs::engine().ok()?.identity(), ..original.clone() };
		if !got.agrees_with(&current, &recorded, &original) {
			return None;
		}
		let saved = doc.steps.get(self.orders.len()..)?;
		for (order, step) in checked.new.iter().zip(saved) {
			if step.phase != checked.phase || step.ask.is_some() != matches!(order, Order::Decide { .. }) {
				return None;
			}
		}
		self.orders_before_turn = self.orders.len();
		self.orders.extend(checked.new);
		self.state = checked.state;
		self.phase = Some(checked.phase);
		self.batch += 1;
		Some(())
	}

	fn end(&self, doc: &ContractRunDoc, body: &Value) -> bool {
		let Ok(ended) = serde_json::from_value::<ContractEnd>(body.clone()) else { return false };
		if body["outcome"] != json!(doc.run.state)
			|| body.get("result_of") != doc.adopted.map(Value::from).as_ref()
			|| doc.run.ended.as_ref().is_some_and(|saved| *saved != ended)
			|| (body.get("limit").is_some()
				&& (ended.reason != ContractEndReason::WorkLimit
					|| !matches!(
						ended.limit,
						Some(StopReason::Depth | StopReason::Children | StopReason::Descendants)
					)))
			|| (body.get("code").is_some() && !matches!(&self.expected, Some(Err(code)) if ended.code == Some(*code)))
			|| (body.get("detail").is_some()
				&& !matches!(
					ended.reason,
					ContractEndReason::AccessLost | ContractEndReason::OrderRefused | ContractEndReason::AssigneeGone
				)) {
			return false;
		}
		self.matches_run(doc, Some(ended.reason))
	}

	fn matches_run(&self, doc: &ContractRunDoc, reason: Option<ContractEndReason>) -> bool {
		use ContractEndReason::*;
		use ContractRunState::*;

		let orders = self.orders.len();
		let last = self.orders.last();
		let after_turn = self.batch > 0 && self.expected.is_none() && !matches!(last, Some(Order::End { .. }));
		let new_orders = after_turn && self.orders_before_turn < orders;
		let (state, ordered, adopted) = match reason {
			None if after_turn && doc.run.ended.is_none() => (Running, orders, None),
			Some(InvalidTurn) if matches!(self.expected, Some(Err(_))) => (Failed, orders, None),
			Some(AccessLost) if !self.events.is_empty() && matches!(self.expected, Some(Ok(_))) => {
				(Failed, orders, None)
			}
			Some(OrderRefused) if new_orders && !self.events.is_empty() => (Failed, self.orders_before_turn, None),
			Some(WorkLimit) if new_orders => (Failed, self.orders_before_turn, None),
			Some(TimeLimit) if after_turn => (Failed, orders, None),
			Some(Closed) if after_turn => (Canceled, orders, None),
			Some(AssigneeGone)
				if after_turn
					&& matches!(last, Some(Order::Decide { .. }))
					&& self.events.len() + 1 == orders
					&& !self.events.iter().any(|e| e.order.0 as usize == orders) =>
			{
				(Stopped, orders, None)
			}
			Some(Contract) if self.expected.is_none() => match last {
				Some(Order::End { outcome: Outcome::Done, of: Some(q) }) => (Done, orders, Some(q.0)),
				Some(Order::End { outcome: Outcome::Stopped, of: None }) => (Stopped, orders, None),
				_ => return false,
			},
			_ => return false,
		};
		let open = if reason.is_some() { 0 } else { ordered - self.events.len() };
		// Every order has a work item of its own, and every decision a question of its own.
		let shared = doc.steps.iter().enumerate().any(|(n, step)| {
			let same = |s: &OrderedStep| s.item == step.item || (s.ask.is_some() && s.ask == step.ask);
			doc.steps[..n].iter().any(same)
		});
		if shared {
			return false;
		}
		doc.run.state == state
			&& doc.run.ended_at.is_some() == reason.is_some()
			&& doc.run.steps.ordered as usize == ordered
			&& doc.steps.len() + usize::from(reason == Some(Contract)) == ordered
			&& doc.run.steps.open as usize == open
			&& doc.adopted == adopted
	}

	fn deliver(&mut self, doc: &ContractRunDoc, outline: &Outline, body: &Value) -> Option<Vec<u8>> {
		let encoded = body["event"].as_str()?;
		if doc.events.get(self.events.len())? != encoded {
			return None;
		}
		let event = wire::decode_event(&BASE64.decode(encoded).ok()?)?;
		let order = self.orders.get(event.order.0.checked_sub(1)? as usize)?;
		let facts = super::facts::restore(outline, order, &body["facts"])?;
		if body["order"] != event.order.0 || !check_answer(&self.orders, &self.events, &event, &facts) {
			return None;
		}
		let input = turn::input(&doc.needs, &self.state, &event)?;
		self.events.push(event);
		Some(input)
	}

	async fn entry(
		&mut self,
		doc: &ContractRunDoc,
		version: &ContractVersionDoc,
		entry: &ChainEntry,
	) -> Result<bool, Fault> {
		let body = json!(entry.body);
		let outline = &version.version.outline;
		let must_end = self.orders.len() > doc.steps.len() || matches!(self.orders.last(), Some(Order::End { .. }));
		if self.ended
			|| (self.expected.is_some() && !matches!(entry.kind, ChainKind::Turn | ChainKind::Ended))
			|| (must_end && entry.kind != ChainKind::Ended)
		{
			return Ok(false);
		}
		let (export, input) = match entry.kind {
			ChainKind::Started if entry.number == 1 => {
				let Some(module) = version.module.as_ref().and_then(|s| BASE64.decode(s).ok()) else {
					return Ok(false);
				};
				let Some(input) = BASE64.decode(&doc.needs).ok() else { return Ok(false) };
				if body_digest(&module) != doc.module_sha256
					|| wire::decode_start(&input).is_none()
					|| doc.approval.hash != doc.run.hash
					|| !runs::built(&version.version)
					|| version.version.number != doc.run.version
					|| version.contract_id != doc.run.contract_id
					|| version.version.hash != doc.run.hash
					|| version.version.build.as_ref().is_none_or(|b| b.module_sha256 != doc.module_sha256)
					|| body["version"] != doc.run.version
					|| body["module_sha256"] != doc.module_sha256
					|| body["logic_sha256"]
						!= json!(version.version.build.as_ref().and_then(|b| b.logic_sha256.as_deref()))
					|| serde_json::from_value(body["approval"].clone()).ok().as_ref() != Some(&doc.approval)
					|| body["needs"] != doc.needs
					|| serde_json::from_value(body["engine"].clone()).ok().as_ref() != Some(&doc.engine)
					|| serde_json::from_value(body["limits"].clone()).ok().as_ref() != Some(&doc.limits)
					|| body["format"] != wire::FORMAT_VERSION
				{
					return Ok(false);
				}
				let current = runs::engine()?.identity();
				if doc.engine.abi != current.abi {
					return Err(unavailable("This server does not support the recorded contract ABI."));
				}
				if doc.engine != current || doc.limits.contract() != doc.limits {
					return Err(unavailable("This server does not have the recorded contract engine."));
				}
				(Export::Start, input)
			}
			// A holder can report a final outcome during a workspace stop.
			ChainKind::Event if self.batch > 0 => {
				let Some(input) = self.deliver(doc, outline, &body) else { return Ok(false) };
				(Export::Next, input)
			}
			ChainKind::Turn => return Ok(self.accepts_turn(doc, &body).is_some()),
			ChainKind::Stopped if !self.stopped && self.batch > 0 => {
				self.stopped = true;
				return Ok(body["reason"].is_string());
			}
			ChainKind::Continued if self.stopped => {
				self.stopped = false;
				return Ok(body["reason"].is_string());
			}
			ChainKind::Ended => {
				self.ended = true;
				return Ok(self.end(doc, &body));
			}
			_ => return Ok(false),
		};
		let answer = doc.call(runs::Workload::Replay, version.module.clone(), export, input).await?;
		self.expected = Some(turn::check_answer(outline, self.phase, &self.orders, &self.events, answer));
		Ok(true)
	}

	fn complete(&self, doc: &ContractRunDoc) -> bool {
		(self.ended || self.matches_run(doc, None))
			&& self.batch == doc.batches.len()
			&& self.events.len() == doc.events.len()
			&& self.phase == doc.run.ordered_in
			&& BASE64.encode(&self.state) == doc.state
	}
}

pub async fn verify(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	use VerificationResult::*;
	let who = cx.enter().await?;
	let doc = runs::read(cx, &who).await?;
	// Reserve the whole replay before loading its history. Otherwise another
	// request could take the worker between two turns and interrupt this one.
	static PLACE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
	let _place = PLACE.try_acquire().map_err(|_| unavailable("The contract verifier is busy."))?;
	let key = ContractVersionDoc::key_for(&doc.workspace_id, &doc.run.contract_id, doc.run.version);
	let version: Option<ContractVersionDoc> = cx.tx.get(&key).await?;
	let query = Query::default().is("workspace", doc.workspace_id.as_str()).is("root", doc.run.work_item_id.as_str());
	let entries = cx.tx.find::<ContractEntryDoc>(query).await?;
	let mut answer = Verification { ok: true, head: doc.run.head.clone(), entries: vec![] };
	let mut replay = Replay::default();
	let mut previous = "0".repeat(64);
	let mut prefix = Follows;
	for (i, record) in entries.iter().enumerate() {
		let e = &record.entry;
		let number = i as u64 + 1;
		let linked = e.number == number
			&& e.prev == previous
			&& e.contract == doc.run.hash
			&& history::hash(e).as_ref() == Some(&e.hash)
			&& e.erased == e.body.is_none()
			&& e.body.as_ref().is_none_or(|body| history::digest(body).as_ref() == Some(&e.body_sha256));
		let result = if !linked || prefix == Differs {
			Differs
		} else if e.erased || prefix == Erased {
			Erased
		} else if let Some(version) = version.as_ref()
			&& replay.entry(&doc, version, e).await?
		{
			Follows
		} else {
			Differs
		};
		previous.clone_from(&e.hash);
		prefix = result;
		answer.entries.push(VerifiedEntry {
			number,
			result,
			problem: match result {
				Differs if !linked => Some("The history hash or position differs.".into()),
				Differs => Some("The recorded run does not follow this history.".into()),
				_ => None,
			},
		});
	}
	if answer.head.number != entries.len() as u64
		|| previous != answer.head.hash
		|| (prefix == Follows && !replay.complete(&doc))
	{
		prefix = Differs;
		if let Some(last) = answer.entries.last_mut() {
			last.result = Differs;
			last.problem = Some("The history does not reach the stored head.".into());
		}
	}
	answer.ok = prefix == Follows;
	Reply::json(200, &answer)
}
