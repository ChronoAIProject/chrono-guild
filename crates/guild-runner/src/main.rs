//! Connects a machine to Guild and runs Codex and Claude Code on assigned work.

mod answer;
mod guild;
mod lease;
mod place;
mod process;
mod program;
mod prompt;
mod results;
mod runner;
mod secrets;
mod settings;
mod state;
mod tools;
mod work;
mod worktree;

use std::{path::PathBuf, process::ExitCode, sync::LazyLock};

use clap::Parser;
use guild_client::contract::CONTRACT_VERSION;
use settings::{Failure, Settings};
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
	/// The settings file.
	#[arg(long, default_value = "guild-runner.toml")]
	settings: PathBuf,
	/// Read the settings, ask Guild where the agents belong, and end.
	#[arg(long)]
	check: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
	let filter = tracing_subscriber::EnvFilter::try_from_env("GUILD_LOG").unwrap_or_else(|_| "info".into());
	tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).init();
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
	if args.check {
		let guild = guild::Guild::new(&settings.url, settings.token_command.clone())?;
		guild.client().await?;
		let place = place::Place::find(&guild, &settings).await?;
		println!("The settings are fine. The runtime is {}.", place.runtime);
		for (agent, at) in settings.agents.iter().zip(place.agents) {
			println!("`{}` works in {}.", agent.id, at.workspace);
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
	runner::run(settings, stopping).await
}
