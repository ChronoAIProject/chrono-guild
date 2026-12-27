//! NyxID tells Guild to forget what it remembers.

use std::time::Duration;

use guild_contract::{
	error::ErrorCode,
	identity::{ClearIdentity, Subject},
};
use nyxid_client::{
	Secret,
	events::{self, Change, EventError},
};

use crate::{
	app::Shared,
	background::{in_time, report},
	cx::{Cx, Reply},
	docs::{ClearDoc, SessionDoc},
	erasure::is_known,
	fault::{Fault, refuse},
	org::forbidden,
	store::{Doc, Query},
};

pub async fn receive_identity_event(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let refused = || refuse(ErrorCode::SignatureInvalid, "The signature or timestamp did not verify.");
	let secret = Secret::new(cx.app.identity_secret.as_deref().ok_or_else(refused)?);
	let event = events::read(&secret, &cx.call().headers, &cx.call().body).map_err(|error| match error {
		EventError::Signature => refused(),
		EventError::Malformed => Fault::field(
			"",
			"is not an event of NyxID. `event_id` must equal `X-NyxID-Delivery-Id`, and `data` must have the ids that \
			 this `event_type` needs",
		),
	})?;
	if event.id.len() > 128 {
		return Err(Fault::field("event_id", "is 1 to 128 characters"));
	}
	let (mut signed_out, mut ended_key) = (None, None);
	let clear = match event.change {
		// This is one browser or app at NyxID, and the session here is another one.
		Change::SessionRevoked { user }
		| Change::ConsentRevoked { user, .. }
		| Change::MembershipChanged { user, .. } => ClearIdentity::User(Subject(user)),
		Change::AgentKeyEnded { user, key } => {
			ended_key = Some(key);
			ClearIdentity::User(Subject(user))
		}
		// An access token counts until its end also after this, so the sessions must end here.
		Change::TokensRevoked { user } | Change::UserDisabled { user } => {
			signed_out = Some(user.clone());
			ClearIdentity::User(Subject(user))
		}
		Change::OrganizationDeleted { organization } => ClearIdentity::Organization(Subject(organization)),
		Change::SigningKeysChanged => ClearIdentity::Everything,
		// Nobody knows what it is about, so nothing that Guild remembers is safe from it.
		_ => {
			metrics::counter!("guild_identity_events_unknown_total").increment(1);
			tracing::warn!(
				"NyxID sent an event of a kind that this version does not know, so Guild forgets everything"
			);
			ClearIdentity::Everything
		}
	};
	// Also when the database is away. Then NyxID hears of an error and sends the event again.
	if let Some(nyxid) = cx.app.identity.nyxid() {
		forget(nyxid, &clear).await;
	}
	if order(cx, format!("event/{}", event.id), clear, ended_key).await?
		&& let Some(subject) = signed_out
	{
		// Only the first time. When NyxID sends the event again, the person may have signed in since.
		for doc in cx.tx.find::<SessionDoc>(Query::default().is("subject", subject.as_str())).await? {
			cx.tx.delete::<SessionDoc>(&doc.key);
		}
	}
	Ok(Reply::empty())
}

pub async fn clear_identity(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	if !cx.call().caller.operator {
		return Err(forbidden("Only a platform administrator can do this."));
	}
	let clear = cx.body()?;
	cx.target = match &clear {
		ClearIdentity::User(Subject(person)) => is_known(cx, person).await?.then(|| person.clone()),
		ClearIdentity::Organization(Subject(id)) => Some(id.clone()),
		ClearIdentity::Everything => Some("everything".into()),
	};
	let key = format!("operator/{}", cx.call().request_id);
	order(cx, key, clear, None).await?;
	Ok(Reply::empty())
}

/// Returns false if this was ordered before.
async fn order(cx: &mut Cx<'_>, key: String, clear: ClearIdentity, ended_key: Option<String>) -> Result<bool, Fault> {
	let new = cx.tx.get::<ClearDoc>(&key).await?.is_none();
	if new {
		cx.tx.put(&ClearDoc { key, clear, received_ms: cx.now_ms(), done: false, ended_key }).await?;
	}
	Ok(new)
}

const LOOK: Duration = Duration::from_secs(1);
/// Keys end after 60 seconds by themselves. The rest is for clocks that differ and looks that fail.
const RECENT_MS: i64 = 90_000;
const AT_ONCE: usize = 100;

/// Does every clear that is not finished, whichever replica stored it. All replicas do this, so one that
/// lost only its own way to Valkey holds up nobody.
pub async fn watch_clears(app: Shared) {
	let Some(nyxid) = app.identity.nyxid() else { return };
	let mut draining = app.draining.subscribe();
	let mut tick = tokio::time::interval(LOOK);
	tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
	let mut seen = std::collections::BTreeSet::new();
	loop {
		tokio::select! {
			_ = tick.tick() => {}
			() = async { let _ = draining.wait_for(|on| *on).await; } => return,
		}
		if app.keys.waits_for().is_some() {
			continue;
		}
		report("clear sign-in data", in_time(clears(&app, nyxid, &mut seen)).await);
	}
}

async fn clears(
	app: &Shared,
	nyxid: &crate::nyxid::NyxId,
	seen: &mut std::collections::BTreeSet<String>,
) -> Result<(), Fault> {
	let mut look = app.store.look().await?;
	let now = jiff::Timestamp::now().as_millisecond();
	let recent = look.find::<ClearDoc>(Query::default().at_most("recent", RECENT_MS - now)).await?;
	// Keys are in the memory of each replica. While Valkey is down, only this tells it to drop them.
	let keys: std::collections::BTreeSet<String> = recent.into_iter().map(|doc| doc.key).collect();
	if !keys.is_subset(seen) {
		nyxid.forget();
	}
	*seen = keys;
	if look.keys(ClearDoc::NAME, &Query::default().is("unfinished", 1).limit(1)).await?.is_empty() {
		return Ok(());
	}
	while clear_some(app, nyxid).await? {}
	Ok(())
}

/// Clears Valkey. Returns false if it must be tried again.
async fn forget(nyxid: &crate::nyxid::NyxId, clear: &ClearIdentity) -> bool {
	match clear {
		ClearIdentity::User(user) => nyxid.clear(Some(&user.0)).await,
		ClearIdentity::Organization(id) => nyxid.memberships.clear(&id.0).await,
		ClearIdentity::Everything => nyxid.clear(None).await,
	}
}

/// Returns false if it must be tried again.
async fn carry_out(app: &Shared, nyxid: &crate::nyxid::NyxId, doc: &ClearDoc) -> bool {
	let forgotten = forget(nyxid, &doc.clear).await;
	let (ClearIdentity::User(user), Some(key)) = (&doc.clear, &doc.ended_key) else { return forgotten };
	let told = crate::key_uses::ended(app, &user.0, key, doc.received_ms).await;
	let is_told = told.is_ok();
	report("states of agent keys", told);
	forgotten && is_told
}

/// Many at once, so that one behind a burst does not wait for the others. Returns whether there may be more.
async fn clear_some(app: &Shared, nyxid: &crate::nyxid::NyxId) -> Result<bool, Fault> {
	let mut cx = Cx::begin(app, None).await?;
	let mut unfinished = cx.tx.find::<ClearDoc>(Query::default().is("unfinished", 1).limit(AT_ONCE)).await?;
	let cleared = unfinished.iter().map(|doc| carry_out(app, nyxid, doc));
	let cleared = futures_util::future::join_all(cleared).await;
	let more = unfinished.len() == AT_ONCE && cleared.iter().all(|done| *done);
	for (doc, _) in unfinished.iter_mut().zip(cleared).filter(|(_, done)| *done) {
		let waited = Duration::from_millis(cx.now_ms().abs_diff(doc.received_ms));
		metrics::histogram!("guild_identity_clear_seconds").record(waited);
		doc.done = true;
		cx.tx.put(doc).await?;
	}
	// If another replica was faster, the next look finds what is left.
	cx.commit().await?;
	Ok(more)
}
