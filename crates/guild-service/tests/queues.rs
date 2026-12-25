//! A queue that is too long to look at in one transaction.

mod support;

use guild_client::{
	Held,
	contract::{common::*, erasure::*, error::ErrorCode, lifecycle::*, runtime::*, work::*},
};
use mongodb::bson::{Document, doc};
use support::*;

const MANY: usize = 260;

struct Setup {
	guild: Guild,
	office: Office,
	queue: Vec<WorkItem>,
}

impl Setup {
	/// One agent that takes one work item at a time, with a long queue.
	async fn new() -> Outcome<Self> {
		let guild = Guild::start(1).await?;
		let people = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
		let office = Office::open_as(people, Delivery::Stream, 1, 1).await?;
		let mut queue = vec![];
		while queue.len() < MANY {
			for made in futures_util::future::join_all((0..20).map(|_| office.assign(0))).await {
				queue.push(made?);
			}
		}
		Ok(Self { guild, office, queue })
	}

	async fn count(&self, what: impl Fn(&WorkItem) -> bool) -> Outcome<usize> {
		let items = self.guild.all("work_items").await?;
		let items = items.into_iter().map(|doc| serde_json::from_value::<WorkItem>(doc["item"].clone()));
		Ok(items.collect::<Result<Vec<_>, _>>()?.iter().filter(|item| what(item)).count())
	}

	async fn reach(&self, what: &str, wanted: usize, fits: impl Fn(&WorkItem) -> bool) -> Outcome {
		until(what, 60, async || Ok((self.count(&fits).await? == wanted).then_some(()))).await
	}
}

fn offered(item: &WorkItem) -> bool {
	item.status == Status::Queued && item.holds.is_empty()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_agent_gets_nothing_more_from_a_long_queue() -> Outcome {
	let setup = Setup::new().await?;
	let (id, worker) = (&setup.office.workspace.id, setup.office.worker(0));
	let held = Held::from(&worker.claim_work_item(id, &setup.queue[0].id, &claim(None), &random()).await?);
	// Most of the queue still looks as if it were on offer.
	for item in setup.queue.iter().rev().take(20) {
		let refused = worker.claim_work_item(id, &item.id, &claim(None), &random()).await.unwrap_err();
		assert_eq!(refused.code(), Some(ErrorCode::NotClaimable));
	}
	assert_eq!(
		setup.office.person.get_agent(id, &setup.office.agents[0].id, &Default::default()).await?.active_runs,
		1
	);
	setup.reach("the queue waits for the agent", MANY - 1, |item| item.holds == [Hold::Capacity]).await?;

	let release = serde_json::from_value(serde_json::json!({ "reason": "Later", "counts": false }))?;
	worker.release_run(&held, &release, &random()).await?;
	setup.reach("the queue is on offer again", MANY, offered).await?;
	assert!(setup.guild.all("queues").await?.is_empty());
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_queue_does_not_keep_a_runtime_connected() -> Outcome {
	let setup = Setup::new().await?;
	let (office, worker) = (&setup.office, setup.office.worker(0));
	let id = &office.workspace.id;
	worker.claim_work_item(id, &setup.queue[MANY - 1].id, &claim(None), &random()).await?;
	office.person.remove_connection(id, &office.runtime_id).await?;
	let refused = worker.claim_work_item(id, &setup.queue[MANY - 2].id, &claim(None), &random()).await;
	assert_eq!(refused.unwrap_err().code(), Some(ErrorCode::NotFound));
	let running = office.person.get_work_item(id, setup.queue[MANY - 1].id.as_str()).await?;
	assert_eq!((running.run_id, running.assignee), (None, None), "what runs comes first");
	setup.reach("nobody has the work", MANY, |item| item.assignee.is_none() && item.status == Status::Waiting).await?;
	assert!(setup.guild.all("queues").await?.is_empty());
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_comes_back_keeps_what_was_not_taken_away_yet() -> Outcome {
	let setup = Setup::new().await?;
	let office = &setup.office;
	let (id, agent) = (&office.workspace.id, &office.agents[0]);
	let put = async |state| {
		let wanted = serde_json::json!({ "name": agent.name, "state": state,
			"owner": { "type": "person", "id": "alice" }, "max_concurrent_runs": 1 });
		office.runtime.put_agent(id, &office.runtime_id, &agent.external_id, &serde_json::from_value(wanted)?).await?;
		Outcome::Ok(())
	};
	put(AgentState::Archived).await?;
	put(AgentState::Active).await?;
	until("the queue is done", 60, async || Ok(setup.guild.all("queues").await?.is_empty().then_some(()))).await?;
	let kept = setup.count(|item| item.assignee == Some(Assignee::Agent(agent.id.clone()))).await?;
	assert!(kept <= MANY - 100, "{kept}");
	assert_eq!(setup.count(offered).await?, kept);
	assert_eq!(setup.count(|item| item.status == Status::Waiting).await?, MANY - kept);
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rest_of_a_queue_goes_with_its_workspace() -> Outcome {
	let setup = Setup::new().await?;
	let (guild, id) = (&setup.guild, &setup.office.workspace.id);
	let queues = guild.data().await?.collection::<Document>("queues");
	setup.office.worker(0).claim_work_item(id, &setup.queue[0].id, &claim(None), &random()).await?;
	let rest = queues.find_one(doc! {}).await?.ok_or("the queue was done too soon")?;
	let whole = CreateErasure {
		workspace_id: id.clone(),
		member: "alice".into(),
		erase_text: false,
		erase_workspace: true,
		new_owner: None,
	};
	let root = client(&guild.url, "dev-person-root");
	let erasure = root.create_erasure(&whole, &random()).await?;
	until("the workspace is gone", 30, async || Ok(guild.all("workspaces").await?.is_empty().then_some(()))).await?;
	// As a request does that began before the erasure and ends after it.
	queues.replace_one(doc! { "_id": rest.get_str("_id")? }, &rest).upsert(true).await?;
	until("the erasure is done", 200, async || {
		Ok((root.get_erasure(&erasure.id).await?.state == ErasureState::Done).then_some(()))
	})
	.await?;
	assert!(guild.all("queues").await?.is_empty());
	setup.guild.clean().await
}
