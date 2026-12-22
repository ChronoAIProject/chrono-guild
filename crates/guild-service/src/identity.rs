//! NyxID tells Guild to forget what it remembers.

use guild_contract::{error::ErrorCode, identity::IdentityEvent, signing::TOLERANCE_SECONDS};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::{
	cx::{Cx, Reply},
	docs::IdentityEventDoc,
	fault::{Fault, refuse},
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
	if cx.tx.get::<IdentityEventDoc>(&event.event_id).await?.is_none() {
		let received_ms = cx.now_ms();
		cx.tx.put(&IdentityEventDoc { event, received_ms }).await?;
	}
	Ok(Reply::empty())
}

fn unhex(text: &str) -> Option<Vec<u8>> {
	if !text.len().is_multiple_of(2) || !text.is_ascii() {
		return None;
	}
	(0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok()).collect()
}
