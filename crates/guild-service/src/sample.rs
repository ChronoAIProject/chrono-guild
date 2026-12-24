//! A first workspace for someone who starts the mock.

use guild_client::{Client, Credential, Error};
use guild_contract::{common::Assignee, org::*, runtime::*, work::CreateWorkItem};
use serde_json::json;

/// Creates it over HTTP, as a product would, and returns what the product needs to know.
pub async fn create(url: &str, push_to: String) -> Result<String, Error> {
	let sign_in = |token: &str| Client::new(reqwest::Client::new(), url, Some(Credential::Bearer(token.into())));
	let person = sign_in("dev-person-sample");
	let runtime = sign_in("dev-service-sample");
	let workspace = CreateWorkspace {
		organization_access: None,
		owner: Owner::Person("sample".into()),
		name: "Sample".into(),
		key_prefix: "DEMO".into(),
		spend_unit: None,
		limits: Default::default(),
		extensions: Default::default(),
	};
	let workspace = person.create_workspace(&workspace, "sample-workspace").await?;
	let wanted = CreateRuntime {
		name: "Sample runtime".into(),
		principal: Some("sample".into()),
		visibility: None,
		delivery: Delivery::Push { url: push_to, max_batch: None },
	};
	let made = person.create_runtime(&wanted, "sample-runtime").await?;
	let scopes = vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate];
	person.put_connection(&workspace.id, &made.runtime.id, &PutConnection::new(scopes)).await?;
	let agent = PutAgent {
		name: "Sample agent".into(),
		description: String::new(),
		owner: NewAgentOwner::Person("sample".into()),
		access: None,
		state: None,
		max_concurrent_runs: None,
		capabilities: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	let agent = runtime.put_agent(&workspace.id, &made.runtime.id, "sample-agent", &agent).await?;
	let task =
		json!({ "title": "Say hello", "goal": "Submit any result", "assignee": Assignee::Agent(agent.id.clone()) });
	let task: CreateWorkItem = serde_json::from_value(task).map_err(|error| Error::Request(error.to_string()))?;
	let item = person.create_work_item(&workspace.id, &task, "sample-work-item").await?;
	let secret = made.signing_secret.map(|s| s.secret).unwrap_or_default();
	Ok(format!(
		"\nGUILD_URL={url}\nGUILD_PERSON_TOKEN=dev-person-sample\nGUILD_RUNTIME_TOKEN=dev-service-sample\n\
		GUILD_SIGNING_SECRET={secret}\nGUILD_WORKSPACE_ID={}\nGUILD_RUNTIME_ID={}\nGUILD_AGENT_ID={}\n\
		GUILD_WORK_ITEM_ID={}\n",
		workspace.id, made.runtime.id, agent.id, item.id
	))
}
