//! What a name, a title, a label and an address may be, and that nothing old fails because of it.

mod support;

use std::time::Duration;

use guild_client::{
	Client, Error, Held,
	contract::{ids::*, lifecycle::Status, org::*, work::*},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use support::*;

const BAD: [&str; 7] = ["two\nlines", "a\ttab", "\u{7}", "a\u{2028}b", "a\u{2029}b", "  ", "\u{200b}\u{feff}\u{202e}"];
/// The second one has a sign for the reading direction, and the third one an invisible one that joins two pictures.
const GOOD: [&str; 4] = ["Müller & Söhne", "\u{200f}שלום", "👩\u{200d}💻", "日本語"];

fn read<T: DeserializeOwned>(value: Value) -> T {
	serde_json::from_value(value).unwrap()
}

/// The field that an answer complains about. None if Guild took it.
fn wrong<T>(outcome: Result<T, Error>) -> Outcome<Option<String>> {
	match outcome {
		Ok(_) => Ok(None),
		Err(Error::Refused(refusal)) if !refusal.problem.errors.is_empty() => {
			Ok(Some(refusal.problem.errors[0].field.clone()))
		}
		Err(other) => Err(other.into()),
	}
}

struct Setup {
	guild: Guild,
	office: Office,
	project: ProjectId,
	department: DepartmentId,
	trigger: TriggerId,
	item: WorkItemId,
	run: Held,
}

impl Setup {
	async fn new() -> Outcome<Self> {
		let guild = Guild::start(1).await?;
		let office = Office::open(&guild, &Receiver::start().await?, 1, 9).await?;
		let (id, person, agent) = (&office.workspace.id, &office.person, &office.agents[0].id);
		let project = person.create_project(id, &read(json!({ "name": "Launch" })), &random()).await?.id;
		let leader = json!({ "type": "agent", "id": agent });
		let team = json!({ "name": "Research", "leader": leader, "members": [], "routing": "open" });
		let department = person.create_department(id, &read(team), &random()).await?.id;
		let source = json!({ "type": "schedule", "cron": "0 9 * * *", "time_zone": "UTC" });
		let daily = json!({ "name": "Daily", "source": source, "template": { "title": "T", "goal": "G" } });
		let trigger = person.create_trigger(id, &read(daily), &random()).await?.trigger.id;
		let item = person.create_work_item(id, &office.task(0), &random()).await?.id;
		let run = office.worker(0).claim_work_item(id, &item, &claim(None), &random()).await?;
		Ok(Self { run: Held::from(&run), guild, project, department, trigger, item, office })
	}

	fn person(&self) -> &Client {
		&self.office.person
	}

	fn id(&self) -> &WorkspaceId {
		&self.office.workspace.id
	}

	/// Changes the stored record, as if a version without the rule had written it.
	async fn stored(&self, table: &str, id: &str, change: impl FnOnce(&mut Value)) -> Outcome {
		self.guild.edit(table, &format!("{}/{id}", self.id()), change).await
	}
}

fn resource(name: &str, uri: &str) -> Value {
	json!([{ "kind": "url", "name": name, "uri": uri }])
}

/// Every body that brings a name, with the place where it does.
fn bodies(name: &str) -> Vec<(&'static str, Value, &'static str)> {
	let named = resource(name, "https://example.com");
	let artifact = json!({ "name": name, "uri": "https://example.com" });
	vec![
		("createWorkspace", json!({ "name": name }), "/name"),
		("updateWorkspace", json!({ "name": name }), "/name"),
		("putMember", json!({ "display_name": name, "role": "member" }), "/display_name"),
		("createDepartment", json!({ "name": name }), "/name"),
		("updateDepartment", json!({ "name": name.repeat(2) }), "/name"),
		("createProject", json!({ "name": name }), "/name"),
		("createProject", json!({ "name": name.repeat(3), "resources": named }), "/name"),
		("createProject", json!({ "name": random(), "resources": named }), "/resources/0/name"),
		("updateProject", json!({ "name": name.repeat(2) }), "/name"),
		("updateProject", json!({ "resources": named }), "/resources/0/name"),
		("createRuntime", json!({ "name": name, "delivery": { "type": "stream" } }), "/name"),
		("updateRuntime", json!({ "name": name }), "/name"),
		("putAgent", json!({ "name": name }), "/name"),
		("putAgent", json!({ "name": "a", "skills": [{ "name": name }] }), "/skills/0/name"),
		("putAgent", json!({ "name": "a", "resources": named }), "/resources/0/name"),
		("createTrigger", json!({ "name": name, "template": { "title": "T", "goal": "G" } }), "/name"),
		("createTrigger", json!({ "name": "a", "template": { "title": name, "goal": "G" } }), "/template/title"),
		("updateTrigger", json!({ "name": name }), "/name"),
		("updateTrigger", json!({ "template": { "title": "T", "goal": "G", "labels": [name] } }), "/template/labels/0"),
		(
			"updateTrigger",
			json!({ "template": { "title": "T", "goal": "G", "resources": named } }),
			"/template/resources/0/name",
		),
		("createWorkItem", json!({ "title": name, "goal": "G" }), "/title"),
		("createWorkItem", json!({ "title": "T", "goal": "G", "labels": ["b", name] }), "/labels/1"),
		("createWorkItem", json!({ "title": "T", "goal": "G", "resources": named }), "/resources/0/name"),
		("updateWorkItem", json!({ "title": name }), "/title"),
		("updateWorkItem", json!({ "labels": [name] }), "/labels/0"),
		("updateWorkItem", json!({ "resources": named }), "/resources/0/name"),
		("createArtifact", artifact.clone(), "/name"),
		("submitRun", json!({ "result": { "summary": "Done" }, "artifacts": [artifact] }), "/artifacts/0/name"),
	]
}

impl Setup {
	/// Sends the body, with whatever else the operation needs, and says which field was wrong.
	async fn sends(&self, operation: &str, mut body: Value) -> Outcome<Option<String>> {
		let (id, person, key) = (self.id(), self.person(), random());
		let leader = json!({ "type": "agent", "id": self.office.agents[0].id });
		let more = match operation {
			"createWorkspace" => json!({ "owner": { "type": "person", "id": "alice" }, "key_prefix": "ANY" }),
			"createDepartment" => json!({ "leader": leader, "members": [], "routing": "open" }),
			"putAgent" => json!({ "owner": { "type": "person", "id": "alice" } }),
			"createTrigger" => json!({ "source": { "type": "webhook" } }),
			_ => json!({}),
		};
		body.as_object_mut().ok_or("a body")?.extend(more.as_object().ok_or("a body")?.clone());
		match operation {
			// Another person each time, because each has room for a few only.
			"createWorkspace" => {
				let name = random();
				body["owner"]["id"] = name.clone().into();
				let other = client(&self.guild.url, &format!("dev-person-{name}"));
				wrong(other.create_workspace(&read(body), &key).await)
			}
			"updateWorkspace" => {
				let now = person.get_workspace(id).await?.revision;
				wrong(person.update_workspace(id, now, &read(body), &key).await)
			}
			"putMember" => wrong(person.put_member(id, "bob", &read(body)).await),
			"createDepartment" => wrong(person.create_department(id, &read(body), &key).await),
			"updateDepartment" => {
				let now = person.get_department(id, &self.department).await?.revision;
				wrong(person.update_department(id, &self.department, now, &read(body), &key).await)
			}
			"createProject" => wrong(person.create_project(id, &read(body), &key).await),
			"updateProject" => {
				let now = person.get_project(id, &self.project).await?.revision;
				wrong(person.update_project(id, &self.project, now, &read(body), &key).await)
			}
			"createRuntime" => wrong(person.create_runtime(&read(body), &key).await),
			"updateRuntime" => {
				let runtime = &self.office.runtime_id;
				let now = person.get_runtime(runtime).await?.revision;
				wrong(person.update_runtime(runtime, now, &read(body), &key).await)
			}
			"putAgent" => {
				let runtime = &self.office.runtime_id;
				wrong(self.office.runtime.put_agent(id, runtime, "texts", &read(body)).await)
			}
			"createTrigger" => wrong(person.create_trigger(id, &read(body), &key).await),
			"updateTrigger" => {
				let now = person.get_trigger(id, &self.trigger).await?.revision;
				wrong(person.update_trigger(id, &self.trigger, now, &read(body), &key).await)
			}
			"createWorkItem" => wrong(person.create_work_item(id, &read(body), &key).await),
			"updateWorkItem" => {
				let now = person.get_work_item(id, self.item.as_str()).await?.revision;
				wrong(person.update_work_item(id, &self.item, now, &read(body), &key).await)
			}
			"createArtifact" => wrong(person.create_artifact(id, &self.item, &read(body), &key).await),
			"submitRun" => wrong(self.office.worker(0).submit_run(&self.run, &read(body), &key).await),
			other => Err(format!("{other} is not known here").into()),
		}
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_is_one_line_with_something_to_see() -> Outcome {
	let setup = Setup::new().await?;
	for name in BAD {
		for (operation, body, field) in bodies(name) {
			assert_eq!(setup.sends(operation, body).await?.as_deref(), Some(field), "{operation} {name:?}");
		}
	}
	for name in GOOD {
		for (operation, body, _) in bodies(name) {
			// The run ends with it, so only one can do that.
			if operation != "submitRun" || name == GOOD[3] {
				assert_eq!(setup.sends(operation, body).await?, None, "{operation} {name:?}");
			}
		}
	}
	setup.guild.clean().await
}

/// Whoever changes something else is not asked for a better name.
#[tokio::test(flavor = "multi_thread")]
async fn an_old_name_or_address_is_in_nobodys_way() -> Outcome {
	let setup = Setup::new().await?;
	let (id, person, old) = (setup.id(), setup.person(), "from\nbefore");
	let resources = resource(old, "data:text/plain,old");
	let agent = read(json!({ "name": "a", "owner": { "type": "person", "id": "alice" } }));
	let agent = setup.office.runtime.put_agent(id, &setup.office.runtime_id, "texts", &agent).await?;
	person.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	setup.stored("members", "bob", |doc| doc["member"]["display_name"] = old.into()).await?;
	for (table, key, at) in [
		("departments", setup.department.as_str(), "department"),
		("projects", setup.project.as_str(), "project"),
		("agents", agent.id.as_str(), "agent"),
		("triggers", setup.trigger.as_str(), "trigger"),
	] {
		setup.stored(table, key, |doc| doc[at]["name"] = old.into()).await?;
	}
	let texts = json!({ "title": old, "labels": [old], "resources": resources, "goal": "G" });
	let into = |place: &mut Value| place.as_object_mut().unwrap().extend(texts.as_object().unwrap().clone());
	setup.stored("projects", setup.project.as_str(), |doc| doc["project"]["resources"] = resources.clone()).await?;
	setup
		.stored("agents", agent.id.as_str(), |doc| {
			doc["agent"]["resources"] = resources.clone();
			doc["agent"]["skills"] = json!([{ "name": old, "uri": "blob:old" }]);
		})
		.await?;
	setup.stored("work_items", setup.item.as_str(), |doc| into(&mut doc["item"])).await?;
	setup.stored("triggers", setup.trigger.as_str(), |doc| into(&mut doc["trigger"]["template"])).await?;

	let skills = json!([{ "name": old, "uri": "blob:old" }]);
	let whole = json!({ "title": old, "goal": "New", "labels": [old, "new"], "resources": resources });
	let keep = [
		("putMember", json!({ "display_name": old, "role": "admin" })),
		("updateDepartment", json!({ "name": old, "description": "New" })),
		("updateProject", json!({ "name": old, "resources": resources, "description": "New" })),
		("putAgent", json!({ "name": old, "resources": resources, "skills": skills, "description": "New" })),
		("updateTrigger", json!({ "name": old, "template": whole })),
		("updateWorkItem", whole),
	];
	for (operation, body) in keep {
		assert_eq!(setup.sends(operation, body).await?, None, "{operation}");
	}
	for (operation, body, field) in bodies("a new\none") {
		assert_eq!(setup.sends(operation, body).await?.as_deref(), Some(field), "{operation}");
	}
	assert_eq!(person.get_work_item(id, setup.item.as_str()).await?.title, old);

	// The template from before still starts work.
	let at = jiff::Timestamp::now() - Duration::from_secs(1);
	let key = format!("{id}/{}", setup.trigger);
	let due = |doc: &mut Value| doc["trigger"]["next_fire_at"] = at.to_string().into();
	setup.guild.edit_due(("triggers", "i.fire"), &key, at, due).await?;
	until("the trigger fires", 30, async || {
		let found =
			person.list_work_items(id, &WorkItemQuery { label: Some(old.into()), ..Default::default() }).await?;
		Ok(found.items.into_iter().find(|item| item.id != setup.item && item.title == old))
	})
	.await?;
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_address_runs_no_program_and_a_sign_in_is_safe() -> Outcome {
	let setup = Setup::new().await?;
	let artifact = |uri: &str| json!({ "name": "a", "uri": uri });
	for uri in ["JavaScript:alert(1)", " data:text/html,x", "vbscript:x", "blob:https://example.com/x"] {
		let named = resource("a", uri);
		let skills = json!([{ "name": "a", "uri": uri }]);
		for (operation, body, field) in [
			("createProject", json!({ "name": random(), "resources": named }), "/resources/0/uri"),
			("updateProject", json!({ "resources": named }), "/resources/0/uri"),
			("putAgent", json!({ "name": "a", "resources": named }), "/resources/0/uri"),
			("putAgent", json!({ "name": "a", "skills": skills }), "/skills/0/uri"),
			("createWorkItem", json!({ "title": "T", "goal": "G", "resources": named }), "/resources/0/uri"),
			("updateWorkItem", json!({ "resources": named }), "/resources/0/uri"),
			("createArtifact", artifact(uri), "/uri"),
			("submitRun", json!({ "result": { "summary": "Done" }, "artifacts": [artifact(uri)] }), "/artifacts/0/uri"),
		] {
			assert_eq!(setup.sends(operation, body).await?.as_deref(), Some(field), "{operation} {uri:?}");
		}
	}
	for uri in ["http://example.com", "urn:uuid:7d444840-9dc0-11d1-b245-5ffdce74fad2", "ssh://example.com/a.git"] {
		assert_eq!(setup.sends("createArtifact", artifact(uri)).await?, None, "{uri}");
	}

	let worker = setup.office.worker(0);
	let pause =
		|url: &str| -> Pause { read(json!({ "until": { "type": "authorization", "reason": "Sign in", "url": url } })) };
	for url in ["http://example.com/a", "urn:uuid:1", "app://open", "javascript:x", "http://localhost.example.com"] {
		let refused = worker.pause_run(&setup.run, &pause(url), &random()).await;
		assert_eq!(wrong(refused)?.as_deref(), Some("/until/url"), "{url}");
	}
	let paused = worker.pause_run(&setup.run, &pause("http://127.0.0.1:8080/sign-in"), &random()).await?;
	assert_eq!(paused.status, Status::Waiting);
	setup.guild.clean().await
}
