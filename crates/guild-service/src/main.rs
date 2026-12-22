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
		#[arg(long, env = "GUILD_MONGODB_DATABASE", default_value = "guild")]
		mongodb_database: String,
		/// Any text. It encrypts the signing secrets in the database, so mocks that share one need the same.
		#[arg(long, env = "GUILD_MOCK_KEY", hide_env_values = true)]
		mock_key: Option<String>,
	},
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
	let filter = tracing_subscriber::EnvFilter::try_from_env("GUILD_LOG").unwrap_or_else(|_| "info".into());
	tracing_subscriber::fmt().json().with_env_filter(filter).with_writer(std::io::stderr).init();
	let Args {
		command:
			Command::Mock { listen, signing_secret, push_to, identity_secret, mongodb_url, mongodb_database, mock_key },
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
		Some(url) => Store::mongodb(&url, &mongodb_database).await?,
		None => Store::memory(),
	};
	let mut app = App::new(store, Identity::Development, &key, PushPolicy::Local);
	app.identity_secret = Some(identity_secret);
	app.fixed_signing_secret = signing_secret;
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

async fn stop_signal() {
	use tokio::signal::unix::{SignalKind, signal};
	let mut terminate = signal(SignalKind::terminate()).expect("the system supports signals");
	tokio::select! {
		_ = terminate.recv() => {}
		_ = tokio::signal::ctrl_c() => {}
	}
}
