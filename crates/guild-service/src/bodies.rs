//! Seals what was stored before this deployment sealed whole documents, or under a key that another
//! provider made. Documents that are written meanwhile are sealed as they are written.

use std::time::Duration;

use guild_contract::{common::Timestamp, ids::WorkspaceId, inbox::*};

use crate::{
	app::Shared,
	background::in_time,
	docs::{AuditDoc, SealingDoc, each_sealed_kind},
	fault::Fault,
	keys::Keys,
	store::{Doc, Store},
	vault::new_id,
};

const LOOK_AT: usize = 1000;
const AT_ONCE: usize = 25;
const TRIES: u32 = 10;
/// Requests go first.
const BREATH: Duration = Duration::from_millis(5);
/// A transaction that began before every replica sealed has ended by then. The database ends it after 60
/// seconds, and clocks can differ a little.
const MARGIN_MS: i64 = 90_000;

/// Opens one stored document for `by`, who helps someone. The workspace can see that in its audit list.
pub async fn show(store: &Store, keys: &Keys, kind: &str, key: &str, by: &str) -> Result<String, String> {
	keys.load(store).await?;
	let text = async {
		let mut tx = store.begin().await?;
		let Some(text) = tx.text(kind, key).await? else { return Ok(None) };
		let now = jiff::Timestamp::now();
		let record = AuditRecord {
			id: new_id(now),
			at: Timestamp(now),
			actor: None,
			subject: by.to_owned(),
			operation: "guild show".to_owned(),
			target: format!("{kind}/{key}"),
			request_id: String::new(),
			outcome: AuditOutcome::Allowed,
			fields: vec![],
			moved: None,
		};
		let workspace_id = key.split('/').next().and_then(|id| WorkspaceId::try_from(id.to_owned()).ok());
		tx.put(&AuditDoc { workspace_id, record }).await?;
		tx.commit().await?;
		Ok(Some(text))
	};
	let text = text.await.map_err(|_: Fault| "the document cannot be opened, or the database does not answer")?;
	Ok(text.ok_or("there is no such document")?)
}

pub trait EachKind {
	fn kind<D: Doc>(&self) -> impl Future<Output = Result<(), Fault>> + Send;
}

struct Pass<'a> {
	app: &'a Shared,
	/// The data keys that the current provider made.
	keys: Vec<String>,
	found: std::sync::atomic::AtomicU64,
}

/// Returns whether every document is sealed under a key of `provider`. `since_ms` is when all replicas
/// began to seal with one.
pub async fn seal_all(app: &Shared, provider: &str, keys: Vec<String>, since_ms: i64) -> Result<bool, Fault> {
	let began = jiff::Timestamp::now().as_millisecond();
	let Some(state) = read(app).await? else { return Ok(false) };
	if state.complete_for.as_deref() == Some(provider) {
		return Ok(true);
	}
	let pass = Pass { app, keys, found: Default::default() };
	each_sealed_kind(&pass).await?;
	let found = pass.found.into_inner();
	if found > 0 {
		tracing::info!(count = found, "sealed stored documents");
	}
	// Before the first look that found nothing, some were stored as they are.
	let since_ms = if state.complete_for.is_none() { since_ms.max(state.starts_ms) } else { since_ms };
	if found > 0 || began < since_ms + MARGIN_MS {
		return Ok(false);
	}
	let mut tx = app.store.begin().await?;
	tx.put(&SealingDoc { complete_for: Some(provider.to_owned()), ..state }).await?;
	tx.commit().await?;
	tracing::info!("every stored document is sealed with the current key");
	Ok(true)
}

async fn read(app: &Shared) -> Result<Option<SealingDoc>, Fault> {
	in_time(async { app.store.begin().await?.get(SealingDoc::KEY).await }).await
}

impl EachKind for Pass<'_> {
	async fn kind<D: Doc>(&self) -> Result<(), Fault> {
		let mut after: Option<String> = None;
		loop {
			let look = async {
				let mut tx = self.app.store.begin().await?;
				tx.sealed_otherwise(D::NAME, &self.keys, after.as_deref(), LOOK_AT).await
			};
			let (others, last) = in_time(look).await?;
			for few in others.chunks(AT_ONCE) {
				again::<D>(self.app, few).await?;
				self.found.fetch_add(few.len() as u64, std::sync::atomic::Ordering::Relaxed);
				tokio::time::sleep(BREATH).await;
			}
			let Some(last) = last else { return Ok(()) };
			after = Some(last);
		}
	}
}

/// Writes a few documents as they are, which seals them. Someone may change one meanwhile.
async fn again<D: Doc>(app: &Shared, keys: &[String]) -> Result<(), Fault> {
	let mut tries = 1;
	loop {
		match in_time(once::<D>(app, keys)).await {
			Err(Fault::Conflict) if tries < TRIES => tries += 1,
			done => return done,
		}
		tokio::time::sleep(BREATH * tries).await;
	}
}

async fn once<D: Doc>(app: &Shared, keys: &[String]) -> Result<(), Fault> {
	let mut tx = app.store.begin().await?;
	for key in keys {
		match tx.get::<D>(key).await {
			Ok(Some(doc)) => tx.put(&doc).await?,
			Ok(None) => {}
			// It stays as it is and is found again by the next look.
			Err(Fault::Internal(_)) => tracing::error!(kind = D::NAME, record = key, "a document cannot be read"),
			Err(fault) => return Err(fault),
		}
	}
	tx.commit().await
}
