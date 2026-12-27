//! Runs every check against a Guild that is already running. It knows the service only by its address.

mod checks;
mod kit;

use std::{net::SocketAddr, process::ExitCode, sync::Arc, time::Instant};

use clap::Parser;
use guild_client::contract::ids::{AgentId, WorkItemId, WorkspaceId};
use tokio::sync::Semaphore;

/// Without options, it checks a mock on this machine. It creates a workspace for each check and leaves
/// it there, so point it at a test deployment and never at production.
#[derive(Parser)]
#[command(version, about)]
pub struct Args {
	#[arg(long, env = "GUILD_URL", default_value = "http://127.0.0.1:28280")]
	url: String,
	/// Where to listen for pushes.
	#[arg(long, env = "GUILD_CHECK_LISTEN", default_value = "127.0.0.1:0")]
	listen: SocketAddr,
	/// The address under which Guild reaches that listener. By default it is the listener itself, which
	/// only a Guild on this machine accepts.
	#[arg(long, env = "GUILD_CHECK_PUSH_URL")]
	push_url: Option<String>,
	/// `subject=token` for a person who may create a workspace for themselves.
	#[arg(long, env = "GUILD_CHECK_PERSON", default_value = "alice=dev-person-alice", hide_env_values = true)]
	person: kit::Login,
	/// A second person.
	#[arg(long, env = "GUILD_CHECK_OTHER_PERSON", default_value = "bob=dev-person-bob", hide_env_values = true)]
	other_person: kit::Login,
	/// A service account that runs agents.
	#[arg(long, env = "GUILD_CHECK_RUNTIME", default_value = "svc-one=dev-service-svc-one", hide_env_values = true)]
	runtime: kit::Login,
	/// A second service account.
	#[arg(
		long,
		env = "GUILD_CHECK_OTHER_RUNTIME",
		default_value = "svc-two=dev-service-svc-two",
		hide_env_values = true
	)]
	other_runtime: kit::Login,
	/// `subject=token` for a platform administrator who is signed in. An empty one skips those checks.
	#[arg(long, env = "GUILD_CHECK_ADMINISTRATOR", default_value = "root=dev-person-root", hide_env_values = true)]
	administrator: kit::MaybeLogin,
	/// A service account that may report the spend of others. An empty one skips that check.
	#[arg(long, env = "GUILD_CHECK_SPEND_REPORTER", default_value = "costs=dev-service-costs", hide_env_values = true)]
	spend_reporter: kit::MaybeLogin,
	/// The key that signs NyxID's events. An empty one skips that check.
	#[arg(long, env = "GUILD_IDENTITY_EVENT_SECRET", default_value = "mock-identity-secret", hide_env_values = true)]
	identity_secret: String,
	/// Run only the checks whose name contains one of these.
	only: Vec<String>,
	#[command(subcommand)]
	executor: Option<Executor>,
}

#[derive(clap::Subcommand)]
enum Executor {
	/// Works on one work item until it is killed. The runner starts this itself.
	#[command(hide = true)]
	Executor { workspace: String, agent: String, item: String, key: String },
}

/// Between the starts of two checks.
const APART: std::time::Duration = std::time::Duration::from_millis(200);
/// How many run at a time. More would only wait inside a Guild on a slow machine, until it refuses some of them.
const AT_ONCE: usize = 16;

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
	let args = Args::parse();
	if let Some(Executor::Executor { workspace, agent, item, key }) = &args.executor {
		let client = kit::client(&args.url, Some(&args.runtime))?;
		let client = client.as_agent(&AgentId::try_from(agent.clone())?);
		let (workspace, item) = (WorkspaceId::try_from(workspace.clone())?, WorkItemId::try_from(item.clone())?);
		return checks::work_until_killed(client, &workspace, &item, key).await;
	}
	let kit = kit::Kit::start(&args).await?;
	let mut running = tokio::task::JoinSet::new();
	let places = Arc::new(Semaphore::new(AT_ONCE));
	for (name, check) in checks::all() {
		if !args.only.is_empty() && !args.only.iter().any(|part| name.contains(part.as_str())) {
			continue;
		}
		// All at once they would go over the limit on the requests of one person.
		tokio::time::sleep(APART).await;
		let place = places.clone().acquire_owned().await?;
		let work = check(kit.clone());
		running.spawn(async move {
			let _place = place;
			let started = Instant::now();
			(name, work.await, started.elapsed().as_secs_f32())
		});
	}
	let (mut passed, mut failed, mut skipped) = (0, 0, 0);
	while let Some(done) = running.join_next().await {
		let (name, outcome, seconds) = done?;
		match outcome {
			Ok(()) => {
				passed += 1;
				println!("ok    {name} ({seconds:.1} s)");
			}
			Err(error) if error.is::<kit::Skipped>() => {
				skipped += 1;
				println!("skip  {name}: {error}");
			}
			Err(error) => {
				failed += 1;
				println!("FAIL  {name} ({seconds:.1} s)\n      {error:#}");
			}
		}
	}
	println!("{passed} passed, {failed} failed, {skipped} skipped");
	Ok(if failed == 0 && passed > 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}
