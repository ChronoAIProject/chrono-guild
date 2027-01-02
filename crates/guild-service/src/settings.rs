//! Every setting of the program. A name here is part of what an operator relies on.

use std::{
	collections::BTreeSet,
	io::Write,
	net::SocketAddr,
	path::{Path, PathBuf},
	sync::Arc,
	time::Duration,
};

use clap::{Args, Subcommand, ValueEnum};
use guild_service::{
	app::{App, PushPolicy},
	auth::Identity,
	board::{self, Board},
	builder, erasure,
	erasure_list::ErasureList,
	keys::{Documents, Keys},
	kms::{GcpKms, KeyProvider, Local},
	limits::{DEFAULTS, Limits},
	nyxid::{self, NyxId},
	ring::Ring,
	store::Store,
	vault::{self, Vault},
};
use guild_valkey::{Rate, Valkey};
use nyxid_client::{Accepted, Client, Service};
use zeroize::Zeroizing;

/// Longer than a load balancer usually needs to notice that a replica stops.
pub const STOP_DELAY: Duration = Duration::from_secs(5);

#[derive(Args)]
pub struct Shared {
	/// The connection string of a MongoDB replica set.
	#[arg(long, env = "GUILD_MONGODB_URL", hide_env_values = true)]
	mongodb_url: Option<String>,
	/// The one in the connection string counts if this is not set.
	#[arg(long, env = "GUILD_MONGODB_DATABASE")]
	mongodb_database: Option<String>,
	/// `rediss://host:port`
	#[arg(long, env = "GUILD_VALKEY_URL", hide_env_values = true)]
	valkey_url: Option<String>,
	#[arg(long, env = "GUILD_VALKEY_USER")]
	valkey_user: Option<String>,
	#[arg(long, env = "GUILD_VALKEY_PASSWORD", hide_env_values = true)]
	valkey_password: Option<String>,
	/// The certificate authority of Valkey, as PEM text or as the path of a file.
	#[arg(long, env = "GUILD_VALKEY_CA", hide_env_values = true)]
	valkey_ca: Option<String>,
	/// Part of every key in Valkey, so that two deployments never read each other's data.
	#[arg(long, env = "GUILD_ENVIRONMENT", default_value = "development")]
	environment: String,
	#[command(flatten)]
	limits: LimitSettings,
	/// The most replicas that ever run. One that loses Valkey allows its share of the limit.
	#[arg(long, env = "GUILD_MAX_REPLICAS", default_value_t = 3)]
	max_replicas: u32,
	/// Set this when every replica can open sealed documents. All of them then store work, messages and
	/// names sealed, for good. A new database does so from the start.
	#[arg(long, env = "GUILD_SEAL_TEXT")]
	seal_text: bool,
	/// Enable the work report once every writer records timing. The mock enables it by default.
	#[arg(long, env = "GUILD_WORK_STATS", num_args = 0..=1, default_missing_value = "true")]
	work_stats: Option<bool>,
	/// Enable contract storage, approval and runs once every replica supports them.
	#[arg(long, env = "GUILD_CONTRACTS", num_args = 0..=1, default_missing_value = "true",
		action = clap::ArgAction::Set, default_value_t = false)]
	contracts: bool,
	/// Build submitted versions with a separate workflow builder.
	#[arg(long, env = "GUILD_CONTRACT_BUILDS", num_args = 0..=1, default_missing_value = "true",
		action = clap::ArgAction::Set, default_value_t = false)]
	contract_builds: bool,
	/// HTTPS origin of the builder, including its port.
	#[arg(long, env = "GUILD_BUILDER_URL", hide_env_values = true)]
	builder_url: Option<String>,
	/// File with the builder's PEM certificate authority.
	#[arg(long, env = "GUILD_BUILDER_CA", hide_env_values = true)]
	builder_ca: Option<PathBuf>,
	/// File with Guild's PEM client certificate and any intermediates.
	#[arg(long, env = "GUILD_BUILDER_CERT", hide_env_values = true)]
	builder_cert: Option<PathBuf>,
	/// File with Guild's PEM client private key.
	#[arg(long, env = "GUILD_BUILDER_KEY", hide_env_values = true)]
	builder_key: Option<PathBuf>,
	/// Enable new reviewed versions and runs once every server and runner supports them.
	#[arg(long, env = "GUILD_REVIEWED_CONTRACTS", num_args = 0..=1, default_missing_value = "true",
		action = clap::ArgAction::Set, default_value_t = false)]
	reviewed_contracts: bool,
	/// Seconds from the stop signal until streams close and background work moves, 0 to 8.
	/// With a positive delay the replica still answers requests up to 12 seconds after the signal.
	/// At 0 it stops taking requests at once. The default is 5, or 0 in the mock.
	#[arg(long, env = "GUILD_STOP_DELAY_SECONDS", value_parser = clap::value_parser!(u8).range(0..=8))]
	stop_delay_seconds: Option<u8>,
}

impl Shared {
	fn builder(&self) -> Result<Option<builder::Client>, String> {
		if !self.contract_builds {
			return Ok(None);
		}
		if !self.contracts {
			return Err("GUILD_CONTRACT_BUILDS requires GUILD_CONTRACTS.".into());
		}
		Ok(Some(builder::Client::new(
			self.builder_url.as_deref().ok_or("GUILD_CONTRACT_BUILDS requires GUILD_BUILDER_URL.")?,
			self.builder_ca.as_deref().ok_or("GUILD_CONTRACT_BUILDS requires GUILD_BUILDER_CA.")?,
			self.builder_cert.as_deref().ok_or("GUILD_CONTRACT_BUILDS requires GUILD_BUILDER_CERT.")?,
			self.builder_key.as_deref().ok_or("GUILD_CONTRACT_BUILDS requires GUILD_BUILDER_KEY.")?,
		)?))
	}

	pub fn stop_delay(&self, usual: Duration) -> Duration {
		self.stop_delay_seconds.map_or(usual, |seconds| Duration::from_secs(seconds.into()))
	}
}

/// How many requests may come. Each pair is the number a second and how many may come at once.
#[derive(Args)]
struct LimitSettings {
	/// One caller in one workspace.
	#[arg(long, env = "GUILD_RATE_PER_SECOND", default_value_t = DEFAULTS.in_workspace.per_second)]
	rate_per_second: u32,
	#[arg(long, env = "GUILD_RATE_BURST", default_value_t = DEFAULTS.in_workspace.burst)]
	rate_burst: u32,
	/// A person over all workspaces, together with their agent keys.
	#[arg(long, env = "GUILD_PERSON_RATE_PER_SECOND", default_value_t = DEFAULTS.person.per_second)]
	person_rate_per_second: u32,
	#[arg(long, env = "GUILD_PERSON_RATE_BURST", default_value_t = DEFAULTS.person.burst)]
	person_rate_burst: u32,
	/// A listed service account over all workspaces.
	#[arg(long, env = "GUILD_PRODUCT_RATE_PER_SECOND", default_value_t = DEFAULTS.product.per_second)]
	product_rate_per_second: u32,
	#[arg(long, env = "GUILD_PRODUCT_RATE_BURST", default_value_t = DEFAULTS.product.burst)]
	product_rate_burst: u32,
	/// Everyone together.
	#[arg(long, env = "GUILD_TOTAL_RATE_PER_SECOND", default_value_t = DEFAULTS.deployment.per_second)]
	total_rate_per_second: u32,
	#[arg(long, env = "GUILD_TOTAL_RATE_BURST", default_value_t = DEFAULTS.deployment.burst)]
	total_rate_burst: u32,
	/// Open streams of everyone on one replica.
	#[arg(long, env = "GUILD_MAX_STREAMS", default_value_t = DEFAULTS.streams, value_parser = clap::value_parser!(u32).range(10..))]
	max_streams: u32,
	/// Answers of everyone on one replica that nobody has read yet, in MiB. One person can use an eighth of it.
	#[arg(long, env = "GUILD_MAX_UNREAD_MIB", default_value_t = DEFAULTS.unread_mib, value_parser = clap::value_parser!(u32).range(8..=4096))]
	max_unread_mib: u32,
	/// Active workspaces that one person owns. The mock has none of the limits on what people keep unless
	/// they are set.
	#[arg(long, env = "GUILD_MAX_WORKSPACES_PER_PERSON")]
	max_workspaces_per_person: Option<u32>,
	#[arg(long, env = "GUILD_MAX_WORKSPACES_PER_ORGANIZATION")]
	max_workspaces_per_organization: Option<u32>,
	/// Active private runtimes that one person owns.
	#[arg(long, env = "GUILD_MAX_RUNTIMES_PER_PERSON")]
	max_runtimes_per_person: Option<u32>,
	/// Agents of one workspace that are not archived.
	#[arg(long, env = "GUILD_MAX_AGENTS_PER_WORKSPACE")]
	max_agents_per_workspace: Option<u32>,
	/// People in one workspace.
	#[arg(long, env = "GUILD_MAX_MEMBERS_PER_WORKSPACE")]
	max_members_per_workspace: Option<u32>,
	/// Active departments of one workspace.
	#[arg(long, env = "GUILD_MAX_DEPARTMENTS_PER_WORKSPACE")]
	max_departments_per_workspace: Option<u32>,
	/// Active projects of one workspace.
	#[arg(long, env = "GUILD_MAX_PROJECTS_PER_WORKSPACE")]
	max_projects_per_workspace: Option<u32>,
	/// Queued work items of one workspace. At this number, it gets no new work without a parent.
	#[arg(long, env = "GUILD_MAX_QUEUED_WORK_ITEMS")]
	max_queued_work_items: Option<u32>,
	/// Runs that any one workspace may start in 24 hours, whatever its own limits say.
	#[arg(long, env = "GUILD_MAX_RUNS_PER_DAY", default_value_t = DEFAULTS.runs_per_day)]
	max_runs_per_day: u32,
	/// The same for reported spend, in whole units of the workspace's `spend_unit`.
	#[arg(long, env = "GUILD_MAX_SPEND_PER_DAY", default_value_t = DEFAULTS.spend_per_day)]
	max_spend_per_day: u32,
}

impl LimitSettings {
	/// `usual` counts where nothing is set.
	fn limits(&self, usual: &Limits) -> Limits {
		let rate = |per_second, burst| Rate { per_second, burst };
		Limits {
			in_workspace: rate(self.rate_per_second, self.rate_burst),
			person: rate(self.person_rate_per_second, self.person_rate_burst),
			product: rate(self.product_rate_per_second, self.product_rate_burst),
			deployment: rate(self.total_rate_per_second, self.total_rate_burst),
			webhook: usual.webhook,
			streams: self.max_streams,
			unread_mib: self.max_unread_mib,
			workspaces_per_person: self.max_workspaces_per_person.unwrap_or(usual.workspaces_per_person),
			workspaces_per_organization: self
				.max_workspaces_per_organization
				.unwrap_or(usual.workspaces_per_organization),
			runtimes_per_person: self.max_runtimes_per_person.unwrap_or(usual.runtimes_per_person),
			agents_per_workspace: self.max_agents_per_workspace.unwrap_or(usual.agents_per_workspace),
			members_per_workspace: self.max_members_per_workspace.unwrap_or(usual.members_per_workspace),
			departments_per_workspace: self.max_departments_per_workspace.unwrap_or(usual.departments_per_workspace),
			projects_per_workspace: self.max_projects_per_workspace.unwrap_or(usual.projects_per_workspace),
			queued_work_items: self.max_queued_work_items.unwrap_or(usual.queued_work_items),
			runs_per_day: self.max_runs_per_day,
			spend_per_day: self.max_spend_per_day,
		}
	}
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Provider {
	Local,
	GcpKms,
}

/// Which key wraps the data keys that seal secrets and stored answers.
#[derive(Args)]
struct KeySettings {
	/// `local` takes the first of the master keys. `gcp-kms` never sees its key.
	#[arg(long, env = "GUILD_KEY_PROVIDER", value_enum, default_value = "local")]
	key_provider: Provider,
	/// `<version>:<32 bytes in Base64>`, separated by commas. The first one wraps, and all of them open.
	#[arg(long, env = "GUILD_MASTER_KEYS", hide_env_values = true)]
	master_keys: Option<String>,
	/// `projects/…/locations/…/keyRings/…/cryptoKeys/…`
	#[arg(long, env = "GUILD_KMS_KEY", hide_env_values = true)]
	kms_key: Option<String>,
	/// Another key of the same kind that only opens, while one takes over from the other.
	#[arg(long, env = "GUILD_KMS_KEY_PREVIOUS", hide_env_values = true)]
	kms_key_previous: Option<String>,
	/// Another address of the same service.
	#[arg(long, env = "GUILD_KMS_ENDPOINT")]
	kms_endpoint: Option<String>,
	/// Set this when every replica runs with the new key settings. The new key then takes over.
	#[arg(long, env = "GUILD_KEY_TAKE_OVER")]
	key_take_over: bool,
}

/// Where the stored documents are, and what opens them.
#[derive(Args)]
pub struct Stored {
	#[command(flatten)]
	keys: KeySettings,
	#[arg(long, env = "GUILD_MONGODB_URL", hide_env_values = true)]
	mongodb_url: String,
	#[arg(long, env = "GUILD_MONGODB_DATABASE")]
	mongodb_database: Option<String>,
}

#[derive(Args)]
pub struct Show {
	/// The collection, such as `work_items`.
	#[arg(long)]
	kind: String,
	/// The `_id` of the document.
	#[arg(long)]
	key: String,
	/// Who looks at it. The audit record names them.
	#[arg(long)]
	by: String,
	#[command(flatten)]
	stored: Stored,
}

impl Show {
	pub async fn run(self) -> Result<(), String> {
		let (keys, store) = self.stored.open().await?;
		println!("{}", guild_service::bodies::show(&store, &keys, &self.kind, &self.key, &self.by).await?);
		Ok(())
	}
}

#[derive(Subcommand)]
pub enum Builder {
	/// Prevent approvals and new runs of versions built with this image.
	Withdraw {
		/// The full 40-digit hexadecimal commit of the image.
		image_id: String,
		#[command(flatten)]
		stored: Box<Stored>,
	},
	/// Print withdrawn image IDs, one per line.
	List(Box<Stored>),
}

impl Builder {
	pub async fn run(self) -> Result<(), String> {
		match self {
			Self::Withdraw { image_id, stored } => {
				let (_, store) = stored.open().await?;
				let (image, changed) = builder::withdraw(&store, &image_id).await?;
				if changed {
					println!("Withdrew {image}.");
				} else {
					println!("{image} was already withdrawn.");
				}
			}
			Self::List(stored) => {
				let (_, store) = stored.open().await?;
				for image in builder::list(&store).await? {
					println!("{image}");
				}
			}
		}
		Ok(())
	}
}

#[derive(Subcommand)]
pub enum Erasures {
	/// Print every erasure, one JSON object on each line, and their number and digest on the last line. The list
	/// holds ids and times, no names and no text.
	Export {
		/// Write the list to this file instead. An older list stays until the new one is whole.
		#[arg(long)]
		file: Option<PathBuf>,
		#[command(flatten)]
		stored: Box<Stored>,
	},
	/// Read what `export` printed and do each erasure again. Also raises the event numbers of every workspace, so
	/// that none comes twice. Do this before a restored database serves.
	Apply {
		/// Read the list from this file and not from the standard input.
		#[arg(long)]
		file: Option<PathBuf>,
		#[command(flatten)]
		stored: Box<Stored>,
	},
}

impl Erasures {
	pub async fn run(self) -> Result<(), String> {
		match self {
			Self::Export { file, stored } => {
				let app = stored.app().await?;
				let list = erasure::list(&app).await?;
				let text = list.write()?;
				match file {
					Some(file) => {
						replace(&file, &text).map_err(|why| format!("cannot write {}: {why}", file.display()))?
					}
					None => {
						let mut out = std::io::stdout().lock();
						let written = out.write_all(text.as_bytes()).and_then(|()| out.flush());
						written.map_err(|why| format!("cannot print the list: {why}"))?;
					}
				}
				erasure::note_list(&app, &list).await?;
			}
			Self::Apply { file, stored } => {
				let list = match file {
					Some(file) => std::fs::read_to_string(&file)
						.map_err(|why| format!("cannot read {}: {why}", file.display()))?,
					None => std::io::read_to_string(std::io::stdin()).map_err(|why| why.to_string())?,
				};
				let ErasureList { erasures, written_at } = ErasureList::read(&list)?;
				let count = erasures.len();
				let applied = erasure::apply(&stored.app().await?.into(), erasures).await?;
				for note in applied.notes {
					println!("{note}");
				}
				println!("workspaces with raised event numbers: {}", applied.raised);
				println!("erasures repeated: {count}");
				println!("The list is from {}. If someone was erased later, erase them again.", written_at.0);
			}
		}
		Ok(())
	}
}

/// A failure on the way leaves the old file as it is.
fn replace(file: &Path, text: &str) -> std::io::Result<()> {
	let new = file.with_added_extension("new");
	let mut out = std::fs::File::create(&new)?;
	out.write_all(text.as_bytes())?;
	out.sync_all()?;
	std::fs::rename(&new, file)
}

impl Stored {
	/// For a command that changes documents and serves no request.
	async fn app(self) -> Result<App, String> {
		let (keys, store) = self.open().await?;
		keys.load(&store).await?;
		Ok(App::new(store, Identity::Nobody, keys, PushPolicy::Public))
	}

	async fn open(self) -> Result<(Keys, Store), String> {
		let ring = Arc::default();
		let store = Store::mongodb(&self.mongodb_url, self.mongodb_database.as_deref(), Arc::clone(&ring)).await?;
		Ok((self.keys.open(false, ring)?, store))
	}

	/// Tells whether older keys are still needed. Returns whether only the current one is.
	pub async fn check(self) -> Result<bool, String> {
		let (keys, store) = self.open().await?;
		let left = keys.leftovers(&store).await?;
		println!("values that a master key sealed itself: {}", left.old_format);
		println!("values under data keys that another key made: {}", left.values);
		println!("data keys that another key wrapped: {}", left.data_keys);
		let documents = match left.documents {
			Documents::Plain => "stored as plain text",
			Documents::Mixed => "not all are sealed with the current key yet",
			Documents::Sealed => "sealed with the current key",
		};
		println!("work, messages and names: {documents}");
		let clean = left.is_clean();
		println!("{}", if clean { "Older keys can be removed." } else { "Keep the older keys." });
		Ok(clean)
	}
}

impl KeySettings {
	fn open(self, seal_text: bool, ring: Arc<Ring>) -> Result<Keys, String> {
		let some = |value: Option<String>| value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
		let endpoint = some(self.kms_endpoint);
		if endpoint.as_deref().is_some_and(|url| !is_safe(url)) {
			return Err("GUILD_KMS_ENDPOINT must be an HTTPS address".into());
		}
		let kms = |setting: &str, name: Option<String>| -> Result<Option<Box<dyn KeyProvider>>, String> {
			let Some(name) = some(name) else { return Ok(None) };
			let key = GcpKms::new(&name, endpoint.as_deref()).map_err(|why| format!("{setting} {why}"))?;
			Ok(Some(Box::new(key)))
		};
		let wrong = |why| format!("GUILD_MASTER_KEYS: {why}");
		let master = some(self.master_keys).map(Zeroizing::new);
		let raw = master.as_ref().map(|keys| vault::master_keys(keys)).transpose().map_err(wrong)?.unwrap_or_default();
		let vault = master.map(|keys| Vault::parse(&keys)).transpose().map_err(wrong)?;
		let mut others: Vec<Box<dyn KeyProvider>> =
			raw.iter().map(|(_, key)| Box::new(Local::new(key)) as Box<dyn KeyProvider>).collect();
		let current = match self.key_provider {
			Provider::Local if others.is_empty() => return Err("GUILD_MASTER_KEYS is not set".into()),
			Provider::Local => others.remove(0),
			Provider::GcpKms => kms("GUILD_KMS_KEY", self.kms_key)?.ok_or("GUILD_KMS_KEY is not set")?,
		};
		others.extend(kms("GUILD_KMS_KEY_PREVIOUS", self.kms_key_previous)?);
		Ok(Keys::new(current, others, vault, self.key_take_over, seal_text, ring))
	}
}

#[derive(Args)]
pub struct Serve {
	#[arg(long, env = "GUILD_LISTEN", default_value = "0.0.0.0:8080")]
	pub listen: SocketAddr,
	/// Serves `/metrics`. Keep it inside the cluster.
	#[arg(long, env = "GUILD_METRICS_LISTEN", default_value = "0.0.0.0:9090")]
	pub metrics_listen: SocketAddr,
	#[command(flatten)]
	keys: KeySettings,
	/// Where NyxID answers.
	#[arg(long, env = "GUILD_NYXID_URL")]
	nyxid_url: String,
	/// `iss` of NyxID's tokens. The address of NyxID if not set. If one NyxID has several names, separate them
	/// with commas.
	#[arg(long, env = "GUILD_NYXID_ISSUER", value_delimiter = ',')]
	nyxid_issuer: Vec<String>,
	/// `aud` of NyxID's access tokens, also separated by commas. The issuers if not set.
	#[arg(long, env = "GUILD_NYXID_AUDIENCE", value_delimiter = ',')]
	nyxid_audience: Vec<String>,
	/// The id of Guild's own service in NyxID.
	#[arg(long, env = "GUILD_NYXID_SERVICE_ID")]
	nyxid_service_id: String,
	/// `aud` of the assertion that NyxID's proxy adds, as set in NyxID for Guild's service.
	#[arg(long, env = "GUILD_NYXID_ASSERTION_AUDIENCE")]
	nyxid_assertion_audience: String,
	/// The confidential client with which Guild asks NyxID about tokens.
	#[arg(long, env = "GUILD_NYXID_CLIENT_ID")]
	nyxid_client_id: String,
	#[arg(long, env = "GUILD_NYXID_CLIENT_SECRET", hide_env_values = true)]
	nyxid_client_secret: String,
	/// Clients whose access tokens count, separated by commas. Nobody signs in with a token without it.
	#[arg(long, env = "GUILD_NYXID_CLIENTS", value_delimiter = ',')]
	nyxid_clients: Vec<String>,
	/// Those of the clients that only a person in a browser can use.
	#[arg(long, env = "GUILD_NYXID_PEOPLE_CLIENTS", value_delimiter = ',')]
	nyxid_people_clients: Vec<String>,
	/// Those of the clients that may show that a person confirmed an answer elsewhere, such as in a private chat.
	#[arg(long, env = "GUILD_NYXID_CONFIRMING_CLIENTS", value_delimiter = ',')]
	nyxid_confirming_clients: Vec<String>,
	/// Clients for which a person may approve one exact set-up request on a page.
	#[arg(long, env = "GUILD_NYXID_REQUEST_CLIENTS", value_delimiter = ',')]
	nyxid_request_clients: Vec<String>,
	/// Service accounts whose tokens count, separated by commas.
	#[arg(long, env = "GUILD_NYXID_SERVICE_ACCOUNTS", value_delimiter = ',')]
	nyxid_service_accounts: Vec<String>,
	/// Those of the service accounts that may ask where a person can work, such as NyxID's own.
	#[arg(long, env = "GUILD_NYXID_DIRECTORY_ACCOUNTS", value_delimiter = ',')]
	nyxid_directory_accounts: Vec<String>,
	/// Those of the service accounts that may report what the runs of others cost, if a workspace names them.
	#[arg(long, env = "GUILD_NYXID_SPEND_REPORTERS", value_delimiter = ',')]
	nyxid_spend_reporters: Vec<String>,
	/// App ids allowed to act as runtimes when the signed identity names an app, separated by commas.
	#[arg(long, env = "GUILD_NYXID_RUNTIME_APPS", value_delimiter = ',')]
	nyxid_runtime_apps: Vec<String>,
	/// The NyxID role of a platform administrator. Without it there is none.
	#[arg(long, env = "GUILD_NYXID_OPERATOR_ROLE")]
	nyxid_operator_role: Option<String>,
	/// Signs the events that NyxID sends. Without it none is accepted.
	#[arg(long, env = "GUILD_NYXID_EVENT_SECRET", hide_env_values = true)]
	nyxid_event_secret: Option<String>,
	/// Where the address of a caller stands in `X-Forwarded-For`, counted from the end. It is 1 behind one proxy
	/// that adds the address of its caller, more behind several, and 0 if callers reach Guild without a proxy.
	#[arg(long, env = "GUILD_ADDRESS_POSITION")]
	address_position: Option<usize>,
	#[command(flatten)]
	board: BoardSettings,
	#[command(flatten)]
	pub shared: Shared,
}

/// The web board. It is served only if its address is set.
#[derive(Args)]
struct BoardSettings {
	/// Where people open the board, such as `https://guild.example`.
	#[arg(long, env = "GUILD_BOARD_URL")]
	board_url: Option<String>,
	/// The NyxID client of the board. `GUILD_NYXID_PEOPLE_CLIENTS` must name it too.
	#[arg(long, env = "GUILD_BOARD_CLIENT_ID")]
	board_client_id: Option<String>,
	/// Only if that client is a confidential one.
	#[arg(long, env = "GUILD_BOARD_CLIENT_SECRET", hide_env_values = true)]
	board_client_secret: Option<String>,
	/// The folder with the built pages. The image sets it.
	#[arg(long, env = "GUILD_BOARD_FILES")]
	board_files: Option<PathBuf>,
}

impl BoardSettings {
	fn open(self, people_clients: &BTreeSet<String>) -> Result<Option<Board>, String> {
		let some = |value: Option<String>| value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
		let Some(address) = some(self.board_url) else { return Ok(None) };
		let url = url::Url::parse(&address).ok().filter(|url| is_safe(&address) && url.path() == "/");
		let url = url.ok_or("GUILD_BOARD_URL must be an HTTPS address without a path")?;
		let client_id = some(self.board_client_id).ok_or("GUILD_BOARD_CLIENT_ID is not set")?;
		if !people_clients.contains(&client_id) {
			return Err("GUILD_NYXID_PEOPLE_CLIENTS does not name the client in GUILD_BOARD_CLIENT_ID".into());
		}
		let folder = self.board_files.ok_or("GUILD_BOARD_FILES is not set")?;
		let client = match some(self.board_client_secret) {
			Some(secret) => Client::confidential(client_id, secret),
			None => Client::public(client_id),
		};
		let settings = board::Settings { origin: url.origin().ascii_serialization(), client };
		Board::open(settings, &folder).map(Some)
	}
}

#[cfg(feature = "mock")]
#[derive(Args)]
pub struct Mock {
	#[arg(long, env = "GUILD_LISTEN", default_value = "127.0.0.1:28280")]
	pub listen: SocketAddr,
	/// Give every new runtime this signing secret. `spec/signing/vectors.json` has one for tests.
	#[arg(long, env = "GUILD_MOCK_SIGNING_SECRET", hide_env_values = true)]
	pub signing_secret: Option<String>,
	/// Create a sample workspace: a company of agents at work, and one agent with a work item for you.
	#[arg(long, env = "GUILD_MOCK_SAMPLE")]
	pub sample: bool,
	/// The same, and push the events of that one agent to this address on this machine.
	#[arg(long, env = "GUILD_MOCK_PUSH_TO")]
	pub push_to: Option<String>,
	/// The key that signs NyxID's events.
	#[arg(long, env = "GUILD_IDENTITY_EVENT_SECRET", default_value = "mock-identity-secret", hide_env_values = true)]
	pub identity_secret: String,
	/// Any text. It encrypts the signing secrets in the database, so mocks that share one need the same.
	#[arg(long, env = "GUILD_MOCK_KEY", hide_env_values = true)]
	pub mock_key: Option<String>,
	#[command(flatten)]
	pub shared: Shared,
}

impl Serve {
	pub async fn open(self) -> Result<App, String> {
		let builder = self.shared.builder()?;
		let filled = |name: &str, value: String| {
			let value = value.trim().to_owned();
			if value.is_empty() { Err(format!("{name} is empty")) } else { Ok(value) }
		};
		let values = |values: Vec<String>| -> Vec<String> {
			values.into_iter().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()).collect()
		};
		let list = |all: Vec<String>| -> BTreeSet<String> { values(all).into_iter().collect() };
		let some = |value: Option<String>| value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
		let url = filled("GUILD_NYXID_URL", self.nyxid_url)?.trim_end_matches('/').to_owned();
		if !is_safe(&url) {
			return Err("GUILD_NYXID_URL must be an HTTPS address without a user name, a query or a fragment".into());
		}
		let mut issuers = values(self.nyxid_issuer);
		if issuers.is_empty() {
			issuers.push(url.clone());
		}
		let mut audiences = values(self.nyxid_audience);
		if audiences.is_empty() {
			audiences.clone_from(&issuers);
		}
		let (clients, people_clients) = (list(self.nyxid_clients), list(self.nyxid_people_clients));
		if !people_clients.is_subset(&clients) {
			return Err("GUILD_NYXID_PEOPLE_CLIENTS names a client that GUILD_NYXID_CLIENTS does not".into());
		}
		let confirming_clients = list(self.nyxid_confirming_clients);
		if !confirming_clients.is_subset(&clients) {
			return Err("GUILD_NYXID_CONFIRMING_CLIENTS names a client that GUILD_NYXID_CLIENTS does not".into());
		}
		let request_clients = list(self.nyxid_request_clients);
		if !request_clients.is_subset(&clients) {
			return Err("GUILD_NYXID_REQUEST_CLIENTS names a client that GUILD_NYXID_CLIENTS does not".into());
		}
		if clients.is_empty() {
			tracing::warn!("GUILD_NYXID_CLIENTS is empty, so no person can sign in");
		}
		let board = self.board.open(&people_clients)?;
		let service_accounts = list(self.nyxid_service_accounts);
		let directory_accounts = list(self.nyxid_directory_accounts);
		if !directory_accounts.is_subset(&service_accounts) {
			return Err(
				"GUILD_NYXID_DIRECTORY_ACCOUNTS names an account that GUILD_NYXID_SERVICE_ACCOUNTS does not".into()
			);
		}
		let spend_reporters = list(self.nyxid_spend_reporters);
		if !spend_reporters.is_subset(&service_accounts) {
			return Err(
				"GUILD_NYXID_SPEND_REPORTERS names an account that GUILD_NYXID_SERVICE_ACCOUNTS does not".into()
			);
		}
		let service_id = filled("GUILD_NYXID_SERVICE_ID", self.nyxid_service_id)?;
		let assertion_audience = filled("GUILD_NYXID_ASSERTION_AUDIENCE", self.nyxid_assertion_audience)?;
		if assertion_audience == service_id {
			return Err("GUILD_NYXID_ASSERTION_AUDIENCE must differ from GUILD_NYXID_SERVICE_ID".into());
		}
		let library = nyxid_client::NyxId::builder(url)
			.issuers(issuers)
			.audiences(audiences)
			.product("guild", env!("CARGO_PKG_VERSION"))
			.build()
			.map_err(|error| error.to_string())?;
		let mut accepted = Accepted::clients(clients);
		accepted.service_accounts = service_accounts;
		accepted.limited = true;
		let nyxid = nyxid::Settings {
			service: Service { id: service_id, audience: assertion_audience },
			client: Client::confidential(
				filled("GUILD_NYXID_CLIENT_ID", self.nyxid_client_id)?,
				filled("GUILD_NYXID_CLIENT_SECRET", self.nyxid_client_secret)?,
			),
			accepted,
			people_clients,
			confirming_clients,
			request_clients,
			operator_role: some(self.nyxid_operator_role),
		};
		let ring = Arc::default();
		let keys = self.keys.open(self.shared.seal_text, Arc::clone(&ring))?;
		let url = self.shared.mongodb_url.as_deref().ok_or("GUILD_MONGODB_URL is not set")?;
		let valkey = self.shared.valkey()?.ok_or("GUILD_VALKEY_URL is not set")?;
		let store = Store::mongodb(url, self.shared.mongodb_database.as_deref(), ring).await?;
		connect(&valkey).await;
		let identity = Identity::NyxId(NyxId::new(library, nyxid, Some(valkey.clone())).into());
		let mut app = App::new(store, identity, keys, PushPolicy::Public);
		app.identity_secret = some(self.nyxid_event_secret);
		app.address_position = self.address_position;
		app.board = board;
		app.directory_accounts = directory_accounts;
		app.spend_reporters = spend_reporters;
		app.runtime_apps = list(self.nyxid_runtime_apps);
		tracing::info!(count = app.runtime_apps.len(), "Apps listed in GUILD_NYXID_RUNTIME_APPS");
		app.work_stats = self.shared.work_stats.unwrap_or(false);
		app.contracts = self.shared.contracts;
		app.builder = builder;
		app.reviewed_contracts = self.shared.reviewed_contracts;
		app.limit(self.shared.limits.limits(&DEFAULTS));
		app.share(Some(valkey), self.shared.max_replicas);
		Ok(app)
	}
}

/// Plain HTTP is only for a stand-in on this machine.
fn is_safe(address: &str) -> bool {
	let Ok(url) = url::Url::parse(address) else { return false };
	let local = match url.host() {
		Some(url::Host::Domain(name)) => name == "localhost",
		Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
		Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
		None => return false,
	};
	let plain =
		url.username().is_empty() && url.password().is_none() && url.query().is_none() && url.fragment().is_none();
	plain && (url.scheme() == "https" || url.scheme() == "http" && local)
}

async fn connect(valkey: &Valkey) {
	if valkey.connect(Duration::from_secs(30)).await.is_err() {
		tracing::warn!("Valkey does not answer, so this replica starts without it");
	}
}

impl Shared {
	#[cfg(feature = "mock")]
	pub async fn mock(self, identity: Identity, key: Option<&str>) -> Result<App, String> {
		let builder = self.builder()?;
		let key = match (key, &self.mongodb_url) {
			(Some(text), _) => guild_service::vault::mock_key(text),
			(None, None) => guild_service::vault::random(),
			(None, Some(_)) => return Err("--mongodb-url needs --mock-key".into()),
		};
		let ring = Arc::default();
		let store = match &self.mongodb_url {
			Some(url) => Store::mongodb(url, self.mongodb_database.as_deref(), Arc::clone(&ring)).await?,
			None => Store::memory(),
		};
		let valkey = self.valkey()?;
		if let Some(valkey) = &valkey {
			connect(valkey).await;
		}
		let keys = Keys::local(&key, self.seal_text, ring);
		keys.load(&store).await?;
		let mut app = App::new(store, identity, keys, PushPolicy::Local);
		app.work_stats = self.work_stats.unwrap_or(true);
		app.contracts = self.contracts;
		app.builder = builder;
		app.reviewed_contracts = self.reviewed_contracts;
		// One person often stands for everybody in the tests of a product.
		let endless = Limits {
			workspaces_per_person: u32::MAX,
			workspaces_per_organization: u32::MAX,
			runtimes_per_person: u32::MAX,
			agents_per_workspace: u32::MAX,
			members_per_workspace: u32::MAX,
			departments_per_workspace: u32::MAX,
			projects_per_workspace: u32::MAX,
			queued_work_items: u32::MAX,
			..DEFAULTS
		};
		app.limit(self.limits.limits(&endless));
		app.share(valkey, self.max_replicas);
		Ok(app)
	}

	fn valkey(&self) -> Result<Option<Valkey>, String> {
		let Some(address) = self.valkey_url.clone() else { return Ok(None) };
		let authority = self.valkey_ca.clone().filter(|ca| !ca.trim().is_empty()).map(pem).transpose()?;
		let (user, password) = (self.valkey_user.clone(), self.valkey_password.clone());
		let settings =
			guild_valkey::Settings { address, user, password, authority, environment: self.environment.clone() };
		Valkey::new(settings).map(Some)
	}
}

/// A platform can give a certificate as text or as a file.
fn pem(value: String) -> Result<String, String> {
	if value.trim_start().starts_with("-----BEGIN") {
		return Ok(value);
	}
	std::fs::read_to_string(&value).map_err(|error| format!("the certificate authority of Valkey: {error}"))
}

#[test]
fn contracts_default_to_off() {
	use clap::Parser;

	#[derive(Parser)]
	struct Options {
		#[command(flatten)]
		settings: Shared,
	}

	let defaults = Options::try_parse_from(["test"]).unwrap().settings;
	assert!(!defaults.contracts);
	assert!(!defaults.reviewed_contracts);
	assert!(defaults.builder().unwrap().is_none());
	let enabled = Options::try_parse_from(["test", "--contracts", "--contract-builds"]).unwrap().settings;
	assert!(matches!(enabled.builder(), Err(why) if why.contains("GUILD_BUILDER_URL")));
	assert!(Options::try_parse_from(["test", "--contract-builds", "invalid"]).is_err());
	assert!(Options::try_parse_from(["test", "--reviewed-contracts"]).unwrap().settings.reviewed_contracts);
	assert!(Options::try_parse_from(["test", "--reviewed-contracts", "invalid"]).is_err());
	assert!(Options::try_parse_from(["test", "--contracts"]).unwrap().settings.contracts);
	assert!(Options::try_parse_from(["test", "--contracts", "invalid"]).is_err());
}

#[cfg(test)]
#[test]
fn plain_http_is_only_for_this_machine() {
	for good in
		["https://id.example", "https://id.example/base", "http://localhost:1", "http://127.0.0.1:1", "http://[::1]:1"]
	{
		assert!(is_safe(good), "{good}");
	}
	for bad in [
		"http://id.example",
		"http://localhost:1@id.example",
		"http://localhost.id.example",
		"https://a@id.example",
		"https://id.example?a",
		"id.example",
		"",
	] {
		assert!(!is_safe(bad), "{bad}");
	}
}
