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
	let event: IdentityEvent = cx.body()?;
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
/// Longer than the clocks of two replicas may differ, plus a few looks.
const RECENT_MS: i64 = 15_000;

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
	let unfinished = look.tx.find::<ClearDoc>(Query::default().is("unfinished", 1).limit(100)).await?;
	drop(look);
	// Keys are in the memory of each replica. While Valkey is down, only this tells it to drop them.
	let keys: std::collections::BTreeSet<String> =
		recent.into_iter().filter(|doc| doc.clear == ClearIdentity::Everything).map(|doc| doc.key).collect();
	if !keys.is_subset(seen) {
		nyxid.forget_keys();
	}
	*seen = keys;
	for mut doc in unfinished {
		let cleared = match &doc.clear {
			ClearIdentity::User(user) => nyxid.clear(Some(&user.0)).await,
			// Nothing about organizations is remembered yet.
			ClearIdentity::Organization(_) => true,
			ClearIdentity::Everything => nyxid.clear(None).await,
		};
		if cleared {
			let mut cx = Cx::begin(app, None).await?;
			let waited = Duration::from_millis(cx.now_ms().abs_diff(doc.received_ms));
			metrics::histogram!("guild_identity_clear_seconds").record(waited);
			doc.done = true;
			cx.tx.put(&doc).await?;
			match cx.commit().await {
				Ok(()) | Err(Fault::Conflict) => {}
				Err(fault) => return Err(fault),
			}
		}
	}
	Ok(())
}

fn unhex(text: &str) -> Option<Vec<u8>> {
	if !text.len().is_multiple_of(2) || !text.is_ascii() {
		return None;
	}
	(0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok()).collect()
}
