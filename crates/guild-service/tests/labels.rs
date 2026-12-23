//! Work is found by its labels, and the database does not show them.

mod support;

use base64::{Engine, engine::general_purpose::STANDARD};
use guild_client::{
	Client, Error,
	contract::{error::ErrorCode, lifecycle::Status, runtime::Delivery, work::*},
};
use hmac::{Hmac, KeyInit, Mac};
use mongodb::bson::{Bson, Document, doc};
use sha2::Sha256;
use support::*;

const NEWS: &str = "team:news";

async fn open(guild: &Guild) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, 1, 5).await
}

async fn labeled(office: &Office, labels: &[&str]) -> Outcome<WorkItem> {
	let labels = labels.iter().map(|&label| label.to_owned()).collect();
	let task = CreateWorkItem { labels, ..office.task(0) };
	Ok(office.person.create_work_item(&office.workspace.id, &task, &random()).await?)
}

fn by(label: &str) -> WorkItemQuery {
	WorkItemQuery { label: Some(label.into()), ..Default::default() }
}

async fn keys(who: &Client, office: &Office, query: &WorkItemQuery) -> Result<Vec<String>, Error> {
	let page = who.list_work_items(&office.workspace.id, query).await?;
	Ok(page.items.into_iter().map(|item| item.key).collect())
}

/// What stands in the search field for each stored work item.
async fn marks(guild: &Guild) -> Outcome<Vec<Bson>> {
	let mut found =
		guild.data().await?.collection::<Document>("work_items").find(doc! {}).sort(doc! { "_id": 1 }).await?;
	let mut marks = vec![];
	while found.advance().await? {
		marks.extend(found.deserialize_current()?.get_document("i")?.get("label").cloned());
	}
	Ok(marks)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_label_finds_exactly_its_work() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	assert_eq!(keys(person, &office, &by(NEWS)).await?, Vec::<String>::new(), "nothing has a label yet");
	let first = labeled(&office, &[NEWS, "urgent", NEWS]).await?;
	let second = labeled(&office, &["urgent"]).await?;
	let third = labeled(&office, &[NEWS]).await?;
	labeled(&office, &["Team:News", "team:new", "team", " team:news"]).await?;
	labeled(&office, &[]).await?;
	assert_eq!(keys(person, &office, &by(NEWS)).await?, [&*first.key, &third.key]);
	assert_eq!(keys(person, &office, &by("urgent")).await?, [&*first.key, &second.key]);

	// The other replica reads the key that the first one made.
	let there = client(&guild.replicas[1].url, "dev-person-alice");
	let page = WorkItemQuery { limit: Some(1), ..by(NEWS) };
	let one = there.list_work_items(id, &page).await?;
	assert_eq!(one.items[0].id, first.id);
	let two = there.list_work_items(id, &WorkItemQuery { cursor: one.next_cursor, ..page }).await?;
	assert_eq!((&two.items[0].id, two.next_cursor), (&third.id, None));

	person
		.close_work_item(id, &first.id, &Close { outcome: CloseAs::Canceled, reason: "Old".into() }, &random())
		.await?;
	let open = WorkItemQuery { status: Some(Status::Queued), ..by(NEWS) };
	assert_eq!(keys(person, &office, &open).await?, [&*third.key]);

	let now = person.get_work_item(id, second.id.as_str()).await?;
	let change = UpdateWorkItem { labels: Some(vec![NEWS.into()]), ..Default::default() };
	there.update_work_item(id, &second.id, now.revision, &change, &random()).await?;
	assert_eq!(keys(person, &office, &by("urgent")).await?, [&*first.key]);
	assert_eq!(keys(person, &office, &by(NEWS)).await?, [&*first.key, &second.key, &third.key]);

	// Only what the caller may see.
	let bob = client(&guild.url, "dev-person-bob");
	assert_eq!(keys(&bob, &office, &by(NEWS)).await.unwrap_err().code(), Some(ErrorCode::NotFound));
	for wrong in ["", &"x".repeat(51)] {
		assert_eq!(keys(person, &office, &by(wrong)).await.unwrap_err().code(), Some(ErrorCode::InvalidRequest));
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_database_does_not_show_labels() -> Outcome {
	let guild = Guild::start(1).await?;
	let offices = [open(&guild).await?, open(&guild).await?];
	for office in &offices {
		labeled(office, &[NEWS]).await?;
	}
	let marks = marks(&guild).await?;
	assert_eq!(marks.len(), 2);
	assert_ne!(marks[0], marks[1], "a reader sees that two workspaces use one label");
	for name in guild.data().await?.list_collection_names().await? {
		let mut found = guild.data().await?.collection::<Document>(&name).find(doc! {}).await?;
		while found.advance().await? {
			assert!(!format!("{:?}", found.deserialize_current()?).contains(NEWS), "{name} shows it");
		}
	}
	guild.clean().await
}

/// This is how the version before the filter stores it.
async fn store_as_before(guild: &Guild, item: &WorkItem) -> Outcome {
	let key = format!("{}/{}", item.workspace_id, item.id);
	guild.edit("work_items", &key, |doc| drop(doc.as_object_mut().unwrap().remove("label_marks"))).await?;
	let old = doc! { "$set": { "i.v": 3_i64 }, "$unset": { "i.label": "" } };
	guild.data().await?.collection::<Document>("work_items").update_one(doc! { "_id": key }, old).await?;
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn work_from_before_the_filter_is_found() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let first = labeled(&office, &[NEWS]).await?;
	let second = labeled(&office, &["other"]).await?;
	guild.replicas[0].kill().await;
	for item in [&first, &second] {
		store_as_before(&guild, item).await?;
	}
	guild.data().await?.collection::<Document>("label_keys").delete_many(doc! {}).await?;
	guild.add().await?;
	let office = Office { person: client(&guild.url, "dev-person-alice"), ..office };
	let find = async || match keys(&office.person, &office, &by(NEWS)).await {
		Err(error) if error.code() == Some(ErrorCode::Unavailable) => Ok(None),
		done => Ok(Some(done?)),
	};
	assert_eq!(until("the work is found", 20, find).await?, [&*first.key]);

	// A replica of the old version writes beside the new one. A list that lacks the work never comes.
	store_as_before(&guild, &first).await?;
	assert_eq!(until("the work is found again", 20, find).await?, [&*first.key]);
	guild.clean().await
}

/// Both replicas make a key for the labels in a transaction that fails after more than one work item used it.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_that_was_never_stored_marks_nothing() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let (first, second) = (labeled(&office, &[NEWS]).await?, labeled(&office, &[NEWS]).await?);
	guild.replicas.remove(0).kill().await;
	for item in [&first, &second] {
		store_as_before(&guild, item).await?;
	}
	let data = guild.data().await?;
	data.collection::<Document>("label_keys").delete_many(doc! {}).await?;

	let mut held = data.client().start_session().await?;
	held.start_transaction().await?;
	let last = format!("{}/{}", second.workspace_id, std::cmp::max(&first.id, &second.id));
	let items = data.collection::<Document>("work_items");
	let hold = items.update_one(doc! { "_id": last }, doc! { "$inc": { "held": 1 } }).session(&mut held);
	assert_eq!(hold.await?.matched_count, 1);
	let runtimes = data.collection::<Document>("runtimes");
	for _ in 0..2 {
		// A replica comes to the runtimes right after it tried the work items.
		runtimes.update_many(doc! {}, doc! { "$set": { "i.v": 1_i64 } }).await?;
		guild.add().await?;
		let tried = async || Ok((runtimes.count_documents(doc! { "i.v": 1_i64 }).await? == 0).then_some(()));
		until("the replica has tried", 20, tried).await?;
	}
	assert_eq!(marks(&guild).await?, Vec::<Bson>::new(), "no batch went through");
	held.abort_transaction().await?;

	for replica in &guild.replicas {
		let person = client(&replica.url, "dev-person-alice");
		let find = async || match keys(&person, &office, &by(NEWS)).await {
			Err(error) if error.code() == Some(ErrorCode::Unavailable) => Ok(None),
			done => Ok(Some(done?)),
		};
		let mut found = until("this replica finds the work", 60, find).await?;
		found.sort();
		assert_eq!(found, [&*first.key, &*second.key]);
	}
	let stored = guild.all("label_keys").await?;
	assert_eq!(stored.len(), 1);
	let mut mac = Hmac::<Sha256>::new_from_slice(&STANDARD.decode(stored[0]["key"].as_str().unwrap())?)?;
	mac.update(format!("{}/{NEWS}", office.workspace.id).as_bytes());
	let mark = STANDARD.encode(mac.finalize().into_bytes());
	for found in marks(&guild).await? {
		assert_eq!(found, Bson::from(mark.clone()), "a mark is not made with the stored key");
	}
	guild.clean().await
}
