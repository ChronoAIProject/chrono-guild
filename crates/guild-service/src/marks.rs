//! Keyed hashes that stand for a label or a person, so that whoever reads them learns neither.
//!
//! The key is made once and stored like the rest, sealed if text is sealed. Each hash includes the workspace, so
//! equal ones of two workspaces do not look alike.

use base64::{Engine, engine::general_purpose::STANDARD};
use guild_contract::ids::WorkspaceId;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::{docs::MarkKeyDoc, fault::Fault, kms::RawKey, store::Tx, vault::random};

pub struct Marks(RawKey);

impl Marks {
	/// None if there is no key yet, and so no mark. The process does not remember it: this transaction may have
	/// made the key itself and may still fail, and marks made with a key that nobody stored are never found.
	pub async fn stored(tx: &mut Tx) -> Result<Option<Self>, Fault> {
		let Some(doc) = tx.get::<MarkKeyDoc>(MarkKeyDoc::KEY).await? else { return Ok(None) };
		let bytes = STANDARD.decode(&*doc.key).map_err(Fault::internal)?;
		let damaged = |_| Fault::Internal("the key for marks is damaged".into());
		Ok(Some(Self(RawKey::new(bytes.try_into().map_err(damaged)?))))
	}

	pub async fn stored_or_new(tx: &mut Tx) -> Result<Self, Fault> {
		if let Some(marks) = Self::stored(tx).await? {
			return Ok(marks);
		}
		let key = RawKey::new(random());
		tx.put(&MarkKeyDoc { key: STANDARD.encode(*key).into() }).await?;
		Ok(Self(key))
	}

	fn of(&self, parts: &[&str]) -> Hmac<Sha256> {
		let mut mac = Hmac::<Sha256>::new_from_slice(&*self.0).expect("any length is a key");
		parts.iter().for_each(|part| mac.update(part.as_bytes()));
		mac
	}

	pub fn label(&self, workspace: &WorkspaceId, label: &str) -> String {
		STANDARD.encode(self.of(&[workspace.as_str(), "/", label]).finalize().into_bytes())
	}

	/// No label can have the same one, because no workspace id begins like this.
	pub fn person(&self, workspace: &WorkspaceId, subject: &str) -> String {
		STANDARD.encode(self.of(&["person/", workspace.as_str(), "/", subject]).finalize().into_bytes())
	}
}
