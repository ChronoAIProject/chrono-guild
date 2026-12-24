//! Documents that an older version stored lack the search fields that came later. While a new version
//! rolls out, replicas of the old one still write such documents, so this never stops looking.

use std::time::Duration;

use crate::{
	app::Shared,
	background::{in_time, report},
	docs::*,
	events::{about, work_item},
	fault::Fault,
	labels::mark_labels,
	store::{Doc, Query},
};

const LOOK: Duration = Duration::from_secs(15);
const AT_ONCE: usize = 100;

pub async fn watch_old_documents(app: Shared) {
	let mut draining = app.draining.subscribe();
	let mut tick = tokio::time::interval(LOOK);
	loop {
		tokio::select! {
			_ = tick.tick() => {}
			() = async { let _ = draining.wait_for(|on| *on).await; } => return,
		}
		if app.keys.waits_for().is_some() {
			tick.reset_after(std::time::Duration::from_secs(1));
			continue;
		}
		report("search fields of workspaces", all::<WorkspaceDoc>(&app, WORKSPACES_VERSION).await);
		report("search fields of members", all::<MemberDoc>(&app, MEMBERS_VERSION).await);
		report("search fields of agents", all::<AgentDoc>(&app, AGENTS_VERSION).await);
		report("search fields of departments", all::<DepartmentDoc>(&app, DEPARTMENTS_VERSION).await);
		report("search fields of projects", all::<ProjectDoc>(&app, PROJECTS_VERSION).await);
		report("search fields of work items", all_items(&app).await);
		report("search fields of asks", all::<AskDoc>(&app, ASKS_VERSION).await);
		report("search fields of runtimes", all::<RuntimeDoc>(&app, RUNTIMES_VERSION).await);
		report("search fields of events", all_events(&app).await);
	}
}

/// Most often there is none, and then no transaction has to begin.
async fn has_old<D: Doc>(app: &Shared, version: i64) -> Result<bool, Fault> {
	let old = Query::default().before(INDEX_VERSION, version).limit(1);
	Ok(!app.store.look().await?.keys(D::NAME, &old).await?.is_empty())
}

async fn all_items(app: &Shared) -> Result<(), Fault> {
	while in_time(some_items(app)).await? == AT_ONCE {}
	Ok(())
}

async fn some_items(app: &Shared) -> Result<usize, Fault> {
	if !has_old::<ItemDoc>(app, ITEMS_VERSION).await? {
		return Ok(0);
	}
	let mut tx = app.store.begin().await?;
	let mut old: Vec<ItemDoc> = tx.find(Query::default().before(INDEX_VERSION, ITEMS_VERSION).limit(AT_ONCE)).await?;
	for doc in &mut old {
		mark_labels(&mut tx, doc).await?;
		tx.put(doc).await?;
	}
	if !old.is_empty() {
		tx.commit().await?;
		tracing::info!(kind = ItemDoc::NAME, count = old.len(), "brought search fields up to date");
	}
	Ok(old.len())
}

async fn all_events(app: &Shared) -> Result<(), Fault> {
	while in_time(some_events(app)).await? == AT_ONCE {}
	Ok(())
}

async fn some_events(app: &Shared) -> Result<usize, Fault> {
	if !has_old::<EventDoc>(app, EVENTS_VERSION).await? {
		return Ok(0);
	}
	let mut tx = app.store.begin().await?;
	let old: Vec<EventDoc> = tx.find(Query::default().before(INDEX_VERSION, EVENTS_VERSION).limit(AT_ONCE)).await?;
	// All at once, so that the look at each event finds them read.
	let items = old.iter().filter_map(|doc| Some(within(&doc.event.workspaceid, work_item(&doc.event.body)?)));
	tx.load::<ItemDoc>(items).await?;
	for mut doc in old.iter().cloned() {
		doc.about = Some(about(&mut tx, &doc.event).await?);
		tx.put(&doc).await?;
	}
	if !old.is_empty() {
		tx.commit().await?;
		tracing::info!(kind = EventDoc::NAME, count = old.len(), "brought search fields up to date");
	}
	Ok(old.len())
}

async fn all<D: Doc>(app: &Shared, version: i64) -> Result<(), Fault> {
	while in_time(some::<D>(app, version)).await? == AT_ONCE {}
	Ok(())
}

/// Writes each document as it is, which computes its search fields again. If someone changes one
/// meanwhile, the commit fails and the next look finds what is left.
async fn some<D: Doc>(app: &Shared, version: i64) -> Result<usize, Fault> {
	if !has_old::<D>(app, version).await? {
		return Ok(0);
	}
	let mut tx = app.store.begin().await?;
	let old: Vec<D> = tx.find(Query::default().before(INDEX_VERSION, version).limit(AT_ONCE)).await?;
	for doc in &old {
		tx.put(doc).await?;
	}
	if !old.is_empty() {
		tx.commit().await?;
		tracing::info!(kind = D::NAME, count = old.len(), "brought search fields up to date");
	}
	Ok(old.len())
}
