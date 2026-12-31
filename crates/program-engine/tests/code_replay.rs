#![cfg_attr(
	feature = "code",
	allow(clippy::result_large_err, reason = "Exercise the public error type with both mismatch entries")
)]

use program_engine::{
	Engine,
	Entry::{self, Answer, Ask},
	Error, Json, Language, Limits,
	Outcome::{self, Done, Waiting},
	Program, Request, Run, parse_json,
};
use serde_json::json;
use std::sync::LazyLock;

const REVERSE: &str = "Promise.all(['a','b'].map(async k=>request(k,await request(k,0))))";
static ENGINE: LazyLock<Engine> = LazyLock::new(|| Engine::new().unwrap());

fn js(source: &str) -> Program {
	Program { language: Language::Js, source: source.into(), prelude: String::new() }
}
fn ts(source: &str) -> Program {
	Program { language: Language::Ts, ..js(source) }
}

fn replay(p: &Program, history: &[Entry]) -> Result<Run<Outcome>, Error> {
	ENGINE.replay(p, &Json::Null, history, Limits::CODE)
}
fn run(source: &str) -> Result<Run<Outcome>, Error> {
	replay(&js(source), &[])
}

fn req(n: u32, name: &str, args: Json) -> Request {
	Request { n, name: name.into(), args }
}
fn ask(n: u32, name: &str, args: Json) -> Entry {
	Ask(req(n, name, args))
}
fn ok(n: u32, v: i32) -> Entry {
	Answer(n, Ok(json!(v)))
}

fn history() -> Vec<Entry> {
	vec![
		ask(1, "a", json!(0)),
		ask(2, "b", json!(0)),
		ok(2, 20),
		ask(3, "b", json!(20)),
		ok(1, 10),
		ask(4, "a", json!(10)),
		ok(3, 30),
		ok(4, 40),
	]
}

#[test]
fn reversed_answers_and_each_prefix() {
	let recorded = history();
	let p = js(REVERSE);
	for (length, expected) in [
		(0, vec![req(1, "a", json!(0)), req(2, "b", json!(0))]),
		(1, vec![req(2, "b", json!(0))]),
		(2, vec![]),
		(3, vec![req(3, "b", json!(20))]),
		(4, vec![]),
		(5, vec![req(4, "a", json!(10))]),
		(6, vec![]),
		(7, vec![]),
	] {
		assert_eq!(replay(&p, &recorded[..length]).unwrap().value, Waiting(expected));
	}
	assert_eq!(replay(&p, &recorded).unwrap().value, Done(json!([40, 30])));
}

#[test]
fn divergence_reports_the_first_difference_including_premature_answers() {
	for replacement in [ask(3, "a", json!(20)), ask(2, "b", json!(20)), ask(3, "b", json!(21)), ok(1, 10)] {
		let mut h = history();
		let actual = h[3].clone();
		h[3] = replacement.clone();
		h[4] = ok(999, 0);
		assert_eq!(
			replay(&js(REVERSE), &h).unwrap_err(),
			Error::Mismatch { entry: 4, recorded: Some(replacement), actual: Some(actual) }
		);
	}
	for (length, extra) in
		[(4, ok(2, 20)), (2, ok(0, 1)), (2, ok(u32::MAX, 0)), (8, ok(4, 40)), (8, ask(5, "x", json!({})))]
	{
		let mut h = history();
		h.truncate(length);
		h.push(extra.clone());
		assert_eq!(
			replay(&js(REVERSE), &h).unwrap_err(),
			Error::Mismatch { entry: length + 1, recorded: Some(extra), actual: None }
		);
	}
}

#[test]
fn rejections_settle_promises_and_jobs_drain_between_answers() {
	let p = js("request('a',0).catch(e=>e.value).then(x=>x+1).then(x=>request('b',x))");
	let h = [ask(1, "a", json!(0)), Answer(1, Err(json!({"value":7}))), ask(2, "b", json!(8)), ok(2, 9)];
	assert_eq!(replay(&p, &h).unwrap().value, Done(json!(9)));
	assert_eq!(replay(&p, &h[..2]).unwrap().value, Waiting(vec![req(2, "b", json!(8))]));
	assert_eq!(
		run("const p = Promise.reject(1); await Promise.resolve(); p.catch(x=>x)").unwrap().value,
		Done(json!(1))
	);
	assert!(matches!(run("Promise.reject('rejected'); 1"),Err(Error::Program {message,..}) if message=="rejected"));
	assert!(matches!(replay(&js("request('a',0)"), &h[..2]), Err(Error::Program { .. })));
	assert_eq!(run("new Promise(()=>{})").unwrap_err(), Error::Stalled);
	assert_eq!(run("request('a',0); 1").unwrap_err(), Error::Stalled);
}

#[test]
fn match_canonical_data_and_keep_ecmascript_order() {
	let h = [ask(1, "x", json!({"b":0,"a":{"z":0.0000001,"n":1.0}})), ok(1, 2)];
	let p = js("const a={a:{n:1,z:1e-7},b:-0}; const promise=request('x',a); a.b=2; await promise");
	assert_eq!(replay(&p, &h).unwrap().value, Done(json!(2)));
	let out = run("({b:1,9:2,3:3,a:4})").unwrap();
	let Done(value) = out.value else { panic!() };
	assert_eq!(value.as_object().unwrap().keys().collect::<Vec<_>>(), ["3", "9", "b", "a"]);
	assert_eq!(
		run("const x=new Map([['k',2]]); const y=new Set([3,3]); [x.get('k'),...y,Number.isNaN(0/0)]").unwrap().value,
		Done(json!([2, 3, true]))
	);
}

#[test]
fn refuse_non_json_and_duplicate_keys_at_both_boundaries() {
	for raw in [r#"{"x":1,"\u0078":2}"#, r#"[{"a":0,"a":0}]"#, "1e999", "-9007199254740992", "null true", r#""\ud800""#]
	{
		assert_eq!(parse_json(raw.as_bytes()).unwrap_err(), Error::InvalidJson);
	}
	for source in [
		"NaN",
		"Infinity",
		"9007199254740992",
		"1n",
		"[undefined]",
		"[Symbol()]",
		"[()=>0]",
		"Array(3)",
		"let x={}; x.x=x; x",
		"({get x(){return 1}})",
		r#""\ud800""#,
		"new Map()",
		"request('x',-Infinity)",
		r#"JSON.parse('{"a":1,"a":2}')"#,
		"JSON.parse('1e999'); 0",
		"JSON.parse('9007199254740992'); 1",
	] {
		assert_eq!(run(source).unwrap_err(), Error::InvalidJson);
	}
	let bad = json!(u64::MAX);
	assert_eq!(ENGINE.replay(&js("1"), &bad, &[], Limits::CODE).unwrap_err(), Error::InvalidJson);
	assert_eq!(replay(&js("1"), &[Answer(1, Err(bad))]).unwrap_err(), Error::InvalidJson);
	assert_eq!(run("void 0").unwrap().value, Done(Json::Null));
}

#[test]
fn only_the_selected_tool_names_cross_as_data() {
	let source = r#"return await tools["x');throw 1;//"]({frozen:Object.isFrozen(input.names)})"#;
	let (p, input) = Program::with_tools(Language::Js, source, &["absent", "x');throw 1;//"]).unwrap();
	assert_eq!(input, json!({"names":["x');throw 1;//"]}));
	let (other, _) = Program::with_tools(Language::Js, "tools.read({})", &["read"]).unwrap();
	assert_eq!(p.prelude, other.prelude);
	let out = ENGINE.replay(&p, &input, &[], Limits::CODE).unwrap();
	assert_eq!(out.value, Waiting(vec![req(1, "x');throw 1;//", json!({"frozen":true}))]));
}

#[test]
fn restricted_realm() {
	let checks = r#"
		const names=["Date","performance","setTimeout","clearTimeout","setInterval","queueMicrotask",
		  "Intl","WeakMap","WeakSet","WeakRef","FinalizationRegistry","SharedArrayBuffer","Atomics",
		  "eval","Function","WebAssembly","Float16Array","Float32Array","Float64Array","DataView",
		  "fetch","console","process","require"];
		const methods=[Math.random, String.prototype.localeCompare, String.prototype.toLocaleLowerCase,
		  String.prototype.toLocaleUpperCase, Object.prototype.toLocaleString, [].toLocaleString,
		  (0).toLocaleString, (1n).toLocaleString, new Uint8Array().toLocaleString,
		  (()=>{}).constructor,(async()=>{}).constructor,(function*(){}).constructor,
		  (async function*(){}).constructor,request.constructor,({}).constructor.constructor];
		names.every(n=>!(n in globalThis)) && methods.every(f=>f===undefined);
	"#;
	assert_eq!(run(checks).unwrap().value, Done(json!(true)));
	for (source, kind) in [
		("Date()", "ReferenceError"),
		("eval('1')", "ReferenceError"),
		("Math.random()", "TypeError"),
		("(()=>{}).constructor('')", "TypeError"),
		("import('m')", "SyntaxError"),
		("import x from 'm'", "SyntaxError"),
	] {
		assert!(matches!(run(source),Err(Error::Program{message,..}) if message.starts_with(kind)));
	}
}

#[test]
fn positions_and_messages_are_in_the_original_source() {
	let e = run("(async()=>{throw Error('bad')})()").unwrap_err();
	assert_eq!(e, Error::Program { message: "Error: bad".into(), line: 1, column: 12 });
	for p in [js("1;\r\nconst a = '😀'; missing()"), ts("1;\nconst a: '😀' = '😀'; missing()")] {
		let prefix = p.source.split_once("missing").unwrap().0.lines().last().unwrap();
		let want = prefix.encode_utf16().count() as u32 + 1;
		assert!(
			matches!(replay(&p,&[]),Err(Error::Program{message,line:2,column}) if column==want && message.starts_with("ReferenceError"))
		);
	}
	assert!(matches!(run("throw 'a'.repeat(499)+'😀'"),Err(Error::Program{message,..}) if message=="a".repeat(499)));
	assert!(matches!(run("1;\nPromise.reject('bad')"), Err(Error::Program { line: 2, column: 15, .. })));
	assert!(matches!(run("1;\nJSON.parse('oops')"), Err(Error::Program { line: 2, .. })));
	assert!(matches!(run("throw 'a'.repeat(501)"),Err(Error::Program{message,..}) if message.len()==500));
	assert!(
		matches!(run("1;\n1 +"),Err(Error::Program{message,line:2,column:4}) if message.starts_with("SyntaxError"))
	);
	let mut p = js("boom()");
	p.prelude = "1;\nfunction boom(){throw 'prelude'}".into();
	assert_eq!(replay(&p, &[]).unwrap_err(), Error::Prelude { message: "prelude".into(), line: 2, column: 17 });
	p.prelude = "1;\n2;\n3;".into();
	assert!(matches!(replay(&p, &[]), Err(Error::Program { line: 1, column: 1, .. })));
}

#[test]
fn erase_types_without_loading_modules() {
	let p = ts("interface A { import: number } const o: A = {import: 4}; o.import");
	assert_eq!(replay(&p, &[]).unwrap().value, Done(json!(4)));
	assert_eq!(
		replay(&ts("const n: number = await request('a',0); return n+1"), &[ask(1, "a", json!(0)), ok(1, 4)])
			.unwrap()
			.value,
		Done(json!(5))
	);
	for source in ["enum X { A, B }; X.A", "import type {X} from 'm'; 1", "type X = import('m').X; 1", "import('m')"] {
		assert_eq!(replay(&ts(source), &[]).unwrap_err(), Error::UnsupportedSyntax);
	}
	let p = ts("const x='😀'; const y: = 2");
	assert!(matches!(replay(&p, &[]), Err(Error::Program { line: 1, column: 24, .. })));
}

#[test]
fn redaction_and_separate_identities() {
	let p = Program { prelude: "const x='private';".into(), ..js("throw 'private'") };
	let err = replay(&p, &[]).unwrap_err();
	let entry = ask(1, "private", json!("private"));
	let result = Waiting(vec![req(1, "private", json!("private"))]);
	let mismatch = Error::Mismatch { entry: 1, recorded: Some(entry.clone()), actual: None };
	let id = ENGINE.code_id(&p, Limits::CODE);
	let text = format!("{id:?}{p:?}{err:?}{err}{entry:?}{result:?}{mismatch}{mismatch:?}");
	assert!(!text.contains("private"));
	assert_eq!(id.stripper_sha256, None);
	let other = ENGINE.code_id(&ts(&p.source), Limits::CODE);
	assert!(other.stripper_sha256.is_some());
	assert_eq!(id.source_sha256, other.source_sha256);
	assert_ne!(id.prelude_sha256, other.prelude_sha256);
	assert_ne!(id.engine, other.engine);
	let contract = ENGINE.identity();
	assert_eq!(contract.runtime, include_str!("../src/runtime.txt"));
	assert!(!contract.runtime.contains("quickjs"));
	assert!(id.engine.runtime.starts_with(&contract.runtime));
	let names: Vec<_> = id
		.engine
		.runtime
		.lines()
		.skip(contract.runtime.lines().count())
		.map(|line| line.split_whitespace().next().unwrap())
		.collect();
	assert_eq!(names, ["indexmap", "ryu-js", "serde_json", "quickjs", "realm"]);
	let r = run("3").unwrap();
	let changed = Run { steps: r.steps + 1, ..r.clone() };
	assert!(r.agrees_with(&id.engine, &r, &id.engine));
	assert!(!r.agrees_with(&id.engine, &changed, &id.engine));
	let mut previous = id.engine.clone();
	previous.release = "previous".into();
	assert!(r.agrees_with(&id.engine, &changed, &previous));
	assert!(r.agrees_with(&id.engine, &changed, &other.engine));
	assert!(!r.agrees_with(&id.engine, &run("4").unwrap(), &other.engine));
}

const SEQUENTIAL: &str = "let total=0; for(let i=0;i<input;i++) total+=await request('x',i); total";

fn sequential(count: u32) -> Vec<Entry> {
	(1..=count).flat_map(|n| [ask(n, "x", json!(n - 1)), ok(n, 1)]).collect()
}

#[test]
fn code_policy_can_only_be_lowered() {
	let max = Limits::CODE;
	assert_eq!(
		max,
		Limits {
			fuel: 250_000_000,
			memory: 64 << 20,
			program: 32768,
			input: 65536,
			answer: 1 << 20,
			output: 262144,
			depth: 1024
		}
	);
	assert_eq!(
		Limits {
			fuel: u64::MAX,
			memory: u64::MAX,
			program: u64::MAX,
			input: u64::MAX,
			answer: u64::MAX,
			output: u64::MAX,
			depth: u32::MAX
		}
		.code(),
		max
	);
	for (limits, error) in [
		(Limits { fuel: 1, ..max }, Error::Steps),
		(Limits { depth: 1, ..max }, Error::Depth),
		(Limits { memory: 65536, ..max }, Error::Memory),
		(Limits { input: 3, ..max }, Error::InputSize),
		(Limits { program: 0, ..max }, Error::ProgramSize),
		(Limits { output: 1, ..max }, Error::OutputSize),
	] {
		assert_eq!(ENGINE.replay(&js("10"), &Json::Null, &[], limits).unwrap_err(), error);
	}
	let mut p = js("1");
	p.prelude = " ".repeat(64 * 1024 + 1);
	assert_eq!(replay(&p, &[]).unwrap_err(), Error::ProgramSize);
	p.prelude = "for(;;){}".into();
	assert_eq!(replay(&p, &[]).unwrap_err(), Error::Steps);
	assert_eq!(run(&" ".repeat(max.program as usize + 1)).unwrap_err(), Error::ProgramSize);
	assert_eq!(run(&" ".repeat(max.program as usize)).unwrap().value, Done(Json::Null));
	assert_eq!(ENGINE.replay(&js("1"), &json!("x".repeat(65535)), &[], max).unwrap_err(), Error::InputSize);
	assert_eq!(run("'x'.repeat(262143)").unwrap_err(), Error::OutputSize);
	assert_eq!(run("'x'.repeat(262142)").unwrap().value, Done(json!("x".repeat(262142))));
	assert_eq!(run("request('x','a'.repeat(65535))").unwrap_err(), Error::OutputSize);
	assert_eq!(replay(&js("1"), &vec![ok(1, 1); 1025]).unwrap_err(), Error::InputSize);
	assert_eq!(ENGINE.replay(&js(SEQUENTIAL), &json!(51), &sequential(50), max).unwrap_err(), Error::RequestLimit);
}

#[test]
fn a_full_answer_and_four_mebibytes_of_successes_and_rejections() {
	let p = js("let size=0; for(let i=0;i<input;i++) size+=(await request('x',0).catch(e=>e)).length; size");
	let mut h = Vec::new();
	for n in 1..=4 {
		let data = json!("x".repeat((1 << 20) - 2));
		h.extend([ask(n, "x", json!(0)), Answer(n, if n % 2 == 0 { Err(data) } else { Ok(data) })]);
	}
	for n in [1, 4] {
		let r = ENGINE.replay(&p, &json!(n), &h[..2 * n], Limits::CODE).unwrap();
		assert_eq!(r.value, Done(json!(n * ((1 << 20) - 2))));
		assert_eq!(r.steps, if n == 1 { 47_670_531 } else { 148_750_733 });
	}
	h.extend([ask(5, "x", json!(0)), ok(5, 1)]);
	assert_eq!(replay(&p, &h).unwrap_err(), Error::AnswerSize);
	assert_eq!(replay(&p, &[Answer(1, Err(json!("x".repeat((1 << 20) - 1))))]).unwrap_err(), Error::AnswerSize);
	let small = Limits { answer: 3, ..Limits::CODE };
	assert_eq!(ENGINE.replay(&p, &json!(1), &[Answer(1, Ok(Json::Null))], small).unwrap_err(), Error::AnswerSize);
}

#[test]
fn depth_heap_and_fuel_fail_closed() {
	for (source, error) in [
		("try{while(true){}}catch(e){1}", Error::Steps),
		("let a=[];for(;;)a.push(new Uint8Array(256*1024))", Error::Memory),
		("function f(){return f()}; try{f()}catch(e){1}", Error::Depth),
		("let v=1; for(let i=0;i<65;i++)v=[v];v", Error::Depth),
	] {
		assert_eq!(run(source).unwrap_err(), error);
	}
	for n in [64, 65] {
		let source = format!("{}0{}", "[".repeat(n), "]".repeat(n));
		let input = serde_json::from_str(&source).unwrap();
		let parsed = parse_json(source.as_bytes());
		let r = ENGINE.replay(&js("input"), &input, &[], Limits::CODE);
		if n == 64 {
			assert_eq!(parsed.unwrap(), input);
			assert_eq!(r.unwrap().value, Done(input));
		} else {
			assert_eq!(parsed.unwrap_err(), Error::Depth);
			assert_eq!(r.unwrap_err(), Error::Depth);
		}
	}
	assert_eq!(run("1+2").unwrap().value, Done(json!(3)));
}

#[test]
fn instances_never_share_globals_jobs_or_buffers() {
	let ready = std::sync::Barrier::new(8);
	std::thread::scope(|scope| {
		for n in 1..=8 {
			let ready = &ready;
			scope.spawn(move || {
				let p =
					js("if('seen' in globalThis)throw 'stale'; globalThis.seen=input; [await request('x',input),seen]");
				let h = [ask(1, "x", json!(n)), ok(1, n + 1)];
				ready.wait();
				assert_eq!(ENGINE.replay(&p, &json!(n), &h, Limits::CODE).unwrap().value, Done(json!([n + 1, n])));
			});
		}
	});
}

#[test]
fn code_fixtures_and_the_shared_meter() {
	for (p, input, h, value, steps) in [
		(js("(async()=>1+2)()"), Json::Null, vec![], json!(3), 13_909_470),
		(ts("const x: number = 3; x"), Json::Null, vec![], json!(3), 13_721_135),
		(js(REVERSE), Json::Null, history(), json!([40, 30]), 15_211_070),
		(js(SEQUENTIAL), json!(10), sequential(10), json!(10), 18_159_523),
		(js(SEQUENTIAL), json!(50), sequential(50), json!(50), 33_128_923),
	] {
		let r = ENGINE.replay(&p, &input, &h, Limits::CODE).unwrap();
		println!("fixture {:?} {} entries {} fuel", p.language, h.len(), r.steps);
		assert_eq!(r.value, Done(value));
		assert_eq!(r.steps, steps);
		let exact = Limits { fuel: r.steps, ..Limits::CODE };
		assert_eq!(ENGINE.replay(&p, &input, &h, exact).unwrap(), r);
		assert_eq!(ENGINE.replay(&p, &input, &h, Limits { fuel: r.steps - 1, ..exact }).unwrap_err(), Error::Steps);
	}
}

#[test]
fn stored_entries_reject_duplicate_keys_before_map_construction() {
	for raw in [
		r#"{"Ask":{"n":1,"name":"x","args":{"a":1,"a":2}}}"#,
		r#"{"Answer":[1,{"Ok":{"nested":{"x":1,"x":2}}}]}"#,
		r#"{"Answer":[1,{"Err":{"code":1,"code":2}}]}"#,
	] {
		assert!(serde_json::from_str::<Entry>(raw).is_err());
	}
	let round_trip = serde_json::to_vec(&history()).unwrap();
	assert_eq!(serde_json::from_slice::<Vec<Entry>>(&round_trip).unwrap(), history());
}
