//! One question, review or choice that is put to an agent. It has no run, and it changes no file.

use std::time::Duration;

use guild_client::{
	Client,
	contract::{ask::*, ids::*},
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

/// Guild gives the question to a person after an hour.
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
		_ => return Ok(()),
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
	let desk =
		Desk::new(&machine.folder, id.clone(), workspace.clone(), asked.work_item_id.clone(), Task::Answer(kind));
	let voice = Voice::new();
	let tools = machine.tools.open(desk.clone());
	let looks = Agent { access: Access::Read, ..agent.clone() };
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
				decided = tokio::time::timeout(LONGEST, decide(&mut program, &voice, &desk, kind, voice.ask(&asked, item.as_ref()))) => {
					decided.unwrap_or_else(|_| Err("the agent took too long".into()))
				}
				// The question stays open, and the next process finds it.
				() = stop(&mut stopping) => Err("this program stops".into()),
			};
			program.end().await;
			decided
		}
		Err(error) => Err(error),
	};
	worktree.forget().await?;
	let (body, key) = (&AnswerAsk { answer: decided?, usage: None }, &random());
	let send = |c: Client| async move { c.as_agent(id).answer_ask(workspace, ask, body, key).await };
	machine.guild.settle(LONGEST, send).await.map(drop)
}

async fn decide(
	program: &mut Program,
	voice: &Voice,
	desk: &Desk,
	kind: AskKind,
	text: String,
) -> Result<Answer, Failure> {
	let _ = program.tell.send(text);
	let mut reminded = false;
	while let Some(said) = program.said.recv().await {
		let Said::Turn(ended) = said else { continue };
		let last = ended?;
		match desk.take() {
			Some(Decision::Answer(answer)) => return Ok(answer),
			_ if matches!(kind, AskKind::Question | AskKind::Overview) && !last.trim().is_empty() => {
				return Ok(Answer::Question { text: secrets::remove(last.trim()).chars().take(8000).collect() });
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
