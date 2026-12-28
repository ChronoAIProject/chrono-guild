//! Keeps the lease of one run, whatever else the run waits for. Rule W9.

use std::{
	sync::{Arc, Mutex},
	time::Duration,
};

use guild_client::{
	Held,
	contract::{common::Usage, ids::AgentId, work::*},
};
use tokio::{
	sync::{Notify, watch},
	task::JoinHandle,
	time::Instant,
};

use crate::{
	guild::Guild, halted::Halted, process::Mark, settings::Failure, state::Run as Record, tools::Desk, work::Machine,
};

/// Stopping the processes takes a moment, and must be done when the lease ends.
const MARGIN: Duration = Duration::from_secs(2);
const TRY_AGAIN: Duration = Duration::from_secs(5);

/// What a heartbeat says about the run.
#[derive(Clone, Default)]
pub struct Said {
	pub progress: Option<String>,
	pub usage: Usage,
	pub continuation: Option<String>,
}

struct Shared {
	guild: Arc<Guild>,
	halted: Arc<Halted>,
	desk: Arc<Desk>,
	agent: AgentId,
	held: Held,
	/// The name of the model, if others may know it.
	model: Option<String>,
	seconds: u32,
	said: Mutex<Said>,
	/// The last continuation that Guild has from here. Held during a heartbeat, so that an older one never comes last.
	saved: tokio::sync::Mutex<Option<String>>,
	early: Notify,
	/// True once the run is not valid any more. Rule W8.
	over: watch::Sender<bool>,
	program: tokio::sync::Mutex<Standing>,
}

/// The program, and whether everything of it must stand still.
#[derive(Default)]
struct Standing {
	mark: Option<Mark>,
	still: bool,
}

/// The lease is kept until this is dropped.
pub struct Lease {
	shared: Arc<Shared>,
	task: JoinHandle<()>,
}

impl Drop for Lease {
	fn drop(&mut self) {
		self.task.abort();
	}
}

impl Lease {
	/// `confirmed` is when the last call was sent that Guild has confirmed.
	pub fn keep(
		machine: &Machine,
		run: &Record,
		desk: Arc<Desk>,
		model: Option<String>,
		confirmed: Instant,
		over: watch::Sender<bool>,
	) -> Self {
		let (said, saved, early, program) = Default::default();
		let (guild, halted) = (machine.guild.clone(), machine.halted.clone());
		let (agent, held, seconds) = (run.agent.clone(), run.held.clone(), machine.settings.lease_seconds);
		let shared =
			Arc::new(Shared { guild, halted, desk, agent, held, model, seconds, said, saved, early, over, program });
		Self { task: tokio::spawn(shared.clone().keep(confirmed)), shared }
	}

	pub fn say(&self, change: impl FnOnce(&mut Said)) {
		change(&mut self.shared.said.lock().expect("nobody panics while it is held"));
	}

	/// The next heartbeat goes now, because it says something that must not be lost.
	pub fn now(&self) {
		self.shared.early.notify_one();
	}

	/// Sends a heartbeat unless Guild has this continuation. False if Guild did not answer.
	pub async fn save(&self) -> bool {
		let wanted = self.shared.said.lock().expect("nobody panics while it is held").continuation.clone();
		let has_it = *self.shared.saved.lock().await == wanted;
		has_it || self.shared.heartbeat().await.is_some()
	}

	/// No heartbeat from here on, and the program must end now. In a stopped workspace, the next heartbeat would
	/// end the run before its result is sent.
	pub fn rest(&self) {
		self.task.abort();
	}

	/// The program that must stand still if the lease ends. It does so at once if that has happened.
	pub async fn program(&self, mark: Mark) -> Result<(), Failure> {
		let mut program = self.shared.program.lock().await;
		if program.still {
			mark.freeze().await?;
		}
		program.mark = Some(mark);
		Ok(())
	}

	/// Call it before the program ends, because its number can then belong to another one.
	pub async fn no_program(&self) {
		self.shared.program.lock().await.mark = None;
	}
}

impl Shared {
	async fn keep(self: Arc<Self>, mut confirmed: Instant) {
		let lease = Duration::from_secs(self.seconds.into());
		let (mut next, mut still, mut halted) = (confirmed + lease / 3, false, false);
		loop {
			let (at, mut end) = (next, confirmed + lease - MARGIN);
			let beat = async {
				loop {
					tokio::select! {
						() = tokio::time::sleep_until(at) => break,
						() = self.early.notified() => break,
						() = self.halted.until(&self.held.workspace_id, !halted) => {
							halted = !halted;
							// The answer ends the run, so what the agent has finished goes before it.
							if halted && !self.desk.is_done() {
								break;
							}
						}
					}
				}
				(Instant::now(), self.heartbeat().await)
			};
			tokio::pin!(beat);
			let (sent, kept) = loop {
				tokio::select! {
					biased;
					() = tokio::time::sleep_until(end), if !still => match self.stand(true).await {
						Ok(()) => still = true,
						Err(error) => {
							tracing::error!(run = %self.held.run_id, %error, "the lease has ended and the program does not stand still");
							end = Instant::now() + Duration::from_secs(1);
						}
					},
					answer = &mut beat => break answer,
				}
			};
			next = match kept {
				Some(true) => {
					confirmed = sent;
					if still {
						match self.stand(false).await {
							Ok(()) => still = false,
							Err(error) => {
								tracing::warn!(run = %self.held.run_id, %error, "the program does not go on yet")
							}
						}
					}
					if still { Instant::now() + TRY_AGAIN } else { sent + lease / 3 }
				}
				Some(false) => {
					self.over.send_replace(true);
					return;
				}
				None => Instant::now() + TRY_AGAIN,
			};
		}
	}

	async fn stand(&self, still: bool) -> std::io::Result<()> {
		let mut program = self.program.lock().await;
		if still {
			tracing::warn!(run = %self.held.run_id, "the lease ends without an answer from Guild, so the program stands still");
		}
		match &program.mark {
			Some(mark) if still => mark.freeze().await?,
			Some(mark) => mark.thaw().await?,
			None => {}
		}
		program.still = still;
		Ok(())
	}

	/// None if Guild did not answer. False if the run is over.
	async fn heartbeat(&self) -> Option<bool> {
		let mut saved = self.saved.lock().await;
		let said = self.said.lock().expect("nobody panics while it is held").clone();
		let beat = Heartbeat {
			lease_seconds: Some(self.seconds),
			progress: said.progress,
			percent: None,
			model: self.model.clone(),
			usage: Some(said.usage),
			continuation: said.continuation.clone(),
		};
		let client = match self.guild.client().await {
			Ok(client) => client.as_agent(&self.agent),
			Err(error) => {
				tracing::warn!(%error, "there is no token");
				return None;
			}
		};
		match client.heartbeat_run(&self.held, &beat).await {
			Ok(run) => {
				*saved = said.continuation;
				Some(run.state == RunState::Active)
			}
			Err(error) if error.ends_run() => Some(false),
			Err(error) => {
				tracing::warn!(run = %self.held.run_id, %error, "a heartbeat did not work");
				self.guild.again(&error).await;
				None
			}
		}
	}
}

/// Waits until the run is not valid any more.
pub async fn over(over: &watch::Sender<bool>) {
	let _ = over.subscribe().wait_for(|over| *over).await;
}
