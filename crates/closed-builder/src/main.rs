#[cfg(not(target_os = "linux"))]
fn main() {
	eprintln!("use the Linux builder image");
	std::process::exit(1);
}

#[cfg(target_os = "linux")]
mod build;
#[cfg(target_os = "linux")]
mod isolation;
#[cfg(target_os = "linux")]
mod service;

#[cfg(target_os = "linux")]
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[cfg(target_os = "linux")]
fn main() -> Result<()> {
	use rustix::process::{DumpableBehavior, set_dumpable_behavior};
	let command = std::env::args().nth(1).ok_or("expected serve, trial or measure")?;
	if command == "prepare-kit" {
		let kit = std::path::Path::new(build::KIT);
		std::fs::create_dir(kit)?;
		return contract_builder::prepare_kit(kit).map_err(|error| format!("cannot build kit: {error:?}").into());
	}
	if matches!(command.as_str(), "judge" | "check-filter") {
		// Disabling dumps can make this file root-owned.
		std::fs::write("/proc/self/oom_score_adj", "1000")
			.map_err(|e| format!("cannot set oom_score_adj for the build: {e}"))?;
	}
	set_dumpable_behavior(DumpableBehavior::NotDumpable)?;
	if command == "check-filter" {
		return isolation::restrict();
	}
	if command == "judge" {
		isolation::restrict()?;
		return build::judge();
	}
	isolation::prepare()?;
	tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
		match command.as_str() {
			"serve" => service::serve().await,
			"trial" => build::trial().await,
			"measure" => build::measure().await,
			_ => Err("expected serve, trial or measure".into()),
		}
	})
}
