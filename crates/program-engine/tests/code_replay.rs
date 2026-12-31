use program_engine::{
	Engine,
	Entry::{self, Answer, Ask},
	Error, Fault, Json, Language, Limits,
	Outcome::{Cut, Done, Failed, Waiting},
	Program, Replay, Request, parse_json,
};
use serde_json::json;
use std::sync::LazyLock;

const REVERSE: &str = "return Promise.all(['a','b'].map(async k=>request(k,await request(k,0))))";
static ENGINE: LazyLock<Engine> = LazyLock::new(|| Engine::new().unwrap());

fn js(source: &str) -> Program {
	Program { language: Language::Js, source: source.into(), bindings: Json::Null, prelude: String::new() }
}
fn ts(source: &str) -> Program {
	Program { language: Language::Ts, ..js(source) }
}

fn replay(p: &Program, history: &[Entry]) -> Result<Replay, Error> {
	ENGINE.replay(p, &Json::Null, history, Limits::CODE)
}
fn run(source: &str) -> Result<Replay, Error> {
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
		assert_eq!(replay(&p, &recorded[..length]).unwrap().outcome, Waiting(expected));
	}
	assert_eq!(replay(&p, &recorded).unwrap().outcome, Done(json!([40, 30])));
}

#[test]
fn record_the_new_request_before_giving_the_next_answer() {
	let p = js("return Promise.all([request('a', 0), request('b', 0).then(n => request('b', n))])");
	let mut h = vec![ask(1, "a", json!(0)), ask(2, "b", json!(0)), ok(2, 20)];
	let r = replay(&p, &h).unwrap();
	let third = req(3, "b", json!(20));
	assert_eq!(r.outcome, Waiting(vec![third.clone()]));
	assert_eq!(r.open, [1, 3]);
	h.push(ok(1, 10));
	assert!(matches!(replay(&p, &h), Err(Error::Mismatch { entry: 4, .. })));
	h.insert(3, Ask(third));
	let r = replay(&p, &h).unwrap();
	assert_eq!(r.outcome, Waiting(vec![]));
	assert_eq!(r.open, [3]);
	h.push(ok(3, 30));
	assert_eq!(replay(&p, &h).unwrap().outcome, Done(json!([10, 30])));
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
			Error::Mismatch { entry: 4, recorded: Some(Box::new(replacement)), actual: Some(Box::new(actual)) }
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
			Error::Mismatch { entry: length + 1, recorded: Some(Box::new(extra)), actual: None }
		);
	}
}

#[test]
fn rejections_settle_promises_and_jobs_drain_between_answers() {
	let p = js("return request('a',0).catch(e=>e.value).then(x=>x+1).then(x=>request('b',x))");
	let h = [ask(1, "a", json!(0)), Answer(1, Err(json!({"value":7}))), ask(2, "b", json!(8)), ok(2, 9)];
	assert_eq!(replay(&p, &h).unwrap().outcome, Done(json!(9)));
	assert_eq!(replay(&p, &h[..2]).unwrap().outcome, Waiting(vec![req(2, "b", json!(8))]));
	assert_eq!(
		run("const p = Promise.reject(1); await Promise.resolve(); return p.catch(x=>x)").unwrap().outcome,
		Done(json!(1))
	);
	assert!(
		matches!(run("Promise.reject('rejected'); 1").unwrap().outcome,Failed(Fault::Uncaught {message,..}) if message=="rejected")
	);
	assert!(matches!(
		replay(&js("return request('a',0)"), &h[..2]).unwrap().outcome,
		Failed(Fault::Uncaught { answer: Some(1), .. })
	));
	assert_eq!(run("return new Promise(()=>{})").unwrap().outcome, Failed(Fault::Unsettled));
	assert_eq!(run("request('a',0); 1").unwrap().outcome, Failed(Fault::Unsettled));
}

#[test]
fn match_canonical_data_and_keep_ecmascript_order() {
	let h = [ask(1, "x", json!({"b":0,"a":{"z":0.0000001,"n":1.0}})), ok(1, 2)];
	let p = js("const a={a:{n:1,z:1e-7},b:-0}; const promise=request('x',a); a.b=2; return await promise");
	assert_eq!(replay(&p, &h).unwrap().outcome, Done(json!(2)));
	let out = run("return ({b:1,9:2,3:3,a:4})").unwrap();
	let Done(value) = out.outcome else { panic!() };
	assert_eq!(value.as_object().unwrap().keys().collect::<Vec<_>>(), ["3", "9", "b", "a"]);
	assert_eq!(
		run("const x=new Map([['k',2]]); const y=new Set([3,3]); return [x.get('k'),...y,Number.isNaN(0/0)]")
			.unwrap()
			.outcome,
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
		"(()=>{let x={};x.x=x;return x})()",
		"({get x(){return 1}})",
		r#""\ud800""#,
		"new Map()",
		r#"JSON.parse('{"a":1,"a":2}')"#,
		"JSON.parse('1e999'); 0",
		"JSON.parse('9007199254740992'); 1",
	] {
		assert_eq!(run(&format!("return {source}")).unwrap().outcome, Failed(Fault::InvalidResult));
	}
	let bad = json!(u64::MAX);
	assert_eq!(ENGINE.replay(&js("1"), &bad, &[], Limits::CODE).unwrap_err(), Error::InvalidJson);
	assert_eq!(replay(&js("1"), &[Answer(1, Err(bad))]).unwrap_err(), Error::InvalidJson);
	assert_eq!(run("void 0").unwrap().outcome, Done(Json::Null));
}

#[test]
fn only_the_selected_tool_names_cross_as_data() {
	let source = r#"return await tools["x');throw 1;//"]({hidden:typeof bindings, keys:Object.keys(tools)})"#;
	let p = Program::with_tools(Language::Js, source, &["selected", "x');throw 1;//"]).unwrap();
	assert_eq!(p.bindings, json!({"names":["selected","x');throw 1;//"]}));
	let other = Program::with_tools(Language::Js, "return tools.read({})", &["read"]).unwrap();
	assert_eq!(p.prelude, other.prelude);
	let out = replay(&p, &[]).unwrap();
	assert_eq!(
		out.outcome,
		Waiting(vec![req(1, "x');throw 1;//", json!({"hidden":"undefined","keys":["selected","x');throw 1;//"]}))])
	);
}

#[test]
fn restricted_realm() {
	let checks = r#"
		const names=["Date","performance","setTimeout","clearTimeout","setInterval","queueMicrotask",
		  "Intl","WeakMap","WeakSet","WeakRef","FinalizationRegistry","SharedArrayBuffer","Atomics",
		  "eval","Function","WebAssembly","Float16Array","Float32Array","Float64Array","DataView",
		  "fetch","process","require"];
		const methods=[Math.random, String.prototype.localeCompare, String.prototype.toLocaleLowerCase,
		  String.prototype.toLocaleUpperCase, Object.prototype.toLocaleString, [].toLocaleString,
		  (0).toLocaleString, (1n).toLocaleString, new Uint8Array().toLocaleString,
		  (()=>{}).constructor,(async()=>{}).constructor,(function*(){}).constructor,
		  (async function*(){}).constructor,request.constructor,({}).constructor.constructor];
		return names.every(n=>!(n in globalThis)) && methods.every(f=>f===undefined);
	"#;
	assert_eq!(run(checks).unwrap().outcome, Done(json!(true)));
	for (source, kind) in [
		("Date()", "ReferenceError"),
		("eval('1')", "ReferenceError"),
		("Math.random()", "TypeError"),
		("(()=>{}).constructor('')", "TypeError"),
		("import('m')", "SyntaxError"),
		("import x from 'm'", "SyntaxError"),
	] {
		let outcome = run(source).unwrap().outcome;
		assert!(
			matches!(outcome,Failed(Fault::Syntax{message,..}|Fault::Uncaught{message,..}) if message.starts_with(kind))
		);
	}
}

#[test]
fn positions_and_messages_are_in_the_original_source() {
	let e = run("(async()=>{throw Error('bad')})()").unwrap();
	assert_eq!(e.steps, 14_562_555);
	assert_eq!(e.outcome, Failed(Fault::Uncaught { message: "Error: bad".into(), line: 1, column: 12, answer: None }));
	for p in [js("1;\r\nconst a = '😀'; missing()"), ts("1;\nconst a: '😀' = '😀'; missing()")] {
		let prefix = p.source.split_once("missing").unwrap().0.lines().last().unwrap();
		let want = prefix.encode_utf16().count() as u32 + 1;
		assert!(
			matches!(replay(&p,&[]).unwrap().outcome,Failed(Fault::Uncaught{message,line:2,column,..}) if column==want && message.starts_with("ReferenceError"))
		);
	}
	assert!(
		matches!(run("throw 'a'.repeat(499)+'😀'").unwrap().outcome,Failed(Fault::Uncaught{message,..}) if message=="a".repeat(499))
	);
	assert!(matches!(
		run("1;\nPromise.reject('bad')").unwrap().outcome,
		Failed(Fault::Uncaught { line: 2, column: 15, .. })
	));
	assert!(matches!(run("1;\nJSON.parse('oops')").unwrap().outcome, Failed(Fault::Uncaught { line: 2, .. })));
	assert!(
		matches!(run("throw 'a'.repeat(501)").unwrap().outcome,Failed(Fault::Uncaught{message,..}) if message.len()==500)
	);
	assert!(
		matches!(run("1;\n1 +").unwrap().outcome,Failed(Fault::Syntax{message,line:2,column:4}) if message.starts_with("SyntaxError"))
	);
	let mut p = js("boom()");
	p.prelude = "1;\nfunction boom(){throw 'prelude'}".into();
	assert_eq!(replay(&p, &[]).unwrap_err(), Error::Prelude { message: "prelude".into(), line: 2, column: 17 });
	p.prelude = "1;\n2;\n3;".into();
	assert!(matches!(replay(&p, &[]).unwrap().outcome, Failed(Fault::Uncaught { line: 1, column: 1, .. })));
}

#[test]
fn erase_types_without_loading_modules() {
	let p = ts("interface A { import: number } const o: A = {import: 4}; return o.import");
	assert_eq!(replay(&p, &[]).unwrap().outcome, Done(json!(4)));
	assert_eq!(
		replay(&ts("const n: number = await request('a',0); return n+1"), &[ask(1, "a", json!(0)), ok(1, 4)])
			.unwrap()
			.outcome,
		Done(json!(5))
	);
	for source in ["enum X { A, B }; X.A", "import type {X} from 'm'; 1", "type X = import('m').X; 1", "import('m')"] {
		assert!(matches!(replay(&ts(source), &[]).unwrap().outcome, Failed(Fault::Syntax { .. })));
	}
	let p = ts("const x='😀'; const y: = 2");
	assert!(matches!(replay(&p, &[]).unwrap().outcome, Failed(Fault::Syntax { line: 1, column: 24, .. })));
}

#[test]
fn redaction_and_separate_identities() {
	let p = Program { prelude: "const x='private';".into(), ..js("throw 'private'") };
	let err = replay(&p, &[]).unwrap();
	let entry = ask(1, "private", json!("private"));
	let result = Waiting(vec![req(1, "private", json!("private"))]);
	let mismatch = Error::Mismatch { entry: 1, recorded: Some(Box::new(entry.clone())), actual: None };
	let id = ENGINE.code_id(&p, Limits::CODE);
	let text = format!("{id:?}{p:?}{err:?}{:?}{entry:?}{result:?}{mismatch}{mismatch:?}", err.outcome);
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
	assert_eq!(id.engine.abi, "quickjs-replay-v2");
	assert!(id.engine.runtime.starts_with(&contract.runtime));
	let names: Vec<_> = id
		.engine
		.runtime
		.lines()
		.skip(contract.runtime.lines().count())
		.map(|line| line.split_whitespace().next().unwrap())
		.collect();
	assert_eq!(names, ["indexmap", "ryu-js", "serde_json", "quickjs", "realm"]);
	let r = run("return 3").unwrap();
	let changed = Replay { steps: r.steps + 1, ..r.clone() };
	assert!(r.agrees_with(&id.engine, &r, &id.engine));
	assert!(!r.agrees_with(&id.engine, &changed, &id.engine));
	let mut previous = id.engine.clone();
	previous.release = "previous".into();
	assert!(r.agrees_with(&id.engine, &changed, &previous));
	assert!(r.agrees_with(&id.engine, &changed, &other.engine));
	assert!(!r.agrees_with(&id.engine, &run("return 4").unwrap(), &other.engine));
}

const SEQUENTIAL: &str = "let total=0; for(let i=0;i<input;i++) total+=await request('x',i); return total";

fn sequential(count: u32) -> Vec<Entry> {
	(1..=count).flat_map(|n| [ask(n, "x", json!(n - 1)), ok(n, 1)]).collect()
}

#[test]
fn log_limits_are_recorded_only_for_code() {
	let contract = json!(Limits::CONTRACT);
	assert!(contract.get("log_bytes").is_none() && contract.get("log_lines").is_none());
	assert_eq!(serde_json::from_value::<Limits>(contract).unwrap(), Limits::CONTRACT);
	let limits = ENGINE.code_id(&js(""), Limits::CODE).limits;
	assert_eq!(json!(limits)["log_bytes"], 1024);
	assert_eq!(json!(limits)["log_lines"], 16);
}

#[test]
fn code_policy_can_only_be_lowered() {
	let max = Limits::CODE;
	assert_eq!(
		max,
		Limits {
			fuel: 2_000_000_000,
			memory: 64 << 20,
			program: 32768,
			input: 65536,
			answer: 1 << 20,
			output: 262144,
			depth: 1024,
			log_lines: 16,
			log_bytes: 1024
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
			depth: u32::MAX,
			log_lines: u32::MAX,
			log_bytes: u64::MAX
		}
		.code(),
		max
	);
	for (limits, fault) in [
		(Limits { fuel: 1, ..max }, Fault::Steps),
		(Limits { depth: 1, ..max }, Fault::Depth),
		(Limits { memory: 65536, ..max }, Fault::Memory),
	] {
		assert_eq!(ENGINE.replay(&js("10"), &Json::Null, &[], limits).unwrap().outcome, Failed(fault));
	}
	for (limits, error) in [
		(Limits { input: 3, ..max }, Error::InputSize),
		(Limits { program: 0, ..max }, Error::ProgramSize),
		(Limits { depth: 0, ..max }, Error::Depth),
	] {
		assert_eq!(ENGINE.replay(&js("10"), &Json::Null, &[], limits).unwrap_err(), error);
	}
	let mut p = js("1");
	p.prelude = " ".repeat(64 * 1024 + 1);
	assert_eq!(replay(&p, &[]).unwrap_err(), Error::ProgramSize);
	p.prelude = "for(;;){}".into();
	assert!(matches!(replay(&p, &[]), Err(Error::Prelude { .. })));
	assert_eq!(run(&" ".repeat(max.program as usize + 1)).unwrap_err(), Error::ProgramSize);
	assert_eq!(run(&" ".repeat(max.program as usize)).unwrap().outcome, Done(Json::Null));
	assert_eq!(ENGINE.replay(&js("1"), &json!("x".repeat(65535)), &[], max).unwrap_err(), Error::InputSize);
	assert!(matches!(run("return 'x'.repeat(262143)").unwrap().outcome, Cut { full_bytes: 262145, .. }));
	assert_eq!(run("return 'x'.repeat(262142)").unwrap().outcome, Done(json!("x".repeat(262142))));
	assert_eq!(run("request('x','a'.repeat(65535))").unwrap().outcome, Failed(Fault::InvalidRequest));
	assert_eq!(replay(&js("1"), &vec![ok(1, 1); 1025]).unwrap_err(), Error::InputSize);
	assert_eq!(
		ENGINE.replay(&js(SEQUENTIAL), &json!(51), &sequential(50), max).unwrap().outcome,
		Failed(Fault::RequestLimit)
	);
}

#[test]
fn a_full_answer_and_four_mebibytes_of_successes_and_rejections() {
	let p = js("let size=0; for(let i=0;i<input;i++) size+=(await request('x',0).catch(e=>e)).length; return size");
	let mut h = Vec::new();
	for n in 1..=4 {
		let data = json!("x".repeat((1 << 20) - 2));
		h.extend([ask(n, "x", json!(0)), Answer(n, if n % 2 == 0 { Err(data) } else { Ok(data) })]);
	}
	for n in [1, 4] {
		let r = ENGINE.replay(&p, &json!(n), &h[..2 * n], Limits::CODE).unwrap();
		assert_eq!(r.outcome, Done(json!(n * ((1 << 20) - 2))));
		assert_eq!(r.steps, if n == 1 { 48_106_553 } else { 151_080_647 });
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
		("try{while(true){}}catch(e){1}", Fault::Steps),
		("let a=[];for(;;)a.push(new Uint8Array(256*1024))", Fault::Memory),
		("function f(){return f()}; try{f()}catch(e){1}", Fault::Depth),
		("let v=1; for(let i=0;i<65;i++)v=[v];return v", Fault::Depth),
	] {
		assert_eq!(run(source).unwrap().outcome, Failed(error));
	}
	for n in [64, 65] {
		let source = format!("{}0{}", "[".repeat(n), "]".repeat(n));
		let input = serde_json::from_str(&source).unwrap();
		let parsed = parse_json(source.as_bytes());
		let r = ENGINE.replay(&js("return input"), &input, &[], Limits::CODE);
		if n == 64 {
			assert_eq!(parsed.unwrap(), input);
			assert_eq!(r.unwrap().outcome, Done(input));
		} else {
			assert_eq!(parsed.unwrap_err(), Error::Depth);
			assert_eq!(r.unwrap_err(), Error::Depth);
		}
	}
	assert_eq!(run("return 1+2").unwrap().outcome, Done(json!(3)));
}

#[test]
fn instances_never_share_globals_jobs_or_buffers() {
	let ready = std::sync::Barrier::new(8);
	std::thread::scope(|scope| {
		for n in 1..=8 {
			let ready = &ready;
			scope.spawn(move || {
				let p = js(
					"if('seen' in globalThis)throw 'stale'; globalThis.seen=input; return [await request('x',input),seen]",
				);
				let h = [ask(1, "x", json!(n)), ok(1, n + 1)];
				ready.wait();
				assert_eq!(ENGINE.replay(&p, &json!(n), &h, Limits::CODE).unwrap().outcome, Done(json!([n + 1, n])));
			});
		}
	});
}

#[test]
fn code_fixtures_and_the_shared_meter() {
	for (p, input, h, value, steps) in [
		(js("return (async()=>1+2)()"), Json::Null, vec![], json!(3), 14_421_776),
		(ts("const x: number = 3; return x"), Json::Null, vec![], json!(3), 14_249_779),
		(js(REVERSE), Json::Null, history(), json!([40, 30]), 15_728_683),
		(js(SEQUENTIAL), json!(10), sequential(10), json!(10), 18_306_775),
		(js(SEQUENTIAL), json!(50), sequential(50), json!(50), 31_975_775),
	] {
		let r = ENGINE.replay(&p, &input, &h, Limits::CODE).unwrap();
		println!("fixture {:?} {} entries {} fuel", p.language, h.len(), r.steps);
		assert_eq!(r.outcome, Done(value));
		assert_eq!(r.steps, steps);
		let exact = Limits { fuel: r.steps, ..Limits::CODE };
		assert_eq!(ENGINE.replay(&p, &input, &h, exact).unwrap(), r);
		assert_eq!(
			ENGINE.replay(&p, &input, &h, Limits { fuel: r.steps - 1, ..exact }).unwrap().outcome,
			Failed(Fault::Steps)
		);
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

#[test]
fn only_an_explicit_return_supplies_a_result() {
	for body in ["1+2", "return", "return undefined", "if (true) { 5; }", "await 1"] {
		assert_eq!(run(body).unwrap().outcome, Done(Json::Null));
	}
	assert_eq!(
		run("var local = 1; return [this===undefined, arguments.length, 'local' in globalThis]").unwrap().outcome,
		Done(json!([true, 0, false]))
	);
	for body in ["request('a',0)", "request('a',0); return 3"] {
		let r = run(body).unwrap();
		assert_eq!(r.outcome, Failed(Fault::Unsettled));
		assert_eq!((r.issued, r.open), (1, vec![1]));
	}
	let p = js("await request('a',0)");
	assert_eq!(replay(&p, &[]).unwrap().outcome, Waiting(vec![req(1, "a", json!(0))]));
	assert_eq!(replay(&p, &[ask(1, "a", json!(0)), ok(1, 9)]).unwrap().outcome, Done(Json::Null));
}

#[test]
fn cut_counts_through_the_end_under_fuel() {
	let r = run("return 'x'.repeat(300000)").unwrap();
	assert_eq!(r.outcome, Cut { prefix: format!("\"{}", "x".repeat(262143)), full_bytes: 300002 });
	let p = js(r#"return {"a":"😀\n\t\u0000","b":[true,-0,1e-7]}"#);
	let text = r#"{"a":"😀\n\t\u0000","b":[true,0,1e-7]}"#;
	for i in [0, 1, 7, 8, 9, 10, 11, text.len() - 1, text.len()] {
		let r = ENGINE.replay(&p, &Json::Null, &[], Limits { output: i as u64, ..Limits::CODE }).unwrap();
		if i == text.len() {
			assert_eq!(r.outcome, Done(parse_json(text.as_bytes()).unwrap()));
		} else {
			assert_eq!(
				r.outcome,
				Cut { prefix: text[..text.floor_char_boundary(i)].into(), full_bytes: text.len() as u64 }
			);
		}
	}
	let tiny = Limits { output: 1, ..Limits::CODE };
	let result = |src: &str| ENGINE.replay(&js(src), &Json::Null, &[], tiny).unwrap();
	assert_eq!(result("return ['too big',NaN]").outcome, Failed(Fault::InvalidResult));
	assert_eq!(result("return ['too big',()=>0]").outcome, Failed(Fault::InvalidResult));
	let big = result("return 'x'.repeat(300000)");
	assert!(big.steps > result("return 'x'.repeat(300)").steps);
	assert_eq!(
		ENGINE
			.replay(&js("return 'x'.repeat(300000)"), &Json::Null, &[], Limits { fuel: big.steps - 1, ..tiny })
			.unwrap()
			.outcome,
		Failed(Fault::Steps)
	);
}

#[test]
fn bad_requests_never_reach_the_host() {
	for body in [
		"request('',0)",
		"request('x',NaN)",
		"request('x',1n)",
		"request(12,{})",
		"request('a')",
		"request('a',()=>0)",
		"request('a',{get k(){throw 1}})",
	] {
		let r = run(body).unwrap();
		assert_eq!(r.outcome, Failed(Fault::InvalidRequest));
		assert_eq!((r.issued, r.open), (0, vec![]));
	}
}

#[test]
fn escaped_answer_sizes_include_quotes_for_either_disposition() {
	let p = js("return request('a',0).catch(e=>e)");
	for answer in [Ok(json!("\n")), Err(json!("\n"))] {
		let h = [ask(1, "a", json!(0)), Answer(1, answer)];
		let size = |answer| ENGINE.replay(&p, &Json::Null, &h, Limits { answer, ..Limits::CODE });
		assert_eq!(size(3).unwrap_err(), Error::AnswerSize);
		assert_eq!(size(4).unwrap().outcome, Done(json!("\n")));
	}
}

#[test]
fn uncaught_preserves_only_the_original_rejection() {
	let same = json!({"code":"failed","message":"missing"});
	let h = [ask(1, "x", json!(0)), Answer(1, Err(same.clone())), ask(2, "x", json!(0)), Answer(2, Err(same))];
	for (thrown, expected) in [("first", Some(1)), ("e", Some(2)), ("{...e}", None), ("new Error('other')", None)] {
		let p = js(&format!(
			"const first=await request('x',0).catch(e=>e); try{{await request('x',0)}}catch(e){{throw {thrown}}}"
		));
		let r = replay(&p, &h).unwrap();
		assert_eq!((r.issued, r.open), (2, vec![]));
		assert!(matches!(r.outcome,Failed(Fault::Uncaught{answer,..}) if answer==expected));
	}
	let r = replay(&js("return await request('x',0)"), &h[..2]).unwrap();
	assert!(matches!(r.outcome, Failed(Fault::Uncaught { answer: Some(1), .. })));
}

#[test]
fn syntax_positions_include_non_erasable_typescript() {
	for (source, expected) in [
		("1;\n  enum E { A }", 3),
		("1;\nclass C { constructor(public a: number) {} }", 23),
		("1;\n  import('mod')", 3),
	] {
		let r = replay(&ts(source), &[]).unwrap();
		assert!(r.steps > 0 && r.issued == 0 && r.open.is_empty());
		let Failed(Fault::Syntax { line, column, message }) = r.outcome else { panic!() };
		assert!(!message.is_empty() && message.len() <= 500);
		assert_eq!((line, column), (2, expected));
	}
	assert!(matches!(
		run("throw new SyntaxError('user')").unwrap().outcome,
		Failed(Fault::Uncaught { answer: None, .. })
	));
}

#[test]
fn reports_pending_requests_even_when_another_job_fails() {
	let r = replay(&js(REVERSE), &history()[..3]).unwrap();
	assert_eq!((r.issued, &r.open), (3, &vec![1, 3]));
	let done = replay(&js(REVERSE), &history()).unwrap();
	assert_eq!((done.issued, done.open), (4, vec![]));
	let p = js("console.log('start'); await request('a',0); console.log(2); request('b',1); while(true){}");
	let r = replay(&p, &[ask(1, "a", json!(0)), ok(1, 5)]).unwrap();
	assert_eq!(r.outcome, Failed(Fault::Steps));
	assert!(r.steps > 0 && r.steps <= Limits::CODE.fuel);
	assert_eq!((r.issued, r.open), (2, vec![2]));
	assert_eq!(r.log, ["\"start\"", "2"]);
	let r = run("for(let n=0;n<51;n++)request('x',n)").unwrap();
	assert_eq!(r.outcome, Failed(Fault::RequestLimit));
	assert_eq!(r.issued, 50);
	assert_eq!(r.open, (1..=50).collect::<Vec<_>>());
}

#[test]
fn replay_comparison_checks_every_reported_field() {
	let p = js("console.log(1); return request('a',0)");
	let id = ENGINE.code_id(&p, Limits::CODE).engine;
	let mut old = id.clone();
	old.release = "old".into();
	let r = replay(&p, &[ask(1, "a", json!(0))]).unwrap();
	assert_eq!(r.outcome, Waiting(vec![]));
	let saved: Replay = serde_json::from_slice(&serde_json::to_vec(&r).unwrap()).unwrap();
	assert!(r.agrees_with(&id, &saved, &id));
	for other in [
		Replay { issued: 2, ..r.clone() },
		Replay { open: vec![2], ..r.clone() },
		Replay { log: vec![], ..r.clone() },
		Replay { outcome: Done(Json::Null), ..r.clone() },
	] {
		assert!(!r.agrees_with(&id, &other, &old));
	}
	assert!(std::mem::size_of::<Error>() < 128);
}

#[test]
fn log_is_bounded_and_survives_replays_and_faults() {
	let p = js(
		r#"console.log("a\nb", {a:[true,1]}, null); console.log(); await request("x",0); console.log(3); throw "bad""#,
	);
	let waiting = replay(&p, &[]).unwrap();
	assert_eq!(waiting.log, [r#""a\nb" {"a":[true,1]} null"#, ""]);
	let failed = replay(&p, &[ask(1, "x", json!(0)), ok(1, 5)]).unwrap();
	assert_eq!(failed.log, [r#""a\nb" {"a":[true,1]} null"#, "", "3"]);
	assert!(matches!(failed.outcome, Failed(Fault::Uncaught { .. })));
	assert_eq!(
		run("return [Object.getOwnPropertyNames(console), Object.getPrototypeOf(console)]").unwrap().outcome,
		Done(json!([["log"], null]))
	);
	let lines = run("for(let i=0;i<16;i++)console.log(i)").unwrap().log;
	assert_eq!(lines.len(), 16);
	assert_eq!(lines[15], "15");
	let more = run("for(let i=0;i<100;i++)console.log(i)").unwrap().log;
	assert_eq!(&more[..15], &lines[..15]);
	assert_eq!(more[15], "[truncated]");
	let exact = run("console.log('x'.repeat(1021))").unwrap();
	assert_eq!(exact.log[0].len() + 1, 1024);
	for arg in ["'x'.repeat(1022)", "NaN", "1n", "(()=>{let a={};a.a=a;return a})()", "({get a(){throw 1}})"] {
		let r = run(&format!("console.log(1); console.log({arg}); console.log(3); return true")).unwrap();
		assert_eq!(r.outcome, Done(json!(true)));
		assert_eq!(r.log, ["1", "[truncated]"]);
	}
	let three = js("console.log(1);console.log(2);console.log(3)");
	for (log_lines, log_bytes, expected) in
		[(2, 1024, vec!["1", "[truncated]"]), (16, 4, vec!["1", "2"]), (0, 1024, vec![])]
	{
		let r = ENGINE.replay(&three, &Json::Null, &[], Limits { log_lines, log_bytes, ..Limits::CODE }).unwrap();
		assert_eq!(r.log, expected);
	}
	let p = js("console.log(1); console.log(2); console.log('long string')");
	assert_eq!(
		ENGINE.replay(&p, &Json::Null, &[], Limits { log_bytes: 14, ..Limits::CODE }).unwrap().log,
		["1", "[truncated]"]
	);
}

#[test]
fn bindings_are_frozen_and_removed_before_the_body() {
	let bindings = json!([{"path":["task_board","list_items"],"name":"task-board__list_items"}]);
	let prelude = r#"
	const nyx = (() => {
	  if (!Object.isFrozen(bindings[0].path)) throw Error("mutable bindings");
	  const known = new Set(bindings.map(b=>b.name));
	  const root = Object.create(null);
	  root.call = (name,args) => {
	    if (!known.has(name)) throw Error("Unknown tool " + name);
	    if (args===null || typeof args!=="object" || Array.isArray(args)) throw TypeError("expected an object");
	    return request(name,args);
	  };
	  for (const {path:[group,method],name} of bindings) {
	    root[group] ??= Object.create(null);
	    root[group][method] = args => root.call(name,args);
	  }
	  return root;
	})();
	"#;
	let mut p = Program {
		prelude: prelude.into(),
		bindings,
		..js(r#"
	if (typeof bindings !== 'undefined' || 'bindings' in globalThis || !Object.isFrozen(input.query)) throw Error('data');
	return Promise.all([nyx.task_board.list_items(input.query), nyx.call("task-board__list_items",{})])
	"#)
	};
	let input = json!({"query":{"id":7}});
	let names = "task-board__list_items";
	let asks = vec![req(1, names, input["query"].clone()), req(2, names, json!({}))];
	assert_eq!(ENGINE.replay(&p, &input, &[], Limits::CODE).unwrap().outcome, Waiting(asks));
	for (source, msg) in
		[("nyx.call('unknown-name',{})", "unknown-name"), ("nyx.task_board.list_items([])", "expected an object")]
	{
		p.source = source.into();
		assert!(matches!(replay(&p,&[]),Err(Error::Prelude{message,..}) if message.contains(msg)));
	}
	p.bindings = json!("x".repeat(65535));
	assert_eq!(replay(&p, &[]).unwrap_err(), Error::InputSize);
	p.bindings = json!("x".repeat(65534));
	p.prelude = String::new();
	p.source = "return input".into();
	assert_eq!(ENGINE.replay(&p, &input, &[], Limits::CODE).unwrap().outcome, Done(input));
}

#[test]
fn faults_do_not_hide_unused_history() {
	for p in [js("throw Error('oops')"), js("return NaN"), ts("enum X { A }")] {
		assert!(matches!(replay(&p, &[ok(1, 5)]), Err(Error::Mismatch { entry: 1, .. })));
	}
	let p = js("await request('x',0); throw 'bad'");
	let mut h = vec![ask(1, "x", json!(0)), ok(1, 5)];
	assert!(matches!(replay(&p, &h).unwrap().outcome, Failed(Fault::Uncaught { .. })));
	h.push(ok(1, 6));
	assert!(matches!(replay(&p, &h), Err(Error::Mismatch { entry: 3, .. })));
}

#[test]
fn prelude_failures_stay_outside_replay() {
	for source in ["throw 1", "const v =", "function f(){f()} f()", "JSON.parse('1e999')"] {
		let p = Program { prelude: source.into(), ..js("return 4") };
		assert!(matches!(replay(&p, &[]), Err(Error::Prelude { .. })));
	}
}

#[test]
fn broken_names_are_not_issued() {
	let r = run(r#"return request("\ud800",{})"#).unwrap();
	assert_eq!(r.outcome, Failed(Fault::InvalidRequest));
	assert_eq!((r.issued, r.open), (0, vec![]));
}

// Exercise every prefix in release, where the full history is inexpensive.
#[cfg(not(debug_assertions))]
#[test]
fn fifty_serial_answers_rebuild_all_prefixes() {
	let p = js(SEQUENTIAL);
	let h = sequential(50);
	let start = std::time::Instant::now();
	for answered in 0..=50 {
		let r = ENGINE.replay(&p, &json!(50), &h[..2 * answered], Limits::CODE).unwrap();
		if answered == 50 {
			assert_eq!(r.outcome, Done(json!(50)));
			assert_eq!(r.issued, 50);
			assert!(r.open.is_empty());
		} else {
			let next = answered as u32 + 1;
			assert_eq!(r.outcome, Waiting(vec![req(next, "x", json!(answered))]));
			assert_eq!(r.open, [next]);
			assert_eq!(r.issued, next);
		}
	}
	println!("51 replays in {:?}", start.elapsed());
}

#[test]
fn every_issued_request_is_open_when_the_batch_exceeds_the_host_budget() {
	let r = run("const name='x'.repeat(65536), value='a'.repeat(40000);
		return Promise.all(Array.from({length:50}, () => request(name, value)))")
	.unwrap();
	assert_eq!(r.outcome, Failed(Fault::InvalidRequest));
	assert_eq!(r.issued, 50);
	assert_eq!(r.open, (1..=50).collect::<Vec<_>>());
}

#[test]
fn a_rejected_tool_is_a_program_fault_at_the_call_site() {
	let h = [ask(1, "read", json!(0)), Answer(1, Err(json!({"message":"missing"})))];
	for body in ["return tools.read(0)", "return await tools.read(0)"] {
		let p = Program::with_tools(Language::Js, &format!("\n{body}"), &["read"]).unwrap();
		let r = replay(&p, &h).unwrap();
		assert!(matches!(r.outcome, Failed(Fault::Uncaught { answer: Some(1), line: 2, .. })));
	}
}

#[test]
fn code_has_its_own_fuel_for_each_replay() {
	let p = js("let s=0; for (let i=0;i<5000;i++) s+=i; return s");
	let r = replay(&p, &[]).unwrap();
	assert_eq!(r.outcome, Done(json!(12_497_500)));
	assert!(r.steps > Limits::CONTRACT.fuel);
	assert_eq!(replay(&p, &[]).unwrap(), r);
	let reduced = Limits { fuel: Limits::CONTRACT.fuel, ..Limits::CODE };
	assert_eq!(ENGINE.replay(&p, &Json::Null, &[], reduced).unwrap().outcome, Failed(Fault::Steps));
}
