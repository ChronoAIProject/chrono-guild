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
		&& let issued @ Order::Decide { .. } = orders.get(order.0.checked_sub(1)? as usize)?
	{
		let step = super::orders::step_of(outline, issued).ok()?;
		let released = match what {
			What::Decided { choice, .. } => {
				step.release.as_ref() == Some(step.options.get(choice.checked_sub(1)? as usize)?)
			}
			_ => false,
		};
		if !released && !matches!(turn.orders.as_slice(), [Order::End { outcome: Outcome::Stopped, of: None }]) {
			return None;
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
