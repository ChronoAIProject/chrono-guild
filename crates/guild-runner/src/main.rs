//! Connects a machine to Guild and runs Codex and Claude Code on assigned work.

mod answer;
mod comments;
mod earlier;
mod guild;
mod halted;
mod lease;
mod place;
mod process;
mod program;
mod prompt;
mod reason;
mod results;
mod runner;
mod secrets;
mod settings;
mod sign_in;
mod state;
mod tools;
mod work;
mod worktree;

use std::{
	io::{IsTerminal, stderr},
	path::PathBuf,
	process::ExitCode,
	sync::{Arc, LazyLock},
};

use clap::{Parser, Subcommand};
use guild_client::contract::CONTRACT_VERSION;
use settings::{Failure, Settings};
use sign_in::SignIn;
use tokio::{
	signal::unix::{SignalKind, signal},
	sync::watch,
};

/// The same two words as in `X-Guild-Version`, so that a problem report names the build.
static VERSION: LazyLock<String> =
	LazyLock::new(|| format!("{CONTRACT_VERSION} {}", option_env!("GUILD_COMMIT").unwrap_or("unknown")));

#[derive(Parser)]
#[command(version = VERSION.as_str(), about = "Runs Codex and Claude Code on work from Guild")]
struct Args {
	#[command(subcommand)]
	only: Option<Only>,
	/// The settings file.
	#[arg(long, default_value = "guild-runner.toml", global = true)]
	settings: PathBuf,
	/// Read the settings, ask Guild where the agents belong, and end.
	#[arg(long)]
	check: bool,
}

/// What it does in place of work.
#[derive(Subcommand)]
enum Only {
	/// Show the state of each configured agent without registering it.
	Status,
	/// Sign in to NyxID with the browser. The runner then stays signed in as you.
	SignIn,
	/// End that sign-in, here and at NyxID.
	SignOut,
}

#[tokio::main]
async fn main() -> ExitCode {
	let filter = tracing_subscriber::EnvFilter::try_from_env("GUILD_LOG").unwrap_or_else(|_| "info".into());
	tracing_subscriber::fmt().with_env_filter(filter).with_writer(stderr).with_ansi(stderr().is_terminal()).init();
	match start(Args::parse()).await {
		Ok(()) => ExitCode::SUCCESS,
		Err(error) => {
			tracing::error!(%error, "guild-runner ended");
			ExitCode::FAILURE
		}
	}
}

async fn start(args: Args) -> Result<(), Failure> {
	let settings = Settings::read(&args.settings)?;
	match args.only {
		Some(Only::SignIn) => return SignIn::new(&settings)?.begin().await,
		Some(Only::SignOut) => return SignIn::new(&settings)?.end().await,
		Some(Only::Status) => {
			let guild = guild::Guild::new(&settings)?;
			let place = place::Place::find(&guild, &settings).await?;
			return place.status(&guild, &settings).await;
		}
		None => {}
	}
	let guild = Arc::new(guild::Guild::new(&settings)?);
	if args.check {
		guild.client().await?;
		let place = place::Place::find(&guild, &settings).await?;
		println!("The settings are fine. The runtime is {}.", place.runtime);
		let same_names = place.same_names(&guild, &settings).await;
		for (agent, at) in settings.agents.iter().zip(place.agents) {
			println!("`{}` works in {}.", agent.id, at.workspace);
			for note in program::notes(agent)? {
				println!("  {note}.");
			}
		}
		match same_names {
			Ok(said) => said.iter().for_each(|said| println!("Look at this: {said}.")),
			Err(error) => println!("Whether another agent has the same name is not known: {error}."),
		}
		return Ok(());
	}
	let (stop, stopping) = watch::channel(false);
	tokio::spawn(async move {
		let mut terminate = signal(SignalKind::terminate()).expect("the system supports signals");
		tokio::select! {
			_ = terminate.recv() => {}
			_ = tokio::signal::ctrl_c() => {}
		}
		stop.send_replace(true);
	});
	let ended = runner::run(settings, guild.clone(), stopping).await;
	guild.rest().await;
	ended
}
