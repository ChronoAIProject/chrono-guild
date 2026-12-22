use std::{net::SocketAddr, sync::Arc, time::Duration};

use clap::{Parser, Subcommand};
use guild_contract::signing::Secret;
use guild_service::{
	app::{App, PushPolicy},
	auth::Identity,
	background, http, sample,
	store::Store,
	vault,
};
use guild_valkey::{Rate, Settings, Valkey};

#[derive(Parser)]
#[command(version, about = "Coordinates work between AI agents and people")]
struct Args {
	#[command(subcommand)]
	command: Command,
}

#[derive(Subcommand)]
enum Command {
	/// Serve the core operations with development sign-in, for one machine. Without a database,
	/// everything is lost on exit.
	Mock {
		#[arg(long, env = "GUILD_LISTEN", default_value = "127.0.0.1:28280")]
		listen: SocketAddr,
		/// Give every new runtime this signing secret. `spec/signing/vectors.json` has one for tests.
		#[arg(long, env = "GUILD_MOCK_SIGNING_SECRET", hide_env_values = true)]
		signing_secret: Option<String>,
		/// Create a sample workspace with an agent and one work item, and push its events to this address
		/// on this machine.
		#[arg(long, env = "GUILD_MOCK_PUSH_TO")]
		push_to: Option<String>,
		/// The key that signs NyxID's events.
		#[arg(
			long,
			env = "GUILD_IDENTITY_EVENT_SECRET",
			default_value = "mock-identity-secret",
			hide_env_values = true
		)]
		identity_secret: String,
		/// Keep the data in this MongoDB replica set. Several mocks may share it.
		#[arg(long, env = "GUILD_MONGODB_URL", hide_env_values = true)]
		mongodb_url: Option<String>,
		/// The one in the connection string counts if this is not set.
		#[arg(long, env = "GUILD_MONGODB_DATABASE")]
		mongodb_database: Option<String>,
		/// Any text. It encrypts the signing secrets in the database, so mocks that share one need the same.
		#[arg(long, env = "GUILD_MOCK_KEY", hide_env_values = true)]
		mock_key: Option<String>,
		/// Share limits and background work with other mocks through this Valkey, `rediss://host:port`.
		#[arg(long, env = "GUILD_VALKEY_URL")]
		valkey_url: Option<String>,
		#[arg(long, env = "GUILD_VALKEY_USER")]
		valkey_user: Option<String>,
		#[arg(long, env = "GUILD_VALKEY_PASSWORD", hide_env_values = true)]
		valkey_password: Option<String>,
		/// The certificate authority of that Valkey, as PEM text or as the path of a file.
		#[arg(long, env = "GUILD_VALKEY_CA")]
		valkey_ca: Option<String>,
		/// Separates the keys of one deployment from those of another.
		#[arg(long, env = "GUILD_ENVIRONMENT", default_value = "development")]
		environment: String,
		/// Requests a second for each caller in each workspace.
		#[arg(long, env = "GUILD_RATE_PER_SECOND", default_value_t = 50)]
		rate_per_second: u32,
		/// Requests that one caller may send at once.
		#[arg(long, env = "GUILD_RATE_BURST", default_value_t = 200)]
		rate_burst: u32,
		/// The most replicas that ever run. One that loses Valkey allows its share of the limit.
		#[arg(long, env = "GUILD_MAX_REPLICAS", default_value_t = 3)]
		max_replicas: u32,
	},
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
	let filter = tracing_subscriber::EnvFilter::try_from_env("GUILD_LOG").unwrap_or_else(|_| "info".into());
	tracing_subscriber::fmt().json().with_env_filter(filter).with_writer(std::io::stderr).init();
	let Args {
		command:
			Command::Mock {
				listen,
				signing_secret,
				push_to,
				identity_secret,
				mongodb_url,
				mongodb_database,
				mock_key,
				valkey_url,
				valkey_user,
				valkey_password,
				valkey_ca,
				environment,
				rate_per_second,
				rate_burst,
				max_replicas,
			},
	} = Args::parse();
	if let Some(secret) = &signing_secret {
		Secret::parse(secret)?;
	}
	if !listen.ip().is_loopback() {
		tracing::warn!("the mock believes any caller, and it listens beyond this machine");
	}
	let key = match (&mock_key, &mongodb_url) {
		(Some(text), _) => vault::mock_key(text),
		(None, None) => vault::random(),
		(None, Some(_)) => return Err("--mongodb-url needs --mock-key".into()),
	};
	let store = match mongodb_url {
		Some(url) => Store::mongodb(&url, mongodb_database.as_deref()).await?,
		None => Store::memory(),
	};
	let mut app = App::new(store, Identity::Development, &key, PushPolicy::Local);
	app.identity_secret = Some(identity_secret);
	app.fixed_signing_secret = signing_secret;
	let valkey = match valkey_url {
		Some(address) => {
			let authority = valkey_ca.map(pem).transpose()?;
			let valkey = Valkey::new(Settings {
				address,
				user: valkey_user,
				password: valkey_password,
				authority,
				environment,
			})?;
			if valkey.connect(Duration::from_secs(30)).await.is_err() {
				tracing::warn!("Valkey does not answer, so this replica starts without it");
			}
			Some(valkey)
		}
		None => None,
	};
	app.share(valkey, Rate { per_second: rate_per_second, burst: rate_burst }, max_replicas);
	let app = Arc::new(app);
	let listener = tokio::net::TcpListener::bind(listen).await?;
	let url = format!("http://{}", listener.local_addr()?);
	println!("Guild mock on {url}");
	if let Some(push_to) = push_to {
		tokio::spawn(async move {
			match sample::create(&url, push_to).await {
				Ok(settings) => println!("{settings}"),
				Err(error) => eprintln!("the sample was not created: {error}"),
			}
		});
	}
	let worker = tokio::spawn(background::work(app.clone()));
	let stop = app.clone();
	axum::serve(listener, http::router(app))
		.with_graceful_shutdown(async move {
			stop_signal().await;
			stop.draining.send_replace(true);
		})
		.await?;
	let _ = tokio::time::timeout(Duration::from_secs(12), worker).await;
	Ok(())
}

/// A platform can give a certificate as text or as a file.
fn pem(value: String) -> Result<String, String> {
	if value.trim_start().starts_with("-----BEGIN") {
		return Ok(value);
	}
	std::fs::read_to_string(&value).map_err(|error| format!("the certificate authority {value}: {error}"))
}

async fn stop_signal() {
	use tokio::signal::unix::{SignalKind, signal};
	let mut terminate = signal(SignalKind::terminate()).expect("the system supports signals");
	tokio::select! {
		_ = terminate.recv() => {}
		_ = tokio::signal::ctrl_c() => {}
	}
}
