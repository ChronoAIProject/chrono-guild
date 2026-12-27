//! What someone sees who starts the mock with a sample.

mod support;

use std::{
	fs::Permissions,
	os::unix::fs::PermissionsExt,
	path::{Path, PathBuf},
	process::Stdio,
	sync::{Arc, Mutex},
	time::Duration,
};

use axum::{Router, body::Bytes, http::HeaderMap, http::StatusCode};
use guild_client::contract::{
	ask::*, common::*, error::ErrorCode, lifecycle::Status, org::*, runtime::*, signing::Secret, work::*,
};
use support::*;
use tokio::process::{Child, Command};

/// Someone's own machine: the program `guild` is on it, and everything that it writes goes into one folder.
struct Machine {
	folder: PathBuf,
	_guard: Child,
}

impl Machine {
	fn new() -> Outcome<Self> {
		let word = random();
		let folder = std::env::temp_dir().join(format!("guild-sample-{word}"));
		std::fs::create_dir(&folder)?;
		// Its command line has the word, so the guard finds the mock whatever happens to the shell.
		let program = env!("CARGO_BIN_EXE_guild");
		let text = format!("#!/bin/sh\nexec '{program}' \"$@\" --listen 127.0.0.1:0 --mock-key {word}\n");
		let own = folder.join("guild");
		std::fs::write(&own, text)?;
		std::fs::set_permissions(&own, Permissions::from_mode(0o755))?;
		Ok(Self { _guard: guard(&word)?, folder })
	}

	fn command(&self, program: impl AsRef<Path>) -> Command {
		let mut command = Command::new(program.as_ref());
		let others = std::env::var("PATH").unwrap_or_default();
		command.env("PATH", format!("{}:{others}", self.folder.display())).current_dir(&self.folder);
		command.kill_on_drop(true);
		command
	}
}

impl Drop for Machine {
	fn drop(&mut self) {
		let _ = std::fs::remove_dir_all(&self.folder);
	}
}

/// The settings that the mock has printed so far.
fn printed(text: &str, name: &str) -> Option<String> {
	text.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('=')).map(Into::into)
}

/// The guide shows a piece of work from its claim to its result, for those who call Guild without Rust.
#[tokio::test(flavor = "multi_thread")]
async fn the_calls_in_the_guide_do_what_it_says() -> Outcome {
	let guide = include_str!("../../../docs/kit.md");
	let (_, part) = guide.split_once("## Call it without Rust").ok_or("the guide has no such part")?;
	let (calls, _) = part.split_once("```sh\n").and_then(|(_, rest)| rest.split_once("```")).ok_or("no calls")?;
	let machine = Machine::new()?;
	let mut shell = machine.command("bash");
	shell.args(["-c", &format!("set -euo pipefail\n{calls}")]).stderr(Stdio::piped()).stdout(Stdio::piped());
	let output = tokio::time::timeout(Duration::from_secs(60), shell.output()).await??;
	let said = String::from_utf8(output.stdout)?;
	assert!(output.status.success(), "{said}{}", String::from_utf8_lossy(&output.stderr));
	assert_eq!(said, "\"active\"\n\"French\"\n\"completed\"\n");
	Ok(())
}

/// Whoever starts it gives the secret to the receiver, so the first push must not come before that is possible.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_receiver_needs_is_printed_before_the_first_push() -> Outcome {
	let machine = Machine::new()?;
	let file = machine.folder.join("printed");
	let first: Arc<Mutex<Option<(String, HeaderMap, Bytes)>>> = Arc::default();
	let (seen, read) = (first.clone(), file.clone());
	let router = Router::new().fallback(async move |headers: HeaderMap, body: Bytes| {
		let text = std::fs::read_to_string(&read).unwrap_or_default();
		seen.lock().unwrap().get_or_insert((text, headers, body));
		StatusCode::NO_CONTENT
	});
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
	let address = format!("http://{}/events", listener.local_addr()?);
	tokio::spawn(async move { axum::serve(listener, router).await });

	let mut mock = machine.command(machine.folder.join("guild"));
	mock.args(["mock", "--push-to", &address]).stdout(std::fs::File::create(&file)?).stderr(Stdio::null());
	let _mock = mock.spawn()?;
	let (text, headers, body) = until("the first push", 30, async || Ok(first.lock().unwrap().clone())).await?;
	let secret = printed(&text, "GUILD_SIGNING_SECRET").ok_or("the first push came before the secret")?;
	let now = jiff::Timestamp::now().as_second();
	let push = guild_client::receive(&[Secret::parse(&secret)?], &headers, &body, now)?;
	assert!(!push.events.is_empty());

	// The program of the runtime is not the person, as in a real installation. So the mock finds a call that does
	// not say for whom it is.
	let text = until("everything is there", 30, async || {
		let text = std::fs::read_to_string(&file)?;
		Ok(printed(&text, "GUILD_WORK_ITEM_ID").map(|_| text))
	})
	.await?;
	let setting = |name: &str| printed(&text, name).ok_or(format!("{name} is not printed"));
	let program = client(&setting("GUILD_URL")?, &setting("GUILD_RUNTIME_TOKEN")?);
	let (workspace, item) = (setting("GUILD_WORKSPACE_ID")?.try_into()?, setting("GUILD_WORK_ITEM_ID")?);
	let refused = program.get_work_item(&workspace, &item).await.expect_err("nobody was named");
	assert_eq!(refused.code(), Some(ErrorCode::NotFound));
	let agent = program.as_agent(&setting("GUILD_AGENT_ID")?.try_into()?);
	assert_eq!(agent.get_work_item(&workspace, &item).await?.status, Status::Queued);
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sample_is_a_company_of_agents_at_work() -> Outcome {
	let guild = Guild::with(1, vec![("GUILD_MOCK_SAMPLE", "true".into())]).await?;
	let person = client(&guild.url, "dev-person-sample");
	let (id, items) = until("the sample is complete", 30, async || {
		let Some(place) = person.get_my_workspaces().await?.workspaces.pop() else { return Ok(None) };
		let items = person.list_work_items(&place.id, &WorkItemQuery::default()).await?.items;
		Ok((items.len() == 6).then_some((place.id, items)))
	})
	.await?;

	let workspace = person.get_workspace(&id).await?;
	assert!(workspace.coordinator.is_some());
	// Someone listens for the company, and nobody yet for the agent that waits for the reader.
	let listens = |agent: &Agent| agent.last_seen_at.is_some() != (agent.name == "Sample agent");
	until("the company is there", 10, async || {
		let agents = person.list_agents(&id, &AgentQuery::default()).await?.items;
		Ok((agents.len() == 7 && agents.iter().all(listens)).then_some(()))
	})
	.await?;
	let departments = person.list_departments(&id, &Default::default()).await?.items;
	assert_eq!(departments.len(), 2);
	for Department { name, leader, members, .. } in &departments {
		assert!(matches!(leader, Some(Leader::Agent(_))), "{name}: {leader:?}");
		assert!(members.iter().all(|party| matches!(party, Party::Agent(_))), "{name}: {members:?}");
	}

	let root = items.iter().find(|item| item.title == "Launch the website").ok_or("no goal")?;
	let tree = person.get_work_tree(&id, root.id.as_str(), &Default::default()).await?;
	let status = |title: &str| tree.items.iter().find(|item| item.title == title).map(|item| item.status);
	assert_eq!(tree.items.len(), 5);
	assert_eq!(status("Launch the website"), Some(Status::Working));
	assert_eq!(status("Choose colors and type"), Some(Status::Completed));
	assert_eq!(status("Write the start page"), Some(Status::InReview));
	assert_eq!(status("Build the sign-up form"), Some(Status::Working));
	let test = items.iter().find(|item| item.title == "Test the sign-up form").ok_or("no test")?;
	assert_eq!((test.status, &test.holds[..]), (Status::Queued, &[Hold::Blocked][..]));
	let form = items.iter().find(|item| item.title == "Build the sign-up form").ok_or("no form")?;
	let asks =
		person.list_asks(&id, &AskQuery { work_item_id: Some(form.id.clone()), ..Default::default() }).await?.items;
	assert!(asks.iter().any(|ask| ask.state == AskState::Open && matches!(ask.body, AskBody::Question { .. })));
	guild.clean().await
}
