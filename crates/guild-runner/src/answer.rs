//! One question, review or choice that is put to an agent. It has no run, and it changes no file.

use std::time::Duration;

use guild_client::{
	Client,
	contract::{
		ask::*,
		common::{Party, Usage},
		ids::*,
		runtime::AgentState,
	},
};
use serde_json::json;
use tokio::sync::Notify;

use crate::{
	earlier,
	guild::{is_refused, random},
	program::{Program, Said, Start},
	prompt::{Job, Voice},
	secrets,
	settings::{Access, Agent, Failure},
	tools::{AskKind, Decision, Desk, Task},
	work::{Machine, stop},
	worktree::Worktree,
};

/// Guild gives the question to a person after an hour. The rest is for the call that passes it on before.
const LONGEST: Duration = Duration::from_secs(50 * 60);

/// `news` says that something has perhaps happened to the question.
pub async fn answer(
	machine: &Machine,
	workspace: &WorkspaceId,
	agent: &Agent,
	id: &AgentId,
	ask: &AskId,
	news: &Notify,
) -> Result<(), Failure> {
	let patience = Duration::from_secs(60);
	let asked =
		machine.guild.settle(patience, |c: Client| async move { c.as_agent(id).get_ask(workspace, ask).await }).await?;
	let kind = match asked.body {
		_ if asked.state != AskState::Open || asked.to != Party::Agent(id.clone()) => {
			return Ok(());
		}
		_ if agent.program == crate::settings::Program::Commands => {
			let note = Some("This agent only runs commands.".into());
			let why = PassAsk { reason: PassReason::NeedsPerson, note, usage: None };
			return pass_on(machine, workspace, id, &asked, why).await;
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
	let mut before = json!({});
	let item = match &asked.work_item_id {
		Some(on) => {
			let read = |c: Client| async move { c.as_agent(id).get_work_item(workspace, on.as_str()).await };
			let item = machine.guild.settle(patience, read).await?;
			earlier::add(&mut before, &machine.guild, |c| c.as_agent(id), workspace, on, id).await?;
			Some(item)
		}
		None => None,
	};
	let kind = match kind {
		AskKind::Routing if item.as_ref().is_some_and(|item| item.assignee.is_some()) => AskKind::Department,
		other => other,
	};
	let name = asked.work_item_id.as_ref().map_or(ask.as_str(), |on| on.as_str());
	let worktree = Worktree::new(machine.folder.look(ask), agent.repository.as_deref(), name);
	let result = item.as_ref().and_then(|item| item.result.as_ref()?.output.as_ref());
	let shown = worktree.look(&agent.base, result.and_then(|output| output["commit"].as_str())).await?;
	let on = is_on(machine, workspace, id).await;
	if !matches!(on, Ok(true)) {
		worktree.forget().await?;
		on?;
		return pass_on(machine, workspace, id, &asked, only(PassReason::AgentStopped)).await;
	}
	let in_dollars = machine.halted.in_dollars(&machine.guild, &machine.place.runtime, workspace).await;
	let desk = Desk::new(
		&machine.folder,
		id.clone(),
		workspace.clone(),
		asked.work_item_id.clone(),
		Task::Answer(kind),
		vec![],
	);
	let voice = Voice::new();
	let tools = machine.tools.open(Some(desk.clone()));
	let looks = Agent { access: Access::Read, arguments: None, ..agent.clone() };
	let instructions = voice.instructions(agent, Job::Answer { shown });
	let program = Program::start(Start {
		programs: &machine.settings.programs,
		known: &machine.folder,
		id,
		agent: &looks,
		folder: &worktree.path,
		instructions: &instructions,
		tools: &tools,
		session: None,
		session_used: None,
	});
	let mut used = None;
	let decided = match program.await {
		Ok(mut program) => {
			let mut stopping = machine.stopping.clone();
			let decided = tokio::select! {
				biased;
				() = machine.halted.until(workspace, true) => None,
				() = over(machine, workspace, id, &asked, news) => {
					tracing::info!(agent = %id, %ask, "nobody waits for this answer any more, so the agent stops");
					None
				}
				decided = tokio::time::timeout(LONGEST, decide(&mut program, &voice, &desk, kind, voice.ask(&asked, item.as_ref(), before), &mut used)) => {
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
	// Guild would refuse an answer. If the workspace is stopped, the question stays open and is found after the undo.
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
	// Money counts only in dollars, and only if no service tells Guild what the answer cost.
	let money = in_dollars && asked.spend_reporter.is_none();
	let usage = used.map(|used| Usage { spend_micros: if money { used.spend_micros } else { 0 }, ..used });
	match decided {
		Ok(answer) => {
			let (revision, key, body) = (asked.revision, &random(), &AnswerAsk { answer, usage });
			let send =
				|c: Client| async move { c.as_agent(id).answer_ask_at(workspace, ask, revision, body, key).await };
			machine.guild.settle(LONGEST, send).await?;
			Ok(())
		}
		Err(why) => pass_on(machine, workspace, id, &asked, PassAsk { usage, ..why }).await,
	}
}

/// Ends when Guild would refuse an answer, because the question was withdrawn, or somebody else has it or answered it.
async fn over(machine: &Machine, workspace: &WorkspaceId, id: &AgentId, asked: &Ask, news: &Notify) {
	let read = |c: Client| async move { c.as_agent(id).get_ask(workspace, &asked.id).await };
	let mut waits = true;
	while waits {
		news.notified().await;
		// An event can be old, so it is only a reason to look. A refusal says that the agent has nothing to do with it.
		waits = machine.guild.settle(Duration::MAX, read).await.is_ok_and(|now| still_counts(asked, &now, id));
	}
}

/// Whether an answer to the question as the agent read it still counts. It does if the agent was switched off since
/// then and nobody has answered.
fn still_counts(read: &Ask, now: &Ask, id: &AgentId) -> bool {
	let switched_off =
		now.pass_reason == Some(PassReason::AgentStopped) && now.escalated_from == Some(Party::Agent(id.clone()));
	now.state == AskState::Open && (now.revision == read.revision || switched_off)
}

/// An older Guild also asks an agent that is paused or switched off, and somebody can do that at any time.
async fn is_on(machine: &Machine, workspace: &WorkspaceId, id: &AgentId) -> Result<bool, Failure> {
	let read = |c: Client| async move { c.as_agent(id).get_agent(workspace, id, &Default::default()).await };
	let agent = machine.guild.settle(Duration::from_secs(60), read).await?;
	Ok(agent.enabled && agent.state == AgentState::Active)
}

async fn pass_on(
	machine: &Machine,
	workspace: &WorkspaceId,
	id: &AgentId,
	asked: &Ask,
	mut why: PassAsk,
) -> Result<(), Failure> {
	let (ask, reason) = (&asked.id, why.reason);
	let send = async |body: &PassAsk| {
		let key = &random();
		let pass = |c: Client| async move { c.as_agent(id).pass_ask(workspace, ask, asked.revision, body, key).await };
		machine.guild.settle(LONGEST, pass).await
	};
	let mut sent = send(&why).await;
	// A Guild from before 1.0.0-draft.10 does not know the note. During an update, only some of its replicas do.
	if why.note.is_some() && sent.as_ref().is_err_and(is_refused) {
		why.note = None;
		sent = send(&why).await;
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
	used: &mut Option<Usage>,
) -> Result<Decided, Failure> {
	let _ = program.tell.send(text);
	let mut reminded = false;
	while let Some(said) = program.said.recv().await {
		let last = match said {
			Said::Used(so_far) => {
				*used = Some(so_far);
				continue;
			}
			Said::Turn(ended) => ended?,
			_ => continue,
		};
		match desk.take() {
			Some(Decision::Answer(answer)) => return Ok(Ok(answer)),
			Some(Decision::PassOn(why)) => return Ok(Err(why)),
			_ if matches!(kind, AskKind::Question | AskKind::Overview) && !last.trim().is_empty() => {
				let text = secrets::remove(last.trim()).chars().take(8000).collect();
				return Ok(Ok(Answer::Question { text, note: None }));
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
