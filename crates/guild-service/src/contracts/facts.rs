//! Only the facts needed by the delivery rule. Principals are run-local numbers.
use guild_contract::contracts::Outline;
use guild_contract_kit::{
	kit::{Order, Who},
	validate::{AnswerFacts, Identity},
};
use serde_json::{Value, json};

pub(super) fn snapshot(facts: &AnswerFacts) -> Value {
	let person = |i: &Identity| json!({"by":i.by.0,"member":i.member,"human":i.human,"person":i.person});
	match facts {
		AnswerFacts::Work { member, output_valid } => json!({"member":member,"output_valid":output_valid}),
		AnswerFacts::Check { command, ran, bound, runner, exit, same_result } => json!({
			"command":command,"ran":ran,"bound":bound,"runner":runner,"exit":exit,"same_result":same_result
		}),
		AnswerFacts::Review { identity, same_result, excluded } => json!({
			"identity":person(identity),"same_result":same_result,"excluded":excluded.iter().map(|p|p.0).collect::<Vec<_>>()
		}),
		AnswerFacts::Decide { identity, same_result, options }
		| AnswerFacts::Escalate { identity, same_result, options } => json!({
			"identity":person(identity),"same_result":same_result,"options":options
		}),
	}
}

pub(super) fn restore(outline: &Outline, order: &Order, f: &Value) -> Option<AnswerFacts> {
	let number = |v: &Value| u32::try_from(v.as_u64()?).ok();
	let identity = || {
		let i = &f["identity"];
		Some(Identity {
			by: Who(number(&i["by"])?),
			member: i["member"].as_bool()?,
			human: i["human"].as_bool()?,
			person: i["person"].as_bool()?,
		})
	};
	let same = || f["same_result"].as_bool();
	Some(match order {
		Order::Work { .. } => {
			AnswerFacts::Work { member: f["member"].as_bool()?, output_valid: f["output_valid"].as_bool()? }
		}
		Order::Check { .. } => AnswerFacts::Check {
			command: number(&f["command"])?,
			ran: number(&f["ran"])?,
			bound: f["bound"].as_u64()?,
			runner: f["runner"].as_u64()?,
			exit: i32::try_from(f["exit"].as_i64()?).ok()?,
			same_result: same()?,
		},
		Order::Review { .. } => AnswerFacts::Review {
			identity: identity()?,
			same_result: same()?,
			excluded: f["excluded"].as_array()?.iter().map(|v| number(v).map(Who)).collect::<Option<_>>()?,
		},
		Order::Decide { .. } => {
			let step = super::orders::step_of(outline, order).ok()?;
			let options = number(&f["options"])?;
			if options as usize != step.options.len() {
				return None;
			}
			if step.release.is_some() {
				AnswerFacts::Decide { identity: identity()?, same_result: same()?, options }
			} else {
				AnswerFacts::Escalate { identity: identity()?, same_result: same()?, options }
			}
		}
		Order::End { .. } => return None,
	})
}
