//! NyxID tells Guild to forget what it remembers.

use std::time::Duration;

use guild_contract::{
	error::ErrorCode,
	identity::{ClearIdentity, IdentityChange, IdentityEvent},
	signing::TOLERANCE_SECONDS,
};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::{
	app::Shared,
	background::{in_time, report},
	cx::{Cx, Reply},
	docs::ClearDoc,
	fault::{Fault, refuse},
	org::forbidden,
	store::Query,
};

pub async fn receive_identity_event(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let refused = || refuse(ErrorCode::SignatureInvalid, "The signature or timestamp did not verify.");
	let secret = cx.app.identity_secret.as_deref().ok_or_else(refused)?;
	let timestamp = cx.header("x-nyxid-timestamp").ok_or_else(refused)?;
	let signature = cx.header("x-nyxid-signature").and_then(|s| s.strip_prefix("sha256=")).ok_or_else(refused)?;
	let sent: i64 = timestamp.parse().map_err(|_| refused())?;
	if cx.now.as_second().abs_diff(sent) > TOLERANCE_SECONDS as u64 {
		return Err(refused());
	}
	let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(Fault::internal)?;
	mac.update(timestamp.as_bytes());
	mac.update(b".");
	mac.update(&cx.call().body);
	mac.verify_slice(&unhex(signature).ok_or_else(refused)?).map_err(|_| refused())?;
	#[derive(serde::Deserialize)]
	struct Kind {
		event_type: String,
	}
	// NyxID may add fields and kinds later. A refusal would lose an event that Guild understands, and
	// NyxID would repeat one that it does not.
	let body: &[u8] = &cx.call().body;
	let malformed = |error: serde_json::Error| Fault::field("", error.to_string());
	let kind: Kind = serde_json::from_slice(body).map_err(malformed)?;
	if !IdentityChange::KINDS.contains(&kind.event_type.as_str()) {
		metrics::counter!("guild_identity_events_ignored_total").increment(1);
		tracing::warn!("NyxID sent an event of a kind that this version does not know");
		return Ok(Reply::empty());
	}
	let event: IdentityEvent = serde_json::from_slice(body).map_err(malformed)?;
	if event.event_id.is_empty() || event.event_id.len() > 128 {
		return Err(Fault::field("event_id", "is 1 to 128 characters"));
	}
	if cx.header("x-nyxid-delivery-id") != Some(event.event_id.as_str()) {
		return Err(Fault::field("X-NyxID-Delivery-Id", "must equal `event_id`"));
	}
	let clear = match event.change {
		IdentityChange::SessionRevoked { user_id, .. }
		| IdentityChange::TokensRevoked { user_id }
		| IdentityChange::UserDisabled { user_id }
		| IdentityChange::ConsentRevoked { user_id, .. }
		| IdentityChange::AgentKeyRevoked { user_id, .. }
		| IdentityChange::AgentKeyRotated { user_id, .. }
		| IdentityChange::MemberRemoved { user_id, .. }
		| IdentityChange::MemberRoleChanged { user_id, .. } => ClearIdentity::User(user_id),
		IdentityChange::OrganizationDeleted { organization_id } => ClearIdentity::Organization(organization_id),
		IdentityChange::SigningKeysChanged {} => ClearIdentity::Everything,
	};
	// Also when the database is away. Then NyxID hears of an error and sends the event again.
	if let Some(nyxid) = cx.app.identity.nyxid() {
		forget(nyxid, &clear).await;
	}
	order(cx, format!("event/{}", event.event_id), clear).await
}

pub async fn clear_identity(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	if !cx.call().caller.operator {
		return Err(forbidden("Only a platform administrator can do this."));
	}
	let clear = cx.body()?;
	let key = format!("operator/{}", cx.call().request_id);
	order(cx, key, clear).await
}

async fn order(cx: &mut Cx<'_>, key: String, clear: ClearIdentity) -> Result<Reply, Fault> {
	if cx.tx.get::<ClearDoc>(&key).await?.is_none() {
		cx.tx.put(&ClearDoc { key, clear, received_ms: cx.now_ms(), done: false }).await?;
	}
	Ok(Reply::empty())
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
	let mut look = Cx::begin(app, None).await?;
	let recent = look.tx.find::<ClearDoc>(Query::default().at_most("recent", RECENT_MS - look.now_ms())).await?;
	drop(look);
	// Keys are in the memory of each replica. While Valkey is down, only this tells it to drop them.
	let keys: std::collections::BTreeSet<String> = recent.into_iter().map(|doc| doc.key).collect();
	if !keys.is_subset(seen) {
		nyxid.forget_keys();
	}
	*seen = keys;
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

/// Many at once, so that one behind a burst does not wait for the others. Returns whether there may be more.
async fn clear_some(app: &Shared, nyxid: &crate::nyxid::NyxId) -> Result<bool, Fault> {
	let mut cx = Cx::begin(app, None).await?;
	let mut unfinished = cx.tx.find::<ClearDoc>(Query::default().is("unfinished", 1).limit(AT_ONCE)).await?;
	let cleared = unfinished.iter().map(|doc| forget(nyxid, &doc.clear));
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

fn unhex(text: &str) -> Option<Vec<u8>> {
	if !text.len().is_multiple_of(2) || !text.is_ascii() {
		return None;
	}
	(0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok()).collect()
}
