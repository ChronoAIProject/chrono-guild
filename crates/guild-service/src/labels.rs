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
	app::App,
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

/// None if nothing ever had a label.
async fn stored_key(app: &App, tx: &mut Tx) -> Result<Option<RawKey>, Fault> {
	if let Some(key) = app.label_key.get() {
		return Ok(Some(key.clone()));
	}
	let Some(doc) = tx.get::<LabelKeyDoc>(LabelKeyDoc::KEY).await? else { return Ok(None) };
	let bytes = STANDARD.decode(&*doc.key).map_err(Fault::internal)?;
	let key = RawKey::new(bytes.try_into().map_err(|_| Fault::Internal("the key for labels is damaged".into()))?);
	let _ = app.label_key.set(key.clone());
	Ok(Some(key))
}

/// What to look for. None if nothing can have this label.
pub async fn sought(app: &App, tx: &mut Tx, workspace: &WorkspaceId, label: &str) -> Result<Option<String>, Fault> {
	Ok(stored_key(app, tx).await?.map(|key| mark(&key, workspace, label)))
}

/// Must follow every change of the labels.
pub async fn mark_labels(app: &App, tx: &mut Tx, doc: &mut ItemDoc) -> Result<(), Fault> {
	let mut marks = vec![];
	if !doc.item.labels.is_empty() {
		let key = match stored_key(app, tx).await? {
			Some(key) => key,
			// This transaction may still fail, so the key counts only once it was read.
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
