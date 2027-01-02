//! Real `guild` processes on one database, with a proxy that shares requests out as a load balancer does.

#![allow(dead_code, reason = "each test file uses its own part")]

pub mod kms;
pub mod model;
pub mod nyxid;

use std::{
	collections::{BTreeMap, BTreeSet, HashMap},
	ops::RangeInclusive,
	process::Stdio,
	sync::{
		Arc, Mutex, OnceLock,
		atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering},
	},
	time::{Duration, Instant},
};

use axum::{
	Router,
	body::{Body, Bytes, to_bytes},
	extract::{Request, State},
	http::{HeaderMap, StatusCode},
	response::Response,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{StreamExt, TryStreamExt, stream};
use guild_client::{
	Client, Credential, Push,
	contract::{
		ask::StopReason, common::*, error::ErrorCode, ids::*, org::*, request::Received, runtime::*, signing::Secret,
		work::*,
	},
	receive,
};
use mongodb::{
	bson::{Document, doc},
	options::ReadConcern,
};
use serde_json::{Value, json};
use tokio::{
	io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt},
	process::{Child, Command},
};

pub type Outcome<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// `compose.yaml` reads the same variables, so two people can run the tests on one machine.
fn port_of(variable: &str, usual: u16) -> u16 {
	std::env::var(variable).map_or(usual, |port| port.parse().unwrap_or_else(|_| panic!("{variable} is not a port")))
}

pub fn mongodb_url() -> String {
	let local = || format!("mongodb://127.0.0.1:{}/?replicaSet=guild", port_of("GUILD_TEST_MONGODB_PORT", 28200));
	std::env::var("GUILD_TEST_MONGODB_URL").unwrap_or_else(|_| local())
}

/// Of the server in [`mongodb_url`], which must be on this machine.
pub fn mongodb_port() -> u16 {
	let url = mongodb_url();
	let server = url.trim_start_matches("mongodb://").split(['/', '?']).next().unwrap_or_default();
	server.rsplit_once(':').and_then(|(_, port)| port.parse().ok()).expect("the address of MongoDB has a port")
}

pub fn valkey_port() -> u16 {
	port_of("GUILD_TEST_VALKEY_PORT", 28201)
}

/// A change after which these limits hold and no others.
pub fn exactly(limits: &WorkspaceLimits) -> UpdateWorkspaceLimits {
	let all = json!(WorkspaceLimits::DEFAULTS);
	let mut change: serde_json::Map<_, _> =
		all.as_object().unwrap().keys().map(|key| (key.clone(), json!(null))).collect();
	change.extend(json!(limits).as_object().unwrap().clone());
	serde_json::from_value(change.into()).unwrap()
}

/// The agent as the leader of a department.
pub fn leads(party: &Party) -> Leader {
	let Party::Agent(id) = party else { panic!("{party:?} is a person") };
	Leader::Agent(id.clone())
}

pub fn random() -> String {
	let mut bytes = [0; 8];
	getrandom::fill(&mut bytes).unwrap();
	bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A number below `end`.
pub fn pick(end: usize) -> usize {
	let mut bytes = [0; 8];
	getrandom::fill(&mut bytes).unwrap();
	(u64::from_le_bytes(bytes) % end as u64) as usize
}

/// A port for a container, which must know it before it starts and may start again on it. The system
/// gives none below 32768 to anyone who lets it choose, and each test in this process gets another one.
pub fn port() -> u16 {
	static NEXT: OnceLock<AtomicUsize> = OnceLock::new();
	let next = NEXT.get_or_init(|| AtomicUsize::new(pick(3000)));
	loop {
		let port = 29_000 + (next.fetch_add(1, Ordering::Relaxed) % 3000) as u16;
		if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
			return port;
		}
	}
}

pub struct Replica {
	pub url: String,
	/// Only `serve` answers here.
	pub metrics: String,
	process: Child,
	/// Its port is free again, and anyone may take it. So nobody sends a request there any more.
	gone: Arc<AtomicBool>,
	/// What it wrote to its log.
	pub log: Arc<Mutex<Vec<String>>>,
}

impl Replica {
	/// Ends the process at once, like a lost machine.
	pub async fn kill(&mut self) {
		self.process.kill().await.unwrap();
		self.gone.store(true, Ordering::Relaxed);
	}

	/// Like `kill`, for a test that shares the replicas between tasks.
	pub async fn crash(&self) -> Outcome {
		self.gone.store(true, Ordering::Relaxed);
		let id = self.process.id().ok_or("it has ended")?.to_string();
		Command::new("kill").args(["-KILL", &id]).status().await?;
		Ok(())
	}

	pub fn crashed(&self) -> bool {
		self.gone.load(Ordering::Relaxed)
	}

	/// Asks the process to finish, as a platform does.
	pub async fn stop(&self) -> Outcome {
		let id = self.process.id().ok_or("it has ended")?.to_string();
		Command::new("kill").args(["-TERM", &id]).status().await?;
		Ok(())
	}

	/// Whether the process has ended by itself.
	pub fn ended(&mut self) -> bool {
		let ended = self.process.try_wait().is_ok_and(|status| status.is_some());
		self.gone.fetch_or(ended, Ordering::Relaxed);
		ended
	}

	/// The status and the text of `/readyz`.
	pub async fn readiness(&self) -> Outcome<(u16, String)> {
		let answer = reqwest::get(format!("{}/readyz", self.url)).await?;
		Ok((answer.status().as_u16(), answer.text().await?))
	}

	/// Its memory in MiB, and the processor time it has used.
	pub async fn usage(&self) -> Outcome<(u64, String)> {
		let id = self.process.id().ok_or("it has ended")?.to_string();
		let output = Command::new("ps").args(["-o", "rss=,time=", "-p", &id]).output().await?;
		let output = String::from_utf8(output.stdout)?;
		let (memory, time) = output.trim().split_once(' ').ok_or("ps said something else")?;
		Ok((memory.parse::<u64>()? / 1024, time.trim().to_owned()))
	}
}

/// What a line holds back. The connections stay open, and what was sent arrives when it flows again.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Stall {
	Nothing,
	Everything,
	/// Only the connection that was opened as this one, counted from 0.
	Connection(usize),
	/// Only connections that were opened before this one. New ones work.
	Before(usize),
	/// Only what asks MongoDB to commit. So a transaction writes and then stays open.
	Commits,
	/// Only what the server says.
	Answers,
	/// Only commands with these bytes, such as [`SEARCH_ASKS`].
	With(&'static [u8]),
}

/// How the protocol of MongoDB names it.
const COMMIT: &[u8] = b"commitTransaction";
pub const SEARCH_ASKS: &[u8] = b"\x02find\0\x05\0\0\0asks\0";

fn has(sent: &[u8], wanted: &[u8]) -> bool {
	sent.windows(wanted.len()).any(|part| part == wanted)
}

impl Stall {
	fn holds(self, connection: usize, answer: bool, sent: &[u8]) -> bool {
		match self {
			Self::Nothing => false,
			Self::Everything => true,
			Self::Connection(held) => connection == held,
			Self::Before(first) => connection < first,
			Self::Answers => answer,
			Self::Commits => has(sent, COMMIT),
			Self::With(wanted) => has(sent, wanted),
		}
	}
}

/// A way to a server on this machine that can be cut or held.
#[derive(Clone)]
pub struct Line {
	pub port: u16,
	server: Arc<AtomicU16>,
	open: tokio::sync::watch::Sender<bool>,
	held: tokio::sync::watch::Sender<Stall>,
	opened: Arc<AtomicUsize>,
	late_ms: Arc<AtomicU64>,
	/// Every command that passed, if the server is a MongoDB and someone listens.
	heard: Option<Arc<Mutex<Vec<Asked>>>>,
}

/// One command to MongoDB, as its protocol carries it.
pub struct Asked {
	/// Such as `find agents`.
	pub what: String,
	/// The session and its number in it.
	pub transaction: Option<(String, i64)>,
	/// The most documents that it asks for.
	pub limit: Option<i64>,
	message: Vec<u8>,
}

impl Asked {
	/// Takes the first message, once all of it has arrived. None in the result is no command.
	fn first(arrived: &mut Vec<u8>) -> Option<Option<Self>> {
		/// The kind of message that holds a command.
		const COMMAND: i32 = 2013;
		let number = |at: usize| Some(i32::from_le_bytes(arrived.get(at..at + 4)?.try_into().ok()?));
		let (length, kind) = (number(0)? as usize, number(12)?);
		if arrived.len() < length {
			return None;
		}
		let message: Vec<u8> = arrived.drain(..length).collect();
		// The header has 16 bytes, the flags 4, and one says what follows.
		let Some(command) = (kind == COMMAND).then(|| Document::from_reader(&message[21..]).ok()).flatten() else {
			return Some(None);
		};
		let transaction = command.get("lsid").map(ToString::to_string).zip(command.get_i64("txnNumber").ok());
		let (name, of) = command.iter().next()?;
		let what = of.as_str().map_or_else(|| name.clone(), |of| format!("{name} {of}"));
		let limit = command.get_i64("limit").or(command.get_i32("limit").map(i64::from)).ok();
		Some(Some(Self { what, transaction, limit, message }))
	}

	/// The command without the message header, for MongoDB to explain.
	pub fn command(&self) -> Document {
		Document::from_reader(&self.message[21..]).expect("already read by Asked::first")
	}

	pub fn bytes(&self) -> usize {
		self.message.len()
	}

	pub fn names(&self, collection: &str) -> bool {
		let name = format!(".{collection}\0");
		self.message.windows(name.len()).any(|part| part == name.as_bytes())
	}
}

impl Line {
	/// It also writes down each command that goes to this MongoDB.
	pub async fn listening(server: u16) -> Outcome<Self> {
		Self::start(server, Some(Arc::default())).await
	}

	pub async fn to(server: u16) -> Outcome<Self> {
		Self::start(server, None).await
	}

	async fn start(server: u16, heard: Option<Arc<Mutex<Vec<Asked>>>>) -> Outcome<Self> {
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
		let line = Self {
			port: listener.local_addr()?.port(),
			server: Arc::new(AtomicU16::new(server)),
			open: tokio::sync::watch::Sender::new(true),
			held: tokio::sync::watch::Sender::new(Stall::Nothing),
			opened: Arc::default(),
			late_ms: Arc::default(),
			heard,
		};
		let Self { server, open, held, opened, late_ms, heard, .. } = line.clone();
		tokio::spawn(async move {
			while let Ok((here, _)) = listener.accept().await {
				let this = opened.fetch_add(1, Ordering::Relaxed);
				let (mut open, held, late_ms, heard) = (open.subscribe(), held.clone(), late_ms.clone(), heard.clone());
				let server = server.load(Ordering::Relaxed);
				tokio::spawn(async move {
					if !*open.borrow() {
						return;
					}
					let Ok(there) = tokio::net::TcpStream::connect(("127.0.0.1", server)).await else { return };
					let ((from_here, to_here), (from_there, to_there)) = (here.into_split(), there.into_split());
					tokio::select! {
						_ = carry(from_here, to_there, held.subscribe(), (this, false), &late_ms, heard.as_deref()) => {}
						_ = carry(from_there, to_here, held.subscribe(), (this, true), &late_ms, None) => {}
						_ = open.wait_for(|open| !open) => {}
					}
				});
			}
		});
		Ok(line)
	}

	/// New connections go to this server. The open ones stay where they are.
	pub fn aim(&self, server: u16) {
		self.server.store(server, Ordering::Relaxed);
	}

	/// Whether connections work at all. Without it, the open ones end and new ones too.
	pub fn set(&self, open: bool) {
		self.open.send_replace(open);
	}

	pub fn hold(&self, held: Stall) {
		self.held.send_replace(held);
	}

	/// Everything arrives this much later, in both directions.
	pub fn slow(&self, by: Duration) {
		self.late_ms.store(by.as_millis() as u64, Ordering::Relaxed);
	}

	/// Holds the connections that are open now.
	pub fn hold_open(&self) {
		self.hold(Stall::Before(self.opened.load(Ordering::Relaxed)));
	}

	/// What it heard since the last call.
	pub fn heard(&self) -> Vec<Asked> {
		self.heard.as_ref().map(|heard| std::mem::take(&mut *heard.lock().unwrap())).unwrap_or_default()
	}
}

async fn carry(
	mut from: tokio::net::tcp::OwnedReadHalf,
	mut to: tokio::net::tcp::OwnedWriteHalf,
	mut held: tokio::sync::watch::Receiver<Stall>,
	(this, answers): (usize, bool),
	late_ms: &AtomicU64,
	heard: Option<&Mutex<Vec<Asked>>>,
) -> Outcome {
	let (mut bytes, mut arrived) = (vec![0; 1 << 16], vec![]);
	loop {
		let count = from.read(&mut bytes).await?;
		if let Some(heard) = heard {
			arrived.extend_from_slice(&bytes[..count]);
			while let Some(asked) = Asked::first(&mut arrived) {
				heard.lock().unwrap().extend(asked);
			}
		}
		held.wait_for(|held| !held.holds(this, answers, &bytes[..count])).await?;
		if count == 0 {
			return Ok(());
		}
		tokio::time::sleep(Duration::from_millis(late_ms.load(Ordering::Relaxed))).await;
		to.write_all(&bytes[..count]).await?;
	}
}

/// A MongoDB of its own with three members, for tests that disturb it. It ends with the value.
pub struct OwnMongo {
	name: String,
	pub url: String,
}

impl OwnMongo {
	fn member(port: impl std::fmt::Display) -> String {
		let own = format!("mongod --port {port} --dbpath /data/db/{port}");
		format!("{own} --replSet own --bind_ip_all --wiredTigerCacheSizeGB 0.25")
	}

	pub async fn start() -> Outcome<Self> {
		let ports = [(); 3].map(|()| port());
		let hosts = ports.map(|port| format!("127.0.0.1:{port}"));
		let own = Self {
			name: format!("chrono-guild-test-{}", random()),
			url: format!("mongodb://{}/?replicaSet=own", hosts.join(",")),
		};
		let members = ports.map(|port| format!("mkdir /data/db/{port} && {} &", Self::member(port)));
		// It goes on when all of them have ended.
		let script = format!("{} sleep infinity", members.join(" "));
		let published = hosts.clone().map(|host| format!("{host}:{}", &host[10..]));
		let mut run = vec!["run", "-d", "--name", &own.name, "--memory", "2g", "--tmpfs", "/data/db"];
		run.extend(published.iter().flat_map(|port| ["-p", port]));
		run.extend(["mongo:8.0", "bash", "-c", &script]);
		docker(&run).await?;
		let members: Vec<_> = (0_i32..).zip(&hosts).map(|(id, host)| doc! { "_id": id, "host": host }).collect();
		let first = mongodb::Client::with_uri_str(format!("mongodb://{}/?directConnection=true", hosts[0])).await?;
		let set = doc! { "replSetInitiate": { "_id": "own", "members": members } };
		until("the members answer", 30, async || Ok(first.database("admin").run_command(set.clone()).await.ok()))
			.await?;
		let admin = own.admin().await?;
		until("a primary with two others", 40, async || {
			let status = admin.run_command(doc! { "replSetGetStatus": 1 }).await?;
			let states = status.get_array("members")?.iter().filter_map(|m| m.as_document()?.get_i32("state").ok());
			let mut states: Vec<_> = states.collect();
			states.sort();
			Ok((states == [1, 2, 2]).then_some(()))
		})
		.await?;
		Ok(own)
	}

	pub async fn admin(&self) -> Outcome<mongodb::Database> {
		Ok(mongodb::Client::with_uri_str(&self.url).await?.database("admin"))
	}

	/// The addresses of the primary and of the others.
	pub async fn members(&self) -> Outcome<(String, Vec<String>)> {
		let hello = self.admin().await?.run_command(doc! { "hello": 1 }).await?;
		let primary = hello.get_str("primary")?.to_owned();
		let hosts = hello.get_array("hosts")?.iter().filter_map(|host| host.as_str());
		let others = hosts.filter(|host| *host != primary).map(str::to_owned).collect();
		Ok((primary, others))
	}

	/// Ends the member at this address at once, like a lost machine.
	pub async fn kill(&self, member: &str) -> Outcome {
		let port = member.rsplit(':').next().unwrap_or_default();
		let own = format!("tr '\\0' ' ' < $p/cmdline 2> /dev/null | grep -q '^mongod --port {port} '");
		let script = format!("for p in /proc/[0-9]*; do {own} && kill -KILL ${{p#/proc/}} && exit; done; exit 1");
		docker(&["exec", &self.name, "bash", "-c", &script]).await.map(drop)
	}

	/// Starts it again with what it had.
	pub async fn start_again(&self, member: &str) -> Outcome {
		let server = Self::member(member.rsplit(':').next().unwrap_or_default());
		docker(&["exec", "-d", &self.name, "bash", "-c", &format!("exec {server} > /dev/null")]).await.map(drop)
	}
}

impl Drop for OwnMongo {
	fn drop(&mut self) {
		let _ = std::process::Command::new("docker").args(["rm", "-f", &self.name]).output();
	}
}

pub const TLS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/dev-tls");

/// A Valkey for one test, which may stop it. Compose runs the one that the other tests share.
pub struct OwnValkey {
	pub name: String,
	pub url: String,
}

impl OwnValkey {
	pub async fn start() -> Outcome<Self> {
		let port = port();
		let own = Self { name: format!("chrono-guild-test-{}", random()), url: format!("rediss://localhost:{port}") };
		let (published, tls) = (format!("127.0.0.1:{port}:28201"), format!("{TLS}:/tls:ro"));
		let server = "valkey-server --port 0 --tls-port 28201 --tls-cert-file /tls/server.crt \
			--tls-key-file /tls/server.key --tls-ca-cert-file /tls/ca.crt --tls-auth-clients no \
			--save  --appendonly no --requirepass development \
			--user guild on >development ~guild:* &guild:* +@all -@admin -@dangerous";
		let mut run = vec!["run", "-d", "--name", &own.name, "-p", &published, "-v", &tls, "valkey/valkey:8.0"];
		run.extend(server.split(['\n', '\t', ' ']).filter(|word| !word.is_empty()));
		let at = run.iter().position(|word| *word == "--save").unwrap();
		run.insert(at + 1, "");
		docker(&run).await?;
		own.cli(&["ping"]).await?;
		Ok(own)
	}

	/// One on this port, for tests that crash or freeze it.
	pub async fn on(port: u16) -> Outcome<Self> {
		let own = Self { name: format!("chrono-guild-test-{port}"), url: format!("rediss://localhost:{port}") };
		let _ = docker(&["rm", "-f", &own.name]).await;
		let (published, tls) = (format!("127.0.0.1:{port}:28201"), format!("{TLS}:/tls:ro"));
		let server = "valkey-server --port 0 --tls-port 28201 --tls-cert-file /tls/server.crt \
			--tls-key-file /tls/server.key --tls-ca-cert-file /tls/ca.crt --tls-auth-clients no \
			--appendonly no --requirepass development --maxmemory 64mb --maxmemory-policy volatile-lru \
			--user guild on >development ~guild:* &guild:* +@all -@admin -@dangerous --save";
		let mut run = vec![
			"run",
			"-d",
			"--memory",
			"128m",
			"--name",
			&own.name,
			"-p",
			&published,
			"-v",
			&tls,
			"valkey/valkey:8.0",
		];
		run.extend(server.split(['\n', '\t', ' ']).filter(|word| !word.is_empty()));
		run.push("");
		docker(&run).await?;
		own.cli(&["ping"]).await?;
		Ok(own)
	}

	/// Ends the server without a word and starts it again. It comes back with what its last `SAVE` wrote.
	pub async fn crash_and_start(&self) -> Outcome {
		docker(&["kill", &self.name]).await?;
		self.start_again().await
	}

	/// Freezes the server. Its connections stay open and nothing is lost.
	pub async fn pause(&self) -> Outcome {
		docker(&["pause", &self.name]).await.map(drop)
	}

	pub async fn resume(&self) -> Outcome {
		docker(&["unpause", &self.name]).await.map(drop)
	}

	pub async fn cli(&self, command: &[&str]) -> Outcome<String> {
		let cli = ["exec", &self.name, "valkey-cli", "--tls", "--cacert", "/tls/ca.crt", "-p", "28201"];
		let login = ["-a", "development", "--no-auth-warning"];
		let all = [&cli[..], &login, command].concat();
		until("Valkey answers", 20, async || Ok(docker(&all).await.ok())).await
	}

	/// Nothing is on its disk, so it comes back empty.
	pub async fn stop(&self) -> Outcome {
		docker(&["stop", "-t", "1", &self.name]).await.map(drop)
	}

	pub async fn start_again(&self) -> Outcome {
		docker(&["start", &self.name]).await?;
		self.cli(&["ping"]).await.map(drop)
	}
}

impl Drop for OwnValkey {
	fn drop(&mut self) {
		let _ = std::process::Command::new("docker").args(["rm", "-f", &self.name]).output();
	}
}

/// Ends every process that has this word in its command line, as soon as nobody keeps the guard any more. This holds
/// also for one that is frozen or has a session of its own, and when somebody kills the test. The word must be random.
pub fn guard(word: &str) -> Outcome<Child> {
	let mut command = Command::new("sh");
	command.args(["-c", "cat; exec pkill -KILL -f -- \"$0\"", word]).stdin(Stdio::piped());
	// What stops the test, such as Ctrl-C, must not stop the guard.
	Ok(command.stdout(Stdio::null()).process_group(0).spawn()?)
}

async fn docker(arguments: &[&str]) -> Outcome<String> {
	let output = Command::new("docker").args(arguments).output().await?;
	if !output.status.success() {
		return Err(String::from_utf8_lossy(&output.stderr).into());
	}
	Ok(String::from_utf8(output.stdout)?)
}

/// One database of its own and the replicas that share it.
pub struct Guild {
	pub database: String,
	pub replicas: Vec<Replica>,
	/// Every request to this address goes to the next replica that is ready.
	pub url: String,
	addresses: Addresses,
	_guard: Child,
	pub settings: Vec<(&'static str, String)>,
	command: &'static str,
	/// Another build to run instead of this one.
	pub program: Option<String>,
	/// Opens the data keys for a test that looks into the database.
	pub kms: Option<kms::Kms>,
	/// By address. A client of its own for each look would use up the ports of the machine.
	clients: tokio::sync::Mutex<HashMap<String, mongodb::Client>>,
}

impl Guild {
	pub async fn start(replicas: usize) -> Outcome<Self> {
		Self::with(replicas, vec![]).await
	}

	/// These settings replace the usual ones. An empty one is not set at all.
	pub async fn with(replicas: usize, settings: Vec<(&'static str, String)>) -> Outcome<Self> {
		let addresses = Arc::new(Mutex::new(vec![]));
		let url = proxy(addresses.clone()).await?;
		let database = format!("test_{}", random());
		let mut guild = Self {
			_guard: guard(&database)?,
			database,
			replicas: vec![],
			url,
			addresses,
			settings,
			command: "mock",
			program: std::env::var("GUILD_TEST_PROGRAM").ok(),
			kms: None,
			clients: Default::default(),
		};
		for _ in 0..replicas {
			guild.add().await?;
		}
		Ok(guild)
	}

	/// The deployed command, which believes only NyxID. It starts no replica yet.
	pub async fn serve(nyxid: &nyxid::NyxId) -> Outcome<Self> {
		let mut guild = Self::with(0, nyxid.settings()).await?;
		guild.command = "serve";
		Ok(guild)
	}

	pub async fn add(&mut self) -> Outcome {
		let mut replica = self.launch().await?;
		let client = Client::new(reqwest::Client::new(), &replica.url, None);
		until("guild is ready", 20, async || match client.get_readiness().await {
			Ok(_) => Ok(Some(())),
			Err(_) if replica.ended() => Err("guild ended at its start".into()),
			Err(_) => Ok(None),
		})
		.await?;
		self.join(replica);
		Ok(())
	}

	/// Requests go to it from now on.
	pub fn join(&mut self, replica: Replica) {
		let backend = Backend { url: replica.url.clone(), gone: replica.gone.clone(), unready: Arc::default() };
		self.addresses.lock().unwrap().push(backend.clone());
		tokio::spawn(check(backend));
		self.replicas.push(replica);
	}

	/// Runs `guild keys` with the settings of the replicas. Returns whether older keys can go, and its text.
	pub async fn check_keys(&self) -> Outcome<(bool, String)> {
		self.command(&["keys"]).await
	}

	/// A command that works on the database, with the settings of the replicas.
	pub fn stored_command(&self, words: &[&str]) -> Command {
		let mut command = Command::new(self.program.as_deref().unwrap_or(env!("CARGO_BIN_EXE_guild")));
		command.args(words).args(["--mongodb-database", &self.database]).env("GUILD_MONGODB_URL", mongodb_url());
		command.envs(self.settings.iter().map(|(name, value)| (name, value)));
		command
	}

	/// Runs a command that ends. Returns whether it went well, and its text.
	pub async fn command(&self, words: &[&str]) -> Outcome<(bool, String)> {
		let output = self.stored_command(words).output().await?;
		Ok((output.status.success(), String::from_utf8(output.stdout)?))
	}

	/// Starts a process and waits until it says where it listens. It need not be ready then. A port that
	/// the test chose could go to another test first, whose replica would answer from its own database.
	pub async fn launch(&self) -> Outcome<Replica> {
		// An older build does not say it.
		let listen = self.program.as_ref().map(|_| format!("127.0.0.1:{}", port()));
		let mut process = Command::new(self.program.as_deref().unwrap_or(env!("CARGO_BIN_EXE_guild")));
		process.args([self.command, "--listen", listen.as_deref().unwrap_or("127.0.0.1:0")]);
		process.args(["--mongodb-database", &self.database]).env("GUILD_METRICS_LISTEN", "127.0.0.1:0");
		process.env("GUILD_MONGODB_URL", mongodb_url()).kill_on_drop(true);
		process
			.env("GUILD_VALKEY_URL", format!("rediss://localhost:{}", valkey_port()))
			.env("GUILD_VALKEY_USER", "guild");
		process.env("GUILD_VALKEY_PASSWORD", "development");
		process.env("GUILD_VALKEY_CA", format!("{TLS}/ca.crt")).env("GUILD_ENVIRONMENT", &self.database);
		// Less than the 2 MiB that a thread gets otherwise. So a request that needs more and more of it
		// fails here first. An older build has its own needs.
		if self.program.is_none() && std::env::var_os("RUST_MIN_STACK").is_none() {
			process.env("RUST_MIN_STACK", (1536 << 10).to_string());
		}
		// One caller does the work of many here.
		for name in ["RATE", "PERSON_RATE", "PRODUCT_RATE", "TOTAL_RATE"] {
			process.env(format!("GUILD_{name}_PER_SECOND"), "100000").env(format!("GUILD_{name}_BURST"), "100000");
		}
		process.env("GUILD_MOCK_KEY", "test").env_remove("GOOGLE_APPLICATION_CREDENTIALS");
		for (name, value) in &self.settings {
			if value.is_empty() {
				process.env_remove(name)
			} else {
				process.env(name, value)
			};
		}
		let shown = self.settings.iter().rfind(|(name, _)| *name == "GUILD_LOG").map(|(_, shown)| shown.clone());
		let shown = shown.or_else(|| std::env::var("GUILD_TEST_LOG").ok()).unwrap_or_else(|| "warn".into());
		process.env("GUILD_LOG", format!("{shown},guild::listens=info"));
		// The deployed command logs to its output. The mock has other things to say there.
		let mut process = if self.command == "serve" {
			process.stdout(Stdio::piped()).spawn()?
		} else {
			process.stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?
		};
		let output: Box<dyn AsyncRead + Send + Unpin> = match (process.stdout.take(), process.stderr.take()) {
			(Some(output), _) => Box::new(output),
			(None, errors) => Box::new(errors.unwrap()),
		};
		let mut lines = tokio::io::BufReader::new(output).lines();
		let log: Arc<Mutex<Vec<String>>> = Arc::default();
		let kept = log.clone();
		tokio::spawn(async move {
			while let Ok(Some(line)) = lines.next_line().await {
				eprintln!("{line}");
				kept.lock().unwrap().push(line);
			}
		});
		let gone = Arc::default();
		let mut replica = Replica { url: String::new(), metrics: String::new(), process, gone, log };
		if let Some(listen) = listen {
			replica.url = format!("http://{listen}");
			return Ok(replica);
		}
		// Without Valkey it waits 30 seconds first.
		let said = until("guild says where it listens", 45, async || {
			let ended = replica.ended();
			let said = replica.log.lock().unwrap().iter().find(|line| line.contains("guild::listens")).cloned();
			if ended && said.is_none() {
				return Err("guild ended at its start. Is MongoDB up? `docker compose up -d --wait`".into());
			}
			Ok(said)
		});
		let said: Value = serde_json::from_str(&said.await?)?;
		replica.url = format!("http://{}", said["listen"].as_str().ok_or("it says no address")?);
		replica.metrics = format!("http://{}/metrics", said["metrics_listen"].as_str().unwrap_or_default());
		Ok(replica)
	}

	/// How many requests since `started` can have had room at this replica under a limit of `burst` at once and then
	/// one a second. If Valkey needed more than 50 ms for one, the replica counted that one in a share of its own.
	/// Then it can be fewer, and up to twice as many.
	pub async fn room(&self, replica: usize, burst: usize, started: Instant) -> Outcome<RangeInclusive<usize>> {
		let later = started.elapsed().as_secs() as usize + 1;
		let metrics = reqwest::get(&self.replicas[replica].metrics).await?.text().await?;
		let alone = metrics.lines().any(|line| line.starts_with("guild_valkey_fallback_total"));
		Ok(if alone { 1..=2 * burst + later } else { burst..=burst + later })
	}

	pub async fn data(&self) -> Outcome<mongodb::Database> {
		let own = self.settings.iter().find(|(name, _)| *name == "GUILD_MONGODB_URL");
		let url = own.map_or_else(mongodb_url, |(_, url)| url.clone());
		let mut clients = self.clients.lock().await;
		if !clients.contains_key(&url) {
			clients.insert(url.clone(), mongodb::Client::with_uri_str(&url).await?);
		}
		Ok(clients[&url].database(&self.database))
	}

	/// The data keys, unwrapped without the service.
	pub async fn data_keys(&self) -> Outcome<HashMap<String, [u8; 32]>> {
		let data = self.data().await?;
		let mut found = data.collection::<Document>("data_keys").find(doc! {}).await?;
		let mut keys = HashMap::new();
		while found.advance().await? {
			let row: Value = serde_json::from_str(found.deserialize_current()?.get_str("b")?)?;
			let (id, wrapped) = (row["id"].as_str().unwrap(), STANDARD.decode(row["wrapped"].as_str().unwrap())?);
			let masters = self.settings.iter().filter(|(name, _)| *name == "GUILD_MASTER_KEYS");
			let masters = masters.flat_map(|(_, keys)| keys.split(',')).filter_map(|key| key.split_once(':'));
			let masters = masters.map(|(_, key)| STANDARD.decode(key).unwrap().try_into().unwrap());
			let bound = format!("guild data key {id}");
			let local = masters.chain([guild_service::vault::mock_key("test")]);
			let mut opened = local.filter_map(|key| kms::open(&key, &wrapped, bound.as_bytes()));
			let opened = opened.next().or_else(|| self.kms.as_ref()?.unwrap_any(&wrapped, &bound));
			if let Some(opened) = opened {
				keys.insert(id.to_owned(), opened.try_into().map_err(|_| "a data key is not 32 bytes")?);
			}
		}
		Ok(keys)
	}

	/// Changes one stored document, as time would. It is stored as it is then, which every replica can read.
	///
	/// Replicas hear of commits and not of this. They see it with their next look, up to 5 seconds later.
	pub async fn edit(&self, name: &str, key: &str, change: impl FnOnce(&mut Value)) -> Outcome {
		self.edit_with(name, key, doc! {}, change).await
	}

	/// As if nothing had come from this runtime for so long.
	pub async fn silent_for(&self, workspace: &WorkspaceId, runtime: &RuntimeId, seconds: i64) -> Outcome {
		let last = (jiff::Timestamp::now() - jiff::SignedDuration::from_secs(seconds)).to_string();
		self.edit("connections", &format!("{workspace}/{runtime}"), |doc| {
			doc["connection"]["last_seen_at"] = last.into();
		})
		.await
	}

	/// The same for work that is due since then. `field` is where a replica looks for it. No replica can come in
	/// between, because all of it is stored at once.
	pub async fn edit_due(
		&self,
		(name, field): (&str, &str),
		key: &str,
		since: jiff::Timestamp,
		change: impl FnOnce(&mut Value),
	) -> Outcome {
		self.edit_with(name, key, doc! { field: [since.as_millisecond()] }, change).await
	}

	async fn edit_with(&self, name: &str, key: &str, mut set: Document, change: impl FnOnce(&mut Value)) -> Outcome {
		let table = self.data().await?.collection::<Document>(name);
		let found = table.find_one(doc! { "_id": key }).await?.ok_or("there is no such document")?;
		let mut body = opened(&self.data_keys().await?, name, &found)?;
		change(&mut body);
		set.insert("b", body.to_string());
		table.update_one(doc! { "_id": key }, doc! { "$set": set, "$unset": { "k": "", "s": "" } }).await?;
		Ok(())
	}

	/// Makes an erasure so old that no request from before it can still store anything. So it can end at once.
	pub async fn age_erasure(&self, id: &ErasureId) -> Outcome {
		let created = jiff::Timestamp::now() - Duration::from_secs(600);
		self.edit("erasures", id.as_str(), |doc| doc["erasure"]["created_at"] = created.to_string().into()).await
	}

	/// Lets this person lead the department, as before `leader` had to be an agent.
	pub async fn led_by_person(&self, office: &Office, department: &Department, person: &Party) -> Outcome<Department> {
		let (workspace, id) = (&office.workspace.id, &department.id);
		let members = department.members.iter().chain([person]).cloned().collect();
		let change = UpdateDepartment { members: Some(members), ..Default::default() };
		office.person.update_department(workspace, id, department.revision, &change, &random()).await?;
		let leader = serde_json::to_value(person)?;
		self.edit("departments", &format!("{workspace}/{id}"), |doc| doc["department"]["leader"] = leader).await?;
		Ok(office.person.get_department(workspace, id).await?)
	}

	/// Supply the first build in the database because the server never builds submitted files.
	pub async fn build_contract(&self, workspace: &WorkspaceId, contract: &ContractId) -> Outcome {
		self.edit("contract_versions", &format!("{workspace}/{contract}/0000000001"), |doc| {
			let module = include_bytes!("../contract_fixture/guest.wasm");
			doc["module"] = json!(STANDARD.encode(module));
			doc["image_id"] = json!("a".repeat(40));
			let v = &mut doc["version"];
			v["state"] = json!("built");
			v["build"] = json!({
				"source_sha256":v["hash"],"module_sha256":guild_client::contract::confirmation::body_digest(module),
				"compiler":"1","verus":"1","library":"1","built_by":{"type":"system"},"built_at":v["published_at"]
			});
			let name = v["outline"]["name"].clone();
			v["promises"] = json!([{"id":"ends","text":name,"proven":true}]);
			v["proven"] = json!(true);
			v["problems"] = json!([{"file":"source","line":1,"column":1,"text":name}]);
			v["examples"] = json!([{"example":"all_good","needs":{},"graph":{
				"contract":{"name":name,"version":1,"hash":v["hash"]},"partial":false,"nodes":[],"edges":[]
			}}]);
		})
		.await
	}

	pub async fn grant(&self, id: &WorkspaceId, contract: &ContractId, giver: &MemberId, recipient: &str) -> Outcome {
		let to = guild_service::erasure::by(recipient);
		let key = format!("{id}/{contract}/0000000001/{to}");
		let body = json!({"workspace_id":id, "contract_id":contract, "number":1,
			"recipient":recipient, "granted_by":giver});
		let index = doc! {"workspace":id.as_str(), "recipient":to, "by":giver.as_str()};
		self.data()
			.await?
			.collection::<Document>("contract_grants")
			.insert_one(doc! {"_id":key, "i":index, "b":body.to_string()})
			.await?;
		Ok(())
	}

	pub async fn build_turns(&self, owner: &str, spaces: &[&WorkspaceId]) -> Outcome {
		let key = guild_service::erasure::by(&format!("person/{owner}"));
		let turns: BTreeMap<_, _> = spaces.iter().enumerate().map(|(n, id)| (id.as_str(), n + 1)).collect();
		let body = json!({"owner":{"type":"person","id":owner},"last_turn":spaces.len(),"workspaces":turns});
		let index = doc! {"workspace":turns.keys().copied().collect::<Vec<_>>(), "last_turn":spaces.len() as i64};
		self.data()
			.await?
			.collection::<Document>("build_turns")
			.insert_one(doc! {"_id":key, "i":index, "b":body.to_string()})
			.await?;
		Ok(())
	}

	/// Makes these events of a workspace, counted from 1, this many days older.
	pub async fn age_events(
		&self,
		workspace: &WorkspaceId,
		events: std::ops::RangeInclusive<u64>,
		days: i64,
	) -> Outcome {
		for sequence in events {
			let change = |doc: &mut Value| {
				let time: jiff::Timestamp = doc["event"]["time"].as_str().unwrap().parse().unwrap();
				let time = time - jiff::SignedDuration::from_hours(24 * days);
				doc["event"]["time"] = time.to_string().into();
			};
			self.edit("events", &format!("{workspace}/{sequence:019}"), change).await?;
		}
		Ok(())
	}

	/// Stores everything as a version did that sealed no whole documents.
	pub async fn make_old(&self) -> Outcome {
		let data = self.data().await?;
		for name in data.list_collection_names().await? {
			let sealed = doc! { "s": { "$exists": true } };
			let mut found = data.collection::<Document>(&name).find(sealed).sort(doc! { "_id": 1 }).await?;
			while found.advance().await? {
				let key = found.deserialize_current()?.get_str("_id")?.to_owned();
				self.edit(&name, &key, |_| {}).await?;
			}
		}
		data.collection::<Document>("sealing").delete_many(doc! {}).await?;
		Ok(())
	}

	pub fn log(&self) -> Vec<String> {
		self.replicas.iter().flat_map(|replica| replica.log.lock().unwrap().clone()).collect()
	}

	/// How many lines with this text the replicas have written to their logs.
	pub fn logged(&self, text: &str) -> usize {
		self.log().iter().filter(|line| line.contains(text)).count()
	}

	/// Every stored document of one kind, as the service wrote it.
	pub async fn all(&self, name: &str) -> Outcome<Vec<Value>> {
		let [all] = self.snapshot([name]).await?;
		Ok(all)
	}

	/// Several kinds at one moment. Separate reads can see a write in one kind and miss it in another.
	///
	/// It reads in a transaction, as the service does. While an older commit is on its way, any other read
	/// already shows a write that a request which comes after it does not see yet.
	pub async fn snapshot<const N: usize>(&self, names: [&str; N]) -> Outcome<[Vec<Value>; N]> {
		let (data, keys) = (self.data().await?, self.data_keys().await?);
		let mut session = data.client().start_session().await?;
		session.start_transaction().read_concern(ReadConcern::snapshot()).await?;
		let mut kinds = [(); N].map(|()| vec![]);
		for (name, all) in names.iter().zip(&mut kinds) {
			let table = data.collection::<Document>(name);
			let found = table.find(doc! {}).sort(doc! { "_id": 1 });
			let mut found = found.session(&mut session).await?;
			while found.advance(&mut session).await? {
				all.push(opened(&keys, name, &found.deserialize_current()?)?);
			}
		}
		session.commit_transaction().await?;
		Ok(kinds)
	}

	/// Call this at the end of a test. A failed test leaves its database for a look.
	pub async fn clean(self) -> Outcome {
		for doc in self.all("asks").await? {
			let ask = &doc["ask"];
			let moved = !ask["escalated_from"].is_null();
			assert!(!moved || !ask["pass_reason"].is_null(), "it moved and does not say why: {ask}");
		}
		Ok(self.data().await?.drop().await?)
	}
}

/// Opens a stored document as the pages describe it, without the service's own code.
pub fn opened(keys: &HashMap<String, [u8; 32]>, kind: &str, row: &Document) -> Outcome<Value> {
	let Ok(sealed) = row.get_binary_generic("s") else { return Ok(serde_json::from_str(row.get_str("b")?)?) };
	let (id, mut bound) = (row.get_str("k")?, vec![]);
	for part in ["body v1", id, kind, row.get_str("_id")?] {
		bound.extend((part.len() as u64).to_be_bytes());
		bound.extend(part.as_bytes());
	}
	let key = keys.get(id).ok_or("no data key")?;
	Ok(serde_json::from_slice(&kms::open(key, sealed, &bound).ok_or("the document does not open")?)?)
}

/// What the proxy knows of one replica.
#[derive(Clone)]
struct Backend {
	url: String,
	/// It has ended, and its port may belong to someone else.
	gone: Arc<AtomicBool>,
	unready: Arc<AtomicBool>,
}

type Addresses = Arc<Mutex<Vec<Backend>>>;

/// Looks once a second, as a load balancer does.
async fn check(backend: Backend) {
	let http = reqwest::Client::builder().timeout(Duration::from_secs(2)).build().unwrap();
	while !backend.gone.load(Ordering::Relaxed) {
		let answer = http.get(format!("{}/readyz", backend.url)).send().await;
		backend.unready.store(!answer.is_ok_and(|answer| answer.status().is_success()), Ordering::Relaxed);
		tokio::time::sleep(Duration::from_secs(1)).await;
	}
}

/// The answer of a replica, for whoever asked a proxy.
pub fn hand_on(answer: reqwest::Response) -> Response {
	let mut response = Response::new(Body::empty());
	*response.status_mut() = answer.status();
	*response.headers_mut() = answer.headers().clone();
	// It is about the connection to the replica.
	response.headers_mut().remove(axum::http::header::CONNECTION);
	// Piece by piece, because an event stream has no end.
	*response.body_mut() = Body::from_stream(futures_util::stream::try_unfold(answer, async |mut answer| {
		Ok::<_, reqwest::Error>(answer.chunk().await?.map(|chunk| (chunk, answer)))
	}));
	response
}

/// The same for a stream that ends after this time.
pub fn hand_on_for(answer: reqwest::Response, lasts: Duration) -> Response {
	let (parts, body) = hand_on(answer).into_parts();
	let end = Box::pin(tokio::time::sleep(lasts));
	Response::from_parts(parts, Body::from_stream(body.into_data_stream().take_until(end)))
}

async fn proxy(addresses: Addresses) -> Outcome<String> {
	static TURN: AtomicUsize = AtomicUsize::new(0);
	async fn pass(State((addresses, http)): State<(Addresses, reqwest::Client)>, request: Request) -> Response {
		let (parts, body) = request.into_parts();
		let body = to_bytes(body, usize::MAX).await.unwrap();
		let mut addresses = addresses.lock().unwrap().clone();
		addresses.retain(|backend| !backend.gone.load(Ordering::Relaxed));
		// If none is ready, a request goes to one of them all the same.
		if addresses.iter().any(|backend| !backend.unready.load(Ordering::Relaxed)) {
			addresses.retain(|backend| !backend.unready.load(Ordering::Relaxed));
		}
		let turn = TURN.fetch_add(1, Ordering::Relaxed);
		for n in 0..addresses.len() {
			let address = &addresses[(turn + n) % addresses.len()].url;
			let sent = http.request(parts.method.clone(), format!("{address}{}", parts.uri));
			match sent.headers(parts.headers.clone()).body(body.clone()).send().await {
				Ok(answer) => return hand_on(answer),
				// A load balancer may try another replica only when the first one got nothing.
				Err(error) if error.is_connect() => println!("the balancer could not connect: {error:?}"),
				Err(error) => {
					println!("the balancer got no answer: {error:?}");
					break;
				}
			}
		}
		let mut response = Response::new(Body::empty());
		*response.status_mut() = StatusCode::BAD_GATEWAY;
		response
	}
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
	let url = format!("http://{}", listener.local_addr()?);
	// A redirect is for the caller to follow.
	let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build()?;
	let router = Router::new().fallback(pass).with_state((addresses, http));
	tokio::spawn(async move { axum::serve(listener, router).await });
	Ok(url)
}

/// A receiver of pushes that keeps every attempt.
#[derive(Clone)]
pub struct Receiver {
	pub url: String,
	pub accepts: Arc<AtomicBool>,
	/// It answers this much later.
	pub late_ms: Arc<AtomicUsize>,
	attempts: Arc<Mutex<Vec<(HeaderMap, Bytes, bool)>>>,
	arrivals: Arc<Mutex<Vec<jiff::Timestamp>>>,
}

impl Receiver {
	pub async fn start() -> Outcome<Self> {
		async fn arrive(State(receiver): State<Receiver>, headers: HeaderMap, body: Bytes) -> StatusCode {
			let accepts = receiver.accepts.load(Ordering::Relaxed);
			receiver.attempts.lock().unwrap().push((headers, body, accepts));
			receiver.arrivals.lock().unwrap().push(jiff::Timestamp::now());
			tokio::time::sleep(Duration::from_millis(receiver.late_ms.load(Ordering::Relaxed) as u64)).await;
			if accepts { StatusCode::NO_CONTENT } else { StatusCode::INTERNAL_SERVER_ERROR }
		}
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
		let url = format!("http://{}", listener.local_addr()?);
		let accepts = Arc::new(AtomicBool::new(true));
		let receiver =
			Self { url, accepts, late_ms: Arc::default(), attempts: Arc::default(), arrivals: Arc::default() };
		let router = Router::new().fallback(arrive).with_state(receiver.clone());
		tokio::spawn(async move { axum::serve(listener, router).await });
		Ok(receiver)
	}

	/// When each attempt arrived.
	pub fn arrivals(&self) -> Vec<jiff::Timestamp> {
		self.arrivals.lock().unwrap().clone()
	}

	/// How long each event was on its way, in milliseconds. One that is sent again counts again.
	pub fn waits_ms(&self) -> Outcome<Vec<i64>> {
		let mut waits = vec![];
		for ((_, body, _), at) in self.attempts.lock().unwrap().iter().zip(self.arrivals()) {
			for event in serde_json::from_slice::<Vec<Value>>(body)? {
				let stored: jiff::Timestamp = event["time"].as_str().ok_or("an event has no time")?.parse()?;
				waits.push(at.as_millisecond() - stored.as_millisecond());
			}
		}
		Ok(waits)
	}

	/// Each attempt with its checked signature, and whether it was accepted.
	pub fn attempts(&self, secret: &str) -> Outcome<Vec<(Push, Bytes, bool)>> {
		let secrets = [Secret::parse(secret)?];
		let now = jiff::Timestamp::now().as_second();
		let attempts = self.attempts.lock().unwrap();
		let read = |(headers, body, accepted): &(HeaderMap, Bytes, bool)| {
			Ok((receive(&secrets, headers, body, now)?, body.clone(), *accepted))
		};
		attempts.iter().map(read).collect()
	}
}

/// A workspace with one connected runtime and its agents.
pub struct Office {
	pub person: Client,
	pub runtime: Client,
	pub workspace: Workspace,
	pub runtime_id: RuntimeId,
	pub secret: String,
	pub agents: Vec<Agent>,
}

pub fn client(url: &str, token: &str) -> Client {
	Client::new(reqwest::Client::new(), url, Some(Credential::Bearer(token.into())))
}

pub async fn personal_runtime(person: &Client) -> Outcome<Connection> {
	let workspace = json!({ "owner": { "type": "person", "id": "alice" }, "name": "Home", "key_prefix": "HOME" });
	let id = person.create_workspace(&serde_json::from_value(workspace)?, &random()).await?.id;
	let wanted = CreateRuntime {
		name: "Laptop".into(),
		principal: None,
		visibility: None,
		delivery: Delivery::Stream,
		external_id: None,
	};
	let runtime = person.create_runtime(&wanted, &random()).await?.runtime;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate]);
	Ok(person.put_connection(&id, &runtime.id, &scopes).await?)
}

pub fn personal_agent() -> PutAgent {
	serde_json::from_value(json!({ "name": "Helper", "owner": { "type": "person", "id": "alice" } })).unwrap()
}

pub async fn run_agents(caller: &Client, connection: &Connection) -> Outcome {
	let (id, runtime) = (&connection.workspace_id, &connection.runtime_id);
	let agent = caller.put_agent(id, runtime, "worker", &personal_agent()).await?;
	caller.as_runtime(runtime).get_workspace(id).await?;
	caller.as_agent(&agent.id).get_workspace(id).await?;
	let seek = SeekConnection { acknowledged: connection.acknowledged };
	caller.seek_connection(id, runtime, &seek, &random()).await?;
	caller.resume_connection(id, runtime, &random()).await?;
	let mut stream = caller.stream_runtime_events(runtime).await?;
	let stream_id = stream.stream_id().ok_or("no stream id")?.clone();
	caller.confirm_stream(runtime, &stream_id).await?;
	let event = next(&mut stream, 10).await?.ok_or("the stream ended")?;
	let ack = Acknowledge { workspace_id: id.clone(), through: event.sequence, stream_id };
	caller.acknowledge_events(runtime, &ack).await?;
	caller.archive_agent(id, runtime, "worker").await?;
	Ok(())
}

impl Office {
	/// Bob becomes the escalation contact. A question that Alice asks can then go to a person.
	pub async fn other_contact(&self) -> Outcome<Party> {
		let id = &self.workspace.id;
		let bob = self.person.put_member(id, "bob", &PutMember::new("someone", Role::Member)).await?.id;
		let contact = UpdateWorkspace { escalation_contact: Some(bob.clone()), ..Default::default() };
		let now = self.person.get_workspace(id).await?.revision;
		self.person.update_workspace(id, now, &contact, &random()).await?;
		Ok(Party::Member(bob))
	}

	pub async fn open(guild: &Guild, receiver: &Receiver, agents: usize, at_once: u32) -> Outcome<Self> {
		let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
		let delivery = Delivery::Push { url: receiver.url.clone(), max_batch: None };
		Self::open_as(callers, delivery, agents, at_once).await
	}

	/// The callers are Alice and the subject `svc`.
	pub async fn open_as(callers: [Client; 2], delivery: Delivery, agents: usize, at_once: u32) -> Outcome<Self> {
		Self::limited(callers, delivery, agents, at_once, WorkspaceLimits::default()).await
	}

	pub async fn limited(
		[person, runtime]: [Client; 2],
		delivery: Delivery,
		agents: usize,
		at_once: u32,
		limits: WorkspaceLimits,
	) -> Outcome<Self> {
		let wanted = CreateWorkspace {
			organization_access: None,
			questions_to_people: None,
			owner: Owner::Person("alice".into()),
			name: "Test".into(),
			key_prefix: format!("T{}", &random().to_uppercase()[..8]),
			spend_unit: None,
			limits,
			external_id: None,
			extensions: Default::default(),
		};
		let workspace = person.create_workspace(&wanted, &random()).await?;
		let wanted = CreateRuntime {
			name: "Test".into(),
			principal: Some("svc".into()),
			visibility: None,
			delivery,
			external_id: None,
		};
		let made = person.create_runtime(&wanted, &random()).await?;
		let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform]);
		person.put_connection(&workspace.id, &made.runtime.id, &scopes).await?;
		let mut office = Self {
			person,
			runtime,
			workspace,
			runtime_id: made.runtime.id,
			secret: made.signing_secret.map(|s| s.secret).unwrap_or_default(),
			agents: vec![],
		};
		for n in 0..agents {
			let wanted = PutAgent {
				name: format!("worker {n}"),
				description: String::new(),
				model: None,
				owner: NewAgentOwner::Person("alice".into()),
				access: None,
				state: None,
				takes_work: None,
				scopes: None,
				max_concurrent_runs: Some(at_once),
				capabilities: vec![],
				supports: vec![],
				skills: vec![],
				resources: vec![],
				extensions: Default::default(),
			};
			let id = &office.runtime_id;
			let agent = office.runtime.put_agent(&office.workspace.id, id, &format!("w{n}"), &wanted).await?;
			office.agents.push(agent);
		}
		Ok(office)
	}

	pub fn task(&self, agent: usize) -> CreateWorkItem {
		CreateWorkItem {
			title: "Test".into(),
			goal: "Hold the rules".into(),
			acceptance_criteria: vec![],
			expected_values: vec![],
			priority: Default::default(),
			labels: vec![],
			department_id: None,
			project_id: None,
			parent_id: None,
			blocked_by: vec![],
			participants: vec![],
			assignee: Some(Assignee::Agent(self.agents[agent].id.clone())),
			originator_subject: None,
			creator_ref: None,
			follows_id: None,
			checks_id: None,
			blocker_failed: None,
			on_failure: None,
			review: Default::default(),
			due_at: None,
			not_before: None,
			resources: vec![],
			input: None,
			limits: Default::default(),
			start: true,
			extensions: Default::default(),
		}
	}

	pub async fn assign(&self, agent: usize) -> Outcome<WorkItem> {
		Ok(self.person.create_work_item(&self.workspace.id, &self.task(agent), &random()).await?)
	}

	pub fn worker(&self, agent: usize) -> Client {
		self.runtime.as_agent(&self.agents[agent].id)
	}
}

pub fn claim(lease_seconds: Option<u32>) -> Claim {
	Claim { lease_seconds, accepts_guidance: false }
}

/// The next event, or None at the end of the stream. It says where the stream was silent.
#[track_caller]
pub fn next(
	stream: &mut guild_client::Events,
	seconds: u64,
) -> impl Future<Output = Outcome<Option<guild_client::contract::event::Event>>> {
	let place = std::panic::Location::caller();
	let wait = async {
		loop {
			match stream.next().await? {
				Some(guild_client::Heard::Event(guild_client::contract::request::Received::Known(event))) => {
					return Outcome::Ok(Some(*event));
				}
				Some(guild_client::Heard::Event(other)) => return Err(format!("{other:?}").into()),
				Some(guild_client::Heard::Alive) => {}
				Some(other @ guild_client::Heard::ReadAgain { .. }) => return Err(format!("{other:?}").into()),
				None => return Ok(None),
			}
		}
	};
	async move {
		let heard = tokio::time::timeout(Duration::from_secs(seconds), wait).await;
		heard.map_err(|_| format!("the stream is silent for {seconds} s at {place}"))?
	}
}

/// There was no room for it, and the caller learns which limit it is.
#[track_caller]
pub fn full<T>(outcome: Result<T, guild_client::Error>, limit: StopReason) {
	// An answer can hold a secret, so it is never printed.
	let refusal = match outcome.map(drop) {
		Err(guild_client::Error::Refused(refusal)) => refusal,
		other => panic!("it must be refused with {limit:?} and was {other:?}"),
	};
	assert_eq!((refusal.problem.code, refusal.problem.limit), (ErrorCode::LimitReached, Some(limit)));
	assert!(!refusal.problem.run_ended);
}

/// Asks, reads the status and leaves the rest of the answer where it is.
pub async fn ask_only(url: &str, token: &str, path: &str) -> Outcome<(tokio::net::TcpStream, String)> {
	let host = url.trim_start_matches("http://");
	let mut caller = tokio::net::TcpStream::connect(host).await?;
	let head = format!("GET {path} HTTP/1.1\r\nhost: {host}\r\nauthorization: Bearer {token}\r\n\r\n");
	caller.write_all(head.as_bytes()).await?;
	let mut answer = vec![0; 12];
	caller.read_exact(&mut answer).await?;
	Ok((caller, String::from_utf8(answer)?.split_off("HTTP/1.1 ".len())))
}

/// Sends until a limit refuses. Returns how many had room, and which limit it was. The limits give one back each
/// second, so on a slow machine a single request after a refusal can have room again.
pub async fn until_refused<T>(
	mut send: impl AsyncFnMut() -> Result<T, guild_client::Error>,
) -> Outcome<(usize, Option<StopReason>)> {
	let sent = async {
		let mut had_room = 0;
		loop {
			match send().await {
				Err(guild_client::Error::Refused(refusal)) if refusal.problem.code == ErrorCode::RateLimited => {
					assert!(refusal.retry_after.is_some_and(|wait| wait >= Duration::from_secs(1)), "{refusal:?}");
					return Ok((had_room, refusal.problem.limit));
				}
				done => drop(done?),
			}
			had_room += 1;
		}
	};
	tokio::time::timeout(Duration::from_secs(60), sent).await.map_err(|_| "no limit refused anything in 60 s")?
}

/// Does all of these with at most 8 under way, and returns what they made in the same order. A test prepares with it.
/// The changes in one workspace wait for each other, and Guild refuses one that has waited for 10 seconds. On a slow
/// machine, many at the same moment take longer than that.
pub async fn few_at_a_time<T, E>(
	all: impl IntoIterator<Item = impl Future<Output = Result<T, E>>>,
) -> Result<Vec<T>, E> {
	stream::iter(all).buffered(8).try_collect().await
}

pub async fn until<T>(what: &str, seconds: u64, mut look: impl AsyncFnMut() -> Outcome<Option<T>>) -> Outcome<T> {
	let wait = async {
		loop {
			if let Some(found) = look().await? {
				return Ok(found);
			}
			tokio::time::sleep(Duration::from_millis(100)).await;
		}
	};
	tokio::time::timeout(Duration::from_secs(seconds), wait).await.map_err(|_| format!("{what}: not in {seconds} s"))?
}

/// Sends a call again as often as Guild says that it has too much to do and how long to wait, as a product does.
/// The call must have the same key each time. Every other refusal counts at once.
pub async fn patiently<T>(send: impl AsyncFn() -> Result<T, guild_client::Error>) -> Outcome<T> {
	until("Guild does what it had no time for", 60, async || match send().await {
		Err(guild_client::Error::Refused(refusal)) if refusal.problem.code == ErrorCode::Unavailable => {
			tokio::time::sleep(refusal.retry_after.ok_or("it does not say how long to wait")?).await;
			Ok(None)
		}
		done => Ok(Some(done?)),
	})
	.await
}

/// Sequence and subject of every event that was accepted, without repeats.
pub fn delivered(attempts: &[(guild_client::Push, axum::body::Bytes, bool)]) -> Vec<(u64, String)> {
	let mut seen = std::collections::HashSet::new();
	let accepted = attempts.iter().filter(|(_, _, accepted)| *accepted).flat_map(|(push, ..)| &push.events);
	let known = accepted.filter_map(|event| match event {
		Received::Known(event) => Some((number(event.sequence), event.subject.clone())),
		_ => None,
	});
	known.filter(|(sequence, _)| seen.insert(*sequence)).collect()
}

/// Waits until the runtime has every event.
pub async fn settled(guild: &Guild, office: &Office) -> Outcome {
	until("every event is acknowledged", 40, async || {
		let last = guild.all("workspaces").await?[0]["sequence"].as_u64();
		let connection =
			&office.runtime.list_runtime_connections(&office.runtime_id, &Default::default()).await?.items[0];
		Ok((Some(number(connection.acknowledged)) == last).then_some(()))
	})
	.await
}

/// Why the work item of this record is on offer to nobody.
fn holds(doc: &Value) -> Vec<&str> {
	doc["item"]["holds"].as_array().into_iter().flatten().filter_map(Value::as_str).collect()
}

/// When this work item may start, in milliseconds since 1970.
fn starts(doc: &Value) -> i64 {
	doc["item"]["not_before"].as_str().map_or(0, millisecond).max(doc["ready_ms"].as_i64().unwrap())
}

/// The rules that join several records. Each write keeps them, so they hold at every moment.
pub async fn check_records(guild: &Guild) -> Outcome {
	// The last deferred start is over by then.
	tokio::time::sleep(Duration::from_secs(2)).await;
	// The service looks for due starts every 250 ms and does one step after the other. A step takes seconds while the
	// database has a lot to do for other tests, so the last start can come late.
	until("no work item waits for a time that is over", 30, async || {
		let now = jiff::Timestamp::now().as_millisecond();
		let queued = |doc: &Value| doc["item"]["status"] == "queued";
		let late = |doc: &Value| queued(doc) && holds(doc).contains(&"not_before") && starts(doc) <= now;
		Ok((!guild.all("work_items").await?.iter().any(late)).then_some(()))
	})
	.await?;
	let [workspaces, members, agents, items, runs, events, totals, asks] =
		guild.snapshot(["workspaces", "members", "agents", "work_items", "runs", "events", "totals", "asks"]).await?;
	let now = jiff::Timestamp::now().as_millisecond();
	for workspace in &workspaces {
		check_order(guild, workspace, &events).await?;
	}
	let used = |doc: &Value| {
		["input_tokens", "output_tokens", "spend_micros"].map(|name| doc["item"]["usage"][name].as_u64().unwrap_or(0))
	};
	let sum = |all: [u64; 3], one: [u64; 3]| std::array::from_fn(|i| all[i] + one[i]);
	for (by, of) in [("workspace", "workspace_id"), ("root", "root_id")] {
		let (mut counted, mut done) = (BTreeMap::new(), BTreeMap::new());
		for doc in totals.iter().filter(|doc| doc["by"] == by) {
			let days = doc["days"].as_object().unwrap().values();
			let days = days.map(|day| ["input", "output", "spend"].map(|name| day[name].as_u64().unwrap()));
			let all = counted.entry(doc["id"].to_string()).or_insert([0; 3]);
			*all = days.fold(*all, sum);
		}
		for doc in &items {
			let all = done.entry(doc["item"][of].to_string()).or_insert([0; 3]);
			*all = sum(*all, used(doc));
		}
		counted.retain(|_, all| *all != [0; 3]);
		done.retain(|_, all| *all != [0; 3]);
		// What an answer about the workspace used belongs to no work, and only its totals have it.
		for doc in asks.iter().filter(|doc| by == "workspace" && doc["ask"]["work_item_id"].is_null()) {
			let of = doc["workspace_id"].to_string();
			if let Some(all) = counted.get(&of).copied() {
				let work = done.entry(of).or_insert([0; 3]);
				assert!((0..3).all(|i| all[i] >= work[i]), "the totals have less than the work");
				*work = all;
			}
		}
		assert_eq!(counted, done, "the totals by {by} differ from the work");
	}
	let by_id = |docs: &[Value], part: &str| -> BTreeMap<String, Value> {
		docs.iter().map(|d| (d[part]["id"].as_str().unwrap().to_owned(), d.clone())).collect()
	};
	let (by_agent, by_item) = (by_id(&agents, "agent"), by_id(&items, "item"));
	let active: Vec<&Value> = runs.iter().filter(|r| r["run"]["state"] == "active").collect();
	for (id, agent) in &by_agent {
		let holds = active.iter().filter(|r| r["run"]["holder"]["id"] == id.as_str()).count();
		assert_eq!(agent["agent"]["active_runs"], holds, "{id} counts its runs wrongly");
		assert!(agent["agent"]["max_concurrent_runs"].as_u64() >= Some(holds as u64), "{id} holds too much");
	}
	for run in &active {
		let item = &by_item[run["run"]["work_item_id"].as_str().unwrap()]["item"];
		assert_eq!(item["run_id"], run["run"]["id"], "a run is active and its work item does not know it");
		assert_eq!(item["status"], "working");
	}
	for (id, doc) in &by_item {
		let item = &doc["item"];
		assert_eq!(item["status"] == "working", !item["run_id"].is_null(), "{id}");
		let mut fences: Vec<u64> = runs.iter().filter(|r| r["run"]["work_item_id"] == id.as_str()).map(fence).collect();
		fences.sort_unstable();
		assert!(fences.iter().copied().eq(1..=fences.len() as u64), "{id} has fences {fences:?}");
		let open_child =
			by_item.values().any(|d| d["item"]["parent_id"] == id.as_str() && d["item"]["closed_at"].is_null());
		assert!(item["closed_at"].is_null() || !open_child, "{id} closed and left a child open");
		if item["status"] != "queued" {
			continue;
		}
		let blocked = item["blocked_by"].as_array().into_iter().flatten();
		let blocked =
			blocked.map(|b| &by_item[b.as_str().unwrap()]["item"]["status"]).any(|status| status != "completed");
		let mut holds = holds(doc);
		holds.sort_by_key(|h| ["blocked", "not_before", "capacity"].iter().position(|name| name == h));
		let starts = starts(doc);
		// One that became due since then may still be held.
		let due = (now - 1000..=now).contains(&starts);
		let early = starts > now || (due && holds.contains(&"not_before"));
		// Only an agent has a capacity.
		let Some(agent) = item["assignee"]["id"].as_str().and_then(|id| by_agent.get(id)) else { continue };
		let agent = &agent["agent"];
		let full = agent["active_runs"].as_u64() >= agent["max_concurrent_runs"].as_u64();
		// The agent of a viewer does nothing.
		let owner = members.iter().map(|doc| &doc["member"]).find(|member| member["id"] == agent["owner"]["id"]);
		let idle = owner.is_some_and(|owner| owner["role"] == "viewer" || owner["active"] == false);
		let expected: Vec<&str> = [(blocked, "blocked"), (early, "not_before"), (full || idle, "capacity")]
			.into_iter()
			.filter_map(|(on, name)| on.then_some(name))
			.collect();
		assert_eq!(holds, expected, "{id} is held for the wrong reasons at {now}: {item}");
		assert_eq!(doc["candidates"].as_array().unwrap().is_empty(), !expected.is_empty(), "{id} has the wrong offer");
	}
	Ok(())
}

/// The events of a workspace are numbered from 1 to its counter, without the numbers that a restore passed over.
/// The workspace and the events must come from one snapshot.
pub async fn check_order(guild: &Guild, workspace: &Value, events: &[Value]) -> Outcome {
	let sequence = |event: &Value| event["event"]["sequence"].as_str().unwrap().parse::<u64>().unwrap();
	let counter = workspace["sequence"].as_u64().unwrap();
	let events: Vec<&Value> =
		events.iter().filter(|event| event["event"]["workspaceid"] == workspace["workspace"]["id"]).collect();
	let mut given = vec![];
	let mut next = 1;
	for kept in guild.all("kept").await?.iter().filter(|kept| kept["workspace_id"] == workspace["workspace"]["id"]) {
		for passed in kept["passed_over"].as_array().into_iter().flatten() {
			let end = |name: &str| passed[name].as_str().unwrap().parse::<u64>().unwrap();
			given.push(next..=end("from"));
			next = end("to") + 1;
		}
	}
	given.push(next..=counter);
	let given = || given.iter().cloned().flatten();
	if events.iter().copied().map(sequence).eq(given()) {
		return Ok(());
	}
	let had: BTreeSet<u64> = events.iter().copied().map(sequence).collect();
	tokio::time::sleep(Duration::from_secs(5)).await;
	let later = guild.all("events").await?;
	let later = later.iter().filter(|event| event["event"]["workspaceid"] == workspace["workspace"]["id"]);
	let later: BTreeSet<u64> = later.map(sequence).collect();
	let missing: Vec<_> = given().filter(|n| !had.contains(n)).map(|n| (n, later.contains(&n))).collect();
	let beyond: Vec<_> = had.range(counter + 1..).collect();
	Err(format!("the order has a gap. Counter {counter}, missing (and there 5 s later) {missing:?}, beyond {beyond:?}")
		.into())
}

pub fn number(sequence: Sequence) -> u64 {
	String::from(sequence).parse().unwrap()
}

fn fence(run: &Value) -> u64 {
	run["run"]["fence"].as_u64().unwrap()
}

fn millisecond(at: &str) -> i64 {
	at.parse::<jiff::Timestamp>().unwrap().as_millisecond()
}
