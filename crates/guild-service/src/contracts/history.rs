use std::collections::BTreeMap;

use guild_contract::{
	common::{HIGHEST, Timestamp},
	confirmation::body_digest,
	contracts::*,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
	cx::Cx,
	docs::{ContractEntryDoc, ContractRunDoc, word},
	fault::Fault,
};

// History bodies contain only integers in the interoperable range. JSON's compact
// string escaping and UTF-16 key order then give the canonical bytes of RFC 8785.
fn canonical(value: &mut Value) -> Option<()> {
	match value {
		Value::Object(fields) => {
			let mut pairs: Vec<_> = std::mem::take(fields).into_iter().collect();
			pairs.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
			fields.extend(pairs);
			fields.values_mut().try_for_each(canonical)?;
		}
		Value::Array(items) => items.iter_mut().try_for_each(canonical)?,
		Value::Number(n) if n.as_i64()?.unsigned_abs() > HIGHEST => return None,
		_ => {}
	}
	Some(())
}

pub(super) fn digest(body: &BTreeMap<String, Value>) -> Option<String> {
	let mut value = serde_json::to_value(body).ok()?;
	canonical(&mut value)?;
	Some(body_digest(&serde_json::to_vec(&value).ok()?))
}

pub(super) fn bytes(hash: &str) -> Option<[u8; 32]> {
	if hash.len() != 64 || !hash.is_ascii() {
		return None;
	}
	let mut result = [0; 32];
	for (i, part) in result.iter_mut().enumerate() {
		*part = u8::from_str_radix(&hash[i * 2..i * 2 + 2], 16).ok()?;
	}
	Some(result)
}

pub(super) fn hash(entry: &ChainEntry) -> Option<String> {
	let kind = word(&entry.kind);
	let mut h = Sha256::new();
	h.update(b"guild-contract-history-1\n");
	h.update(entry.number.to_be_bytes());
	h.update(bytes(&entry.prev)?);
	h.update(bytes(&entry.contract)?);
	h.update((kind.len() as u64).to_be_bytes());
	h.update(kind.as_bytes());
	h.update(entry.at.0.as_millisecond().to_be_bytes());
	h.update(bytes(&entry.body_sha256)?);
	Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

impl ContractRunDoc {
	pub(super) async fn append(&mut self, cx: &mut Cx<'_>, kind: ChainKind, body: Value) -> Result<(), Fault> {
		let bad = || Fault::internal("invalid contract history");
		let body = serde_json::from_value(body).map_err(|_| bad())?;
		let mut entry = ChainEntry {
			number: self.run.head.number.checked_add(1).ok_or_else(bad)?,
			prev: self.run.head.hash.clone(),
			contract: self.run.hash.clone(),
			kind,
			at: Timestamp(jiff::Timestamp::from_millisecond(cx.now_ms()).map_err(Fault::internal)?),
			body_sha256: digest(&body).ok_or_else(bad)?,
			hash: String::new(),
			body: Some(body),
			evidence: None,
			erased: false,
		};
		entry.hash = hash(&entry).ok_or_else(bad)?;
		self.run.head = Head { number: entry.number, hash: entry.hash.clone() };
		let doc = ContractEntryDoc { workspace_id: cx.workspace_id(), root: self.run.work_item_id.clone(), entry };
		cx.tx.put(&doc).await
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	#[test]
	fn published_history_hash() {
		let guide = include_str!("../../../../spec/contracts.md");
		let example = guide.split("```json\n").nth(1).unwrap().split("```").next().unwrap();
		let entries: Vec<ChainEntry> = serde_json::from_str(example).unwrap();
		let last = entries.last().unwrap();
		assert_eq!(last.kind, ChainKind::Ended);
		let end: ContractEnd = serde_json::from_value(serde_json::json!(last.body)).unwrap();
		assert_eq!(end.reason, ContractEndReason::Contract);
		for entry in entries {
			assert_eq!(digest(entry.body.as_ref().unwrap()).unwrap(), entry.body_sha256);
			assert_eq!(hash(&entry).unwrap(), entry.hash);
		}
	}
}
