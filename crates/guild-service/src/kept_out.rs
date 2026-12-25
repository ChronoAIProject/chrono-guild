//! Who was erased in a workspace, and stays out of it until an admin adds them again.
//!
//! For someone who was only removed, their member record says so. An erasure takes the person out of that record,
//! and everyone in the organization may enter an open workspace. So a mark stays behind. It is a keyed hash, apart
//! from the member record and without its id, so it does not say who the erased member was.

use std::collections::BTreeSet;

use guild_contract::{error::ErrorCode, ids::WorkspaceId, org::Owner};

use crate::{
	cx::Cx,
	docs::{ErasureDoc, KeptOutDoc, within},
	fault::{Fault, refuse},
	marks::Marks,
	store::{Query, Tx},
};

/// Only the workspace of an organization can be open to people whom no admin adds.
pub async fn keep_out(cx: &mut Cx<'_>, subject: &str) -> Result<(), Fault> {
	if !matches!(cx.workspace().workspace.owner, Owner::Organization(_)) {
		return Ok(());
	}
	let workspace_id = cx.workspace_id();
	let mark = Marks::stored_or_new(&mut cx.tx).await?.person(&workspace_id, subject);
	cx.tx.put(&KeptOutDoc { workspace_id, mark }).await
}

/// Those of these workspaces that this person stays out of.
pub async fn closed_to<'a>(
	tx: &mut Tx,
	subject: &str,
	workspaces: impl Iterator<Item = &'a WorkspaceId>,
) -> Result<BTreeSet<WorkspaceId>, Fault> {
	let Some(marks) = Marks::stored(tx).await? else { return Ok(BTreeSet::new()) };
	let keys = workspaces.map(|id| within(id, marks.person(id, subject))).collect();
	let found: Vec<KeptOutDoc> = tx.find(Query::default().among(keys)).await?;
	Ok(found.into_iter().map(|doc| doc.workspace_id).collect())
}

/// An admin gives this person a place. While the erasure runs, it still removes what it finds of them here, so it
/// has to end first.
pub async fn let_in(cx: &mut Cx<'_>, subject: &str) -> Result<(), Fault> {
	let workspace = cx.workspace_id();
	let running: Vec<ErasureDoc> = cx.tx.find(Query::default().is("unfinished", 1)).await?;
	let theirs = |doc: &ErasureDoc| doc.erasure.workspace_id == workspace && doc.subject.as_deref() == Some(subject);
	if running.iter().any(theirs) {
		let why = "The records of this person are still being erased here. Add them again after that.";
		return Err(refuse(ErrorCode::InvalidState, why));
	}
	if let Some(marks) = Marks::stored(&mut cx.tx).await? {
		let key = within(&workspace, marks.person(&workspace, subject));
		if cx.tx.get::<KeptOutDoc>(&key).await?.is_some() {
			cx.tx.delete::<KeptOutDoc>(&key);
		}
	}
	Ok(())
}
