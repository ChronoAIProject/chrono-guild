//! Finds work by its labels without storing them in readable form.
//!
//! The text of a label is sealed with the rest of the work item. The search field holds a hash of it instead,
//! made with a key that is stored once, sealed too. The hash includes the workspace, so equal labels of two
//! workspaces do not look alike.

use base64::{Engine, engine::general_purpose::STANDARD};
use guild_contract::ids::WorkspaceId;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::{
	docs::{ItemDoc, LabelKeyDoc},
	fault::Fault,
	kms::RawKey,
	store::Tx,
	vault::random,
};

fn mark(key: &RawKey, workspace: &WorkspaceId, label: &str) -> String {
	let mut mac = Hmac::<Sha256>::new_from_slice(&**key).expect("any length is a key");
	mac.update(workspace.as_str().as_bytes());
	mac.update(b"/");
	mac.update(label.as_bytes());
	STANDARD.encode(mac.finalize().into_bytes())
}

/// None if nothing ever had a label. The process does not remember it: this transaction may have made the
/// key itself and may still fail, and marks made with a key that nobody stored are never found.
async fn stored_key(tx: &mut Tx) -> Result<Option<RawKey>, Fault> {
	let Some(doc) = tx.get::<LabelKeyDoc>(LabelKeyDoc::KEY).await? else { return Ok(None) };
	let bytes = STANDARD.decode(&*doc.key).map_err(Fault::internal)?;
	let damaged = |_| Fault::Internal("the key for labels is damaged".into());
	Ok(Some(RawKey::new(bytes.try_into().map_err(damaged)?)))
}

/// What to look for. None if nothing can have this label.
pub async fn sought(tx: &mut Tx, workspace: &WorkspaceId, label: &str) -> Result<Option<String>, Fault> {
	Ok(stored_key(tx).await?.map(|key| mark(&key, workspace, label)))
}

/// Must follow every change of the labels.
pub async fn mark_labels(tx: &mut Tx, doc: &mut ItemDoc) -> Result<(), Fault> {
	let mut marks = vec![];
	if !doc.item.labels.is_empty() {
		let key = match stored_key(tx).await? {
			Some(key) => key,
			None => {
				let key = RawKey::new(random());
				tx.put(&LabelKeyDoc { key: STANDARD.encode(*key).into() }).await?;
				key
			}
		};
		marks = doc.item.labels.iter().map(|label| mark(&key, &doc.item.workspace_id, label)).collect();
		marks.sort();
		marks.dedup();
	}
	doc.label_marks = Some(marks);
	Ok(())
}
