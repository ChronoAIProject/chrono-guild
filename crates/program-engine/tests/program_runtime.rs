use std::{sync::Barrier, thread};

use program_engine::{Engine, Error, Export, Limits, Run};

const POLICY: Limits = Limits::CONTRACT;

fn wasm(source: &str) -> Vec<u8> {
	wat::parse_str(source).unwrap()
}

fn contract(declarations: &str, input: &str, start: &str) -> String {
	with_memory("1", declarations, input, start)
}

fn with_memory(memory: &str, declarations: &str, input: &str, start: &str) -> String {
	format!(
		r#"(module
        (memory (export "memory") {memory})
        {declarations}
        (func (export "input") (result i32) {input})
        (func (export "start") (param i32) (result i64) {start})
        (func (export "next") (param i32) (result i64) unreachable))"#
	)
}

fn invoke(declarations: &str, input: &str, start: &str, bytes: &[u8], limits: Limits) -> Result<Run<Vec<u8>>, Error> {
	let engine = Engine::new()?;
	let m = engine.load(&wasm(&contract(declarations, input, start)))?;
	engine.call(&m, Export::Start, bytes, limits)
}

#[test]
fn all_import_kinds_are_refused_by_namespace_and_name() {
	let engine = Engine::new().unwrap();
	for kind in ["func", "global i32", "table 1 funcref", "memory 1", "tag"] {
		let binary = wasm(&format!(r#"(module (import "space" "field" ({kind})))"#));
		let error = engine.load(&binary).unwrap_err();
		assert_eq!(error, Error::Import("space".into(), "field".into()));
		for formatted in [error.to_string(), format!("{error:?}")] {
			assert!(!formatted.contains("space") && !formatted.contains("field"));
		}
	}
}

#[test]
fn load_validates_unused_bodies_and_rejects_automatic_start() {
	let engine = Engine::new().unwrap();
	assert_eq!(engine.load(b"\0asm\x02\0\0\0").unwrap_err(), Error::Version);
	let module = |extra: &str| wasm(&contract(extra, "i32.const 0", "i64.const 0"));
	for invalid in [
		&b"invalid"[..],
		b"(module)",
		&module("(func (result i64) i32.const 0)"),
		&module(&format!("(func {})", "(param i32)".repeat(33))),
	] {
		assert_eq!(engine.load(invalid).unwrap_err(), Error::InvalidModule);
	}
	assert_eq!(engine.load(&module("(func $init unreachable) (start $init)")).unwrap_err(), Error::BadAbi);
}

#[test]
fn only_the_four_typed_exports_are_accepted() {
	let engine = Engine::new().unwrap();
	let valid = contract("", "i32.const 0", "i64.const 0");
	engine.load(&wasm(&valid)).unwrap();
	for (from, to) in [
		(r#"(export "memory")"#, r#"(export "buffer")"#),
		(r#"(memory (export "memory") 1)"#, r#"(global (export "memory") i32 (i32.const 0))"#),
		("input", "buffer"),
		("(result i32) i32.const 0", "(param i32) (result i32) i32.const 0"),
		("(result i32) i32.const 0", "(result i64) i64.const 0"),
		("start", "init"),
		("(param i32) (result i64) i64.const 0", "(param i64) (result i64) i64.const 0"),
		("(param i32) (result i64) i64.const 0", "(param i32) (result i32) i32.const 0"),
		(r#"(export "next")"#, ""),
		("(result i64) unreachable", "(result i32) unreachable"),
		("(module", r#"(module (func (export "extra"))"#),
	] {
		let bad = valid.replacen(from, to, 1);
		assert_eq!(engine.load(&wasm(&bad)).unwrap_err(), Error::BadAbi, "{bad}");
	}
}

#[test]
fn cap_memory_and_tables_before_allocating() {
	let engine = Engine::new().unwrap();
	for (memory, extra, error) in [
		("257", "", Error::Memory),
		("1", "(memory 1)", Error::Memory),
		("1", "(table 4097 funcref)", Error::Memory),
		("1", "(table 1 funcref) (table 1 funcref)", Error::Memory),
		("i64 1", "", Error::BadAbi),
		("1 1 shared", "", Error::BadAbi),
	] {
		let bad = with_memory(memory, extra, "i32.const 0", "i64.const 0");
		assert_eq!(engine.load(&wasm(&bad)).unwrap_err(), error);
	}
	let small = Limits { memory: 65535, ..POLICY };
	assert_eq!(invoke("", "i32.const 0", "i64.const 0", &[], small), Err(Error::Memory));
}

#[test]
fn growth_past_policy_or_declared_limits_traps_even_if_ignored() {
	for (decl, grow) in [
		("", "i32.const 256 memory.grow drop"),
		("(table 4096 funcref)", "ref.null func i32.const 1 table.grow drop"),
		("(table 1 1 funcref)", "ref.null func i32.const 1 table.grow drop"),
	] {
		assert_eq!(invoke(decl, "i32.const 0", &format!("{grow} i64.const 0"), &[], POLICY), Err(Error::Memory));
	}
	let small = Limits { memory: 65536, ..POLICY };
	assert_eq!(invoke("", "i32.const 1 memory.grow", "i64.const 0", &[], small), Err(Error::Memory));
	let growth = "i32.const 1 memory.grow drop i64.const 0x800010000";
	assert_eq!(invoke("", "i32.const 0", growth, &[], POLICY).unwrap().value, [0; 8]);
}

#[test]
fn both_sides_check_word_alignment_overflow_and_memory_bounds() {
	let call = |address, length, output, size| {
		let packed = (length as u64) << 32 | output as u64;
		invoke("", &format!("i32.const {address}"), &format!("i64.const {packed}"), &vec![0; size], POLICY)
	};
	for (address, length, output, size) in [
		(1u32, 8u32, 0u32, 8),
		(0, 8, 0, 7),
		(65536, 8, 0, 8),
		(u32::MAX - 7, 8, 0, 8),
		(0, 7, 0, 8),
		(0, 8, 1, 8),
		(0, 8, 65536, 8),
		(0, 8, u32::MAX - 7, 8),
		(0, 0, 65544, 0),
	] {
		assert_eq!(call(address, length, output, size), Err(Error::BadAbi));
	}
	assert_eq!(call(65528, 8, 65528, 8).unwrap().value, [0; 8]);
	assert!(call(65536, 0, 65536, 0).unwrap().value.is_empty());
	assert_eq!(call(0, u32::MAX, 0, 8), Err(Error::OutputSize));
}

#[test]
fn byte_limits_apply_before_copying_or_running_the_guest() {
	let engine = Engine::new().unwrap();
	assert_eq!(engine.load(&vec![0; POLICY.program as usize + 1]).unwrap_err(), Error::ProgramSize);
	let binary = wasm(&contract("", "unreachable", "unreachable"));
	let m = engine.load(&binary).unwrap();
	let small = Limits { program: binary.len() as u64 - 1, ..POLICY };
	assert_eq!(engine.call(&m, Export::Start, &[], small), Err(Error::ProgramSize));
	let small = Limits { input: 7, ..POLICY };
	assert_eq!(engine.call(&m, Export::Start, &[0; 8], small), Err(Error::InputSize));
	assert_eq!(engine.call(&m, Export::Start, &vec![0; POLICY.input as usize + 1], POLICY), Err(Error::InputSize));
	assert_eq!(engine.call(&m, Export::Start, &[], POLICY), Err(Error::Trap));

	let echo = "local.get 0 i64.extend_i32_u i64.const 32 i64.shl";
	let bytes = (0..=255).cycle().take(POLICY.input as usize).collect::<Vec<u8>>();
	assert_eq!(invoke("", "i32.const 0", echo, &bytes, POLICY).unwrap().value, bytes);
	let small = Limits { output: 7, ..POLICY };
	assert_eq!(invoke("", "i32.const 0", echo, &[0; 8], small), Err(Error::OutputSize));
}

#[test]
fn callers_can_only_reduce_the_policy() {
	let large = Limits {
		fuel: u64::MAX,
		memory: u64::MAX,
		program: u64::MAX,
		input: u64::MAX,
		answer: u64::MAX,
		output: u64::MAX,
		depth: u32::MAX,
		#[cfg(feature = "code")]
		log_lines: u32::MAX,
		#[cfg(feature = "code")]
		log_bytes: u64::MAX,
	};
	assert_eq!(large.contract(), POLICY);
	assert_eq!(
		POLICY,
		Limits {
			fuel: 250_000_000,
			memory: 16 << 20,
			program: 1 << 20,
			input: 65536,
			answer: 65536,
			output: 65536,
			depth: 1024,
			#[cfg(feature = "code")]
			log_lines: 0,
			#[cfg(feature = "code")]
			log_bytes: 0,
		}
	);
}

#[test]
fn floating_point_arithmetic_has_one_nan_representation() {
	let calculate = "i32.const 0 i32.const 0 f64.load f64.sqrt f64.store i64.const 0x800000000";
	let result = invoke("", "i32.const 0", calculate, &(-1.0f64).to_le_bytes(), POLICY).unwrap();
	assert_eq!(result.value, 0x7ff8_0000_0000_0000u64.to_le_bytes());
}

#[test]
fn meter_the_input_function_locals_and_bulk_operations() {
	let small = Limits { fuel: 100, ..POLICY };
	assert_eq!(invoke("", "(loop br 0) unreachable", "i64.const 0", &[], small), Err(Error::Steps));
	let fill = "i32.const 0 i32.const 0 i32.const 65536 memory.fill i64.const 0";
	assert_eq!(invoke("", "i32.const 0", fill, &[], small), Err(Error::Steps));
	let locals = format!("(local {}) i64.const 0", "i64 ".repeat(1024));
	assert_eq!(invoke("", "i32.const 0", &locals, &[], small), Err(Error::Steps));
	assert_eq!(invoke("", "i32.const 0", "unreachable", &[], POLICY), Err(Error::Trap));
}

#[test]
fn recursion_and_value_stack_are_bounded_independently() {
	let recursive = "(func $down (param i32) local.get 0 if local.get 0 i32.const 1 i32.sub call $down end)";
	let descend = |n, depth| {
		invoke(
			recursive,
			"i32.const 0",
			&format!("i32.const {n} call $down i64.const 0"),
			&[],
			Limits { depth, ..POLICY },
		)
	};
	for depth in [3, 1024] {
		descend(depth - 2, depth).unwrap();
		assert_eq!(descend(depth - 1, depth), Err(Error::Depth));
	}
	let wide = recursive.replace("(param i32)", &format!("(param i32) (local {})", "i64 ".repeat(1024)));
	assert_eq!(invoke(&wide, "i32.const 0", "i32.const 300 call $down i64.const 0", &[], POLICY), Err(Error::Depth));
}

#[test]
fn concurrent_calls_get_fresh_memory_globals_and_fuel() {
	let engine = Engine::new().unwrap();
	let barrier = Barrier::new(8);
	let binary = wasm(&contract(
		"(global $g (mut i64) (i64.const 0))",
		"i32.const 0",
		"i32.const 8 i32.const 8 i64.load global.get $g i64.add i32.const 0 i64.load i64.add i64.store
        i64.const 1 global.set $g i64.const 0x800000008",
	));
	thread::scope(|scope| {
		for i in 1..=8u64 {
			let (engine, barrier, binary) = (&engine, &barrier, &binary);
			scope.spawn(move || {
				barrier.wait();
				let module = engine.load(binary).unwrap();
				let input = i.to_le_bytes();
				for _ in 0..10 {
					let run = engine.call(&module, Export::Start, &input, POLICY).unwrap();
					assert_eq!(run.value, input);
					let short = Limits { fuel: run.steps - 1, ..POLICY };
					assert_eq!(engine.call(&module, Export::Start, &input, short), Err(Error::Steps));
				}
			});
		}
	});
}

#[test]
fn cancelled_tasks_hold_their_worker_until_the_closure_exits() {
	use program_engine::{BlockingPool, PoolError};
	use std::{
		sync::mpsc,
		task::{Context, Waker},
	};

	let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
	runtime.block_on(async {
		let pool = BlockingPool::new(1, 1).unwrap();
		let (start, started) = tokio::sync::oneshot::channel();
		let (release, finish) = mpsc::channel();
		let mut dispatched = Box::pin(pool.run(move || {
			start.send(()).unwrap();
			finish.recv().unwrap()
		}));
		let mut cx = Context::from_waker(Waker::noop());
		assert!(dispatched.as_mut().poll(&mut cx).is_pending());
		started.await.unwrap();
		drop(dispatched);

		let mut waiting = Box::pin(pool.run(|| 2));
		assert!(waiting.as_mut().poll(&mut cx).is_pending());
		assert_eq!(pool.run(|| 3).await, Err(PoolError::Busy));
		drop(waiting);
		let mut replacement = Box::pin(pool.run(|| 4));
		assert!(replacement.as_mut().poll(&mut cx).is_pending());
		release.send(()).unwrap();
		assert_eq!(replacement.await, Ok(4));
	});
}

#[test]
fn traps_do_not_affect_another_call() {
	let engine = Engine::new().unwrap();
	let looping = engine.load(&wasm(&contract("", "i32.const 0", "(loop br 0) unreachable"))).unwrap();
	let growing =
		engine.load(&wasm(&contract("", "i32.const 0", "i32.const 256 memory.grow drop i64.const 0"))).unwrap();
	let good = engine.load(include_bytes!("fixtures/fold.wasm")).unwrap();
	let start = Barrier::new(3);
	thread::scope(|scope| {
		let steps = scope.spawn(|| {
			start.wait();
			engine.call(&looping, Export::Start, &[], Limits { fuel: 100_000, ..POLICY })
		});
		let memory = scope.spawn(|| {
			start.wait();
			engine.call(&growing, Export::Start, &[], POLICY)
		});
		start.wait();
		let result = engine.call(&good, Export::Start, &60u64.to_le_bytes(), POLICY).unwrap();
		assert_eq!(result.value, [0u64.to_le_bytes(), 1u64.to_le_bytes()].concat());
		assert_eq!(steps.join().unwrap(), Err(Error::Steps));
		assert_eq!(memory.join().unwrap(), Err(Error::Memory));
	});
}

// Run the full budget only in the optimized fixture jobs.
#[cfg(not(debug_assertions))]
#[test]
fn exhausted_at_the_contract_ceiling() {
	let engine = Engine::new().unwrap();
	let bytes = vec![0; POLICY.input as usize];
	for (name, body) in
		[("branch", ""), ("call", "call $noop"), ("fill", "i32.const 0 i32.const 1 i32.const 65536 memory.fill")]
	{
		let source = with_memory(
			"256",
			"(table 4096 funcref) (func $noop)",
			"i32.const 0",
			&format!("(loop {body} br 0) unreachable"),
		);
		let m = engine.load(&wasm(&source)).unwrap();
		let start = std::time::Instant::now();
		assert_eq!(engine.call(&m, Export::Start, &bytes, POLICY), Err(Error::Steps));
		println!("{name} stopped at the fuel limit in {:?}", start.elapsed());
	}
}

fn load_extra(extra: &str) -> Result<(), Error> {
	Engine::new()?.load(&wasm(&contract(extra, "i32.const 0", "i64.const 0"))).map(drop)
}

#[test]
fn reject_multiple_results_and_loop_parameters() {
	for extra in [
		"(func (result i32 i32) i32.const 0 i32.const 0)",
		"(func (block (result i32 i32) i32.const 0 i32.const 0) drop drop)",
		"(func i32.const 0 (loop (param i32) drop))",
	] {
		assert_eq!(load_extra(extra), Err(Error::InvalidModule), "{extra}");
	}
}

#[test]
fn local_groups_share_one_function_limit() {
	let locals = |n| format!("(func (local {}) (local f64))", "i32 ".repeat(n));
	load_extra(&locals(1023)).unwrap();
	assert_eq!(load_extra(&locals(1024)), Err(Error::InvalidModule));
}

#[test]
fn all_functions_share_the_module_local_limit() {
	let functions = format!("(func (local {}))", "i64 ".repeat(1000)).repeat(100);
	load_extra(&functions).unwrap();
	assert_eq!(load_extra(&(functions + "(func (local i32))")), Err(Error::InvalidModule));
}

#[test]
fn types_are_bounded_before_translation() {
	// The contract declares two more signatures.
	let types = "(type (func))".repeat(998);
	load_extra(&types).unwrap();
	assert_eq!(load_extra(&(types + "(type (func))")), Err(Error::InvalidModule));
}

#[test]
fn active_passive_and_declared_elements_share_one_limit() {
	let segments = format!(
		"(table 1 funcref) (elem (i32.const 0) func 0) (elem func {}) (elem declare funcref (ref.null func))",
		"0 ".repeat(4094)
	);
	load_extra(&segments).unwrap();
	assert_eq!(load_extra(&(segments + "(elem funcref (ref.null func))")), Err(Error::InvalidModule));
}

#[test]
fn running_out_of_fuel_during_growth_is_a_step_limit() {
	let memory = "i32.const 1 memory.grow drop i64.const 0";
	assert!(invoke("", "i32.const 0", memory, &[], POLICY).unwrap().steps > 500);
	assert_eq!(invoke("", "i32.const 0", memory, &[], Limits { fuel: 500, ..POLICY }), Err(Error::Steps));
}

#[test]
fn running_out_of_fuel_during_table_growth_is_a_step_limit() {
	let table = "(table 0 funcref)";
	let grow = "ref.null func i32.const 4096 table.grow drop i64.const 0";
	assert!(invoke(table, "i32.const 0", grow, &[], POLICY).unwrap().steps > 100);
	assert_eq!(invoke(table, "i32.const 0", grow, &[], Limits { fuel: 100, ..POLICY }), Err(Error::Steps));
}

#[test]
fn import_names_end_on_a_character_boundary() {
	let space = "x".repeat(99);
	let name = "💡".repeat(25);
	let source = format!(r#"(module (import "{space}é" "{name}more" (func)))"#);
	let err = Engine::new().unwrap().load(&wasm(&source)).unwrap_err();
	assert_eq!(err, Error::Import(space, name));
}

#[test]
fn validation_precedes_the_export_check() {
	let bad_body = wasm("(module (func (result i64) i32.const 0))");
	let engine = Engine::new().unwrap();
	assert_eq!(engine.load(&bad_body).unwrap_err(), Error::InvalidModule);
	assert_eq!(engine.load(&wasm("(module (func))")).unwrap_err(), Error::BadAbi);
}

#[test]
fn simd_is_refused_even_if_a_dependency_compiles_support_for_it() {
	assert_eq!(load_extra("(func (local v128))"), Err(Error::InvalidModule));
}

#[test]
fn memory64_is_refused_even_if_a_dependency_compiles_support_for_it() {
	let source = with_memory("i64 1", "", "i32.const 0", "i64.const 0");
	assert_eq!(Engine::new().unwrap().load(&wasm(&source)).unwrap_err(), Error::BadAbi);
}

#[test]
fn growth_outside_the_wasm32_address_range_returns_minus_one() {
	for (extra, op) in
		[("", "i32.const 65536 memory.grow"), ("(table 1 funcref)", "ref.null func i32.const -1 table.grow")]
	{
		let body = format!("i32.const 0 {op} i64.extend_i32_s i64.store i64.const 0x800000000");
		assert_eq!(invoke(extra, "i32.const 0", &body, &[], POLICY).unwrap().value, (-1i64).to_le_bytes());
	}
}

#[test]
fn runtime_identity_tracks_only_execution_dependencies() {
	let id = Engine::new().unwrap().identity();
	let names: Vec<_> = id.runtime.lines().map(|line| line.split_whitespace().next().unwrap()).collect();
	assert_eq!(names, ["wasmi", "wasmi_collections", "wasmi_core", "wasmi_ir", "wasmparser"]);
}
