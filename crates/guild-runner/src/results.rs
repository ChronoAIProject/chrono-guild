//! Outcomes of runs, kept until Guild has answered. Rule W10.

use std::{
	collections::HashMap,
	sync::{Arc, Mutex},
	time::Duration,
};

use guild_client::{
	contract::error::ErrorCode,
	outbox::{Call, Folder, Outbox, State},
};
use tokio::sync::{Notify, oneshot};

use crate::{
	guild::{Guild, random},
	settings::Failure,
	state::Run,
};

#[derive(Debug)]
pub enum Answered {
	Done,
	Refused { code: Option<ErrorCode>, detail: String },
}

pub struct Results {
	outbox: Outbox<Folder>,
	waiting: Mutex<HashMap<String, oneshot::Sender<Answered>>>,
	new: Notify,
	guild: Arc<Guild>,
}

impl Results {
	pub async fn open(folder: std::path::PathBuf, guild: Arc<Guild>) -> Result<Self, Failure> {
		let outbox = Outbox::open(Folder::open(folder)?).await?;
		Ok(Self { outbox, waiting: Mutex::default(), new: Notify::new(), guild })
	}

	/// The outcome is on the disk after this. The answer comes when Guild has it.
	pub async fn keep(&self, run: &Run, call: Call) -> Result<oneshot::Receiver<Answered>, Failure> {
		let (key, (tell, answer)) = (random(), oneshot::channel());
		self.waiting.lock().expect("nobody panics while it is held").insert(key.clone(), tell);
		self.outbox.keep(&run.agent, &run.held, call, &key).await?;
		self.new.notify_one();
		Ok(answer)
	}

	/// Sends what waits, for as long as this process lives.
	pub async fn send(&self) {
		let mut wait = Duration::ZERO;
		loop {
			match self.once().await {
				Ok(None) => {
					wait = Duration::ZERO;
					self.new.notified().await;
				}
				again => {
					let least = again.unwrap_or_else(|error| {
						tracing::warn!(%error, "results wait");
						None
					});
					wait = (wait * 2)
						.clamp(Duration::from_secs(1), Duration::from_secs(20))
						.max(least.unwrap_or_default());
					let _ = tokio::time::timeout(wait, self.new.notified()).await;
				}
			}
		}
	}

	/// The time before another try, if something still waits.
	pub async fn once(&self) -> Result<Option<Duration>, Failure> {
		let sent = self.outbox.send(&self.guild.client().await?).await?;
		for (entry, _) in sent.done {
			self.tell(&entry.key, Answered::Done);
		}
		let failed = !sent.failed.is_empty();
		for entry in sent.failed {
			tracing::warn!(run = %entry.run.run_id, state = ?entry.state, "Guild did not take a result");
			self.outbox.forget(&entry.key).await?;
			let answer = match entry.state {
				State::Refused { code, detail } => Answered::Refused { code, detail },
				_ => Answered::Refused { code: None, detail: "it is too old".into() },
			};
			self.tell(&entry.key, answer);
		}
		// What was held back behind a failed call can go now.
		Ok(if failed { Some(Duration::ZERO) } else { sent.again })
	}

	fn tell(&self, key: &str, answer: Answered) {
		if let Some(waiting) = self.waiting.lock().expect("nobody panics while it is held").remove(key) {
			let _ = waiting.send(answer);
		}
	}
}
