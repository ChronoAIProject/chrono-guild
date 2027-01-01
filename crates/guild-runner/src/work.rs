//! One run, from the claim to the result.

mod commands;

use std::{
	collections::{HashSet, VecDeque},
	sync::Arc,
	time::Duration,
};

use anstream::adapter::strip_str;
use guild_client::{
	Client, Held,
	contract::{common::*, error::ErrorCode, ids::*, work::*},
	outbox::Call,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::{
	sync::{mpsc, watch},
	time::{Instant, MissedTickBehavior},
};

use crate::{
	guild::{Guild, random},
	halted::Halted,
	lease::{Lease, over},
	place::Place,
	program::{Program, Said, Start},
	prompt::{Job, Voice, with_first},
	reason::failure,
	results::{Answered, Results},
	runner::Runner,
	secrets,
	settings::{Agent, Failure, Settings},
	state::{Folder, Run},
	tools::{Decision, Desk, Task, Tools},
	worktree::{Branch, Locks, Worktree},
};

/// How often the agent may try to end its turn in a way that Guild refuses.
const REFUSALS: usize = 5;
const LONGEST_TEXT: usize = 8000;
const LONGEST_SUMMARY: usize = 20_000;
/// Lines that wait for Guild while it does not answer.
const MOST_LINES: usize = 5000;
const LONGEST_BATCH: usize = 200_000;
const ERROR_LINES: usize = 5;
const ERROR_CHARS: usize = 1500;

/// Something for a run that comes from outside.
#[derive(Clone, Debug)]
pub enum News {
	/// Look for messages on this work item.
	Message(WorkItemId),
	Answer(AskId),
	Moved(WorkItemId),
}

/// What every run and every answer needs.
pub struct Machine {
	pub settings: Settings,
	pub place: Place,
	pub guild: Arc<Guild>,
	pub folder: Folder,
	pub tools: Arc<Tools>,
	pub results: Results,
	/// One run at a time works in a folder, and nobody removes it meanwhile.
	pub folders: Locks,
	pub halted: Arc<Halted>,
	/// True once this process must end.
	pub stopping: watch::Receiver<bool>,
}

/// Lets another process or another run go on where this one was.
#[derive(Serialize, Deserialize)]
struct Continuation {
	program: String,
	session: String,
	/// The run that wrote this, and what the session had used before it. What was used since then stands in Guild.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	since: Option<(RunId, Usage)>,
}

#[derive(Debug, PartialEq)]
enum End {
	/// Guild has the outcome.
	Told,
	/// The run is not valid any more. Rule W8.
	Over,
	/// This process ends. Rule W11.
	Stopping,
	/// The workspace was stopped after the agent had finished.
	Halted,
	NotStarted(String),
	/// The program did not work. Another try can help.
	Broken(String),
}

pub struct Working<'a> {
	runner: &'a Arc<Runner>,
	machine: &'a Machine,
	agent: &'a Agent,
	run: Run,
	item: WorkItem,
	voice: Voice,
	desk: Arc<Desk>,
	worktree: Worktree,
	/// By the processes that ended.
	used_before: Usage,
	/// Whether the workspace counts money in the unit in which a program names it.
	in_dollars: bool,
	lines: VecDeque<LogEntry>,
	error_text: secrets::ErrorText,
	/// The last lines of standard error and whether each one had room in the log.
	errors: VecDeque<(String, bool)>,
	log_is_full: bool,
	lease: Lease,
	/// What the agent decided when its turn ended. Guild may not know it yet.
	decided: Option<Decision>,
	/// The outcome is on the disk, and reaches Guild also without this run.
	kept: bool,
	/// Messages that the program was sent, with its count of texts at that time.
	messages: VecDeque<(usize, WorkItemId, GuidanceId)>,
	shown: HashSet<GuidanceId>,
	sent: usize,
	took: usize,
	/// The session of the program that runs now is on the disk. Nothing waits for Guild before that, because
	/// this process can die meanwhile.
	settled: bool,
}

/// Works until the run is over. `again` says that an earlier process began it. `claimed` is when the claim was
/// first sent. `ended` says that the run is not valid any more.
pub async fn work(
	runner: &Arc<Runner>,
	agent: &Agent,
	run: Run,
	again: bool,
	claimed: Instant,
	ended: watch::Sender<bool>,
	mut news: mpsc::UnboundedReceiver<News>,
) -> Result<(), Failure> {
	let machine = &runner.machine;
	let (id, item_id) = (run.held.workspace_id.clone(), run.work_item.clone());
	let commands = agent.program == crate::settings::Program::Commands;
	if commands && again {
		let release =
			Release { reason: "The command was interrupted".into(), counts: false, continuation: None, usage: None };
		machine.results.keep(&run, Call::Release(release)).await?;
		return Ok(machine.folder.done_run(&run.held.run_id)?);
	}
	let task = Task::Work(run.held.clone());
	let expected = run.briefing.as_ref().map_or_else(Vec::new, |briefing| briefing.work_item.expected_values.clone());
	let desk = Desk::new(&machine.folder, run.agent.clone(), id.clone(), Some(item_id.clone()), task, expected);
	let lease = Lease::keep(machine, &run, desk.clone(), agent.shown_model(), claimed, ended.clone());
	lease.say(|said| said.usage = run.used);
	let path =
		if commands { machine.folder.check() } else { machine.folder.work(&item_id, agent.repository.as_deref()) };
	let worktree = Worktree::new(path, agent.repository.as_deref(), item_id.as_str());
	let begin = async {
		let item = match &run.briefing {
			Some(briefing) if !again => briefing.work_item.clone(),
			_ => {
				let (agent, id, item) = (&run.agent, &id, item_id.as_str());
				let read = |client: Client| async move { client.as_agent(agent).get_work_item(id, item).await };
				let mut current = machine.guild.settle(Duration::from_secs(60), read).await?;
				if current.step.is_some()
					&& let Some(briefing) = &run.briefing
				{
					current.goal.clone_from(&briefing.work_item.goal);
				}
				current
			}
		};
		// Another agent of this machine may still be on its way out.
		let alone = machine.folders.lock(&worktree.path).await;
		if commands {
			return Ok::<_, Failure>((item, alone, false));
		}
		let (opened, base) = (worktree.clone(), agent.base.clone());
		// Git goes on to its end, also if this run does not.
		tokio::spawn(async move { opened.open(&base).await }).await??;
		let in_dollars = machine.halted.in_dollars(&machine.guild, &machine.place.runtime, &id).await;
		Ok::<_, Failure>((item, alone, in_dollars))
	};
	let mut stopping = machine.stopping.clone();
	let begun = tokio::select! {
		biased;
		() = over(&ended) => return Ok(machine.folder.done_run(&run.held.run_id)?),
		() = stop(&mut stopping) => {
			let reason = "The machine was stopped".to_owned();
			let release = Release { reason, counts: false, continuation: None, usage: None };
			machine.results.keep(&run, Call::Release(release)).await?;
			return Ok(machine.folder.done_run(&run.held.run_id)?);
		}
		begun = begin => begun,
	};
	let (item, _alone, in_dollars) = match begun {
		Ok(begun) => begun,
		Err(error) => {
			let failure = failure(machine, &run, "no_worktree", &error.to_string()).await;
			let fail = Fail { failure, retryable: true, usage: None };
			machine.results.keep(&run, Call::Fail(fail)).await?;
			machine.folder.done_run(&run.held.run_id)?;
			return Err(error);
		}
	};
	let mut working = Working {
		runner,
		machine,
		agent,
		used_before: run.used,
		run,
		item,
		voice: Voice::new(),
		desk,
		worktree,
		in_dollars,
		lines: VecDeque::new(),
		error_text: secrets::ErrorText::default(),
		errors: VecDeque::new(),
		log_is_full: false,
		lease,
		decided: None,
		kept: false,
		messages: VecDeque::new(),
		shown: HashSet::new(),
		sent: 0,
		took: 0,
		settled: false,
	};
	let end = if commands {
		let end = working.command(&ended).await;
		if working.worktree.path.exists()
			&& let Err(error) = working.worktree.forget().await
		{
			tracing::warn!(%error, "the command folder stays");
		}
		if matches!(end, Ok(End::Halted)) {
			// The last heartbeat revokes the run. Only release it if the workspace resumed before that.
			tokio::select! {
				() = over(&ended) => Ok(End::Over),
				() = machine.halted.until(&id, false) => end,
				() = stop(&mut stopping) => Ok(End::Stopping),
			}
		} else {
			end
		}
	} else {
		working.model(again, &ended, &mut news).await
	};
	working.end(end.unwrap_or_else(|error| End::Broken(error.to_string()))).await
}

impl Working<'_> {
	async fn model(
		&mut self,
		again: bool,
		ended: &watch::Sender<bool>,
		news: &mut mpsc::UnboundedReceiver<News>,
	) -> Result<End, Failure> {
		let same_program = format!("{:?}", self.agent.program).to_lowercase();
		let earlier = self.run.briefing.as_ref().and_then(|briefing| briefing.continuation.as_deref());
		let earlier = earlier.and_then(|text| serde_json::from_str::<Continuation>(text).ok());
		// It becomes an argument.
		let earlier = earlier.filter(|earlier| is_name(&earlier.session));
		if self.run.session.is_none()
			&& let Some(earlier) = earlier.filter(|earlier| earlier.program == same_program)
		{
			self.run.session_used = self.used_since(earlier.since);
			self.run.session = Some(earlier.session);
		}
		if again && self.run.session.is_some() {
			self.desk.recall();
		}
		let resuming = self.run.session.is_some();
		let first = self.first(again);
		let mut end = self.session(first, ended, news).await;
		// The session may be on another machine or deleted.
		if resuming && self.sent == 1 && matches!(end, Ok(End::NotStarted(_))) {
			tracing::info!(run = %self.run.held.run_id, "the earlier session cannot go on, so a new one starts");
			self.run.session = None;
			self.desk.forget()?;
			self.sent = 0;
			let first = self.first(again);
			end = self.session(first, ended, news).await;
		}
		end
	}

	async fn end(&mut self, end: End) -> Result<(), Failure> {
		let run = self.run.held.run_id.clone();
		tracing::info!(%run, end = ?end, "the run ended");
		match end {
			End::Told | End::Over => {}
			End::NotStarted(reason) => {
				self.runner.pause(&self.run.agent, &reason);
				self.end_log(&reason).await;
				let release = Release { reason, counts: false, continuation: None, usage: Some(self.run.used) };
				self.machine.results.keep(&self.run, Call::Release(release)).await?;
			}
			End::Stopping | End::Halted if self.kept || self.keep_decided().await? => {}
			End::Stopping | End::Halted => {
				let who = if matches!(end, End::Halted) { "workspace" } else { "machine" };
				let reason = format!("The {who} was stopped");
				let release =
					Release { reason, counts: false, continuation: self.continuation(), usage: Some(self.run.used) };
				self.save_files().await;
				self.machine.results.keep(&self.run, Call::Release(release)).await?;
			}
			End::Broken(why) => {
				self.save_files().await;
				self.end_log(&why).await;
				let failure = failure(self.machine, &self.run, "program_failed", &why).await;
				let fail = Fail { failure, retryable: true, usage: Some(self.run.used) };
				self.machine.results.keep(&self.run, Call::Fail(fail)).await?;
			}
		}
		self.send_lines().await;
		Ok(self.machine.folder.done_run(&run)?)
	}

	/// What an earlier session has used by now: what it had used before one run, and what Guild knows of each run of this
	/// agent from there on. None if Guild does not list that run any more.
	fn used_since(&self, since: Option<(RunId, Usage)>) -> Option<Usage> {
		let (first, before) = since?;
		let runs = &self.run.briefing.as_ref()?.earlier_runs;
		let runs = &runs[runs.iter().position(|run| run.id == first)?..];
		let own = runs.iter().filter(|run| run.holder == Party::Agent(self.run.agent.clone()));
		Some(own.fold(before, |sum, run| tokens(sum, run.usage.input_tokens, run.usage.output_tokens)))
	}

	/// All that a program needs to begin, and more than one needs that has its session.
	fn first(&mut self, again: bool) -> String {
		let (briefing, knows) = (self.run.briefing.as_ref(), self.run.session.is_some());
		let messages = with_first(briefing, again, knows);
		self.shown.extend(messages.iter().map(|message| message.id.clone()));
		self.messages = messages.iter().map(|message| (1, message.work_item_id.clone(), message.id.clone())).collect();
		self.voice.work(&self.run.agent, &self.item, briefing, again, knows)
	}

	/// Starts the program and stays with it until the run ends in some way. The program is gone after it.
	async fn session(
		&mut self,
		first: String,
		ended: &watch::Sender<bool>,
		news: &mut mpsc::UnboundedReceiver<News>,
	) -> Result<End, Failure> {
		self.settled = false;
		self.error_text = secrets::ErrorText::default();
		self.errors.clear();
		let used = self.run.used;
		if self.run.session.is_none() {
			// A new session has used nothing. If this run used something in another one, the next run could not tell what
			// belongs to which.
			self.run.session_used = Some(Usage::default()).filter(|none| used == *none);
		}
		let instructions = self.voice.instructions(self.agent, Job::Work);
		let tools = self.machine.tools.open(Some(self.desk.clone()));
		let program = Program::start(Start {
			programs: &self.machine.settings.programs,
			known: &self.machine.folder,
			id: &self.run.agent,
			agent: self.agent,
			folder: &self.worktree.path,
			instructions: &instructions,
			tools: &tools,
			session: self.run.session.clone(),
			session_used: self.run.session_used.map(|sum| tokens(sum, used.input_tokens, used.output_tokens)),
		})
		.await;
		let mut program = match program {
			Ok(program) => program,
			Err(error) => return Ok(End::NotStarted(cut(&self.error_text.clean(&plain(&error.to_string())), 2000))),
		};
		let (machine, desk) = (self.machine, self.desk.clone());
		let finished_in_a_stop = async {
			loop {
				machine.halted.until(&desk.workspace, true).await;
				if desk.is_done() {
					return;
				}
				// The lease ends the run.
				machine.halted.until(&desk.workspace, false).await;
			}
		};
		let mut stopping = self.machine.stopping.clone();
		let standing = self.lease.program(program.mark.clone()).await;
		let mut end = match standing {
			// Nothing that waits for Guild in there may hold these two up.
			Ok(()) => tokio::select! {
				biased;
				() = stop(&mut stopping) => Ok(End::Stopping),
				() = over(ended) => Ok(End::Over),
				() = finished_in_a_stop => {
					self.lease.rest();
					Ok(End::Halted)
				}
				end = async {
					self.tell(&program, first);
					self.stay(&mut program, news).await
				} => end,
			},
			Err(error) => Err(error),
		};
		self.lease.no_program().await;
		let said = program.end().await;
		// A heartbeat can meet the stop before this process hears of it. Guild still takes finished work.
		if matches!(end, Ok(End::Over)) && self.desk.is_done() && self.is_halted().await {
			end = Ok(End::Halted);
		}
		if matches!(end, Ok(End::Stopping | End::Halted | End::Broken(_) | End::NotStarted(_))) {
			self.hear_out(said).await;
		}
		match &mut end {
			Ok(End::Broken(why)) => *why = with_errors(why, &self.errors, false),
			Ok(End::NotStarted(why)) => *why = with_errors(why, &self.errors, true),
			_ => {}
		}
		self.used_before = self.run.used;
		end
	}

	async fn is_halted(&self) -> bool {
		let Machine { halted, guild, place, .. } = self.machine;
		let open = halted.ask(guild, &place.runtime, &self.desk.workspace).await;
		open.map(|open| open.is_none()).unwrap_or_else(|error| {
			tracing::warn!(run = %self.run.held.run_id, %error, "Guild does not say why the run is over");
			false
		})
	}

	async fn stay(&mut self, program: &mut Program, news: &mut mpsc::UnboundedReceiver<News>) -> Result<End, Failure> {
		let mut flush = tokio::time::interval(Duration::from_secs(1));
		flush.set_missed_tick_behavior(MissedTickBehavior::Delay);
		let mut refusals = 0;
		// A turn may end before the program has taken the next message.
		let mut early: Option<String> = None;
		loop {
			let said = tokio::select! {
				biased;
				Some(news) = news.recv(), if self.settled => {
					self.pass_on(news, program).await;
					continue;
				}
				_ = flush.tick(), if self.settled && !self.lines.is_empty() => {
					self.send_lines().await;
					continue;
				}
				said = program.said.recv() => said,
			};
			// A session that the program has not named by the end of a good turn does not come any more.
			self.settled |= matches!(said, Some(Said::Turn(Ok(_))));
			match said {
				None => {
					let why = early.unwrap_or_else(|| "The program ended before its turn did".into());
					return Ok(if self.took == 0 { End::NotStarted(why) } else { End::Broken(why) });
				}
				Some(Said::Ready) => {}
				Some(Said::Session(session)) => {
					self.run.session = Some(session);
					self.machine.folder.put_run(&self.run)?;
					let continuation = self.continuation();
					self.lease.say(|said| said.continuation = continuation);
					// If this machine dies, the next run can go on with the session.
					self.lease.now();
					self.settled = true;
					self.messages_taken().await;
				}
				Some(Said::Used(used)) => {
					self.count(used);
					// If this process dies, the next one counts from here.
					if let Err(error) = self.machine.folder.put_run(&self.run) {
						tracing::warn!(%error, "what the run used could not be stored");
					}
					let usage = self.run.used;
					self.lease.say(|said| said.usage = usage);
				}
				Some(Said::Line { kind, text, tool }) => {
					if kind == LogKind::Message && !text.trim().is_empty() {
						let progress = cut(&secrets::remove(text.trim()), 480);
						self.lease.say(|said| said.progress = Some(progress));
					}
					self.line(kind, &text, tool);
				}
				Some(Said::Took(took)) => {
					if self.took == 0 && took > 0 {
						self.runner.began(&self.run.agent);
					}
					self.took = took;
					early = None;
					if self.settled {
						self.messages_taken().await;
					}
				}
				Some(Said::Turn(Err(why))) if self.took == 0 => return Ok(End::NotStarted(why)),
				// It has not seen everything yet, so another turn follows.
				Some(Said::Turn(ended)) if self.took < self.sent => early = ended.err(),
				Some(Said::Turn(Err(why))) => return Ok(End::Broken(why)),
				Some(Said::Turn(Ok(last))) => match self.finish(last).await? {
					Finished::Told => return Ok(End::Told),
					Finished::Over => return Ok(End::Over),
					Finished::Refused { what, why } => {
						self.decided = None;
						self.desk.forget()?;
						refusals += 1;
						if refusals == REFUSALS {
							return Ok(End::Broken(format!("Guild refused `{what}` again and again: {why}")));
						}
						self.tell(program, self.voice.refused(what, &why));
					}
				},
			}
		}
	}

	/// This process stops, and the program is gone. A call to Guild can have held up the last things that it
	/// said, and with them the end of its work.
	async fn hear_out(&mut self, mut said: mpsc::Receiver<Said>) {
		let all = async {
			while let Some(said) = said.recv().await {
				match said {
					Said::Session(session) => self.run.session = Some(session),
					Said::Used(used) => self.count(used),
					Said::Line { kind, text, tool } => self.line(kind, &text, tool),
					Said::Took(took) => self.took = took,
					Said::Turn(Ok(last)) if self.took >= self.sent => self.decided = self.decision(&last),
					Said::Ready | Said::Turn(_) => {}
				}
			}
		};
		if tokio::time::timeout(Duration::from_secs(2), all).await.is_err() {
			tracing::warn!("the program said more than could be read");
		}
	}

	/// Puts what the agent decided on the disk, so that its work is not done again. False if there is
	/// nothing, or if the next run has to decide again.
	async fn keep_decided(&mut self) -> Result<bool, Failure> {
		// It can have decided before the end of its turn. With a message that it has not read, it may decide anew.
		let decided = self.decided.take().or_else(|| self.desk.take().filter(|_| self.took >= self.sent));
		let Some(decision) = decided.filter(Decision::ends_work) else { return Ok(false) };
		let branch = match self.commit(self.title()).await {
			Ok(branch) => branch,
			Err(error) => {
				tracing::warn!(%error, "the files of finished work could not be committed");
				return Ok(false);
			}
		};
		let Outcome::Kept(_, call) = self.outcome(decision, branch).await? else { return Ok(false) };
		self.machine.results.keep(&self.run, call).await?;
		Ok(true)
	}

	fn tell(&mut self, program: &Program, text: String) {
		self.sent += 1;
		let _ = program.tell.send(text);
	}

	async fn pass_on(&mut self, news: News, program: &Program) {
		let (id, agent, held) = (&self.run.held.workspace_id, &self.run.agent, &self.run.held);
		let (guild, patience) = (&self.machine.guild, Duration::from_secs(10));
		let start = self.run.briefing.as_ref();
		let texts = match &news {
			News::Message(item) => {
				// Those that the agent has not taken yet are still in the list, before the new ones.
				let read = |c: Client, cursor| async move {
					let query = GuidanceQuery { state: Some(GuidanceState::Pending), limit: Some(200), cursor };
					c.as_agent(agent).during(held).list_guidance(id, item, &query).await
				};
				guild.every(patience, read).await.map(|messages| {
					let own = messages.into_iter().filter(|message| is_for(message, agent, &self.run.work_item));
					let new = own.filter(|message| self.shown.insert(message.id.clone()));
					let told =
						new.map(|message| (self.voice.message(&message), Some((message.work_item_id, message.id))));
					told.collect()
				})
			}
			News::Answer(ask) if start.is_some_and(|start| has_answer(start, ask)) => return,
			News::Answer(ask) => {
				let read =
					guild.settle(patience, |c: Client| async move { c.as_agent(agent).get_ask(id, ask).await }).await;
				read.map(|ask| vec![(self.voice.answered(&ask), None)])
			}
			News::Moved(part) => {
				let read = guild
					.settle(
						patience,
						|c: Client| async move { c.as_agent(agent).get_work_item(id, part.as_str()).await },
					)
					.await;
				read.map(|part| {
					let new = !start.is_some_and(|start| has_end(start, &part));
					new.then(|| (self.voice.moved(&part), None)).into_iter().collect()
				})
			}
		};
		// Messages stay in Guild, and the next briefing has them.
		let texts = texts.unwrap_or_else(|error| {
			tracing::warn!(%error, ?news, "the news could not be read");
			vec![]
		});
		for (text, message) in texts {
			self.tell(program, text);
			self.messages.extend(message.map(|(item, message)| (self.sent, item, message)));
		}
	}

	/// Tells the senders, and only once the agent has the message. Rule W17.
	async fn messages_taken(&mut self) {
		while self.messages.front().is_some_and(|(at, ..)| *at <= self.took) {
			let (_, item, message) = self.messages.pop_front().expect("it was just seen");
			let (id, agent, held) = (&self.run.held.workspace_id, &self.run.agent, &self.run.held);
			let (item, message) = (&item, &message);
			let take = |c: Client| async move { c.as_agent(agent).during(held).take_guidance(id, item, message).await };
			if let Err(error) = self.machine.guild.settle(Duration::from_secs(10), take).await {
				tracing::warn!(%error, "the sender does not know yet that the agent has the message");
			}
		}
	}

	/// None if the agent ended its turn without a word.
	fn decision(&self, last: &str) -> Option<Decision> {
		let said = Some(last.trim()).filter(|last| !last.is_empty());
		self.desk.take().or_else(|| said.map(|last| Decision::Finish { summary: secrets::remove(last), values: None }))
	}

	fn title(&self) -> String {
		format!("{}\n\nWork item {}", self.item.title, self.item.key)
	}

	/// The turn is over, and nothing waits for the agent. Tells Guild what the agent decided.
	async fn finish(&mut self, last: String) -> Result<Finished, Failure> {
		// If this process stops from here on, the decision is still known.
		self.decided = self.decision(&last);
		self.desk.heard(self.decided.as_ref());
		let Some(decision) = self.decided.clone() else {
			let why = "You ended your turn without a word. Say with `finish` what you did.".into();
			return Ok(Finished::Refused { what: "nothing", why });
		};
		let branch = match self.commit(self.title()).await {
			Ok(branch) => branch,
			// The agent can put right what it did, such as a repository of its own without a commit.
			Err(error) => {
				let why = format!("Your files could not be committed. {error}");
				return Ok(Finished::Refused { what: "commit", why });
			}
		};
		self.send_lines().await;
		let (what, sent) = match self.outcome(decision, branch).await? {
			Outcome::Kept(what, call) => (what, self.call(call).await?),
			Outcome::Direct(what, call) => (what, self.directly(&call).await),
		};
		Ok(match sent {
			Sent::Done => Finished::Told,
			Sent::Over => Finished::Over,
			Sent::Refused(why) => Finished::Refused { what, why },
		})
	}

	async fn outcome(&self, decision: Decision, branch: Option<Branch>) -> Result<Outcome, Failure> {
		let (usage, continuation) = (Some(self.run.used), self.continuation());
		Ok(match decision {
			Decision::Finish { summary, values } => {
				let branch = branch.map(|branch| [("branch", branch.name.into()), ("commit", branch.commit.into())]);
				let values = values.map(|values| ("values", Value::Object(values)));
				let parts = branch.into_iter().flatten().chain(values);
				let output: Map<_, _> = parts.map(|(name, part)| (name.to_owned(), part)).collect();
				let output = Some(output).filter(|output| !output.is_empty()).map(Value::Object);
				let result = Submission { summary: cut(&summary, LONGEST_SUMMARY), output };
				Outcome::Kept(
					"finish",
					Call::Submit(Submit { result, artifacts: vec![], model: None, usage, continuation }),
				)
			}
			Decision::Fail { reason, another_try_may_help } => {
				let failure = failure(self.machine, &self.run, "agent_gave_up", &reason).await;
				let fail = Fail { failure, retryable: another_try_may_help, usage };
				Outcome::Kept("fail", Call::Fail(fail))
			}
			Decision::Wait(until) => Outcome::Direct("wait", Direct::Pause(Pause { until, continuation, usage })),
			Decision::HandOff { to, note } => {
				let hand_off = HandOff { to, note: cut(&note, LONGEST_SUMMARY), usage };
				Outcome::Direct("hand_off", Direct::HandOff(hand_off))
			}
			Decision::Answer(_) | Decision::PassOn(_) => return Err("an answer does not end a run".into()),
		})
	}

	/// Sends an outcome that must arrive even if this process dies now.
	async fn call(&mut self, call: Call) -> Result<Sent, Failure> {
		let answer = self.machine.results.keep(&self.run, call).await?;
		self.kept = true;
		let answer = answer.await.unwrap_or(Answered::Done);
		self.kept = false;
		Ok(match answer {
			Answered::Done => Sent::Done,
			Answered::Refused { ends_run: true, .. } => Sent::Over,
			Answered::Refused { detail, .. } => Sent::Refused(detail),
		})
	}

	/// Sends an outcome that the agent chooses again if this process dies now.
	async fn directly(&mut self, call: &Direct) -> Sent {
		let key = &random();
		loop {
			let wait = match self.machine.guild.client().await {
				Ok(client) => match call.send(&client.as_agent(&self.run.agent), &self.run.held, key).await {
					Ok(_) => return Sent::Done,
					Err(error) if error.ends_run() => return Sent::Over,
					Err(error) => match self.machine.guild.again(&error).await {
						Some(wait) => wait,
						None => return Sent::Refused(error.to_string()),
					},
				},
				Err(_) => Duration::from_secs(5),
			};
			// If an earlier try worked, the next heartbeat ends all this.
			tokio::time::sleep(wait.min(Duration::from_secs(20))).await;
		}
	}

	/// Git goes on to its end, also if this run does not.
	async fn commit(&self, message: String) -> Result<Option<Branch>, Failure> {
		let worktree = self.worktree.clone();
		tokio::spawn(async move { worktree.commit(&message).await }).await?
	}

	/// The files of a run that ends without a result stay on the branch too.
	async fn save_files(&self) {
		if self.agent.program == crate::settings::Program::Commands {
			return;
		}
		if let Err(error) = self.commit(format!("Unfinished work on {}", self.item.key)).await {
			tracing::warn!(%error, "the files could not be committed");
		}
	}

	/// Adds what the process that runs now has used so far.
	fn count(&mut self, used: Usage) {
		// Then a service tells Guild what the run cost, and spend from here is refused.
		let reported = self.run.briefing.as_ref().is_some_and(|briefing| briefing.run.spend_reporter.is_some());
		let before = self.used_before;
		self.run.used = Usage {
			input_tokens: plus(before.input_tokens, used.input_tokens),
			output_tokens: plus(before.output_tokens, used.output_tokens),
			// 0 stands for an unknown cost.
			spend_micros: if self.in_dollars && !reported { plus(before.spend_micros, used.spend_micros) } else { 0 },
		};
	}

	fn continuation(&self) -> Option<String> {
		let program = format!("{:?}", self.agent.program).to_lowercase();
		let since = self.run.session_used.map(|used| (self.run.held.run_id.clone(), used));
		let continuation = Continuation { program, session: self.run.session.clone()?, since };
		serde_json::to_string(&continuation).ok()
	}

	fn line(&mut self, kind: LogKind, text: &str, tool: Option<String>) {
		let stderr = kind == LogKind::Notice;
		let mut text = plain(text);
		if stderr {
			text = self.error_text.clean(&text);
		}
		if text.trim().is_empty() {
			return;
		}
		let room = !self.log_is_full && self.lines.len() < MOST_LINES;
		if stderr {
			if self.errors.len() == ERROR_LINES {
				self.errors.pop_front();
			}
			self.errors.push_back((tail(&text, ERROR_CHARS).to_owned(), room));
		}
		if !room {
			return;
		}
		let text =
			if stderr { tail(&text, LONGEST_TEXT).to_owned() } else { cut(&secrets::remove(&text), LONGEST_TEXT) };
		self.queue(kind, text, tool);
	}

	fn queue(&mut self, kind: LogKind, text: String, tool: Option<String>) {
		self.run.logged += 1;
		let (number, at) = (self.run.logged, Timestamp(jiff::Timestamp::now()));
		self.lines.push_back(LogEntry { number, at, kind, text, tool: tool.map(|tool| cut(&tool, 200)) });
	}

	async fn end_log(&mut self, reason: &str) {
		if self.log_is_full {
			return;
		}
		for (text, logged) in std::mem::take(&mut self.errors) {
			if !logged {
				self.queue(LogKind::Notice, text, None);
			}
		}
		self.queue(LogKind::Error, cut(&secrets::remove(&plain(reason)), LONGEST_TEXT), None);
		self.send_lines().await;
	}

	async fn send_lines(&mut self) {
		while !self.lines.is_empty() {
			let mut size = 0;
			let fits = |entry: &&LogEntry| {
				size += entry.text.len();
				size <= LONGEST_BATCH
			};
			let entries: Vec<_> = self.lines.iter().take(100).take_while(fits).cloned().collect();
			let (Ok(()), Ok(client)) = (self.machine.folder.put_run(&self.run), self.machine.guild.client().await)
			else {
				return;
			};
			match client.as_agent(&self.run.agent).append_run_log(&self.run.held, &AppendLog { entries }).await {
				Ok(position) => {
					let waiting = self.lines.len();
					self.lines.retain(|entry| entry.number > position.stored_through);
					// An earlier process counted lines and died before Guild had them. Guild takes none after a gap.
					let next = position.stored_through + 1;
					if self.lines.front().is_some_and(|first| first.number > next) {
						self.lines.iter_mut().zip(next..).for_each(|(entry, number)| entry.number = number);
						self.run.logged = position.stored_through + self.lines.len() as u64;
					} else if self.lines.len() == waiting {
						return;
					}
				}
				// They wait for the next time.
				Err(error) if self.machine.guild.again(&error).await.is_some() => return,
				Err(error) => {
					tracing::info!(run = %self.run.held.run_id, %error, "Guild takes no more of the log");
					self.log_is_full = true;
					self.lines.clear();
				}
			}
		}
	}
}

fn tokens(sum: Usage, input: u64, output: u64) -> Usage {
	Usage {
		input_tokens: plus(sum.input_tokens, input),
		output_tokens: plus(sum.output_tokens, output),
		spend_micros: 0,
	}
}

enum Finished {
	Told,
	Over,
	Refused { what: &'static str, why: String },
}

/// How Guild hears what the agent decided, with its name for the agent.
enum Outcome {
	/// From the disk, also if this process dies.
	Kept(&'static str, Call),
	Direct(&'static str, Direct),
}

enum Direct {
	Pause(Pause),
	HandOff(HandOff),
}

impl Direct {
	async fn send(&self, client: &Client, run: &Held, key: &str) -> Result<WorkItem, guild_client::Error> {
		match self {
			Self::Pause(pause) => match client.pause_run(run, pause, key).await {
				// A Guild from before 1.0.0-draft.10 waits for all parts. During an update, some of its replicas do.
				Err(error)
					if matches!(pause.until, WaitFor::Children { or_failed: true })
						&& error.code() == Some(ErrorCode::InvalidRequest) =>
				{
					let all = Pause { until: WaitFor::Children { or_failed: false }, ..pause.clone() };
					client.pause_run(run, &all, &format!("{key}-all")).await
				}
				sent => sent,
			},
			Self::HandOff(hand_off) => client.hand_off_run(run, hand_off, key).await,
		}
	}
}

enum Sent {
	Done,
	Over,
	Refused(String),
}

/// Guild lists every message about a work item. One that names nobody is for whoever works on it.
fn is_for(message: &Guidance, agent: &AgentId, own: &WorkItemId) -> bool {
	match (&message.recipient, &message.to) {
		(Some(Party::Agent(to)), _) | (None, Some(to)) => to == agent,
		(Some(Party::Member(_)), _) => false,
		(None, None) => message.work_item_id == *own,
	}
}

/// Whether the run began with this answer. Its event can arrive after that, because the end of other work also looks
/// for what waits.
fn has_answer(start: &Briefing, ask: &AskId) -> bool {
	start.asks.iter().any(|told| told.id == *ask && told.answer.is_some())
}

/// The same for the end of a part. One that was started again since then can have another end.
fn has_end(start: &Briefing, part: &WorkItem) -> bool {
	start.related.iter().any(|told| told.work_item_id == part.id && told.closed)
		&& part.closed_at.is_some_and(|at| at <= start.run.started_at)
}

/// Waits until this process must end.
pub async fn stop(stopping: &mut watch::Receiver<bool>) {
	let _ = stopping.wait_for(|stopping| *stopping).await;
}

/// Whether it can be the id of a session and nothing else.
fn is_name(text: &str) -> bool {
	!text.starts_with('-') && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Without the codes that colour a text in a terminal. A code without its end takes at most the rest of its line.
fn plain(text: &str) -> String {
	let lines: Vec<_> = text.split('\n').map(|line| strip_str(line).to_string()).collect();
	lines.join("\n")
}

fn tail(text: &str, most: usize) -> &str {
	let at = text.char_indices().rev().nth(most - 1).map_or(0, |(at, _)| at);
	&text[at..]
}

fn with_errors(why: &str, errors: &VecDeque<(String, bool)>, release: bool) -> String {
	let why = secrets::ErrorText::default().clean(&plain(why));
	if errors.is_empty() {
		return if release { cut(&why, 2000) } else { why };
	}
	let lines = errors.iter().map(|(text, _)| text.as_str()).collect::<Vec<_>>().join("\n");
	let last = tail(&lines, ERROR_CHARS);
	let why = if release { cut(&why, 1999 - last.chars().count()) } else { why };
	format!("{why}\n{last}")
}

/// The schema counts characters.
pub fn cut(text: &str, most: usize) -> String {
	match text.char_indices().nth(most - 1) {
		Some((at, _)) if text[at..].chars().nth(1).is_some() => format!("{}…", &text[..at]),
		_ => text.into(),
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	#[test]
	fn a_session_cannot_be_an_option() {
		assert!(is_name("0199a213-81c0-7800-8aa1_x"));
		assert!(!["--settings=x", "a b", "../x"].into_iter().any(is_name));
	}

	#[test]
	fn a_message_that_names_somebody_else_is_not_for_this_agent() {
		let id = |kind: &str, last: char| format!("{kind}_01k6z0000000000000000000a{last}");
		let (own, other) = (id("wrk", 'a'), id("wrk", 'b'));
		let (me, you, person) = (id("agt", 'a'), id("agt", 'b'), id("mem", 'a'));
		let to = |kind: &str, id: &str| json!({ "type": kind, "id": id });
		for (item, named, wanted) in [
			(&own, json!({}), true),
			(&other, json!({}), false),
			(&own, json!({ "to": me, "recipient": to("agent", &me) }), true),
			(&other, json!({ "to": me, "recipient": to("agent", &me) }), true),
			(&own, json!({ "to": you, "recipient": to("agent", &you) }), false),
			// A Guild from before `recipient`, and a later version that writes to a person.
			(&own, json!({ "to": you }), false),
			(&other, json!({ "to": me }), true),
			(&own, json!({ "recipient": to("member", &person) }), false),
		] {
			let mut message = json!({
				"id": id("gdn", 'a'), "work_item_id": item, "from": { "type": "system" }, "text": "x",
				"state": "pending", "created_at": "2026-12-27T12:00:00Z",
			});
			message.as_object_mut().unwrap().extend(named.as_object().unwrap().clone());
			let message: Guidance = serde_json::from_value(message).unwrap();
			let (agent, own) = (me.clone().try_into().unwrap(), own.clone().try_into().unwrap());
			assert_eq!(is_for(&message, &agent, &own), wanted, "{message:?}");
		}
	}

	#[test]
	fn a_text_loses_only_its_terminal_codes() {
		for (text, left) in [
			(
				"\x1b[2m12:00\x1b[0m \x1b[1;31mERROR\x1b[0m grün: \x1b[38;5;4m错误\x1b[0m 🦀",
				"12:00 ERROR grün: 错误 🦀",
			),
			("it ends here\x1b[3", "it ends here"),
			("it ends here\x1b", "it ends here"),
			("\x1b[0m", ""),
			// The end of this code is missing, and the next line is still there.
			("a \x1b]0;title\r\n\tb\n", "a \n\tb\n"),
			("\tno code: [31m, a[0] und grün 🦀\r\n\n", "\tno code: [31m, a[0] und grün 🦀\r\n\n"),
		] {
			assert_eq!(plain(text), left, "{text:?}");
		}
	}

	#[test]
	fn the_end_of_a_long_error_fits_in_the_reason() {
		let line = "ü".repeat(5000);
		let errors = VecDeque::from([(line, true), ("last".to_owned(), false)]);
		let note = with_errors("Ended", &errors, true);
		assert_eq!(note.chars().count(), "Ended\n".len() + ERROR_CHARS);
		assert!(note.ends_with("ü\nlast"));
	}

	#[test]
	fn a_text_is_cut_between_characters() {
		assert_eq!([cut("grün", 4), cut("grüner", 4), cut("", 4)], ["grün", "grü…", ""]);
	}
}
