//! What both example products need to work for Guild: a store for events, a way to receive them, and a
//! lease that is kept while an agent works. The rules named here are in `spec/workers.md`.

pub mod shelf;

use std::{future::Future, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use axum::{
	Router,
	body::Bytes,
	extract::State,
	http::{HeaderMap, StatusCode},
	response::{IntoResponse, Response},
	routing,
};
use guild_client::{
	Client, Credential, Error, Events, Heard, Held, Reconnect,
	contract::{
		common::Page, error::ErrorCode, event::Event, ids::*, request::Received, runtime::Acknowledge, signing::Secret,
		work::*,
	},
	receive,
};
use shelf::Shelf;
use tokio::time::Instant;

pub type Outcome<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const LEASE: Duration = Duration::from_secs(30);

#[derive(clap::Parser)]
pub struct Settings {
	/// Where Guild is.
	#[arg(long)]
	pub guild: String,
	/// The id that Guild gave to this product.
	#[arg(long, value_parser = |id: &str| RuntimeId::try_from(id.to_owned()))]
	pub runtime: RuntimeId,
	#[arg(long)]
	pub listen: SocketAddr,
	/// Everything that must survive the end of this process.
	#[arg(long)]
	pub folder: PathBuf,
	/// The access token of this product's service account. A real product gets a new one from NyxID in time.
	#[arg(long, env = "GUILD_TOKEN", hide_env_values = true)]
	pub token: String,
	/// The secret with which Guild signs its pushes. Without it, this product keeps a stream open.
	#[arg(long, env = "GUILD_SIGNING_SECRET", hide_env_values = true)]
	pub signing_secret: Option<String>,
}

/// One product. `T` is what makes it different from another one.
pub struct Product<T> {
	pub guild: Client,
	pub runtime: RuntimeId,
	pub shelf: Shelf,
	secret: Option<Secret>,
	pub own: T,
}

pub trait Acts: Send + Sync + Sized + 'static {
	/// Acts on an event. It is called again after a crash or an error, so it must be safe to repeat.
	fn act(product: Arc<Product<Self>>, event: Event) -> impl Future<Output = Outcome> + Send;

	/// The addresses for the people who use this product.
	fn routes() -> Router<Arc<Product<Self>>>;
}

/// The caller of a request, with their own token and not with that of the product.
pub fn person<T>(product: &Product<T>, headers: &HeaderMap) -> Result<Client, Refused> {
	let token = headers.get("authorization").and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "));
	let token = token.ok_or(Refused(StatusCode::UNAUTHORIZED, "Sign in first.".into()))?;
	Ok(product.guild.with(Credential::Bearer(token.into())))
}

#[derive(Debug)]
pub struct Refused(pub StatusCode, pub String);

impl IntoResponse for Refused {
	fn into_response(self) -> Response {
		(self.0, self.1).into_response()
	}
}

impl From<Error> for Refused {
	fn from(error: Error) -> Self {
		let status = match &error {
			Error::Refused(_) => error.status(),
			_ => None,
		};
		Self(status.unwrap_or(StatusCode::BAD_GATEWAY), error.to_string())
	}
}

impl From<std::io::Error> for Refused {
	fn from(error: std::io::Error) -> Self {
		Self(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
	}
}

pub async fn run<T: Acts>(settings: Settings, own: impl FnOnce(&Shelf) -> Outcome<T>) -> Outcome {
	let http = reqwest::Client::builder().timeout(Duration::from_secs(20)).build()?;
	let guild = Client::new(http, &settings.guild, Some(Credential::Bearer(settings.token)));
	let shelf = Shelf::open(&settings.folder)?;
	let own = own(&shelf)?;
	let secret = settings.signing_secret.as_deref().map(Secret::parse).transpose()?;
	let product = Arc::new(Product { guild, runtime: settings.runtime, shelf, secret, own });
	for event in product.shelf.waiting()? {
		start(&product, event);
	}
	if product.secret.is_none() {
		tokio::spawn(stream(product.clone()));
	}
	let router = Router::new()
		.route("/ready", routing::get(async || ()))
		.route("/events", routing::post(pushed::<T>))
		.merge(T::routes())
		.with_state(product);
	axum::serve(tokio::net::TcpListener::bind(settings.listen).await?, router).await?;
	Ok(())
}

/// Stores the events before it answers, and acts on them after that. Rules W2 and W3.
async fn pushed<T: Acts>(State(product): State<Arc<Product<T>>>, headers: HeaderMap, body: Bytes) -> StatusCode {
	let Some(secret) = &product.secret else { return StatusCode::NOT_FOUND };
	let push = match receive(std::slice::from_ref(secret), &headers, &body, jiff::Timestamp::now().as_second()) {
		Ok(push) => push,
		Err(error) => {
			eprintln!("a push was refused: {error}");
			return StatusCode::UNAUTHORIZED;
		}
	};
	for event in push.events {
		if take(&product, event).is_err() {
			return StatusCode::INTERNAL_SERVER_ERROR;
		}
	}
	StatusCode::ACCEPTED
}

/// An event of a type that this build does not know is left alone.
fn take<T: Acts>(product: &Arc<Product<T>>, event: Received<Event>) -> std::io::Result<()> {
	if let Received::Known(event) = event
		&& product.shelf.take(&event)?
	{
		start(product, *event);
	}
	Ok(())
}

fn start<T: Acts>(product: &Arc<Product<T>>, event: Event) {
	let product = product.clone();
	tokio::spawn(async move {
		let mut wait = Duration::from_millis(500);
		while let Err(error) = T::act(product.clone(), event.clone()).await {
			eprintln!("event {} is tried again: {error}", event.id);
			tokio::time::sleep(wait).await;
			wait = (wait * 2).min(Duration::from_secs(30));
		}
		if let Err(error) = product.shelf.done(&event) {
			eprintln!("event {} is repeated after the next start: {error}", event.id);
		}
	});
}

/// For a product without a public address.
async fn stream<T: Acts>(product: Arc<Product<T>>) {
	let guild = product.guild.as_runtime(&product.runtime);
	let mut reconnect = Reconnect::default();
	loop {
		let asked = Instant::now();
		let wait = match guild.stream_runtime_events(&product.runtime).await {
			Ok(events) => {
				let id = events.stream_id().cloned();
				match follow(&product, &guild, events).await {
					Ok(()) if taken(&product, &guild, id).await => {
						eprintln!("another process works for this runtime too");
						reconnect.failed(None)
					}
					// The usual end. The next one goes on after the last acknowledgement, so nothing is missed.
					Ok(()) => reconnect.ended(asked.elapsed()),
					Err(error) => {
						eprintln!("what the stream brought was not stored: {error}");
						reconnect.failed(None)
					}
				}
			}
			Err(error) => {
				eprintln!("no stream was opened: {error}");
				reconnect.failed(error.repeat())
			}
		};
		tokio::time::sleep(wait).await;
	}
}

/// Whether a newer stream took the place of this one. This process opens only one at a time.
async fn taken<T>(product: &Product<T>, guild: &Client, id: Option<StreamId>) -> bool {
	let Some(id) = id else { return false };
	guild.confirm_stream(&product.runtime, &id).await.is_err_and(|error| error.replaced())
}

/// Until the stream ends, because Guild closed it, the line broke, or nothing came for 45 seconds.
async fn follow<T: Acts>(product: &Arc<Product<T>>, guild: &Client, mut events: Events) -> Outcome {
	let stream_id = events.stream_id().ok_or("the stream has no id")?.clone();
	loop {
		let heard = match tokio::time::timeout(Duration::from_secs(45), events.next()).await {
			Ok(Ok(Some(heard))) => heard,
			Ok(Ok(None) | Err(Error::NoAnswer(_))) | Err(_) => return Ok(()),
			Ok(Err(error)) => return Err(error.into()),
		};
		let Heard::Event(event) = heard else { continue };
		// An event of a later version has one too, and nothing else happens with it here.
		let Some((workspace_id, through)) = event.position() else { continue };
		take(product, event)?;
		let body = Acknowledge { stream_id: stream_id.clone(), workspace_id, through };
		// A busy Guild gets it again on the same stream, because a new stream costs it far more.
		match answered(|| guild.acknowledge_events(&product.runtime, &body)).await {
			// The stream is closed.
			Err(error) if error.code() == Some(ErrorCode::InvalidState) => return Ok(()),
			told => told?,
		};
	}
}

/// Sends a call until Guild has answered it. The caller keeps the key the same. Rule W10.
pub async fn answered<T, F: Future<Output = Result<T, Error>>>(mut call: impl FnMut() -> F) -> Result<T, Error> {
	let mut wait = Duration::from_millis(250);
	loop {
		match call().await {
			Err(error) if error.repeat().is_some() => {
				tokio::time::sleep(wait.max(error.repeat().unwrap_or_default())).await;
				wait = (wait * 2).min(Duration::from_secs(10));
			}
			answer => return answer,
		}
	}
}

/// Reads a list to its end. A page can have fewer rows than its limit, so only its cursor says whether more follow.
pub async fn every<T, F: Future<Output = Result<Page<T>, Error>>>(
	call: impl Fn(Option<String>) -> F,
) -> Result<Vec<T>, Error> {
	let (mut all, mut cursor) = (vec![], None);
	loop {
		let page = call(cursor).await?;
		all.extend(page.items);
		cursor = page.next_cursor;
		if cursor.is_none() {
			return Ok(all);
		}
	}
}

/// Claims the work that an event offers. None if someone else has it, or if it ended meanwhile. The key comes
/// from the event, so after a crash the same call returns the same run. Rules W4 and W10.
pub async fn claim(agent: &Client, event: &Event, item: &WorkItemId) -> Outcome<Option<Briefing>> {
	let body = Claim { lease_seconds: Some(LEASE.as_secs() as u32), accepts_guidance: false };
	let key = format!("claim-{}", event.id);
	match agent.claim_work_item(&event.workspaceid, item, &body, &key).await {
		Ok(briefing) => Ok(Some(briefing)),
		Err(error) if error.repeat().is_some() => Err(error.into()),
		Err(error) => {
			eprintln!("{item} is not for us now: {error}");
			Ok(None)
		}
	}
}

/// Keeps the lease while the agent works. None if the run is over. The agent has then stopped. Rules W7 to W9.
pub async fn hold<T>(agent: &Client, held: &Held, work: impl Future<Output = T>) -> Option<T> {
	let lease = async {
		// The claim was sent a moment ago.
		let mut ends = Instant::now() + LEASE - Duration::from_secs(2);
		loop {
			let sent = Instant::now();
			match tokio::time::timeout_at(ends, agent.heartbeat_run(held, &Heartbeat::default())).await {
				Ok(Ok(run)) if run.state == RunState::Active => ends = sent + LEASE,
				Ok(Err(error)) if !error.ends_run() && Instant::now() < ends => {}
				_ => return,
			}
			tokio::time::sleep_until(ends.min(sent + LEASE / 3)).await;
		}
	};
	tokio::select! {
		done = work => Some(done),
		() = lease => None,
	}
}

pub fn random() -> String {
	let mut bytes = [0; 8];
	getrandom::fill(&mut bytes).expect("the system gives random bytes");
	bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
