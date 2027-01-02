use std::{collections::BTreeSet, time::Duration};

use guild_contract::error::ErrorCode;

use crate::{
	background::in_time,
	docs::{BuilderDoc, ContractVersionDoc},
	fault::{Fault, refuse},
	store::{Store, Tx},
};

mod client;
mod queue;
mod result;

pub use client::Client;
pub(crate) use queue::work;

fn image_id(id: &str) -> Result<String, &'static str> {
	if id.len() != 40 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
		return Err("Use the full 40 hexadecimal digits of the builder image commit.");
	}
	Ok(id.to_ascii_lowercase())
}

pub async fn list(store: &Store) -> Result<BTreeSet<String>, String> {
	let read = async {
		let doc = store.look().await?.get::<BuilderDoc>(BuilderDoc::KEY).await?;
		Ok(doc.unwrap_or_default().withdrawn)
	};
	in_time(read).await.map_err(|_| "Cannot read the withdrawn builder images.".into())
}

pub async fn withdraw(store: &Store, id: &str) -> Result<(String, bool), String> {
	let id = image_id(id)?;
	let write = async {
		loop {
			let mut tx = store.begin().await?;
			let mut builder = tx.get::<BuilderDoc>(BuilderDoc::KEY).await?.unwrap_or_default();
			let changed = builder.withdrawn.insert(id.clone());
			if changed {
				tx.put(&builder).await?;
			}
			match tx.commit().await {
				Err(Fault::Conflict) => tokio::time::sleep(Duration::from_millis(20)).await,
				result => return result.map(|()| changed),
			}
		}
	};
	let changed = in_time(write).await.map_err(|_| "Could not confirm the withdrawal. Run the command again.")?;
	Ok((id, changed))
}

impl ContractVersionDoc {
	pub async fn check_image(&self, tx: &mut Tx) -> Result<(), Fault> {
		if self.is_catalog_version() {
			return Ok(());
		}
		let image = self
			.image_id
			.as_deref()
			.and_then(|id| image_id(id).ok())
			.ok_or_else(|| refuse(ErrorCode::InvalidState, "This version has no valid builder image ID."))?;
		let Some(builder) = tx.get::<BuilderDoc>(BuilderDoc::KEY).await? else {
			return tx.put(&BuilderDoc::default()).await;
		};
		if builder.withdrawn.contains(&image) {
			return Err(refuse(ErrorCode::InvalidState, "The builder image for this version was withdrawn."));
		}
		// A snapshot read alone would let an earlier transaction commit after a withdrawal.
		tx.hold(&builder).await
	}
}
