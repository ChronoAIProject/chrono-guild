//! Finds work by its labels without storing them in readable form.
//!
//! The text of a label is sealed with the rest of the work item. The search field holds a keyed hash of it
//! instead.

use guild_contract::ids::WorkspaceId;

use crate::{docs::ItemDoc, fault::Fault, marks::Marks, store::Tx};

/// What to look for. None if nothing can have this label.
pub async fn sought(tx: &mut Tx, workspace: &WorkspaceId, label: &str) -> Result<Option<String>, Fault> {
	Ok(Marks::stored(tx).await?.map(|marks| marks.label(workspace, label)))
}

/// Must follow every change of the labels.
pub async fn mark_labels(tx: &mut Tx, doc: &mut ItemDoc) -> Result<(), Fault> {
	let mut found = vec![];
	if !doc.item.labels.is_empty() {
		let marks = Marks::stored_or_new(tx).await?;
		found = doc.item.labels.iter().map(|label| marks.label(&doc.item.workspace_id, label)).collect();
		found.sort();
		found.dedup();
	}
	doc.label_marks = Some(found);
	Ok(())
}
