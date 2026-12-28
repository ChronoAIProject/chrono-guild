//! The database changes its primary while work goes on.

mod support;

use std::{sync::Arc, time::Duration};

use guild_client::contract::{common::WorkspaceLimits, org::*};
use mongodb::{
	bson::{Document, doc},
	options::{CollectionOptions, WriteConcern},
};
use serde_json::Value;
use support::*;
use tokio::{task::JoinSet, time::Instant};

#[tokio::test(flavor = "multi_thread")]
async fn a_new_primary_during_work_loses_and_doubles_nothing() -> Outcome {
	let mongo = OwnMongo::start().await?;
	let guild = Guild::with(2, vec![("GUILD_MONGODB_URL", mongo.url.clone())]).await?;
	let receiver = Receiver::start().await?;
	let office = Arc::new(Office::open(&guild, &receiver, 1, 5).await?);
	let mut people = JoinSet::new();
	for _ in 0..4 {
		let office = office.clone();
		people.spawn(async move {
			for _ in 0..25 {
				let (task, key) = (office.task(0), random());
				let ends = tokio::time::Instant::now() + Duration::from_secs(40);
				loop {
					match office.person.create_work_item(&office.workspace.id, &task, &key).await {
						Ok(_) => break,
						Err(error) if error.repeat().is_some() && tokio::time::Instant::now() < ends => {
							tokio::time::sleep(Duration::from_millis(100)).await;
						}
						Err(error) => return Err(error.into()),
					}
				}
				tokio::time::sleep(Duration::from_millis(50)).await;
			}
			Outcome::Ok(())
		});
	}
	tokio::time::sleep(Duration::from_millis(300)).await;
	let primary = async || {
		let hello = mongo.admin().await?.run_command(doc! { "hello": 1 }).await?;
		Outcome::Ok(hello.get_str("primary")?.to_owned())
	};
	let first = primary().await?;
	mongo.admin().await?.run_command(doc! { "replSetStepDown": 60 }).await?;
	assert!(!people.is_empty(), "the work was over before the change");
	people.join_all().await.into_iter().collect::<Result<Vec<()>, _>>()?;
	assert_eq!(guild.all("work_items").await?.len(), 100);
	assert_ne!(primary().await?, first);
	settled(&guild, &office).await?;
	check_records(&guild).await?;
	guild.clean().await
}

/// How often a replica looks for new data keys.
const LOOK: Duration = Duration::from_secs(15);

/// For a moment the primary can have a data key that no other member has. If it is lost then, the key is gone,
/// and so is all that was sealed with it.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_sealed_with_a_data_key_that_the_database_lost() -> Outcome {
	let mongo = OwnMongo::start().await?;
	let admin = mongo.admin().await?;
	let set = admin.run_command(doc! { "replSetGetConfig": 1 }).await?;
	let mut set = set.get_document("config")?.clone();
	set.insert("version", set.get_i32("version")? + 1);
	// The primary stays one for a while when it loses the others.
	set.get_document_mut("settings")?.insert("electionTimeoutMillis", 90_000);
	admin.run_command(doc! { "replSetReconfig": set }).await?;

	let mut guild = Guild::with(1, vec![("GUILD_MONGODB_URL", mongo.url.clone())]).await?;
	let keys = guild.data().await?.collection::<Document>("data_keys");
	// Guild makes a second key, and the test takes it away again. The next replica never knew it.
	guild.edit("data_keys", "000001", |key| key["created_ms"] = 1.into()).await?;
	let second = until("a second data key", 40, async || Ok(keys.find_one(doc! { "_id": "000002" }).await?));
	let mut second = second.await?;
	let now = jiff::Timestamp::now().as_millisecond();
	guild.edit("data_keys", "000001", |key| key["created_ms"] = now.into()).await?;
	keys.delete_one(doc! { "_id": "000002" }).await?;
	guild.replicas[0].kill().await;
	guild.add().await?;
	let ready = Instant::now();

	let (first, others) = mongo.members().await?;
	for other in &others {
		mongo.kill(other).await?;
	}
	let mut body: Value = serde_json::from_str(second.get_str("b")?)?;
	body["starts_ms"] = 1.into();
	second.insert("b", body.to_string());
	let here = CollectionOptions::builder().write_concern(WriteConcern::nodes(1)).build();
	keys.client().database(&guild.database).collection_with_options("data_keys", here).insert_one(second).await?;
	// It looks at least once, and has just looked when the primary is lost.
	let looks = ready.elapsed().as_secs() / LOOK.as_secs() + 1;
	tokio::time::sleep_until(ready + LOOK * looks as u32 + Duration::from_secs(4)).await;
	mongo.kill(&first).await?;
	for other in &others {
		mongo.start_again(other).await?;
	}
	let next = mongodb::Client::with_uri_str(format!("mongodb://{}/?directConnection=true", others[0])).await?;
	let steps_up = async || Ok(next.database("admin").run_command(doc! { "replSetStepUp": 1 }).await.ok());
	until("there is a new primary", 40, steps_up).await?;

	let wanted = CreateWorkspace {
		organization_access: None,
		questions_to_people: None,
		owner: Owner::Person("alice".into()),
		name: "After".into(),
		key_prefix: "AFTER".into(),
		spend_unit: None,
		limits: WorkspaceLimits::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let key = random();
	let create = async |replica: usize| {
		let person = client(&guild.replicas[replica].url, "dev-person-alice");
		until("the database takes a workspace", 40, async || match person.create_workspace(&wanted, &key).await {
			Ok(made) => Ok(Some(made)),
			Err(error) if error.repeat().is_some() => Ok(None),
			Err(error) => Err(error.into()),
		})
		.await
	};
	let made = create(1).await?;
	assert!(keys.find_one(doc! { "_id": "000002" }).await?.is_none(), "the others have the key");
	guild.add().await?;
	let read = client(&guild.replicas[2].url, "dev-person-alice").get_workspace(&made.id).await?;
	assert_eq!(read.name, made.name);
	guild.clean().await
}
