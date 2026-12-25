//! What someone sees who starts the mock with a sample.

mod support;

use guild_client::contract::{ask::*, common::*, lifecycle::Status, org::*, runtime::*, work::*};
use support::*;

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
