//! A first workspace for someone who starts the mock.

use std::time::Duration;

use guild_client::{Client, Credential, Error, Held};
use guild_contract::{ask::*, common::*, ids::*, org::*, runtime::*, work::*};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// The longest that there is, so that a machine that sleeps for a moment loses no work.
const LEASE_SECONDS: u32 = 900;

/// Leaves out what has a default, as a product would.
fn body<T: DeserializeOwned>(value: Value) -> Result<T, Error> {
	serde_json::from_value(value).map_err(|error| Error::Request(error.to_string()))
}

/// Agents that no program runs.
pub struct Company {
	team: Client,
	runtime: RuntimeId,
	runs: Vec<(Client, Held)>,
}

/// Creates it over HTTP, as a product would, and prints what the product needs to know. Returns the company
/// that someone must keep at work.
pub async fn create(url: &str, push_to: Option<String>) -> Result<Company, Error> {
	let sign_in = |token: &str| Client::new(reqwest::Client::new(), url, Some(Credential::Bearer(token.into())));
	let person = sign_in("dev-person-sample");
	// Not the person. A service is no member, so a call that leaves out `Acting-As` fails here as it would later.
	let runtime = sign_in("dev-service-sample-runtime");
	let workspace = CreateWorkspace {
		organization_access: None,
		questions_to_people: None,
		owner: Owner::Person("sample".into()),
		name: "Sample company".into(),
		key_prefix: "DEMO".into(),
		spend_unit: None,
		limits: Default::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let workspace = person.create_workspace(&workspace, "sample-workspace").await?;
	let wanted = CreateRuntime {
		name: "Sample runtime".into(),
		principal: Some("sample-runtime".into()),
		visibility: None,
		delivery: push_to.map_or(Delivery::Stream, |url| Delivery::Push { url, max_batch: None }),
		external_id: None,
	};
	let made = person.create_runtime(&wanted, "sample-runtime").await?;
	let secret = made.signing_secret.map(|s| s.secret).unwrap_or_default();
	// Before the connection, because the first push comes right after it, and the receiver needs the secret then.
	println!(
		"\nGUILD_URL={url}\nGUILD_PERSON_TOKEN=dev-person-sample\nGUILD_RUNTIME_TOKEN=dev-service-sample-runtime\n\
		GUILD_SIGNING_SECRET={secret}\nGUILD_WORKSPACE_ID={}\nGUILD_RUNTIME_ID={}",
		workspace.id, made.runtime.id
	);
	let scopes = vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate];
	person.put_connection(&workspace.id, &made.runtime.id, &PutConnection::new(scopes)).await?;
	let agent = PutAgent {
		name: "Sample agent".into(),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Person("sample".into()),
		access: None,
		state: None,
		takes_work: None,
		scopes: None,
		max_concurrent_runs: None,
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	let agent = runtime.put_agent(&workspace.id, &made.runtime.id, "sample-agent", &agent).await?;
	let task = body(json!({
		"title": "Say hello", "goal": "Submit any result", "assignee": Assignee::Agent(agent.id.clone()),
	}))?;
	let item = person.create_work_item(&workspace.id, &task, "sample-work-item").await?;
	let company = company(&person, sign_in("dev-service-sample-team"), &workspace.id).await?;
	println!("GUILD_AGENT_ID={}\nGUILD_WORK_ITEM_ID={}\n", agent.id, item.id);
	Ok(company)
}

/// Departments of agents, and a goal on which they work: one part is done, one is in review, one goes on and
/// has a question, and one waits for that.
async fn company(person: &Client, team: Client, id: &WorkspaceId) -> Result<Company, Error> {
	let wanted = json!({ "name": "Sample team", "principal": "sample-team", "delivery": { "type": "stream" } });
	let runtime = person.create_runtime(&body(wanted)?, "sample-team").await?.runtime.id;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate]);
	person.put_connection(id, &runtime, &scopes).await?;
	let hire = async |external_id: &str, name: &str, description: &str| {
		let owner = NewAgentOwner::Person("sample".into());
		let wanted = json!({ "name": name, "description": description, "owner": owner });
		team.put_agent(id, &runtime, external_id, &body(wanted)?).await.map(|agent| agent.id)
	};
	let coordinator = hire("coordinator", "Coordinator", "Finds a department for each goal").await?;
	let design_lead = hire("design-lead", "Design lead", "Decides what the site looks like").await?;
	let writer = hire("writer", "Writer", "Writes the pages").await?;
	let engineering_lead = hire("engineering-lead", "Engineering lead", "Plans what is built").await?;
	let builder = hire("builder", "Builder", "Builds the site").await?;
	let tester = hire("tester", "Tester", "Tries everything before people do").await?;

	let revision = person.get_workspace(id).await?.revision;
	let appoint = json!({ "coordinator": coordinator, "coordinator_reads_all": true });
	person.update_workspace(id, revision, &body(appoint)?, "sample-coordinator").await?;
	let found = async |name: &str, leader: &AgentId, members: &[&AgentId]| {
		let members: Vec<_> = members.iter().map(|&agent| Party::Agent(agent.clone())).collect();
		let leader = Leader::Agent(leader.clone());
		let wanted = json!({ "name": name, "leader": leader, "members": members, "routing": Routing::Leader });
		person.create_department(id, &body(wanted)?, &format!("sample-{name}")).await.map(|made| made.id)
	};
	let design = found("Design", &design_lead, &[&writer]).await?;
	let engineering = found("Engineering", &engineering_lead, &[&builder, &tester]).await?;

	let give = async |title: &str, goal: &str, to: &AgentId, more: Value| {
		let mut wanted = json!({ "title": title, "goal": goal, "assignee": Assignee::Agent(to.clone()) });
		if let (Some(wanted), Value::Object(more)) = (wanted.as_object_mut(), more) {
			wanted.extend(more);
		}
		person
			.create_work_item(id, &body(wanted)?, &format!("sample-{}", title.replace(' ', "-")))
			.await
			.map(|item| item.id)
	};
	let start = async |agent: &AgentId, item: &WorkItemId, progress: &str, percent: u8, spend_micros: u64| {
		let worker = team.as_agent(agent);
		let claim = Claim { lease_seconds: Some(LEASE_SECONDS), accepts_guidance: true };
		let held = Held::from(&worker.claim_work_item(id, item, &claim, &format!("sample-{item}")).await?);
		let usage = Usage { input_tokens: spend_micros / 5, output_tokens: spend_micros / 50, spend_micros };
		let beat = json!({ "progress": progress, "percent": percent, "usage": usage });
		worker.heartbeat_run(&held, &body(beat)?).await?;
		Ok::<_, Error>((worker, held))
	};
	let submit = async |(worker, held): (Client, Held), summary: &str| {
		worker
			.submit_run(&held, &body(json!({ "result": { "summary": summary } }))?, &format!("sample-{}", held.run_id))
			.await
	};

	let goal = "The new website is online and people can sign up on it";
	let root = give("Launch the website", goal, &engineering_lead, json!({ "priority": "high" })).await?;
	let lead = start(&engineering_lead, &root, "Two of four parts are ready", 50, 210_000).await?;
	let part = |department: &DepartmentId| json!({ "parent_id": root, "department_id": department });
	let look = give("Choose colors and type", "One page that shows both", &design_lead, part(&design)).await?;
	submit(start(&design_lead, &look, "Comparing two sets", 80, 90_000).await?, "Blue and white, with one typeface")
		.await?;
	let mut reviewed = part(&design);
	reviewed["review"] = json!(ReviewPolicy::Leader { role: None });
	let text = give("Write the start page", "Say in 100 words what we do", &writer, reviewed).await?;
	submit(start(&writer, &text, "Second draft", 90, 45_000).await?, "The page has 96 words and one picture").await?;
	let form =
		give("Build the sign-up form", "A person can sign up with an address", &builder, part(&engineering)).await?;
	let build = start(&builder, &form, "The form is there, the check of the address is missing", 60, 130_000).await?;
	let question = json!({
		"to": Party::Agent(engineering_lead.clone()), "text": "Must people confirm their address before they sign in?",
		"choices": ["Yes", "No"], "escalate_after_seconds": 604_800,
	});
	let question: CreateAsk = body(question)?;
	build.0.during(&build.1).create_ask(id, &form, &question, "sample-question").await?;
	let mut blocked = part(&engineering);
	blocked["blocked_by"] = json!([form]);
	give("Test the sign-up form", "Nobody gets stuck on a phone or a computer", &tester, blocked).await?;
	let runs = vec![lead, build];
	Ok(Company { team, runtime, runs })
}

/// Its work goes on until someone ends it, and its agents are never offline.
pub async fn keep(Company { team, runtime, runs }: Company) {
	tokio::join!(keep_working(runs), async {
		loop {
			if let Ok(mut stream) = team.stream_runtime_events(&runtime).await {
				while let Ok(Some(_)) = stream.next().await {}
			}
			tokio::time::sleep(Duration::from_secs(5)).await;
		}
	});
}

async fn keep_working(mut runs: Vec<(Client, Held)>) {
	while !runs.is_empty() {
		tokio::time::sleep(Duration::from_secs(60)).await;
		let mut kept = vec![];
		for (worker, held) in runs {
			match worker.heartbeat_run(&held, &Heartbeat::default()).await {
				Ok(run) if run.state == RunState::Active => kept.push((worker, held)),
				Err(error) if !error.ends_run() => kept.push((worker, held)),
				_ => {}
			}
		}
		runs = kept;
	}
}
