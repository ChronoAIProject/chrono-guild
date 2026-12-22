//! The database changes its primary while work goes on.

mod support;

use std::{sync::Arc, time::Duration};

use mongodb::bson::doc;
use support::*;
use tokio::task::JoinSet;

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
