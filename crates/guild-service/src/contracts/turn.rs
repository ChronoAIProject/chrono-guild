use crate::fault::Fault;
use guild_contract::{
	common::HIGHEST,
	contracts::*,
	values::{ExpectedValue, ValueType, wrong_values},
};
use guild_contract_kit::{
	kit::*,
	state::decode_state,
	validate::{Limits, StepRule, check_turn},
	wire,
};
use program_engine::Run;
use serde_json::{Value, json};

pub(super) fn value(kind: &ValueType, choices: &[String], v: &Value) -> Option<Val> {
	if v.is_null() {
		return Some(Val::Absent);
	}
	Some(match kind {
		ValueType::Number => Val::Number(v.as_i64().filter(|n| n.unsigned_abs() <= HIGHEST)?),
		ValueType::Boolean => Val::Flag(v.as_bool()?),
		ValueType::Choice => Val::Choice(choices.iter().position(|x| x == v)? as u32 + 1),
		ValueType::Text | ValueType::Url | ValueType::Commit => Val::Hidden,
		ValueType::Unknown(_) => return None,
	})
}

pub(super) fn needs(outline: &Outline, wanted: &StartContract) -> Result<Vec<u8>, Fault> {
	for key in wanted.needs.keys() {
		if !outline.needs.iter().any(|n| &n.name == key) {
			let key = key.replace('~', "~0").replace('/', "~1");
			return Err(Fault::field(format!("/needs/{key}"), "is not an input of this contract"));
		}
	}
	let mut values = Vec::new();
	let output = json!({"values":wanted.needs});
	for n in &outline.needs {
		let kind = match n.kind {
			NeedType::Text => ValueType::Text,
			NeedType::Number => ValueType::Number,
			NeedType::YesNo => ValueType::Boolean,
			NeedType::Choice => ValueType::Choice,
			NeedType::Url => ValueType::Url,
			NeedType::Commit => ValueType::Commit,
			NeedType::Unknown => return Err(Fault::field(format!("/needs/{}", n.name), "has an unsupported type")),
		};
		let expected = ExpectedValue {
			name: n.name.clone(),
			kind,
			required: n.required,
			choices: n.choices.clone(),
			description: String::new(),
		};
		let field = format!("/needs/{}", n.name);
		if let Some(error) = wrong_values(std::slice::from_ref(&expected), Some(&output)).first() {
			return Err(Fault::field(field, &error.message));
		}
		values.push(
			value(&expected.kind, &n.choices, &output["values"][&n.name])
				.ok_or_else(|| Fault::field(field, "must be a whole number in the supported range"))?,
		);
	}
	wire::encode_start(&Needs { values }).ok_or_else(|| Fault::field("/needs", "does not fit the contract input"))
}

fn rule(outline: &Outline, s: &StepOutline) -> Option<StepRule> {
	let role = || outline.roles.iter().position(|r| Some(&r.name) == s.role.as_ref()).map(|i| Role(i as u32 + 1));
	Some(match s.kind {
		StepKind::Work => StepRule::Work(role()?),
		StepKind::Review => StepRule::Review(role()?),
		StepKind::Check => StepRule::Check,
		StepKind::Decide if s.release.is_none() => StepRule::Escalate(role()?),
		StepKind::Decide => StepRule::Decide(role()?),
		StepKind::Unknown => return None,
	})
}

pub(super) struct Checked {
	pub phase: u32,
	pub rounds: Rounds,
	pub state: Vec<u8>,
	pub orders: Vec<u8>,
	pub new: Vec<Order>,
}

pub(super) type Answer = Result<Run<Vec<u8>>, InvalidTurnCode>;
pub(super) type CheckedAnswer = Result<(Checked, Run<Vec<u8>>), InvalidTurnCode>;

pub(super) fn check_answer(
	outline: &Outline,
	previous: Option<u32>,
	orders: &[Order],
	events: &[Event],
	answer: Answer,
) -> CheckedAnswer {
	let run = answer?;
	let turn = checked(outline, previous, orders, events, &run.value).ok_or(InvalidTurnCode::StepNotAllowed)?;
	Ok((turn, run))
}

fn checked(
	outline: &Outline,
	previous: Option<u32>,
	orders: &[Order],
	events: &[Event],
	bytes: &[u8],
) -> Option<Checked> {
	let turn = wire::decode_turn(bytes)?;
	let (phase, rounds, _) = decode_state(&turn.state)?;
	let here = outline.states.iter().find(|s| s.number == phase)?;
	if let Some(old) = previous
		&& old != phase
		&& !outline.states.iter().find(|s| s.number == old)?.next.iter().any(|f| f.to == phase)
	{
		return None;
	}
	let rules = outline
		.steps
		.iter()
		.enumerate()
		.map(|(i, s)| {
			if s.number != i as u32 + 1 {
				return None;
			}
			rule(outline, s)
		})
		.collect::<Option<Vec<_>>>()?;
	let limits = Limits { steps: outline.limits.steps, at_once: outline.limits.at_once };
	if !check_turn(&rules, &here.steps, limits, orders, events, &turn.orders) {
		return None;
	}
	if let Some(Event { order, what, .. }) = events.last()
		&& let issued @ Order::Decide { of, .. } = orders.get(order.0.checked_sub(1)? as usize)?
	{
		let step = super::orders::step_of(outline, issued).ok()?;
		let choice = match what {
			What::Decided { choice, .. } => Some(step.options.get(choice.checked_sub(1)? as usize)?),
			_ => None,
		};
		let released = choice.is_some() && step.release.as_ref() == choice;
		if !released && !matches!(turn.orders.as_slice(), [Order::End { outcome: Outcome::Stopped, of: None }]) {
			let profile = outline.reviewed.as_ref()?;
			let old = outline.states.iter().find(|s| Some(s.number) == previous)?;
			if outline.library_phase(old) != Some("PlanDecision")
				|| old.steps != [step.number]
				|| step.release.is_none()
				|| profile.delegate_input.is_none()
				|| choice != Some(profile.replan_choice.as_ref()?)
				|| rounds.limit != profile.replans
			{
				return None;
			}
			let plans = &outline.states.iter().find(|s| outline.library_phase(s) == Some("Planning"))?.steps;
			let issued_plans =
				orders.iter().filter(|o| matches!(o, Order::Work { step, .. } if plans.contains(&step.0))).count()
					as u32;
			let valid = match (outline.library_phase(here), turn.orders.as_slice()) {
				(Some("Planning"), [Order::Work { after, .. }]) => {
					issued_plans > 0
						&& issued_plans <= rounds.limit
						&& rounds.used == issued_plans
						&& after.as_slice() == [*of, OrderNo(of.0.checked_add(1)?), *order]
				}
				(Some("Asking"), [Order::Decide { of: subject, .. }]) => {
					subject == of && issued_plans.checked_sub(1)? == rounds.limit && rounds.used == rounds.limit
				}
				_ => false,
			};
			if !valid {
				return None;
			}
		}
	}
	let state = wire::encode_state_frame(&turn.state)?;
	let orders = wire::encode_orders(&turn.orders)?;
	Some(Checked { phase, rounds, state, orders, new: turn.orders })
}

pub(super) fn prefix(doc: &crate::docs::ContractRunDoc) -> Option<(Vec<Order>, Vec<Event>)> {
	use base64::{Engine, prelude::BASE64_STANDARD as BASE64};
	let mut orders = vec![];
	for frame in &doc.batches {
		orders.extend(wire::decode_orders(&BASE64.decode(frame).ok()?)?);
	}
	let events =
		doc.events.iter().map(|frame| wire::decode_event(&BASE64.decode(frame).ok()?)).collect::<Option<Vec<_>>>()?;
	Some((orders, events))
}

pub(super) fn input(needs: &str, state: &[u8], event: &Event) -> Option<Vec<u8>> {
	use base64::{Engine, prelude::BASE64_STANDARD as BASE64};
	let needs = wire::decode_start(&BASE64.decode(needs).ok()?)?;
	let state = wire::decode_state_frame(state)?;
	wire::encode_next(&needs, &state, event)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn only_the_plan_return_can_continue_without_release() {
		use guild_contract_kit::state::{Payload, encode_state};
		let mut outline: Outline = serde_json::from_str(include_str!(
			"../../../../contracts/built-in/chrono-harness-engineering-v2/outline.json"
		))
		.unwrap();
		let q = OrderNo(1);
		let orders = [
			Order::Work { step: Step(1), role: Role(1), after: vec![] },
			Order::Review { step: Step(2), role: Role(2), of: q },
			Order::Decide { step: Step(17), role: Role(6), of: q },
		];
		let accepts = |outline: &Outline, choice, phase, used, new| {
			let events = [
				Event {
					order: q,
					issued: 1,
					what: What::Worked { values: outline.steps[0].gives.iter().map(|_| Val::Hidden).collect() },
				},
				Event { order: OrderNo(2), issued: 2, what: What::Reviewed { of: q, by: Who(2), approved: true } },
				Event { order: OrderNo(3), issued: 3, what: What::Decided { choice, by: Who(3) } },
			];
			let rounds = Rounds { used, limit: outline.reviewed.as_ref().unwrap().replans };
			let state = encode_state(phase, rounds, Payload::Plain).unwrap();
			let bytes = wire::encode_turn(&Turn { state, orders: vec![new] }).unwrap();
			checked(outline, Some(16), &orders, &events, &bytes).is_some()
		};
		let plan = || Order::Work { step: Step(1), role: Role(1), after: vec![q, OrderNo(2), OrderNo(3)] };
		let build = || Order::Work { step: Step(3), role: Role(3), after: vec![q, OrderNo(2), OrderNo(3)] };
		let ask = || Order::Decide { step: Step(16), role: Role(6), of: q };
		assert!(accepts(&outline, 3, 1, 1, plan()));
		assert!(!accepts(&outline, 3, 1, 0, plan()));
		assert!(!accepts(&outline, 3, 3, 0, build()));
		assert!(!accepts(&outline, 3, 13, 0, ask()));
		assert!(!accepts(&outline, 1, 1, 1, plan()));
		assert!(!accepts(&outline, 1, 3, 0, build()));
		assert!(accepts(&outline, 2, 3, 0, build()));
		outline.reviewed.as_mut().unwrap().replans = 0;
		assert!(accepts(&outline, 3, 13, 0, ask()));
		assert!(!accepts(&outline, 3, 1, 1, plan()));
		outline.steps[16].release = None;
		assert!(!accepts(&outline, 3, 13, 0, ask()));
	}

	#[test]
	fn inputs_follow_the_outline_and_keep_text_out_of_the_guest() {
		let outline: Outline = serde_json::from_value(json!({
			"name":"Notes","roles":[],"steps":[],"states":[],"commands":[],
			"limits":{"steps":1,"at_once":1,"days":1},
			"needs":[
				{"name":"when","type":"choice","required":true,"choices":["later","now"]},
				{"name":"how","type":"yes_no","required":true},
				{"name":"address","type":"url","required":true},
				{"name":"revision","type":"commit","required":false},
				{"name":"count","type":"number","required":true}
			]
		}))
		.unwrap();
		let mut body: StartContract = serde_json::from_value(json!({"needs":{
			"count":-9007199254740991i64,"address":"https://example.org","how":true,"when":"now"
		}}))
		.unwrap();
		let bytes = needs(&outline, &body).unwrap();
		assert_eq!(
			wire::decode_start(&bytes).unwrap().values,
			[Val::Choice(2), Val::Flag(true), Val::Hidden, Val::Absent, Val::Number(-9007199254740991)]
		);
		for (key, bad) in [
			("when", json!("never")),
			("how", json!("yes")),
			("address", json!("relative")),
			("revision", json!("short")),
			("extra", json!(true)),
		] {
			let old = body.needs.insert(key.into(), bad);
			let Err(Fault::Refused(error)) = needs(&outline, &body) else { panic!() };
			assert_eq!(error.errors[0].field, format!("/needs/{key}"));
			body.needs.remove(key);
			if let Some(old) = old {
				body.needs.insert(key.into(), old);
			}
		}
	}
}
