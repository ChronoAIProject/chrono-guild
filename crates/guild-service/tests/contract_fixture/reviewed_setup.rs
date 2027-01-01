use super::{support::*, workflow::build_module};
use guild_client::contract::{
	common::Assignee,
	contracts::{ApproveContract, StartContract},
	ids::ContractId,
	work::WorkItem,
};
use serde_json::{Value, json};

pub async fn register(office: &Office, n: usize, options: Value) -> Outcome {
	let mut agent = json!({"name":format!("worker {n}"),"owner":{"type":"person","id":"alice"},
		"max_concurrent_runs":4,"access":"workspace","supports":["expected_values","commands"],
		"capabilities":["command:validate"]});
	agent.as_object_mut().unwrap().extend(options.as_object().unwrap().clone());
	office
		.runtime
		.put_agent(&office.workspace.id, &office.runtime_id, &format!("w{n}"), &serde_json::from_value(agent)?)
		.await?;
	Ok(())
}

pub async fn reviewed(guild: &Guild, o: &Office) -> Outcome<(ContractId, ApproveContract)> {
	let outline = include_str!("../../../../contracts/built-in/chrono-harness-engineering-v2/outline.json")
		.replace("ask_before_merge", "vote");
	let outline: Value = serde_json::from_str(&outline)?;
	let commands = outline["commands"].as_array().unwrap().iter().map(|s| s.as_str().unwrap());
	let caps: Vec<_> = commands.clone().map(|name| format!("command:{name}")).collect();
	register(o, 0, json!({"capabilities":caps, "supports":["commands","expected_values","check_reports"]})).await?;
	for n in 1..o.agents.len() {
		register(o, n, json!({})).await?;
	}
	let checks = commands.map(|name| (name.to_owned(), o.agents[0].id.clone())).collect();
	let (cid, mut approval) = build_module(
		guild,
		o,
		outline,
		include_str!("../../../../contracts/built-in/chrono-harness-engineering-v2/contract.rs"),
		include_bytes!("../../../../contracts/built-in/chrono-harness-engineering-v2/contract.wasm"),
	)
	.await?;
	let worker = |n: usize| Assignee::Agent(o.agents[n].id.clone());
	approval.roles = [
		("planner".into(), worker(4)),
		("builder".into(), worker(4)),
		("merger".into(), worker(4)),
		("challenger".into(), worker(1)),
		("reader".into(), worker(1)),
		("breaker".into(), worker(2)),
		("tester".into(), worker(1)),
		("judge".into(), worker(3)),
		("approver".into(), approval.roles["writer"].clone()),
	]
	.into();
	approval.checks = checks;
	Ok((cid, approval))
}

pub fn plan_values() -> Value {
	json!({"purpose":"Keep the last entry", "invariants":"Preserve order", "proofs":"Length",
		"tests":"Round trip", "assumptions":"Valid input", "falsifier":"A missing entry"})
}

pub fn needs(show: bool, delegate: bool) -> StartContract {
	serde_json::from_value(
		json!({"needs":{"goal":"Try a change","vote":false,"show_plan":show,"agents_decide":delegate}}),
	)
	.unwrap()
}

pub async fn begin(
	o: &Office,
	cid: &ContractId,
	approval: &ApproveContract,
	show: bool,
	delegate: bool,
) -> Outcome<WorkItem> {
	let (id, p) = (&o.workspace.id, &o.person);
	p.approve_contract(id, cid, 1, approval).await?;
	Ok(p.start_contract(id, cid, &needs(show, delegate), &random()).await?)
}
