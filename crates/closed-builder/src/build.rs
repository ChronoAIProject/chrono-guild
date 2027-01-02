use std::{
	fs,
	io::{self, Read, Seek},
	path::Path,
	process::{Command, Stdio},
	time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use contract_builder::{BuildError, Phase};
use guild_contract::builder::{Outcome, Record, Refusal, Request, ResultLine};

use crate::{
	Result,
	isolation::{self, DISK, MEMORY, TASKS, TIME, Usage},
};

const REPORT: usize = 256 << 10;
const MODULE: usize = 1 << 20;
pub const KIT: &str = "/opt/workflow-kit";
const INPUT: &str = "/tmp/input";
pub const IMAGE: &str = match option_env!("GUILD_COMMIT") {
	Some(value) => value,
	None => "",
};

pub fn judge() -> Result<()> {
	let start = Instant::now();
	let phase = |phase: Phase| eprintln!("{} {}", phase as usize, start.elapsed().as_micros());
	let outcome = match contract_builder::build_with_kit(Path::new(INPUT), Path::new(KIT), phase) {
		Ok(mut artifact) => {
			artifact.version.source = None;
			let record = Box::new(Record {
				outline_sha256: artifact.outline_sha256,
				contract_sha256: artifact.contract_sha256,
				version: artifact.version,
			});
			match artifact.module {
				Some(bytes) => Outcome::Built { record, module: STANDARD.encode(bytes) },
				None => Outcome::Refused { refusal: Refusal::Record(record) },
			}
		}
		Err(BuildError::Refused(p)) => Outcome::Refused { refusal: Refusal::Problems { problems: vec![p] } },
		Err(BuildError::Tool(_)) => Outcome::ToolFault,
	};
	eprintln!("end {}", start.elapsed().as_micros());
	serde_json::to_writer(io::stdout(), &outcome)?;
	Ok(())
}

pub fn example(path: &str) -> Result<Request> {
	let folder = Path::new(path);
	let program =
		if path == "/examples/supplier-invoice" { Path::new("/examples/built-in/write-a-text") } else { folder };
	let read = |base: &Path, file: &str, limit: u64| -> io::Result<String> {
		let mut bytes = Vec::new();
		fs::File::open(base.join(file))?.take(limit + 1).read_to_end(&mut bytes)?;
		if bytes.len() as u64 > limit {
			// The judge reports the size before decoding. The last character may be incomplete.
			return Ok(String::from_utf8_lossy(&bytes).into_owned());
		}
		String::from_utf8(bytes).map_err(io::Error::other)
	};
	Ok(Request {
		attempt_id: "local".into(),
		outline: read(folder, "outline.json", 32 << 10)?,
		source: read(program, "contract.rs", 64 << 10)?,
	})
}

fn limit(elapsed: Duration, usage: &Usage) -> Option<Outcome> {
	if usage.memory >= MEMORY {
		Some(Outcome::TooMuchMemory)
	} else if usage.disk >= DISK || usage.tasks >= TASKS {
		Some(Outcome::ToolFault)
	} else if elapsed >= TIME {
		Some(Outcome::TooLong)
	} else {
		None
	}
}

struct Cleanup;

impl Drop for Cleanup {
	fn drop(&mut self) {
		if isolation::cleanup().is_err() {
			eprintln!("cannot clean build, stopping");
			std::process::exit(1);
		}
	}
}

async fn supervise(input: &Request, start: Instant, usage: &mut Usage, timings: Stdio) -> Outcome {
	let before = isolation::oom_kills();
	let result = run_judge(input, start, usage, timings).await;
	// Sampling can itself fail with ENOMEM. Read the counter after cleanup on every exit path.
	if matches!((before, isolation::oom_kills()), (Some(a), Some(b)) if b > a) {
		Outcome::TooMuchMemory
	} else {
		result.unwrap_or(Outcome::ToolFault)
	}
}

async fn run_judge(input: &Request, start: Instant, usage: &mut Usage, timings: Stdio) -> Result<Outcome> {
	let _cleanup = Cleanup;
	let free = isolation::free_disk()?;
	fs::create_dir(INPUT)?;
	fs::write(Path::new(INPUT).join("outline.json"), &input.outline)?;
	fs::write(Path::new(INPUT).join("contract.rs"), &input.source)?;
	let mut output = tempfile::tempfile_in("/tmp")?;
	let mut child = Command::new("/builder")
		.arg("judge")
		.env_clear()
		.current_dir("/tmp")
		.stdin(Stdio::null())
		.stdout(output.try_clone()?)
		.stderr(timings)
		.spawn()?;
	loop {
		usage.sample(free)?;
		if let Some(result) = limit(start.elapsed(), usage) {
			return Ok(result);
		}
		if let Some(status) = child.try_wait()? {
			if !status.success() {
				return Ok(Outcome::ToolFault);
			}
			break;
		}
		// Reserve room for /proc and one status file while the listener accepts connections.
		let reserve = [output.try_clone()?, output.try_clone()?];
		tokio::time::sleep(Duration::from_millis(5)).await;
		drop(reserve);
	}
	output.rewind()?;
	let mut data = vec![];
	let max = REPORT + MODULE.div_ceil(3) * 4;
	output.take((max + 1) as u64).read_to_end(&mut data)?;
	if data.len() > max {
		return Ok(Outcome::ToolFault);
	}
	Ok(serde_json::from_slice(&data)?)
}

pub async fn run(input: Request, start: Instant) -> (ResultLine, Usage) {
	let mut usage = Usage::default();
	let result = supervise(&input, start, &mut usage, Stdio::null()).await;
	(result_line(input.attempt_id, result), usage)
}

fn result_line(attempt_id: String, result: Outcome) -> ResultLine {
	let message = matches!(result, Outcome::TooLong).then(|| {
		format!(
			"The build reached its limit of {} seconds. Split long proofs into smaller lemmas and try again.",
			TIME.as_secs()
		)
	});
	let mut line = ResultLine { attempt_id, image_id: IMAGE.into(), message, result };
	let module = match &line.result {
		Outcome::Built { module, .. } if STANDARD.decode(module).is_ok_and(|bytes| bytes.len() <= MODULE) => {
			module.len()
		}
		Outcome::Built { .. } | Outcome::Unknown => {
			line.result = Outcome::ToolFault;
			return line;
		}
		_ => 0,
	};
	if serde_json::to_vec(&line).unwrap().len() + 1 > REPORT + module {
		line.result = Outcome::ToolFault;
	}
	line
}

pub async fn trial() -> Result<()> {
	let line = match example("/input") {
		Ok(input) => run(input, Instant::now()).await.0,
		Err(error) => {
			eprintln!("cannot read the two files in /input: {error}");
			result_line("local".into(), Outcome::ToolFault)
		}
	};
	println!("{}", serde_json::to_string(&line)?);
	Ok(())
}

pub fn outcome(result: &Outcome) -> &'static str {
	match result {
		Outcome::Built { .. } => "built",
		Outcome::Refused { .. } => "refused",
		Outcome::TooLong => "too_long",
		Outcome::TooMuchMemory => "too_much_memory",
		Outcome::ToolFault | Outcome::Unknown => "tool_fault",
	}
}

fn phase_times(trace: &str, elapsed: Duration) -> [u64; 4] {
	let mut times = [0; 4];
	let mut end = elapsed.as_micros() as u64;
	for line in trace.lines().rev() {
		let Some((phase, time)) = line.split_once(' ') else { continue };
		let Ok(start) = time.parse::<u64>() else { continue };
		if let Ok(index) = phase.parse::<usize>()
			&& let Some(duration) = times.get_mut(index)
		{
			*duration = end.saturating_sub(start) / 1000;
		}
		end = start;
	}
	times
}

pub async fn measure() -> Result<()> {
	let mut failures = 0;
	for name in [
		"built-in/write-a-text",
		"supplier-invoice",
		"built-in/chrono-harness-engineering",
		"reviewed",
		"built-in/chrono-harness-engineering-v2",
	] {
		for repetition in 1..=5 {
			let Ok(request) = example(&format!("/examples/{name}")) else {
				println!("{name} {repetition} outcome=input_error");
				failures += 1;
				break;
			};
			// Keep phase boundaries even when the supervisor has to kill the judge.
			let mut timings = tempfile::tempfile_in("/tmp")?;
			let mut usage = Usage::default();
			let start = Instant::now();
			let result = supervise(&request, start, &mut usage, timings.try_clone()?.into()).await;
			let line = result_line(request.attempt_id, result);
			let elapsed = start.elapsed();
			timings.rewind()?;
			let mut trace = String::new();
			timings.take(128).read_to_string(&mut trace)?;
			let [source, proof, translation, examples] = phase_times(&trace, elapsed);
			let status = outcome(&line.result);
			let module = match line.result {
				Outcome::Built { record, .. } => record.version.build.map(|b| b.module_sha256),
				_ => None,
			};
			println!(
				"{name} {repetition} outcome={status} ms={} source_ms={source} proof_ms={proof} translation_ms={translation} examples_ms={examples} rss_bytes={} disk_bytes={} processes={} module_sha256={}",
				elapsed.as_millis(),
				usage.memory,
				usage.disk,
				usage.processes,
				module.as_deref().unwrap_or("-")
			);
			if module.is_none() {
				failures += 1;
				break;
			}
		}
	}
	if failures > 0 {
		return Err(format!("{failures} workflows failed").into());
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn phase_times_stop_at_completion_or_at_the_kill() {
		let trace = "0 0\n1 12000\n2 53000\n3 60000\nend 63000\n";
		assert_eq!(phase_times(trace, TIME), [12, 41, 7, 3]);
		assert_eq!(phase_times("0 0\n1 12000\n", Duration::from_millis(100)), [12, 88, 0, 0]);
	}

	#[test]
	fn timeout_tells_the_author_the_limit_and_what_to_simplify() {
		let line = serde_json::to_value(result_line("local".into(), Outcome::TooLong)).unwrap();
		assert_eq!(line["outcome"], "too_long");
		let message = line["message"].as_str().expect("timeout guidance");
		assert!(message.contains(&format!("{} seconds", TIME.as_secs())));
		assert!(message.contains("proof"));
		assert!(line.get("module").is_none());
	}

	#[test]
	fn report_limit_includes_the_ids_and_line_ending() {
		let report = |size| {
			let problem = guild_contract::contracts::Problem {
				file: "contract.rs".into(),
				line: 1,
				column: 1,
				text: "x".repeat(size),
			};
			result_line("a".repeat(128), Outcome::Refused { refusal: Refusal::Problems { problems: vec![problem] } })
		};
		let room = REPORT - serde_json::to_vec(&report(0)).unwrap().len() - 1;
		assert!(matches!(report(room).result, Outcome::Refused { .. }));
		assert!(matches!(report(room + 1).result, Outcome::ToolFault));
	}

	#[test]
	fn limits_include_the_boundary() {
		let mut usage = Usage { memory: MEMORY - 1, ..Usage::default() };
		assert!(limit(TIME - Duration::from_nanos(1), &usage).is_none());
		assert!(matches!(limit(TIME, &usage), Some(Outcome::TooLong)));
		usage.memory += 1;
		assert!(matches!(limit(Duration::ZERO, &usage), Some(Outcome::TooMuchMemory)));
		usage.memory = 0;
		usage.tasks = 64;
		assert!(matches!(limit(TIME, &usage), Some(Outcome::ToolFault)));
		usage.tasks = 0;
		usage.disk = DISK;
		assert!(matches!(limit(Duration::ZERO, &usage), Some(Outcome::ToolFault)));
	}
}
