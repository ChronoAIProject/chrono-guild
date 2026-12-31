#![cfg_attr(
	feature = "code",
	allow(clippy::result_large_err, reason = "Exercise the public error type with both mismatch entries")
)]

use program_engine::{Engine, Error, Export, Limits, Run};

const FOLD: &[u8] = include_bytes!("fixtures/fold.wasm");
const SHA256: &str = "a9c0047de4a044f844ebff66db6b6177ab3606d047703b5eb9741c250b16572c";
const START: u64 = 25;
const NEXT: u64 = 44;

fn words(values: &[u64]) -> Vec<u8> {
	values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

#[test]
fn sixty_successes() {
	let engine = Engine::new().unwrap();
	let limits = Limits::CONTRACT;
	const TOTAL: u64 = 2665;
	for _ in 0..5 {
		let module = engine.load(FOLD).unwrap();
		assert_eq!(module.sha256().map(|byte| format!("{byte:02x}")).concat(), SHA256);
		let start = engine.call(&module, Export::Start, &words(&[60]), limits).unwrap();
		assert_eq!(start.value, words(&[0, 1]));
		assert_eq!(start.steps, START);
		let mut total = start.steps;
		let mut count = u64::from_le_bytes(start.value[..8].try_into().unwrap());
		for i in 1..=60 {
			let run = engine.call(&module, Export::Next, &words(&[60, count, 1]), limits).unwrap();
			assert_eq!(run.value, words(&[i, if i < 60 { 1 } else { 2 }]));
			count = u64::from_le_bytes(run.value[..8].try_into().unwrap());
			total += run.steps;
			assert_eq!(run.steps, NEXT);
		}
		assert_eq!(total, TOTAL);
	}
	println!("sha256={SHA256} start={START} next={NEXT} fold={TOTAL} result=[60,2]");
}

#[test]
fn exact_fuel_is_enough_and_one_less_traps() {
	let engine = Engine::new().unwrap();
	let module = engine.load(FOLD).unwrap();
	for (export, input, value, steps) in
		[(Export::Start, words(&[60]), words(&[0, 1]), START), (Export::Next, words(&[60, 0, 1]), words(&[1, 1]), NEXT)]
	{
		let call = |fuel| engine.call(&module, export, &input, Limits { fuel, ..Limits::CONTRACT });
		assert_eq!(call(steps - 1), Err(Error::Steps));
		assert_eq!(call(steps), Ok(Run { value, steps }));
	}
}

#[test]
fn history_checks_the_returned_words_across_engine_releases() {
	let engine = Engine::new().unwrap();
	let module = engine.load(FOLD).unwrap();
	let limits = Limits { fuel: u64::MAX, ..Limits::CONTRACT };
	let id = engine.contract_id(&module, limits);
	assert_eq!(id.module_sha256, module.sha256());
	assert_eq!(id.limits, Limits::CONTRACT);
	assert_eq!(id.engine, Engine::new().unwrap().identity());
	assert_eq!(id.engine.abi, "wasm32-le64-v1");
	assert_eq!(id.engine.profile, "contract-v1");
	assert!(id.engine.runtime.contains("wasmi v2.0.6"));
	let run = engine.call(&module, Export::Next, &words(&[60, 0, 1]), limits).unwrap();
	let recorded = Run { value: words(&[1, 1]), steps: NEXT };
	assert!(run.agrees_with(&id, &recorded, &id));

	let mut original = id.clone();
	original.engine.release = "previous".into();
	assert!(run.agrees_with(&id, &recorded, &original));
	let repriced = Run { steps: NEXT + 1, ..recorded.clone() };
	assert!(!run.agrees_with(&id, &repriced, &original));
	original.engine.metering = "previous".into();
	assert!(run.agrees_with(&id, &repriced, &original));
	for changed in [[2, 1], [1, 2]] {
		assert!(!run.agrees_with(&id, &Run { value: words(&changed), ..repriced.clone() }, &original));
	}

	let mut wrong_module = original.clone();
	wrong_module.module_sha256[0] ^= 1;
	assert!(!run.agrees_with(&id, &recorded, &wrong_module));
	let mut wrong_abi = original.clone();
	wrong_abi.engine.abi = "different".into();
	assert!(!run.agrees_with(&id, &recorded, &wrong_abi));

	original.limits.fuel = NEXT;
	assert!(run.agrees_with(&id, &recorded, &original));
	assert!(!run.agrees_with(&id, &repriced, &original));
	assert!(!repriced.agrees_with(&id, &recorded, &original));
}
