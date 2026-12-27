//! One question, review or choice that is put to an agent. It has no run, and it changes no file.

use std::time::Duration;

use guild_client::{
	Client, Error,
	contract::{ask::*, error::ErrorCode, ids::*},
};

use crate::{
	guild::random,
	program::{Program, Said, Start},
	prompt::Voice,
	secrets,
	settings::{Access, Agent, Failure},
	tools::{AskKind, Decision, Desk, Task},
	work::{Machine, stop},
	worktree::Worktree,
};

/// Guild gives the question to a person after an hour. The rest is for the call that passes it on before.
const LONGEST: Duration = Duration::from_secs(50 * 60);

pub async fn answer(
	machine: &Machine,
	workspace: &WorkspaceId,
	agent: &Agent,
	id: &AgentId,
	ask: &AskId,
) -> Result<(), Failure> {
	let patience = Duration::from_secs(60);
	let asked =
		machine.guild.settle(patience, |c: Client| async move { c.as_agent(id).get_ask(workspace, ask).await }).await?;
	let kind = match asked.body {
		_ if asked.state != AskState::Open || asked.to != guild_client::contract::common::Party::Agent(id.clone()) => {
			return Ok(());
		}
		AskBody::Question { .. } if asked.work_item_id.is_none() => AskKind::Overview,
		AskBody::Question { .. } => AskKind::Question,
		AskBody::Review { .. } => AskKind::Review,
		AskBody::Routing { .. } => AskKind::Routing,
		_ => {
			tracing::warn!(agent = %id, %ask, "this runner does not know this kind of question. Update it");
			return pass_on(machine, workspace, id, &asked, only(PassReason::Other)).await;
		}
	};
	let item = match &asked.work_item_id {
		Some(on) => {
			let read = |c: Client| async move { c.as_agent(id).get_work_item(workspace, on.as_str()).await };
			Some(machine.guild.settle(patience, read).await?)
		}
		None => None,
	};
	let name = asked.work_item_id.as_ref().map_or(ask.as_str(), |on| on.as_str());
	let worktree = Worktree::new(machine.folder.look(ask), agent.repository.as_deref(), name);
	worktree.look(&agent.base).await?;
	let desk = Desk::new(
		&machine.folder,
		id.clone(),
		workspace.clone(),
		asked.work_item_id.clone(),
		Task::Answer(kind),
		vec![],
	);
	let voice = Voice::new();
	let tools = machine.tools.open(desk.clone());
	let looks = Agent { access: Access::Read, arguments: vec![], ..agent.clone() };
	let instructions = voice.instructions(agent, true);
	let program = Program::start(Start {
		programs: &machine.settings.programs,
		known: &machine.folder,
		id,
		agent: &looks,
		folder: &worktree.path,
		instructions: &instructions,
		tools: tools.place.clone(),
		session: None,
	});
	let decided = match program.await {
		Ok(mut program) => {
			let mut stopping = machine.stopping.clone();
			let decided = tokio::select! {
				biased;
				() = machine.halted.until(workspace, true) => None,
				decided = tokio::time::timeout(LONGEST, decide(&mut program, &voice, &desk, kind, voice.ask(&asked, item.as_ref()))) => {
					Some(decided.unwrap_or(Ok(Err(only(PassReason::TookTooLong)))))
				}
				() = stop(&mut stopping) => Some(Err("this program stops".into())),
			};
			program.end().await;
			decided
		}
		Err(error) => Some(Err(error)),
	};
	worktree.forget().await?;
	// Guild would refuse an answer. The question stays open and is found after the undo.
	let Some(decided) = decided else { return Ok(()) };
	let decided = match decided {
		Ok(decided) => decided,
		Err(error) => {
			// The question stays open if this program stops, and the next process finds it. When the whole machine
			// goes down, the agent can end a moment earlier.
			if tokio::time::timeout(Duration::from_secs(1), stop(&mut machine.stopping.clone())).await.is_ok() {
				return Err(error);
			}
			tracing::warn!(agent = %id, %ask, %error, "the agent could not answer");
			Err(only(PassReason::Other))
		}
	};
	match decided {
		Ok(answer) => {
			let (revision, key, body) = (asked.revision, &random(), &AnswerAsk { answer, usage: None });
			let send =
				|c: Client| async move { c.as_agent(id).answer_ask_at(workspace, ask, revision, body, key).await };
			machine.guild.settle(LONGEST, send).await?;
			Ok(())
		}
		Err(why) => pass_on(machine, workspace, id, &asked, why).await,
	}
}

async fn pass_on(
	machine: &Machine,
	workspace: &WorkspaceId,
	id: &AgentId,
	asked: &Ask,
	why: PassAsk,
) -> Result<(), Failure> {
	let (ask, reason) = (&asked.id, why.reason);
	let send = async |body: &PassAsk| {
		let key = &random();
		let pass = |c: Client| async move { c.as_agent(id).pass_ask(workspace, ask, asked.revision, body, key).await };
		machine.guild.settle(LONGEST, pass).await
	};
	let mut sent = send(&why).await;
	// A Guild from before 1.1.0 does not know the note. During an update, only some of its replicas do.
	let refused = |error: &Failure| error.downcast_ref().and_then(Error::code) == Some(ErrorCode::InvalidRequest);
	if why.note.is_some() && sent.as_ref().is_err_and(refused) {
		sent = send(&only(reason)).await;
	}
	sent?;
	tracing::info!(agent = %id, %ask, ?reason, "a person has the question now");
	Ok(())
}

/// Without words of the agent.
fn only(reason: PassReason) -> PassAsk {
	PassAsk { reason, note: None, usage: None }
}

/// The answer, or why the agent has none.
type Decided = Result<Answer, PassAsk>;

async fn decide(
	program: &mut Program,
	voice: &Voice,
	desk: &Desk,
	kind: AskKind,
	text: String,
) -> Result<Decided, Failure> {
	let _ = program.tell.send(text);
	let mut reminded = false;
	while let Some(said) = program.said.recv().await {
		let Said::Turn(ended) = said else { continue };
		let last = ended?;
		match desk.take() {
			Some(Decision::Answer(answer)) => return Ok(Ok(answer)),
			Some(Decision::PassOn(why)) => return Ok(Err(why)),
			_ if matches!(kind, AskKind::Question | AskKind::Overview) && !last.trim().is_empty() => {
				let text = secrets::remove(last.trim()).chars().take(8000).collect();
				return Ok(Ok(Answer::Question { text }));
			}
			_ if reminded => return Err("the agent gave no answer".into()),
			_ => {
				reminded = true;
				let _ = program.tell.send(voice.refused("nothing", "You ended your turn without the answer."));
			}
		}
	}
	Err("the program ended before its answer".into())
}
