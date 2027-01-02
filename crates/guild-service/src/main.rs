mod settings;

use std::{process::ExitCode, sync::Arc, time::Duration};

use clap::{Parser, Subcommand};
#[cfg(feature = "mock")]
use guild_contract::signing::Secret;
use guild_service::{
	app::Shared,
	background,
	connections::{Listener, Peer},
	erasure::refuse_part_of_a_list,
	http,
};
#[cfg(feature = "mock")]
use guild_service::{auth::Identity, sample};
use metrics_exporter_prometheus::{Matcher, PrometheusBuilder, PrometheusHandle};
use tokio::{
	net::TcpListener,
	sync::{oneshot, watch},
	time::Instant,
};
use tracing_subscriber::fmt::writer::BoxMakeWriter;

/// The log target of the line with the real addresses. A port of 0 lets the system choose.
const LISTENS: &str = "guild::listens";

type Failure = Box<dyn std::error::Error>;

#[derive(Parser)]
#[command(name = "guild", version = http::VERSION.as_str(), about = "Coordinates work between AI agents and people")]
struct Args {
	#[command(subcommand)]
	command: Command,
}

#[derive(Subcommand)]
enum Command {
	/// Run the service. Every setting can come from the environment.
	Serve(Box<settings::Serve>),
	/// Tell whether older encryption keys are still needed. It ends with 0 if they can be removed.
	Keys(Box<settings::Stored>),
	/// Open one stored document and print it. This writes an audit record first.
	Show(Box<settings::Show>),
	/// Keep the erasures outside the database, and repeat them on one that was restored from a backup.
	#[command(subcommand)]
	Erasures(settings::Erasures),
	/// Manage withdrawn workflow builder images.
	#[command(subcommand)]
	Builder(settings::Builder),
	/// Serve every operation with development sign-in, for one machine. Without a database, everything is
	/// lost on exit.
	#[cfg(feature = "mock")]
	Mock(Box<settings::Mock>),
}

#[tokio::main]
async fn main() -> ExitCode {
	let command = Args::parse().command;
	let output = match &command {
		Command::Serve(_) => BoxMakeWriter::new(std::io::stdout),
		Command::Keys(_) | Command::Show(_) | Command::Erasures(_) | Command::Builder(_) => {
			BoxMakeWriter::new(std::io::stderr)
		}
		// The mock prints its address and the sample's settings for scripts to read.
		#[cfg(feature = "mock")]
		Command::Mock(_) => BoxMakeWriter::new(std::io::stderr),
	};
	let filter = tracing_subscriber::EnvFilter::try_from_env("GUILD_LOG").unwrap_or_else(|_| "info".into());
	// Log stores look for the text in `message` at the top.
	tracing_subscriber::fmt().json().flatten_event(true).with_env_filter(filter).with_writer(output).init();
	let ended = match command {
		Command::Serve(settings) => serve(*settings).await,
		Command::Show(settings) => settings.run().await.map_err(Into::into),
		Command::Erasures(settings) => settings.run().await.map_err(Into::into),
		Command::Builder(settings) => settings.run().await.map_err(Into::into),
		Command::Keys(settings) => match settings.check().await {
			Ok(true) => Ok(()),
			Ok(false) => return ExitCode::FAILURE,
			Err(why) => Err(why.into()),
		},
		#[cfg(feature = "mock")]
		Command::Mock(settings) => mock(*settings).await,
	};
	match ended {
		Ok(()) => ExitCode::SUCCESS,
		Err(error) => {
			tracing::error!(%error, "guild ended");
			ExitCode::FAILURE
		}
	}
}

async fn serve(settings: settings::Serve) -> Result<(), Failure> {
	let seconds = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0];
	let metrics = PrometheusBuilder::new().set_buckets_for_metric(Matcher::Suffix("_seconds".into()), &seconds)?;
	let metrics = metrics
		.set_buckets_for_metric(
			Matcher::Full("guild_contract_build_seconds".into()),
			&[0.1, 1.0, 5.0, 10.0, 20.0, 30.0, 60.0, 90.0, 120.0],
		)?
		.install_recorder()?;
	begin_at_zero();
	let (listen, metrics_listen) = (settings.listen, settings.metrics_listen);
	let stop_delay = settings.shared.stop_delay(settings::STOP_DELAY);
	let app = Arc::new(settings.open().await?);
	refuse_part_of_a_list(&app).await?;
	let metrics_listener = TcpListener::bind(metrics_listen).await?;
	tokio::spawn(tidy(metrics.clone()));
	let page = axum::routing::get(move || std::future::ready(metrics.render()));
	let metrics_listen = metrics_listener.local_addr()?;
	tokio::spawn(async move { axum::serve(metrics_listener, axum::Router::new().route("/metrics", page)).await });
	let listener = Listener::bind(listen)?;
	tracing::info!(target: LISTENS, listen = %listener.local_addr()?, %metrics_listen, "ready for requests");
	run(app, listener, stop_delay).await
}

/// Prometheus sees no rise in a counter that begins with 1. So the ones whose first failure matters begin here.
fn begin_at_zero() {
	for (name, results) in [
		("guild_board_sign_ins_total", &["signed_in", "refused"][..]),
		("guild_identity_checks_total", &["active", "refused", "silent"]),
		("guild_pushes_total", &["accepted", "refused", "no_answer"]),
	] {
		for result in results {
			metrics::counter!(name, "result" => *result).increment(0);
		}
	}
	for call in ["encrypt", "decrypt"] {
		metrics::counter!("guild_key_service_calls_total", "call" => call, "result" => "failed").increment(0);
	}
	metrics::counter!("guild_requests_total", "operation" => "receiveIdentityEvent", "status" => "401").increment(0);
}

async fn tidy(metrics: PrometheusHandle) {
	loop {
		tokio::time::sleep(Duration::from_secs(5)).await;
		metrics.run_upkeep();
	}
}

#[cfg(feature = "mock")]
async fn mock(settings: settings::Mock) -> Result<(), Failure> {
	if let Some(secret) = &settings.signing_secret {
		Secret::parse(secret)?;
	}
	if !settings.listen.ip().is_loopback() {
		tracing::warn!("the mock believes any caller, and it listens beyond this machine");
	}
	let stop_delay = settings.shared.stop_delay(Duration::ZERO);
	let mut app = settings.shared.mock(Identity::Development(Box::default()), settings.mock_key.as_deref()).await?;
	app.identity_secret = Some(settings.identity_secret);
	app.directory_accounts = ["directory".to_owned()].into();
	app.spend_reporters = ["costs".to_owned(), "other-costs".to_owned()].into();
	app.fixed_signing_secret = settings.signing_secret;
	let app = Arc::new(app);
	refuse_part_of_a_list(&app).await?;
	let listener = Listener::bind(settings.listen)?;
	let url = format!("http://{}", listener.local_addr()?);
	println!("Guild mock on {url}");
	tracing::info!(target: LISTENS, listen = %listener.local_addr()?, "ready for requests");
	if settings.sample || settings.push_to.is_some() {
		tokio::spawn(async move {
			match sample::create(&url, settings.push_to).await {
				Ok(company) => sample::keep(company).await,
				Err(error) => eprintln!("the sample was not created: {error}"),
			}
		});
	}
	run(app, listener, stop_delay).await
}

/// Counted from the signal to stop. A platform waits about 20 seconds and then kills the process, which would
/// leave leases and transactions behind. A request that Guild works on has its answer by `LAST_ANSWER`, so only
/// a caller that has gone silent is still there at `LAST_REQUEST`.
const LAST_ANSWER: Duration = Duration::from_secs(12);
const LAST_REQUEST: Duration = Duration::from_secs(13);
const LAST_WORK: Duration = Duration::from_secs(17);
/// A database that answers needs one round trip for this. One that is silent takes all of it, and then the process still
/// needs a moment to end.
const LAST_CLOSE: Duration = Duration::from_secs(18);

async fn run(app: Shared, listener: Listener, stop_delay: Duration) -> Result<(), Failure> {
	let (served, last_request) = oneshot::channel();
	let worker = tokio::spawn(background::work(app.clone(), last_request));
	let (stop, store) = (app.clone(), app.store.clone());
	let (asked, stopping) = watch::channel(None);
	let server = axum::serve(listener, http::router(app).into_make_service_with_connect_info::<Peer>())
		.with_graceful_shutdown(async move {
			stop_signal().await;
			let now = Instant::now();
			asked.send_replace(Some(now));
			let by = now + LAST_ANSWER;
			stop.answers_by.send_replace(Some(by.into_std()));
			tracing::info!(drains_after_seconds = stop_delay.as_secs(), "asked to stop");
			tokio::time::sleep_until(now + stop_delay).await;
			tracing::info!("draining");
			stop.draining.send_replace(true);
			if !stop_delay.is_zero() {
				// Returning closes idle connections that a load balancer may still use.
				tokio::time::sleep_until(by).await;
			}
		});
	let end = |limit: Duration| {
		let mut stopping = stopping.clone();
		async move {
			match stopping.wait_for(Option::is_some).await.ok().and_then(|asked| *asked) {
				Some(asked) => tokio::time::sleep_until(asked + limit).await,
				None => std::future::pending().await,
			}
		}
	};
	tokio::select! {
		ended = server => ended?,
		() = end(LAST_REQUEST) => tracing::warn!("a caller stopped in the middle of a request and is cut off"),
	}
	let _ = served.send(());
	tokio::select! {
		_ = worker => {}
		() = end(LAST_WORK) => tracing::warn!("some background work is left to the other replicas"),
	}
	tokio::select! {
		() = store.close() => {}
		() = end(LAST_CLOSE) => tracing::warn!("a transaction may stay open for a minute and a half"),
	}
	Ok(())
}

async fn stop_signal() {
	use tokio::signal::unix::{SignalKind, signal};
	let mut terminate = signal(SignalKind::terminate()).expect("the system supports signals");
	tokio::select! {
		_ = terminate.recv() => {}
		_ = tokio::signal::ctrl_c() => {}
	}
}
