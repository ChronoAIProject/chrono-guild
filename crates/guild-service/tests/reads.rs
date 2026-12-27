//! What a caller can look up, and what the service writes to its log.

mod support;

use guild_client::contract::{ask::*, common::*, error::ErrorCode, runtime::*};
use mongodb::bson::{Document, doc};
use serde_json::Value;
use support::{nyxid::NyxId, *};

#[tokio::test(flavor = "multi_thread")]
async fn everyone_sees_a_public_runtime_but_not_where_it_listens() -> Outcome {
	let guild = Guild::start(1).await?;
	let (alice, bob) = (client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-person-bob"));
	let url = "https://hooks.example.com/secret-path?key=1";
	let wanted = |visibility| CreateRuntime {
		name: "Test".into(),
		principal: Some("svc".into()),
		visibility: Some(visibility),
		delivery: Delivery::Push { url: url.into(), max_batch: None },
		external_id: None,
	};
	let public = alice.create_runtime(&wanted(RuntimeVisibility::Public), &random()).await?.runtime;
	let private = alice.create_runtime(&wanted(RuntimeVisibility::Private), &random()).await?.runtime;
	for insider in [&alice, &client(&guild.url, "dev-service-svc")] {
		assert_eq!(insider.list_runtimes(&Default::default()).await?.items, [public.clone(), private.clone()]);
		assert_eq!(insider.get_runtime(&public.id).await?, public);
		assert_eq!(insider.get_me().await?.runtimes, [public.id.clone(), private.id.clone()]);
	}
	let delivery = Delivery::Push { url: "https://hooks.example.com".into(), max_batch: None };
	let seen = Runtime { delivery, ..public.clone() };
	assert_eq!(bob.list_runtimes(&Default::default()).await?.items, std::slice::from_ref(&seen));
	assert_eq!(bob.get_runtime(&public.id).await?, seen);
	assert_eq!(bob.get_runtime(&private.id).await.unwrap_err().code(), Some(ErrorCode::NotFound));
	assert_eq!(bob.get_me().await?.runtimes, []);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn documents_of_an_older_version_are_found_after_an_upgrade() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 1).await?;
	let person = client(&guild.url, "dev-person-alice");
	let before = person.get_me().await?;
	assert_eq!((before.memberships.len(), before.runtimes.len()), (1, 1));
	let item = office.assign(0).await?;
	let creator = before.memberships[0].member_id.to_string();
	let wanted = CreateAsk {
		to: Party::Agent(office.agents[0].id.clone()),
		text: "Why?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let ask = person.create_ask(&office.workspace.id, &item.id, &wanted, &random()).await?;
	let query = guild_client::contract::work::WorkItemQuery { involves_id: Some(creator), ..Default::default() };
	// This is how the version before these fields stored them.
	let data = guild.data().await?;
	for (kind, field) in
		[("members", "i.subject"), ("runtimes", "i.for"), ("work_items", "i.involved"), ("asks", "i.workspace")]
	{
		let old = doc! { "$unset": { field: "", "i.v": "" } };
		data.collection::<Document>(kind).update_many(doc! {}, old).await?;
	}
	guild.add().await?;
	until("the new replica brings them up to date", 10, async || Ok((person.get_me().await? == before).then_some(())))
		.await?;
	assert_eq!(person.get_runtime(&office.runtime_id).await?.id, office.runtime_id);
	until("the creator finds the work", 10, async || {
		let found = person.list_work_items(&office.workspace.id, &query).await?.items;
		Ok((found.len() == 1 && found[0].id == item.id).then_some(()))
	})
	.await?;
	until("the ask is listed", 10, async || {
		let asks = person.list_asks(&office.workspace.id, &AskQuery::default()).await?.items;
		Ok((asks == std::slice::from_ref(&ask)).then_some(()))
	})
	.await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn log_lines_have_their_text_at_the_top_and_leave_out_health_checks() -> Outcome {
	let nyxid = NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	guild.settings.push(("GUILD_LOG", "info".into()));
	guild.add().await?;
	let anyone = client(&guild.url, "");
	anyone.get_health().await?;
	anyone.get_readiness().await?;
	client(&guild.url, &nyxid.person("alice")).get_me().await?;
	until("the request is in the log", 5, async || Ok((guild.logged("getMe") > 0).then_some(()))).await?;
	let lines: Vec<Value> = guild.log().iter().map(|line| serde_json::from_str(line)).collect::<Result<_, _>>()?;
	assert!(lines.iter().all(|line| line["message"].is_string() && line.get("fields").is_none()), "{lines:?}");
	let of = |operation: &str| lines.iter().filter(|line| line["operation"] == operation).collect::<Vec<_>>();
	assert_eq!((of("getMe").len(), &of("getMe")[0]["status"]), (1, &Value::from(200)));
	// Only checks that failed, from before it was ready.
	let checks = [of("getHealth"), of("getReadiness")].concat();
	assert!(checks.iter().all(|line| line["status"].as_u64() >= Some(400)), "{checks:?}");
	guild.clean().await
}
