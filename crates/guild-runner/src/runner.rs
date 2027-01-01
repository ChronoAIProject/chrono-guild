//! Keeps the connection to Guild, and starts what its events ask for.

use std::{
	collections::{BTreeMap, BTreeSet, HashMap, HashSet, hash_map::Entry},
	sync::{
		Arc, Mutex,
		atomic::{AtomicU8, Ordering},
	},
	time::{Duration, SystemTime},
};

use guild_client::{
	Client, Error, Events, Heard, Held, Reconnect,
	contract::{
		ask::{Ask, AskQuery, AskState},
		common::*,
		error::ErrorCode,
		event::{Event, EventBody},
		ids::*,
		lifecycle::Status,
		org::Workspace,
		request::Received,
		runtime::{Acknowledge, AgentState, PutAgent},
		work::*,
	},
};
use tokio::{
	sync::{Notify, Semaphore, mpsc, watch},
	task::JoinSet,
	time::Instant,
};

use crate::{
	answer,
	guild::{Guild, NoAnswer, random},
	halted::Halted,
	place::Place,
	program,
	results::Results,
	settings::{Agent, Failure, Program, Settings},
	state::{self, Folder},
	tools::Tools,
	work::{Machine, News, cut, stop, work},
	worktree::{self, Locks, Worktree},
};

/// A stream that is silent for longer is dead.
const SILENCE: Duration = Duration::from_secs(45);
/// A slow look for offers that were lost. Events are the normal way.
const LOOK_AGAIN: Duration = Duration::from_secs(300);
/// How often to say that the stream arrives. Guild closes it after 3 minutes without.
const CONFIRM: Duration = Duration::from_secs(60);
/// How long one list may take.
const PATIENCE: Duration = Duration::from_secs(60);
const ANSWERS_AT_ONCE: usize = 2;
/// More than an agent has room for.
const ENOUGH_WORK: u32 = 50;

struct Active {
	agent: AgentId,
	work_item: WorkItemId,
	news: mpsc::UnboundedSender<News>,
	over: watch::Sender<bool>,
}

#[derive(Default)]
struct Room {
	/// Work that an agent has or tries to get.
	busy: HashSet<(AgentId, WorkItemId)>,
	/// Offers that could not be taken. Guild repeats them only after minutes.
	missed: BTreeMap<AgentId, Missed>,
}

#[derive(Default)]
struct Missed {
	items: Vec<WorkItemId>,
	/// There were more than fit into the list. Then only Guild knows them all.
	more: bool,
}

impl Room {
	/// Whether the agent can take this work now. An offer that it cannot take is remembered, also one for work that it
	/// tries to get. That work can have gone to somebody else and come back since.
	fn take(&mut self, at_once: u32, agent: &AgentId, item: &WorkItemId) -> bool {
		let work = (agent.clone(), item.clone());
		let has_room = self.busy.iter().filter(|(who, _)| who == agent).count() < at_once as usize;
		if has_room && !self.busy.contains(&work) {
			return self.busy.insert(work);
		}
		let missed = self.missed.entry(agent.clone()).or_default();
		if !missed.items.contains(item) {
			if missed.items.len() < ENOUGH_WORK as usize {
				missed.items.push(item.clone());
			} else {
				missed.more = true;
			}
		}
		false
	}

	/// Gives the room back. Returns what the agent missed since the last time.
	fn leave(&mut self, agent: &AgentId, item: &WorkItemId) -> Missed {
		self.busy.remove(&(agent.clone(), item.clone()));
		self.missed.remove(agent).unwrap_or_default()
	}
}

/// A question that is being answered.
#[derive(Default)]
struct Answering {
	/// Which agent was asked again meanwhile. A question can go to another agent and come back.
	again: Option<AgentId>,
	news: Arc<Notify>,
}

/// A removed agent still counts as registered. Ignore older events on reconnect.
struct Registered {
	place: usize,
	revision: Revision,
	removed: bool,
}

pub struct Runner {
	pub machine: Machine,
	/// By the id in Guild.
	agents: Mutex<BTreeMap<AgentId, Registered>>,
	active: Mutex<HashMap<RunId, Active>>,
	room: Mutex<Room>,
	asks: Mutex<HashMap<AskId, Answering>>,
	answering: Semaphore,
	tasks: Mutex<JoinSet<()>>,
	/// Runs of an earlier process whose agents are not registered yet.
	earlier: Mutex<Vec<state::Run>>,
	/// How often to say again what the agents support, because Guild was too old to know it.
	unsaid: AtomicU8,
}

pub async fn run(settings: Settings, guild: Arc<Guild>, stopping: watch::Receiver<bool>) -> Result<(), Failure> {
	let (folder, _lock) = Folder::open(&settings.folder)?;
	let runs = folder.runs()?;
	// A program of an earlier process must not go on without its lease.
	end_all(&folder).await?;
	folder.drop_looks()?;
	folder.drop_starts()?;
	for repository in settings.agents.iter().filter_map(|agent| agent.repository.as_deref()).collect::<BTreeSet<_>>() {
		if let Err(error) = worktree::forget_gone(repository, &folder).await {
			tracing::warn!(%error, repository = %repository.display(), "the repository still names old folders");
		}
	}
	let mut waits = stopping.clone();
	let place = tokio::select! {
		place = find(&guild, &settings) => place?,
		() = stop(&mut waits) => return Ok(()),
	};
	let results = Results::open(folder.outbox(), guild.clone()).await?;
	let tools = Tools::serve(guild.clone()).await?;
	let machine = Machine {
		settings,
		place,
		guild,
		folder,
		tools,
		results,
		folders: Locks::new(),
		halted: Arc::new(Halted::default()),
		stopping: stopping.clone(),
	};
	let runner = Arc::new(Runner {
		machine,
		agents: Mutex::default(),
		active: Mutex::default(),
		room: Mutex::default(),
		asks: Mutex::default(),
		answering: Semaphore::new(ANSWERS_AT_ONCE),
		tasks: Mutex::default(),
		earlier: Mutex::new(runs),
		unsaid: AtomicU8::new(0),
	});
	let sender = runner.clone();
	let ended = tokio::select! {
		ended = runner.clone().connected() => ended,
		() = async { sender.machine.results.send().await } => unreachable!("it never ends"),
		() = stop(&mut waits) => Ok(()),
	};
	if !*stopping.borrow() {
		return ended;
	}
	tracing::info!("stopping");
	let mut tasks = std::mem::take(&mut *lock(&runner.tasks));
	let all = async { while tasks.join_next().await.is_some() {} };
	if tokio::time::timeout(Duration::from_secs(20), all).await.is_err() {
		tracing::warn!("some work did not stop in time");
		tasks.shutdown().await;
	}
	end_all(&runner.machine.folder).await?;
	for _ in 0..5 {
		match runner.machine.results.once().await {
			Ok(None) => return Ok(()),
			Ok(Some(wait)) => tokio::time::sleep(wait.max(Duration::from_secs(1))).await,
			Err(error) => tracing::warn!(%error, "results wait"),
		}
	}
	tracing::warn!("results stay in the folder until the next start");
	Ok(())
}

/// Waits for Guild for as long as it does not answer.
async fn find(guild: &Guild, settings: &Settings) -> Result<Place, Failure> {
	loop {
		match Place::find(guild, settings).await {
			Err(error) if error.is::<NoAnswer>() => tracing::warn!(%error, "this is tried again"),
			found => return found,
		}
		tokio::time::sleep(Duration::from_secs(5)).await;
	}
}

/// Ends every program that is still on record.
async fn end_all(folder: &Folder) -> Result<(), Failure> {
	for mark in folder.processes()? {
		mark.kill().await?;
		folder.done_process(&mark)?;
	}
	Ok(())
}

/// Whether Guild refused a call because the stream in it is closed.
fn is_closed(error: &Failure) -> bool {
	error.downcast_ref().and_then(Error::code) == Some(ErrorCode::InvalidState)
}

/// Whether Guild does not know the field yet.
fn is_older(error: &Failure) -> bool {
	matches!(error.downcast_ref(), Some(Error::Refused(refusal))
		if refusal.problem.errors.iter().any(|error| error.field == "/supports"))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
	mutex.lock().expect("nobody panics while it is held")
}

impl Runner {
	async fn connected(self: Arc<Self>) -> Result<(), Failure> {
		let all = self.machine.settings.agents.len();
		let mut known = self.register().await;
		while known == 0 {
			tokio::time::sleep(Duration::from_secs(10)).await;
			known = self.register().await;
		}
		let runner = self.clone();
		self.spawn(async move {
			let Machine { place, guild, settings, .. } = &runner.machine;
			match place.same_names(guild, settings).await {
				Ok(said) => said.iter().for_each(|said| tracing::warn!("{said}")),
				Err(error) => tracing::debug!(%error, "nobody knows whether another agent has the same name"),
			}
		});
		// An outcome from before must be there before anybody looks whether its run is still active.
		while !matches!(self.machine.results.once().await, Ok(None)) {
			tokio::time::sleep(Duration::from_secs(2)).await;
		}
		self.go_on_with_known().await?;
		if known < all {
			let runner = self.clone();
			// The others do not wait for them.
			self.spawn(async move {
				let mut stopping = runner.machine.stopping.clone();
				loop {
					tracing::warn!("some agents are not registered, so this is tried again");
					tokio::select! {
						() = stop(&mut stopping) => return,
						() = tokio::time::sleep(Duration::from_secs(10)) => {}
					}
					let known = runner.register().await;
					if let Err(error) = runner.go_on_with_known().await {
						tracing::warn!(%error, "an earlier run does not go on");
					}
					runner.look();
					if known == all {
						return;
					}
				}
			});
		}
		for event in self.machine.folder.events()? {
			self.handle(&event);
			self.machine.folder.done_event(&event.id)?;
		}
		self.tidy().await;
		let mut reconnect = Reconnect::default();
		loop {
			let begun = Instant::now();
			let wait = match self.open().await {
				Ok((stream, id)) => match self.listen(stream, id.clone()).await {
					Ok(()) if self.taken(&id, begun.elapsed()).await => {
						tracing::warn!("another process with these settings took the stream");
						reconnect.failed(None)
					}
					Ok(()) => reconnect.ended(begun.elapsed()),
					Err(error) => {
						// The next stream can bring the same at once.
						tracing::warn!(%error, "the stream was given up");
						reconnect.failed(None)
					}
				},
				Err(error) => {
					tracing::warn!(%error, "no stream was opened");
					let told = match error.downcast_ref() {
						Some(error) => self.machine.guild.again(error).await,
						None => None,
					};
					reconnect.failed(told)
				}
			};
			tokio::time::sleep(wait).await;
		}
	}

	/// Runs of an earlier process, as soon as Guild knows their agents. The others wait.
	async fn go_on_with_known(self: &Arc<Self>) -> Result<(), Failure> {
		let all = lock(&self.agents).len() == self.machine.settings.agents.len();
		let (now, later) = std::mem::take(&mut *lock(&self.earlier))
			.into_iter()
			.partition(|run| all || lock(&self.agents).contains_key(&run.agent));
		*lock(&self.earlier) = later;
		for run in now {
			self.clone().go_on(run).await?;
		}
		Ok(())
	}

	/// Remember what Guild said in a registration or a later event. Report a removal once per process.
	fn registered(&self, id: &AgentId, place: usize, revision: Revision, removed: bool) {
		let mut agents = lock(&self.agents);
		let previous = agents.get(id);
		if previous.is_some_and(|old| old.revision >= revision) {
			return;
		}
		if previous.is_none_or(|old| old.removed != removed) {
			let name = &self.machine.settings.agents[place].name;
			if removed {
				tracing::warn!(agent = %id, name, "removed from the workspace by a person");
			} else {
				tracing::info!(agent = %id, name, "registered");
			}
		}
		agents.insert(id.clone(), Registered { place, revision, removed });
	}

	/// How many agents Guild knows now. Rule W16 is kept by the person who wrote the settings.
	async fn register(&self) -> usize {
		for n in 0..self.machine.place.agents.len() {
			self.register_agent(n, false).await;
		}
		lock(&self.agents).len()
	}

	async fn register_agent(&self, n: usize, resume: bool) -> bool {
		let Place { runtime, agents } = &self.machine.place;
		let (agent, at) = (&self.machine.settings.agents[n], &agents[n]);
		// A reconnect can register this agent while its program is being checked.
		let _updating = at.updating.lock().await;
		let mut body = at.agent.clone();
		if !resume && let Some(why) = &lock(&at.startup).paused {
			body.state = Some(AgentState::Paused);
			body.description = cut(&format!("The program could not start. {why}\n\n{}", agent.description), 2000);
		}
		let put = async |said: &PutAgent| {
			let put = |c: Client| async move { c.put_agent(&at.workspace, runtime, &agent.id, said).await };
			self.machine.guild.settle(Duration::from_secs(5), put).await
		};
		let mut known = put(&body).await;
		if known.as_ref().is_err_and(is_older) {
			tracing::info!("this Guild is older than the runner, and gives its agents no work that requires a value");
			self.unsaid.store(2, Ordering::Relaxed);
			body.supports.clear();
			known = put(&body).await;
		}
		match known {
			Ok(known) => {
				self.registered(&known.id, n, known.revision, known.removed.is_some());
				if resume {
					lock(&at.startup).paused = None;
				}
				true
			}
			Err(error) => {
				tracing::warn!(name = agent.name, %error, "this agent is not registered");
				false
			}
		}
	}

	pub fn began(&self, agent: &AgentId) {
		let n = lock(&self.agents)[agent].place;
		lock(&self.machine.place.agents[n].startup).began();
	}

	pub fn pause(self: &Arc<Self>, agent: &AgentId, why: &str) {
		let n = lock(&self.agents)[agent].place;
		let at = &self.machine.place.agents[n];
		{
			let mut startup = lock(&at.startup);
			if startup.paused.is_some() {
				return;
			}
			startup.paused = Some(why.to_owned());
		}
		tracing::warn!(%agent, %why, "the program could not start, so the agent takes no more work");
		let (runner, agent) = (self.clone(), agent.clone());
		self.spawn(async move {
			let Machine { settings, place, guild, halted, .. } = &runner.machine;
			let at = &place.agents[n];
			let workspace = &at.workspace;
			let mut stopping = runner.machine.stopping.clone();
			loop {
				runner.register_agent(n, false).await;
				let wait = lock(&at.startup).next_wait();
				tokio::select! {
					() = stop(&mut stopping) => return,
					() = tokio::time::sleep(wait) => {}
				}
				let open = tokio::select! {
					() = stop(&mut stopping) => return,
					result = halted.ask(guild, &place.runtime, workspace) => result,
				};
				if !matches!(open, Ok(Some(_))) || lock(&runner.agents)[&agent].removed {
					continue;
				}
				let until = async {
					tokio::select! {
						() = stop(&mut stopping) => {},
						() = halted.until(workspace, true) => {},
					}
				};
				let ready = program::check(&runner.machine, &agent, &settings.agents[n], until).await;
				if *stopping.borrow() {
					return;
				}
				if ready {
					break;
				}
			}
			while !runner.register_agent(n, true).await {
				tokio::select! {
					() = stop(&mut stopping) => return,
					() = tokio::time::sleep(Duration::from_secs(2)) => {}
				}
			}
			tracing::info!(%agent, "the program starts again");
			runner.look_for(workspace.clone(), vec![agent]);
		});
	}

	async fn open(&self) -> Result<(Events, StreamId), Failure> {
		let runtime = &self.machine.place.runtime;
		let stream = self.machine.guild.client().await?.stream_runtime_events(runtime).await?;
		let id = stream.stream_id().cloned().ok_or("the stream has no id")?;
		Ok((stream, id))
	}

	/// Whether another process took this stream. If nobody can tell now, none did.
	async fn taken(&self, stream: &StreamId, lasted: Duration) -> bool {
		let Ok(client) = self.machine.guild.client().await else { return false };
		let ask = client.confirm_stream(&self.machine.place.runtime, stream);
		let Ok(Err(error)) = tokio::time::timeout(Duration::from_secs(5), ask).await else { return false };
		// An older Guild does not know the call, or does not say why. There it counts as taken if it closed soon.
		let older = matches!(&error, Error::Refused(refusal) if refusal.problem.conflict.is_none()
			&& matches!(refusal.problem.code, ErrorCode::NotFound | ErrorCode::InvalidState));
		error.replaced() || (older && lasted < SILENCE)
	}

	/// Until the stream ends. It fails only if the runner cannot go on with what the stream brings.
	async fn listen(self: &Arc<Self>, stream: Events, id: StreamId) -> Result<(), Failure> {
		tracing::info!("connected");
		// A Guild that was too old is perhaps updated now. An old replica beside the new one can still drop what it
		// does not know, so the agents say it twice.
		if self.unsaid.load(Ordering::Relaxed) > 0 {
			self.unsaid.fetch_sub(1, Ordering::Relaxed);
			let runner = self.clone();
			self.spawn(async move {
				runner.register().await;
			});
		}
		// Offers can have been lost while nobody listened.
		self.look();
		let (through, stored) = mpsc::unbounded_channel();
		tokio::select! {
			ended = self.follow(stream, through) => ended,
			refused = self.acknowledge(id.clone(), stored) => refused,
			() = self.confirm(id) => Ok(()),
		}
	}

	/// Tells Guild how far the events are stored, a few at a time. A busy Guild is told again, and the stream stays
	/// open meanwhile, because a new one costs Guild far more. Ends when Guild takes nothing more for this stream.
	async fn acknowledge(
		&self,
		stream_id: StreamId,
		mut stored: mpsc::UnboundedReceiver<(WorkspaceId, Sequence)>,
	) -> Result<(), Failure> {
		let runtime = &self.machine.place.runtime;
		while let Some(first) = stored.recv().await {
			tokio::time::sleep(Duration::from_millis(300)).await;
			let mut newest = BTreeMap::from([first]);
			while let Ok((workspace, through)) = stored.try_recv() {
				newest.insert(workspace, through);
			}
			for (workspace_id, through) in newest {
				let body = &Acknowledge { stream_id: stream_id.clone(), workspace_id, through };
				let tell = |c: Client| async move { c.acknowledge_events(runtime, body).await };
				match self.machine.guild.settle(Duration::MAX, tell).await {
					Err(error) if is_closed(&error) => return Ok(()),
					told => told?,
				};
			}
		}
		Ok(())
	}

	/// Lets Guild notice when this machine sleeps or has no network. Nobody closes the stream then.
	/// Ends when Guild has closed the stream.
	async fn confirm(&self, stream: StreamId) {
		let (runtime, stream) = (&self.machine.place.runtime, &stream);
		loop {
			let last = SystemTime::now();
			let tell = |c: Client| async move { c.confirm_stream(runtime, stream).await };
			match self.machine.guild.settle(PATIENCE, tell).await {
				Err(error) if is_closed(&error) => return,
				// An older Guild does not know the call. A replica of it can also answer in the middle of an update.
				Err(error) => tracing::debug!(%error, "the stream could not be confirmed"),
				Ok(()) => {}
			}
			// In short steps, because the clock for a sleep can stand still while the machine itself sleeps.
			while last.elapsed().is_ok_and(|passed| passed < CONFIRM) {
				tokio::time::sleep(Duration::from_secs(5)).await;
			}
		}
	}

	async fn follow(
		self: &Arc<Self>,
		mut stream: Events,
		through: mpsc::UnboundedSender<(WorkspaceId, Sequence)>,
	) -> Result<(), Failure> {
		let opened = Instant::now();
		let mut look = tokio::time::interval_at(opened + LOOK_AGAIN, LOOK_AGAIN);
		loop {
			let heard = tokio::select! {
				heard = tokio::time::timeout(SILENCE, stream.next()) => heard,
				_ = look.tick() => {
					self.look();
					continue;
				}
			};
			let heard = match heard {
				Ok(Ok(Some(heard))) => heard,
				Ok(Ok(None)) => return Ok(()),
				Ok(Err(error @ Error::NoAnswer(_))) => {
					let seconds = opened.elapsed().as_secs();
					tracing::info!(%error, seconds, "the stream was cut off, and the runner opens it again");
					return Ok(());
				}
				Ok(Err(error)) => return Err(error.into()),
				Err(_) => {
					tracing::info!("the stream is silent");
					return Ok(());
				}
			};
			match heard {
				Heard::Alive => {}
				Heard::ReadAgain { .. } => self.look(),
				Heard::Event(Received::Known(event)) => {
					// On the disk before Guild may forget it. Rule W2.
					self.machine.folder.put_event(&event)?;
					self.handle(&event);
					self.machine.folder.done_event(&event.id)?;
					let _ = through.send((event.workspaceid.clone(), event.sequence));
				}
				Heard::Event(unknown) => {
					if let Some(position) = unknown.position() {
						let _ = through.send(position);
					}
				}
			}
		}
	}

	/// Starts what the event asks for, and does not wait for it. Doing it twice changes nothing. Rule W3.
	fn handle(self: &Arc<Self>, event: &Event) {
		let workspace = &event.workspaceid;
		if let EventBody::AskCreated(ask)
		| EventBody::AskAnswered(ask)
		| EventBody::AskCanceled(ask)
		| EventBody::AskEscalated(ask) = &event.body
			&& let Some(answering) = lock(&self.asks).get(&ask.id)
		{
			answering.news.notify_one();
		}
		match &event.body {
			EventBody::WorkItemOffered(offered) => {
				for candidate in &offered.candidates {
					if let Party::Agent(agent) = candidate {
						self.start(agent, workspace, &offered.work_item.id);
					}
				}
			}
			EventBody::AskCreated(ask) => {
				if let Party::Agent(agent) = &ask.to {
					self.answer(agent, &ask.id);
				}
			}
			EventBody::AskAnswered(ask) => {
				let asked = |active: &Active| {
					ask.from == Actor::Agent(active.agent.clone())
						&& Some(&active.work_item) == ask.work_item_id.as_ref()
				};
				self.tell(asked, News::Answer(ask.id.clone()));
			}
			EventBody::GuidanceSent(message) => {
				if let Some(run) = &message.run_id
					&& let Some(active) = lock(&self.active).get(run)
				{
					let _ = active.news.send(News::Message(message.work_item_id.clone()));
				}
			}
			EventBody::WorkItemMoved(moved) => {
				let item = &moved.work_item;
				if let Some(run) = &moved.run
					&& matches!(run.state, RunState::Revoked | RunState::Expired)
					&& let Some(active) = lock(&self.active).get(&run.id)
				{
					active.over.send_replace(true);
				}
				if item.is_over() || item.status == Status::Waiting {
					self.tell(
						|active| item.parent_id.as_ref() == Some(&active.work_item),
						News::Moved(item.id.clone()),
					);
				}
				if item.is_over() {
					self.spawn({
						let (runner, item, key) = (self.clone(), item.id.clone(), item.key.clone());
						async move { runner.close(&item, &key).await }
					});
				}
			}
			EventBody::AgentUpdated(change) if change.runtime_id == self.machine.place.runtime => {
				let id = &change.change.id;
				let place = lock(&self.agents).get(id).map(|known| known.place);
				if let Some(place) = place {
					self.registered(id, place, change.change.revision, change.removed);
				}
			}
			EventBody::ConnectionUpdated(connection) if connection.connected => self.spawn({
				let runner = self.clone();
				async move {
					runner.register().await;
					runner.look();
				}
			}),
			// It ends what goes on there, or finds what waited.
			EventBody::WorkspaceUpdated(workspace)
				if workspace.change.fields.iter().any(|field| field == "stopped") =>
			{
				self.look();
			}
			_ => {}
		}
	}

	fn tell(&self, who: impl Fn(&Active) -> bool, news: News) {
		for active in lock(&self.active).values().filter(|active| who(active)) {
			let _ = active.news.send(news.clone());
		}
	}

	fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
		if !*self.machine.stopping.borrow() {
			let mut tasks = lock(&self.tasks);
			while tasks.try_join_next().is_some() {}
			tasks.spawn(task);
		}
	}

	fn settings(&self, agent: &AgentId) -> Option<Agent> {
		let agents = lock(&self.agents);
		let known = agents.get(agent)?;
		let at = &self.machine.place.agents[known.place];
		(!known.removed && lock(&at.startup).paused.is_none())
			.then(|| self.machine.settings.agents[known.place].clone())
	}

	fn workspace(&self, agent: &AgentId) -> Option<WorkspaceId> {
		let place = lock(&self.agents).get(agent)?.place;
		Some(self.machine.place.agents[place].workspace.clone())
	}

	/// Looks for work and questions that wait for the agents, and whether somebody still waits for the answers that
	/// they work on.
	fn look(self: &Arc<Self>) {
		lock(&self.asks).values().for_each(|answering| answering.news.notify_one());
		let mut ours = BTreeMap::<_, Vec<_>>::new();
		for (agent, known) in lock(&self.agents).iter() {
			if !known.removed {
				ours.entry(self.machine.place.agents[known.place].workspace.clone()).or_default().push(agent.clone());
			}
		}
		for (workspace, agents) in ours {
			self.look_for(workspace, agents);
		}
	}

	/// Looks for what waits for these agents of one workspace.
	fn look_for(self: &Arc<Self>, workspace: WorkspaceId, agents: Vec<AgentId>) {
		let runner = self.clone();
		self.spawn(async move {
			let Machine { halted, guild, place, .. } = &runner.machine;
			let open = match halted.ask(guild, &place.runtime, &workspace).await {
				Ok(Some(open)) => open,
				Ok(None) => return,
				Err(error) => return tracing::warn!(%workspace, %error, "the workspace could not be read"),
			};
			tokio::join!(runner.look_for_work(&workspace, &agents), runner.look_for_asks(&open, &agents));
		});
	}

	async fn look_for_work(self: &Arc<Self>, workspace: &WorkspaceId, agents: &[AgentId]) {
		let runtime = &self.machine.place.runtime;
		let query = &WorkItemQuery { claimable: Some(true), limit: Some(ENOUGH_WORK), ..Default::default() };
		// An older Guild refuses it, and on a long list much work for one agent can hide that of the others.
		let read = |c: Client| async move { c.as_runtime(runtime).list_work_items(workspace, query).await };
		let all = if agents.len() > 1 { self.machine.guild.settle(PATIENCE, read).await.ok() } else { None };
		if let Some(whole) = all.filter(|page| page.next_cursor.is_none()) {
			for item in &whole.items {
				item.claimable_by.iter().for_each(|agent| self.start(agent, workspace, &item.id));
			}
			return;
		}
		for agent in agents {
			let (runner, workspace, query, agent) = (self.clone(), workspace.clone(), query.clone(), agent.clone());
			self.spawn(async move {
				let (id, who, mut query, mut seen) = (&workspace, &agent, query, 0);
				// The end of each work looks again. A page of large ones has fewer than its limit.
				while seen < ENOUGH_WORK {
					let asked = &query;
					let read = |c: Client| async move { c.as_agent(who).list_work_items(id, asked).await };
					let page = match runner.machine.guild.settle(PATIENCE, read).await {
						Ok(page) => page,
						Err(error) => return tracing::warn!(%agent, %error, "offers could not be listed"),
					};
					// More than this would not fit into what the agent missed, and then a refusal would look again at once.
					page.items
						.iter()
						.take((ENOUGH_WORK - seen) as usize)
						.for_each(|item| runner.start(who, id, &item.id));
					seen += page.items.len() as u32;
					query.cursor = page.next_cursor;
					if query.cursor.is_none() {
						return;
					}
				}
			});
		}
	}

	async fn look_for_asks(self: &Arc<Self>, workspace: &Workspace, agents: &[AgentId]) {
		let (runtime, id) = (&self.machine.place.runtime, &workspace.id);
		let open = &AskQuery { state: Some(AskState::Open), limit: Some(50), ..Default::default() };
		let mut lists = vec![];
		// Guild reads the work behind each question. So one list for everyone is the cheapest while it is short, and a
		// longer one costs more than a list for each agent.
		let read = |c: Client| async move { c.as_runtime(runtime).list_asks(id, open).await };
		let all = if agents.len() > 1 { self.machine.guild.settle(PATIENCE, read).await.ok() } else { None };
		match all.filter(|page| page.next_cursor.is_none()) {
			Some(whole) => self.answer_all(&whole.items),
			None => lists.extend(agents.iter().map(|agent| (agent, false))),
		}
		// A list leaves out what the coordinator is asked, unless it is wanted.
		if let Some(agent) = workspace.coordinator.as_ref().filter(|agent| agents.contains(agent)) {
			lists.push((agent, true));
		}
		for (agent, to_coordinator) in lists {
			let query = AskQuery { to_id: Some(agent.to_string()), to_coordinator, ..open.clone() };
			let (runner, id, agent) = (self.clone(), id.clone(), agent.clone());
			self.spawn(async move {
				let (id, query, who) = (&id, &query, &agent);
				let read = |c: Client, cursor| async move {
					c.as_agent(who).list_asks(id, &AskQuery { cursor, ..query.clone() }).await
				};
				match runner.machine.guild.every(PATIENCE, read).await {
					Ok(asks) => runner.answer_all(&asks),
					Err(error) => tracing::warn!(%agent, %error, "questions could not be listed"),
				}
			});
		}
	}

	fn answer_all(self: &Arc<Self>, asks: &[Ask]) {
		for ask in asks {
			if let Party::Agent(agent) = &ask.to {
				self.answer(agent, &ask.id);
			}
		}
	}

	/// Claims the work item if the agent is ours and has room.
	fn start(self: &Arc<Self>, agent: &AgentId, workspace: &WorkspaceId, item: &WorkItemId) {
		let Some(settings) = self.settings(agent) else { return };
		if !lock(&self.room).take(settings.at_once, agent, item) {
			return;
		}
		let (runner, agent, workspace, item) = (self.clone(), agent.clone(), workspace.clone(), item.clone());
		self.spawn(async move {
			let claimed = runner.claim(&settings, &agent, &workspace, &item).await;
			let missed = lock(&runner.room).leave(&agent, &item);
			// The end of work looks for everything that waits. After a claim that failed nobody looks.
			if let Err(error) = claimed {
				tracing::info!(%agent, work_item = %item, %error, "not claimed");
				if missed.more {
					runner.look_for(workspace, vec![agent]);
				} else {
					missed.items.iter().for_each(|item| runner.start(&agent, &workspace, item));
				}
			}
		});
	}

	async fn claim(
		self: &Arc<Self>,
		settings: &Agent,
		agent: &AgentId,
		workspace: &WorkspaceId,
		item: &WorkItemId,
	) -> Result<(), Failure> {
		let body = &Claim {
			lease_seconds: Some(self.machine.settings.lease_seconds),
			accepts_guidance: settings.program != Program::Commands,
		};
		let (key, sent) = (&random(), Instant::now());
		let claim = |c: Client| async move {
			let client = c.as_agent(agent);
			if settings.program == Program::Commands {
				client.claim_work_item_with_input(workspace, item, body, key).await
			} else {
				client.claim_work_item(workspace, item, body, key).await.map(|briefing| (briefing, None))
			}
		};
		// Guild may have it although no answer came. A repeat with the same key gets the same run.
		let patience = Duration::from_secs(self.machine.settings.lease_seconds.into());
		let (briefing, raw_input) = self.machine.guild.settle(patience, claim).await?;
		let key = briefing.work_item.key.clone();
		let run = state::Run {
			agent: agent.clone(),
			held: Held::from(&briefing),
			work_item: item.clone(),
			briefing: Some(briefing),
			raw_input,
			session: None,
			session_used: None,
			logged: 0,
			used: Usage::default(),
		};
		self.machine.folder.put_run(&run)?;
		tracing::info!(%agent, work_item = %item, %key, run = %run.held.run_id, "claimed");
		self.work(settings, run, false, sent).await;
		Ok(())
	}

	async fn work(self: &Arc<Self>, settings: &Agent, run: state::Run, again: bool, sent: Instant) {
		let (news, inbox) = mpsc::unbounded_channel();
		// One can have arrived between the claim and now.
		let _ = news.send(News::Message(run.work_item.clone()));
		let over = watch::Sender::new(false);
		let (id, agent) = (run.held.run_id.clone(), run.agent.clone());
		let active = Active { agent: agent.clone(), work_item: run.work_item.clone(), news, over: over.clone() };
		lock(&self.active).insert(id.clone(), active);
		if let Err(error) = work(self, settings, run, again, sent, over, inbox).await {
			tracing::error!(run = %id, %error, "the run broke");
		}
		lock(&self.active).remove(&id);
		// Something else can wait for the room that is free now.
		let runner = self.clone();
		self.spawn(async move {
			tokio::time::sleep(Duration::from_millis(200)).await;
			if let Some(workspace) = runner.workspace(&agent) {
				runner.look_for(workspace, vec![agent]);
			}
		});
	}

	/// A run that an earlier process of this program held.
	async fn go_on(self: Arc<Self>, run: state::Run) -> Result<(), Failure> {
		let sent = Instant::now();
		let beat = &Heartbeat { lease_seconds: Some(self.machine.settings.lease_seconds), ..Default::default() };
		let held = &run;
		let keep = |c: Client| async move { c.as_agent(&held.agent).heartbeat_run(&held.held, beat).await };
		let kept =
			self.machine.guild.settle(Duration::from_secs(self.machine.settings.lease_seconds.into()), keep).await;
		let active = kept.is_ok_and(|run| run.state == RunState::Active);
		// Only a run that goes on takes room, because nobody gives back the room of one that is over.
		let settings = self.settings(&run.agent).filter(|_| active);
		let Some(settings) =
			settings.filter(|settings| lock(&self.room).take(settings.at_once, &run.agent, &run.work_item))
		else {
			tracing::info!(run = %run.held.run_id, "this run of an earlier process is over");
			return Ok(self.machine.folder.done_run(&run.held.run_id)?);
		};
		let what =
			if run.session.is_some() { "in its session" } else { "from the start, because it had no session yet" };
		tracing::info!(run = %run.held.run_id, "this run of an earlier process goes on {what}");
		let runner = self.clone();
		self.spawn(async move {
			let (agent, item) = (run.agent.clone(), run.work_item.clone());
			runner.work(&settings, run, true, sent).await;
			lock(&runner.room).leave(&agent, &item);
		});
		Ok(())
	}

	fn answer(self: &Arc<Self>, agent: &AgentId, ask: &AskId) {
		if self.settings(agent).is_none() {
			return;
		}
		let news = match lock(&self.asks).entry(ask.clone()) {
			Entry::Occupied(mut answering) => {
				answering.get_mut().again = Some(agent.clone());
				return;
			}
			Entry::Vacant(new) => new.insert(Answering::default()).news.clone(),
		};
		let (runner, agent, ask) = (self.clone(), agent.clone(), ask.clone());
		self.spawn(async move {
			let mut next = Some(agent);
			while let Some(agent) = next {
				if let (Some(settings), Some(workspace)) = (runner.settings(&agent), runner.workspace(&agent)) {
					let _turn = if settings.program == Program::Commands {
						None
					} else {
						runner.answering.acquire().await.ok()
					};
					if let Err(error) =
						answer::answer(&runner.machine, &workspace, &settings, &agent, &ask, &news).await
					{
						tracing::warn!(%agent, %ask, %error, "no answer");
					}
				}
				let mut asks = lock(&runner.asks);
				next = asks.get_mut(&ask).and_then(|answering| answering.again.take());
				if next.is_none() {
					asks.remove(&ask);
				}
			}
		});
	}

	/// Folders of work that ended while this program was not there.
	async fn tidy(self: &Arc<Self>) {
		let items = self.machine.folder.works().unwrap_or_default();
		for item in items {
			for agent in self.agents_with_folder(&item) {
				let Some(workspace) = &self.workspace(&agent) else { continue };
				let (agent, item) = (&agent, &item);
				let read = |c: Client| async move { c.as_agent(agent).get_work_item(workspace, item.as_str()).await };
				if let Ok(found) = self.machine.guild.settle(Duration::from_secs(5), read).await
					&& found.is_over()
				{
					self.close(item, &found.key).await;
				}
			}
		}
	}

	fn agents_with_folder(&self, item: &WorkItemId) -> Vec<AgentId> {
		let agents = lock(&self.agents);
		let has = |place: usize| {
			self.machine.folder.work(item, self.machine.settings.agents[place].repository.as_deref()).exists()
		};
		agents.iter().filter(|(_, known)| has(known.place)).map(|(id, _)| id.clone()).collect()
	}

	async fn close(&self, item: &WorkItemId, key: &str) {
		let repositories: HashSet<_> =
			self.machine.settings.agents.iter().map(|agent| agent.repository.clone()).collect();
		for repository in repositories {
			let path = self.machine.folder.work(item, repository.as_deref());
			// A run on it ends first.
			let _alone = self.machine.folders.lock(&path).await;
			if let Err(error) = Worktree::new(path, repository.as_deref(), item.as_str()).close(key).await {
				tracing::warn!(work_item = %item, %error, "the folder stays");
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn agent(number: u32) -> AgentId {
		format!("agt_01k6z{number:021}").try_into().unwrap()
	}

	fn work(number: u32) -> WorkItemId {
		format!("wrk_01k6z{number:021}").try_into().unwrap()
	}

	#[test]
	fn an_offer_that_cannot_be_taken_is_remembered_once() {
		let (mut room, agent, other) = (Room::default(), agent(1), agent(2));
		let (first, second) = (work(1), work(2));
		assert!(room.take(1, &agent, &first));
		assert!(room.take(1, &other, &second), "each agent has its own room");
		assert!(!room.take(1, &agent, &second) && !room.take(1, &agent, &second));
		// It can have gone to somebody else and come back while Guild refuses it.
		assert!(!room.take(1, &agent, &first));
		let missed = room.leave(&agent, &first);
		assert_eq!((missed.items, missed.more), (vec![second.clone(), first.clone()], false));
		assert!(room.take(1, &agent, &first) && room.leave(&agent, &first).items.is_empty());
	}

	#[test]
	fn what_does_not_fit_into_the_list_is_not_forgotten() {
		let (mut room, agent, held) = (Room::default(), agent(1), work(0));
		assert!(room.take(1, &agent, &held));
		let offers: Vec<_> = (1..=ENOUGH_WORK).map(work).collect();
		for _ in 0..2 {
			assert!(offers.iter().all(|item| !room.take(1, &agent, item)));
		}
		assert!(!room.missed[&agent].more);
		assert!(!room.take(1, &agent, &work(ENOUGH_WORK + 1)));
		let missed = room.leave(&agent, &held);
		assert_eq!((missed.items, missed.more), (offers, true));
	}
}
