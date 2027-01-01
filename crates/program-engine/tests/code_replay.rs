use program_engine::{
	CodeId, Data, Engine,
	Entry::{self, Answer, Ask},
	Error, Fault, Language, Limits,
	Outcome::{Cut, Done, Failed, Waiting},
	Program, Replay, Request,
};
use serde_json::json;
use std::sync::LazyLock;

macro_rules! data {
	($($value:tt)*) => {
		Data::new(&json!($($value)*)).unwrap()
	};
}

const REVERSE: &str = "return Promise.all(['a','b'].map(async k=>request(k,await request(k,0))))";
static ENGINE: LazyLock<Engine> = LazyLock::new(|| Engine::new().unwrap());

fn js(source: &str) -> Program {
	Program { language: Language::Js, source: source.into(), bindings: data!(null), prelude: String::new() }
}
fn ts(source: &str) -> Program {
	Program { language: Language::Ts, ..js(source) }
}

fn replay(p: &Program, history: &[Entry]) -> Result<Replay, Error> {
	ENGINE.replay(p, &data!(null), history, Limits::CODE)
}
fn run(source: &str) -> Result<Replay, Error> {
	replay(&js(source), &[])
}

fn req(n: u32, name: &str, args: Data) -> Request {
	Request { n, name: name.into(), args }
}
fn ask(n: u32, name: &str, args: Data) -> Entry {
	Ask(req(n, name, args))
}
fn ok(n: u32, v: i32) -> Entry {
	Answer(n, Ok(data!(v)))
}

fn history() -> Vec<Entry> {
	vec![
		ask(1, "a", data!(0)),
		ask(2, "b", data!(0)),
		ok(2, 20),
		ask(3, "b", data!(20)),
		ok(1, 10),
		ask(4, "a", data!(10)),
		ok(3, 30),
		ok(4, 40),
	]
}

#[test]
fn reversed_answers_and_each_prefix() {
	let recorded = history();
	let p = js(REVERSE);
	for (length, expected) in [
		(0, vec![req(1, "a", data!(0)), req(2, "b", data!(0))]),
		(1, vec![req(2, "b", data!(0))]),
		(2, vec![]),
		(3, vec![req(3, "b", data!(20))]),
		(4, vec![]),
		(5, vec![req(4, "a", data!(10))]),
		(6, vec![]),
		(7, vec![]),
	] {
		assert_eq!(replay(&p, &recorded[..length]).unwrap().outcome, Waiting(expected));
	}
	assert_eq!(replay(&p, &recorded).unwrap().outcome, Done(data!([40, 30])));
}

#[test]
fn record_the_new_request_before_giving_the_next_answer() {
	let p = js("return Promise.all([request('a', 0), request('b', 0).then(n => request('b', n))])");
	let mut h = vec![ask(1, "a", data!(0)), ask(2, "b", data!(0)), ok(2, 20)];
	let r = replay(&p, &h).unwrap();
	let third = req(3, "b", data!(20));
	assert_eq!(r.outcome, Waiting(vec![third.clone()]));
	assert_eq!(r.open, [1, 3]);
	h.push(ok(1, 10));
	assert!(matches!(replay(&p, &h), Err(Error::Mismatch { entry: 4, .. })));
	h.insert(3, Ask(third));
	let r = replay(&p, &h).unwrap();
	assert_eq!(r.outcome, Waiting(vec![]));
	assert_eq!(r.open, [3]);
	h.push(ok(3, 30));
	assert_eq!(replay(&p, &h).unwrap().outcome, Done(data!([10, 30])));
}

#[test]
fn divergence_reports_the_first_difference_including_premature_answers() {
	for replacement in [ask(3, "a", data!(20)), ask(2, "b", data!(20)), ask(3, "b", data!(21)), ok(1, 10)] {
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
		[(4, ok(2, 20)), (2, ok(0, 1)), (2, ok(u32::MAX, 0)), (8, ok(4, 40)), (8, ask(5, "x", data!({})))]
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
	let h = [ask(1, "a", data!(0)), Answer(1, Err(data!({"value":7}))), ask(2, "b", data!(8)), ok(2, 9)];
	assert_eq!(replay(&p, &h).unwrap().outcome, Done(data!(9)));
	assert_eq!(replay(&p, &h[..2]).unwrap().outcome, Waiting(vec![req(2, "b", data!(8))]));
	assert_eq!(
		run("const p = Promise.reject(1); await Promise.resolve(); return p.catch(x=>x)").unwrap().outcome,
		Done(data!(1))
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
	let h = [ask(1, "x", data!({"b":0,"a":{"z":0.0000001,"n":1.0}})), ok(1, 2)];
	let p = js("const a={a:{n:1,z:1e-7},b:-0}; const promise=request('x',a); a.b=2; return await promise");
	assert_eq!(replay(&p, &h).unwrap().outcome, Done(data!(2)));
	let out = run("return ({b:1,9:2,3:3,a:4})").unwrap();
	let Done(value) = out.outcome else { panic!() };
	assert_eq!(value.to_json().as_object().unwrap().keys().collect::<Vec<_>>(), ["3", "9", "b", "a"]);
	assert_eq!(
		run("const x=new Map([['k',2]]); const y=new Set([3,3]); return [x.get('k'),...y,Number.isNaN(0/0)]")
			.unwrap()
			.outcome,
		Done(data!([2, 3, true]))
	);
}

#[test]
fn refuse_non_json_and_duplicate_keys_at_both_boundaries() {
	for raw in [r#"{"x":1,"\u0078":2}"#, r#"[{"a":0,"a":0}]"#, "1e999", "-9007199254740992", "null true", r#""\ud800""#]
	{
		assert_eq!(Data::parse(raw.as_bytes()).unwrap_err(), Error::InvalidJson);
	}
	for source in [
		"NaN",
		"Infinity",
		"9007199254740992",
		"1n",
		"[Symbol()]",
		"[()=>0]",
		"({x:()=>0})",
		"({x:{y:Symbol()}})",
		"({[Symbol()]:undefined})",
		"(()=>{let x={};x.x=x;return x})()",
		"({get x(){return 1}})",
		r#""\ud800""#,
		"new Map()",
	] {
		assert_eq!(run(&format!("return {source}")).unwrap().outcome, Failed(Fault::InvalidResult));
	}
	assert_eq!(Data::new(&json!(u64::MAX)).unwrap_err(), Error::InvalidJson);
	assert_eq!(run("void 0").unwrap().outcome, Done(data!(null)));
}

#[test]
fn undefined_values_follow_json_at_every_boundary() {
	let value = "{a:undefined,b:1,c:undefined,d:{e:undefined},f:[undefined,2,{g:undefined}],h:[,3],i:undefined}";
	let plain = data!({"b":1,"d":{},"f":[null,2,{}],"h":[null,3]});
	assert_eq!(run(&format!("return {value}")).unwrap().outcome, Done(plain.clone()));
	assert_eq!(run("return Array(3)").unwrap().outcome, Done(data!([null, null, null])));
	assert_eq!(run(&format!("return await request('a', {value})")).unwrap().outcome, Waiting(vec![req(1, "a", plain)]));
	let logged = run(&format!("console.log('x', undefined, {value}); return 1")).unwrap();
	assert_eq!(logged.log, [r#""x" null {"b":1,"d":{},"f":[null,2,{}],"h":[null,3]}"#]);
	assert_eq!(logged.outcome, Done(data!(1)));
	// A getter never runs, and a hidden one is not a missing value.
	assert_eq!(run("return {get a(){return undefined}}").unwrap().outcome, Failed(Fault::InvalidResult));
	// Holes cost fuel like values. They can't stretch a request past its limit.
	assert_eq!(run("return Array(4294967295)").unwrap().outcome, Failed(Fault::Steps));
	assert_eq!(run("return await request('a', {x:Array(100000)})").unwrap().outcome, Failed(Fault::InvalidRequest));
}

#[test]
fn only_the_selected_tool_names_cross_as_data() {
	let source = r#"return await tools["x');throw 1;//"]({hidden:typeof bindings, keys:Object.keys(tools)})"#;
	let p = Program::with_tools(Language::Js, source, &["selected", "x');throw 1;//"]).unwrap();
	assert_eq!(p.bindings, data!({"names":["selected","x');throw 1;//"]}));
	let other = Program::with_tools(Language::Js, "return tools.read({})", &["read"]).unwrap();
	assert_eq!(p.prelude, other.prelude);
	let out = replay(&p, &[]).unwrap();
	assert_eq!(
		out.outcome,
		Waiting(vec![req(1, "x');throw 1;//", data!({"hidden":"undefined","keys":["selected","x');throw 1;//"]}))])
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
	assert_eq!(run(checks).unwrap().outcome, Done(data!(true)));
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
fn a_failed_declaration_names_the_destructuring_pattern() {
	let p = js("const first = await request('first', 0)\nconst { id } = await request('second', first)\nreturn id");
	let h = [ask(1, "first", data!(0)), ok(1, 7), ask(2, "second", data!(7)), Answer(2, Ok(data!(null)))];
	let check = |p: &Program, h: &[Entry]| {
		let Failed(Fault::Uncaught { message, line, column, answer }) = replay(p, h).unwrap().outcome else { panic!() };
		assert!(message.starts_with("TypeError"));
		assert_eq!((line, column, answer), (2, 7, None), "{message}");
	};
	check(&p, &h);
	for value in [
		"42",
		"{[Symbol.iterator]() {return this}, next() {return 1}}",
		"{[Symbol.iterator]() {return this}, next() {return {}}, return() {return 1}}",
	] {
		check(&js(&format!("const rows = {value}\nconst [x] = rows")), &[]);
	}
}

#[test]
fn positions_and_messages_are_in_the_original_source() {
	let e = run("(async()=>{throw Error('bad')})()").unwrap();
	assert_eq!(e.steps, 4_252_634);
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
	assert_eq!(
		replay(&p, &[]).unwrap().outcome,
		Failed(Fault::Uncaught { message: "prelude".into(), line: 1, column: 5, answer: None })
	);
	p.prelude = "1;\n2;\n3;".into();
	assert!(matches!(replay(&p, &[]).unwrap().outcome, Failed(Fault::Uncaught { line: 1, column: 1, .. })));
}

#[test]
fn erase_types_without_loading_modules() {
	let p = ts("interface A { import: number } const o: A = {import: 4}; return o.import");
	assert_eq!(replay(&p, &[]).unwrap().outcome, Done(data!(4)));
	assert_eq!(
		replay(&ts("const n: number = await request('a',0); return n+1"), &[ask(1, "a", data!(0)), ok(1, 4)])
			.unwrap()
			.outcome,
		Done(data!(5))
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
	let entry = ask(1, "private", data!("private"));
	let result = Waiting(vec![req(1, "private", data!("private"))]);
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
	assert!(!r.agrees_with(&id, &r, &other));
}

const SEQUENTIAL: &str = "let total=0; for(let i=0;i<input;i++) total+=await request('x',i); return total";

fn sequential(count: u32) -> Vec<Entry> {
	(1..=count).flat_map(|n| [ask(n, "x", data!(n - 1)), ok(n, 1)]).collect()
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
		assert_eq!(ENGINE.replay(&js("10"), &data!(null), &[], limits).unwrap().outcome, Failed(fault));
	}
	for (limits, error) in [
		(Limits { input: 3, ..max }, Error::InputSize),
		(Limits { program: 0, ..max }, Error::ProgramSize),
		(Limits { depth: 0, ..max }, Error::Depth),
	] {
		assert_eq!(ENGINE.replay(&js("10"), &data!(null), &[], limits).unwrap_err(), error);
	}
	let mut p = js("1");
	p.prelude = " ".repeat(64 * 1024 + 1);
	assert_eq!(replay(&p, &[]).unwrap_err(), Error::ProgramSize);
	p.prelude = "for(;;){}".into();
	assert!(matches!(replay(&p, &[]), Err(Error::Prelude { .. })));
	assert_eq!(run(&" ".repeat(max.program as usize + 1)).unwrap_err(), Error::ProgramSize);
	assert_eq!(run(&" ".repeat(max.program as usize)).unwrap().outcome, Done(data!(null)));
	assert_eq!(ENGINE.replay(&js("1"), &data!("x".repeat(65535)), &[], max).unwrap_err(), Error::InputSize);
	assert!(matches!(run("return 'x'.repeat(262143)").unwrap().outcome, Cut { full_bytes: 262145, .. }));
	assert_eq!(run("return 'x'.repeat(262142)").unwrap().outcome, Done(data!("x".repeat(262142))));
	assert_eq!(run("request('x','a'.repeat(65535))").unwrap().outcome, Failed(Fault::InvalidRequest));
	assert_eq!(replay(&js("1"), &vec![ok(1, 1); 1025]).unwrap_err(), Error::InputSize);
	assert_eq!(
		ENGINE.replay(&js(SEQUENTIAL), &data!(51), &sequential(50), max).unwrap().outcome,
		Failed(Fault::RequestLimit)
	);
}

#[test]
fn a_full_answer_and_four_mebibytes_of_successes_and_rejections() {
	let p = js("let size=0; for(let i=0;i<input;i++) size+=(await request('x',0).catch(e=>e)).length; return size");
	let mut h = Vec::new();
	for n in 1..=4 {
		let data = data!("x".repeat((1 << 20) - 2));
		h.extend([ask(n, "x", data!(0)), Answer(n, if n % 2 == 0 { Err(data) } else { Ok(data) })]);
	}
	for n in [1, 4] {
		let r = ENGINE.replay(&p, &data!(n), &h[..2 * n], Limits::CODE).unwrap();
		assert_eq!(r.outcome, Done(data!(n * ((1 << 20) - 2))));
		assert_eq!(r.steps, if n == 1 { 36_950_921 } else { 135_147_293 });
	}
	h.extend([ask(5, "x", data!(0)), ok(5, 1)]);
	assert_eq!(replay(&p, &h).unwrap_err(), Error::TotalAnswerSize);
	assert_eq!(replay(&p, &[Answer(1, Err(data!("x".repeat((1 << 20) - 1))))]).unwrap_err(), Error::AnswerSize);
	let small = Limits { answer: 3, ..Limits::CODE };
	assert_eq!(ENGINE.replay(&p, &data!(1), &[Answer(1, Ok(data!(null)))], small).unwrap_err(), Error::AnswerSize);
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
		let parsed = Data::parse(source.as_bytes());
		if n == 64 {
			let data = parsed.unwrap();
			assert_eq!(data.to_json(), input);
			let r = ENGINE.replay(&js("return input"), &data, &[], Limits::CODE).unwrap();
			assert_eq!(r.outcome, Done(data));
			let wrapped = format!(r#"{{"tool_error":{source}}}"#);
			assert_eq!(Data::parse(wrapped.as_bytes()).unwrap_err(), Error::Depth);
			let envelope = data!({"tool_error":source});
			let h = [ask(1, "x", data!(0)), Answer(1, Err(envelope))];
			assert_eq!(
				replay(&js("return request('x',0).catch(e=>e.tool_error)"), &h).unwrap().outcome,
				Done(data!(source))
			);
		} else {
			assert_eq!(parsed.unwrap_err(), Error::Depth);
			assert_eq!(Data::new(&input).unwrap_err(), Error::Depth);
		}
	}
	assert_eq!(run("return 1+2").unwrap().outcome, Done(data!(3)));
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
				let h = [ask(1, "x", data!(n)), ok(1, n + 1)];
				ready.wait();
				assert_eq!(ENGINE.replay(&p, &data!(n), &h, Limits::CODE).unwrap().outcome, Done(data!([n + 1, n])));
			});
		}
	});
}

#[test]
fn code_fixtures_and_the_shared_meter() {
	for (p, input, h, value, steps) in [
		(js("return (async()=>1+2)()"), data!(null), vec![], data!(3), 4_230_621),
		(ts("const x: number = 3; return x"), data!(null), vec![], data!(3), 4_178_416),
		(js(REVERSE), data!(null), history(), data!([40, 30]), 4_631_199),
		(js(SEQUENTIAL), data!(10), sequential(10), data!(10), 4_592_353),
		(js(SEQUENTIAL), data!(50), sequential(50), data!(50), 5_885_433),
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
		assert_eq!(run(body).unwrap().outcome, Done(data!(null)));
	}
	assert_eq!(
		run("var local = 1; return [this===undefined, arguments.length, 'local' in globalThis]").unwrap().outcome,
		Done(data!([true, 0, false]))
	);
	for body in ["request('a',0)", "request('a',0); return 3"] {
		let r = run(body).unwrap();
		assert_eq!(r.outcome, Failed(Fault::Unsettled));
		assert_eq!((r.issued, r.open), (1, vec![1]));
	}
	let p = js("await request('a',0)");
	assert_eq!(replay(&p, &[]).unwrap().outcome, Waiting(vec![req(1, "a", data!(0))]));
	assert_eq!(replay(&p, &[ask(1, "a", data!(0)), ok(1, 9)]).unwrap().outcome, Done(data!(null)));
}

#[test]
fn cut_counts_through_the_end_under_fuel() {
	let r = run("return 'x'.repeat(300000)").unwrap();
	assert_eq!(r.outcome, Cut { prefix: format!("\"{}", "x".repeat(262143)), full_bytes: 300002 });
	let p = js(r#"return {"a":"😀\n\t\u0000","b":[true,-0,1e-7]}"#);
	let text = r#"{"a":"😀\n\t\u0000","b":[true,0,1e-7]}"#;
	for i in [0, 1, 7, 8, 9, 10, 11, text.len() - 1, text.len()] {
		let r = ENGINE.replay(&p, &data!(null), &[], Limits { output: i as u64, ..Limits::CODE }).unwrap();
		if i == text.len() {
			assert_eq!(r.outcome, Done(Data::parse(text.as_bytes()).unwrap()));
		} else {
			assert_eq!(
				r.outcome,
				Cut { prefix: text[..text.floor_char_boundary(i)].into(), full_bytes: text.len() as u64 }
			);
		}
	}
	let tiny = Limits { output: 1, ..Limits::CODE };
	let result = |src: &str| ENGINE.replay(&js(src), &data!(null), &[], tiny).unwrap();
	assert_eq!(result("return ['too big',NaN]").outcome, Failed(Fault::InvalidResult));
	assert_eq!(result("return ['too big',()=>0]").outcome, Failed(Fault::InvalidResult));
	assert_eq!(result(r#"return ["too big","\ud800"]"#).outcome, Failed(Fault::InvalidResult));
	assert_eq!(result("let v=1; for(let i=0;i<64;i++)v=[v];return [1,v]").outcome, Failed(Fault::Depth));
	let big = result("return 'x'.repeat(300000)");
	assert!(big.steps > result("return 'x'.repeat(300)").steps);
	assert_eq!(
		ENGINE
			.replay(&js("return 'x'.repeat(300000)"), &data!(null), &[], Limits { fuel: big.steps - 1, ..tiny })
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
	for answer in [Ok(data!("\n")), Err(data!("\n"))] {
		let h = [ask(1, "a", data!(0)), Answer(1, answer)];
		let size = |answer| ENGINE.replay(&p, &data!(null), &h, Limits { answer, ..Limits::CODE });
		assert_eq!(size(3).unwrap_err(), Error::AnswerSize);
		assert_eq!(size(4).unwrap().outcome, Done(data!("\n")));
	}
}

#[test]
fn uncaught_preserves_only_the_original_rejection() {
	let same = data!({"code":"failed","message":"missing"});
	let h = [ask(1, "x", data!(0)), Answer(1, Err(same.clone())), ask(2, "x", data!(0)), Answer(2, Err(same))];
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
		("1;\renum E { A }", 1),
		("1;\r\nenum E { A }", 1),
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
	let r = replay(&p, &[ask(1, "a", data!(0)), ok(1, 5)]).unwrap();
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
	let id = ENGINE.code_id(&p, Limits::CODE);
	let mut old = id.clone();
	old.engine.release = "old".into();
	let r = replay(&p, &[ask(1, "a", data!(0))]).unwrap();
	assert_eq!(r.outcome, Waiting(vec![]));
	let saved: Replay = serde_json::from_slice(&serde_json::to_vec(&r).unwrap()).unwrap();
	assert!(r.agrees_with(&id, &saved, &id));
	let changed = Replay { steps: r.steps + 1, ..r.clone() };
	assert!(!r.agrees_with(&id, &changed, &id));
	assert!(r.agrees_with(&id, &changed, &old));
	for other in [
		Replay { issued: 2, ..r.clone() },
		Replay { open: vec![2], ..r.clone() },
		Replay { log: vec![], ..r.clone() },
		Replay { outcome: Done(data!(null)), ..r.clone() },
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
	let failed = replay(&p, &[ask(1, "x", data!(0)), ok(1, 5)]).unwrap();
	assert_eq!(failed.log, [r#""a\nb" {"a":[true,1]} null"#, "", "3"]);
	assert!(matches!(failed.outcome, Failed(Fault::Uncaught { .. })));
	assert_eq!(
		run("return [Object.getOwnPropertyNames(console), Object.getPrototypeOf(console)]").unwrap().outcome,
		Done(data!([["log"], null]))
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
		assert_eq!(r.outcome, Done(data!(true)));
		assert_eq!(r.log, ["1", "[truncated]"]);
	}
	let three = js("console.log(1);console.log(2);console.log(3)");
	for (log_lines, log_bytes, expected) in
		[(2, 1024, vec!["1", "[truncated]"]), (16, 4, vec!["1", "2"]), (0, 1024, vec![])]
	{
		let r = ENGINE.replay(&three, &data!(null), &[], Limits { log_lines, log_bytes, ..Limits::CODE }).unwrap();
		assert_eq!(r.log, expected);
	}
	let p = js("console.log(1); console.log(2); console.log('long string')");
	assert_eq!(
		ENGINE.replay(&p, &data!(null), &[], Limits { log_bytes: 14, ..Limits::CODE }).unwrap().log,
		["1", "[truncated]"]
	);
}

#[test]
fn bindings_are_frozen_and_removed_before_the_body() {
	let bindings = data!([{"path":["task_board","list_items"],"name":"task-board__list_items"}]);
	let prelude = r#"
	const api = (() => {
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
	return Promise.all([api.task_board.list_items(input.query), api.call("task-board__list_items",{})])
	"#)
	};
	let input = data!({"query":{"id":7}});
	let names = "task-board__list_items";
	let asks = vec![req(1, names, data!({"id":7})), req(2, names, data!({}))];
	assert_eq!(ENGINE.replay(&p, &input, &[], Limits::CODE).unwrap().outcome, Waiting(asks));
	for (source, msg) in
		[("api.call('unknown-name',{})", "unknown-name"), ("api.task_board.list_items([])", "expected an object")]
	{
		p.source = source.into();
		assert!(
			matches!(replay(&p,&[]).unwrap().outcome,Failed(Fault::Uncaught{message,line:1,..}) if message.contains(msg))
		);
	}
	p.bindings = data!("x".repeat(65535));
	assert_eq!(replay(&p, &[]).unwrap_err(), Error::InputSize);
	p.bindings = data!("x".repeat(65534));
	p.prelude = String::new();
	p.source = "return input".into();
	assert_eq!(ENGINE.replay(&p, &input, &[], Limits::CODE).unwrap().outcome, Done(input));
}

#[test]
fn faults_do_not_hide_unused_history() {
	for p in [js("throw Error('oops')"), js("return NaN"), ts("enum X { A }")] {
		assert!(matches!(replay(&p, &[ask(1, "x", data!(0))]), Err(Error::Mismatch { entry: 1, .. })));
		assert!(matches!(replay(&p, &[ok(1, 5)]), Err(Error::Mismatch { entry: 1, .. })));
	}
	let p = js("await request('x',0); throw 'bad'");
	let mut h = vec![ask(1, "x", data!(0)), ok(1, 5)];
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
	let mut total = 0;
	for answered in 0..=50 {
		let r = ENGINE.replay(&p, &data!(50), &h[..2 * answered], Limits::CODE).unwrap();
		total += r.steps;
		if answered == 50 {
			assert_eq!(r.outcome, Done(data!(50)));
			assert_eq!(r.issued, 50);
			assert!(r.open.is_empty());
		} else {
			let next = answered as u32 + 1;
			assert_eq!(r.outcome, Waiting(vec![req(next, "x", data!(answered))]));
			assert_eq!(r.open, [next]);
			assert_eq!(r.issued, next);
		}
	}
	assert_eq!(total, 259_484_468);
}

#[test]
fn every_issued_request_is_open_when_the_batch_exceeds_the_host_budget() {
	let p = js("const name='x'.repeat(65536), value='a'.repeat(40000);
		return Promise.all(Array.from({length:50}, () => request(name, value)))");
	let r = replay(&p, &[]).unwrap();
	let h: Vec<_> = (1..=39).map(|n| ask(n, &"x".repeat(65536), data!("a".repeat(40000)))).collect();
	for size in [1, 39] {
		assert!(matches!(replay(&p, &h[..size]), Err(Error::Mismatch { entry: 1, actual: None, .. })));
	}
	assert_eq!(r.outcome, Failed(Fault::InvalidRequest));
	assert_eq!(r.issued, 50);
	assert_eq!(r.open, (1..=50).collect::<Vec<_>>());
}

#[test]
fn a_rejected_tool_is_a_program_fault_at_the_call_site() {
	let h = [ask(1, "read", data!(0)), Answer(1, Err(data!({"message":"missing"})))];
	for body in ["return tools.read(0)", "return await tools.read(0)"] {
		let p = Program::with_tools(Language::Js, &format!("\n{body}"), &["read"]).unwrap();
		let r = replay(&p, &h).unwrap();
		assert!(matches!(r.outcome, Failed(Fault::Uncaught { answer: Some(1), line: 2, .. })));
	}
}

#[test]
fn code_has_its_own_fuel_for_each_replay() {
	let p = js("let i=0; while (i<500000) i++; return i");
	let r = replay(&p, &[]).unwrap();
	assert_eq!(r.outcome, Done(data!(500_000)));
	assert!(r.steps > Limits::CONTRACT.fuel);
	assert_eq!(replay(&p, &[]).unwrap(), r);
	let reduced = Limits { fuel: Limits::CONTRACT.fuel, ..Limits::CODE };
	assert_eq!(ENGINE.replay(&p, &data!(null), &[], reduced).unwrap().outcome, Failed(Fault::Steps));
}

#[test]
fn simple_loops_are_metered_by_work_done() {
	for n in [10_000, 100_000] {
		let r = run(&format!("let i=0; while(i<{n}) i++; return i")).unwrap();
		assert_eq!(r.outcome, Done(data!(n)));
		if n == 10_000 {
			assert!(r.steps < 20_000_000, "{} units", r.steps);
		}
	}
	assert_eq!(run("for(;;){}").unwrap().outcome, Failed(Fault::Steps));
}

#[test]
fn a_handled_helper_error_does_not_locate_the_next_rejection() {
	let p = Program {
		prelude: "function helper(){throw 'caught'}".into(),
		..js("try { helper() } catch {}\nawait new Promise((_, reject) => reject('mine'))")
	};
	let r = replay(&p, &[]).unwrap();
	assert_eq!(r.outcome, Failed(Fault::Uncaught { message: "mine".into(), line: 2, column: 40, answer: None }));
}

#[test]
fn a_settled_executor_cannot_locate_a_later_rejection() {
	let r = run("new Promise(resolve=>{resolve(1); throw 'caught'});\nawait new Promise((_,reject)=>reject('mine'))")
		.unwrap();
	assert_eq!(r.outcome, Failed(Fault::Uncaught { message: "mine".into(), line: 2, column: 37, answer: None }));
}

#[test]
fn a_helper_failure_preserves_the_turn_after_an_answer() {
	let p = Program {
		prelude: "function helper(){throw Error('unknown')}".into(),
		..js("console.log(await request('a',0));\nhelper()")
	};
	let r = replay(&p, &[ask(1, "a", data!(0)), ok(1, 7)]).unwrap();
	assert!(matches!(r.outcome, Failed(Fault::Uncaught { line: 2, column: 7, answer: None, .. })));
	assert_eq!((r.issued, r.open), (1, vec![]));
	assert_eq!(r.log, ["7"]);
	assert!(r.steps > 0);
}

#[test]
fn helpers_keep_the_nearest_call_across_jobs() {
	for prelude in [
		"async function helper(){ await 0; throw 'later' }",
		"function helper(){return Promise.resolve().then(()=>Promise.reject('later'))}",
		"async function helper(){await 0; return new Promise((_, reject) => reject('later'))}",
		"function helper(){ missing() }",
	] {
		let p = Program { prelude: prelude.into(), ..js("function nested(){\n  return helper()\n}\nreturn nested()") };
		let r = replay(&p, &[]).unwrap();
		let Failed(Fault::Uncaught { line, column, .. }) = r.outcome else { panic!() };
		assert_eq!((line, column), (2, 3), "{prelude}");
	}
}

#[test]
fn resource_faults_in_helpers_belong_to_the_body() {
	for (code, fault) in
		[("new Uint8Array(60*1024*1024)", Fault::Memory), ("helper()", Fault::Depth), ("for(;;){}", Fault::Steps)]
	{
		let p = Program { prelude: format!("function helper(){{{code}}}"), ..js("helper()") };
		let limits = Limits { fuel: 30_000_000, ..Limits::CODE };
		assert_eq!(ENGINE.replay(&p, &data!(null), &[], limits).unwrap().outcome, Failed(fault));
	}
}

#[test]
fn invalid_json_in_the_body_throws_at_the_call() {
	for (text, word) in [(r#"{"a":1,"a":2}"#, "duplicate"), ("1e999", "number"), ("9007199254740992", "number")] {
		let call = format!("JSON.parse('{text}')");
		let caught = run(&format!("try {{ {call} }} catch(e) {{ return e instanceof SyntaxError }}")).unwrap();
		assert_eq!(caught.outcome, Done(data!(true)));
		let Failed(Fault::Uncaught { message, line, column, .. }) = run(&format!("1;\n{call}")).unwrap().outcome else {
			panic!()
		};
		assert!(message.starts_with("SyntaxError") && message.contains(word));
		assert_eq!((line, column), (2, 11));
	}
}

#[test]
fn a_terminal_turn_consumes_none_of_its_requests() {
	for src in [
		"request('a',0); return 3",
		"request('a',0)",
		"request('a',0); throw 'boom'",
		"Promise.reject('boom'); request('a',0); return 3",
	] {
		let h = [ask(1, "a", data!(0)), ok(1, 1)];
		for size in [1, 2] {
			assert!(
				matches!(replay(&js(src), &h[..size]), Err(Error::Mismatch { entry: 1, actual: None, .. })),
				"{src}"
			);
		}
	}
}

#[test]
fn the_first_unused_ask_can_follow_an_answer() {
	let p = js("await request('x',0); request('a',0); throw 'boom'");
	let h = [ask(1, "x", data!(0)), ok(1, 1), ask(2, "a", data!(0))];
	assert!(matches!(replay(&p, &h), Err(Error::Mismatch { entry: 3, actual: None, .. })));
	let r = replay(&p, &h[..2]).unwrap();
	assert_eq!((r.issued, r.open), (2, vec![2]));
}

#[test]
fn an_answered_request_need_not_be_awaited() {
	let h = [ask(1, "a", data!({})), ask(2, "b", data!({})), ok(1, 2), ok(2, 3)];
	for (src, want) in [
		("request('a',{});return await request('b',{})", 3),
		("const a=request('a',{});return (await request('b',{}))+(await a)", 5),
	] {
		let p = js(src);
		assert_eq!(replay(&p, &h).unwrap().outcome, Done(data!(want)));
		assert_eq!(replay(&p, &h[..3]).unwrap().open, [2]);
		let first_b = replay(&p, &[h[0].clone(), h[1].clone(), ok(2, 3)]).unwrap();
		assert_eq!(first_b.open, [1]);
		assert_eq!(first_b.outcome, if want == 3 { Failed(Fault::Unsettled) } else { Waiting(vec![]) });
	}
}

#[test]
fn unused_asks_are_checked_on_every_fault() {
	for (p, fault) in [
		(js("for(;;){}"), Fault::Steps),
		(js("new Uint8Array(60*1024*1024)"), Fault::Memory),
		(js("function f(){f()} f()"), Fault::Depth),
		(js("return new Promise(()=>{})"), Fault::Unsettled),
		(js("for(let i=0;i<51;i++) request('x',0)"), Fault::RequestLimit),
		(js("request('',0)"), Fault::InvalidRequest),
		(js("return NaN"), Fault::InvalidResult),
	] {
		let limits = Limits { fuel: 50_000_000, ..Limits::CODE };
		let check = |h: &[Entry]| ENGINE.replay(&p, &data!(null), h, limits);
		assert_eq!(check(&[]).unwrap().outcome, Failed(fault));
		assert!(matches!(check(&[ask(1, "x", data!(0))]), Err(Error::Mismatch { entry: 1, actual: None, .. })));
	}
}

#[test]
fn result_order_is_visible_even_inside_arrays() {
	let p = js("return [{a:1,b:2}]");
	let id = ENGINE.code_id(&p, Limits::CODE);
	let r = replay(&p, &[]).unwrap();
	let reordered = Replay { outcome: Done(data!([{"b":2,"a":1}])), ..r.clone() };
	assert!(!r.agrees_with(&id, &reordered, &id));
	let p = js("return request('x',[{a:1,b:2}])");
	let id = ENGINE.code_id(&p, Limits::CODE);
	let r = replay(&p, &[]).unwrap();
	let reordered = Replay { outcome: Waiting(vec![req(1, "x", data!([{"b":2,"a":1}]))]), ..r.clone() };
	assert!(!r.agrees_with(&id, &reordered, &id));
	let same = Replay { outcome: Waiting(vec![req(1, "x", data!([{"a":1.0,"b":2}]))]), ..r.clone() };
	assert!(r.agrees_with(&id, &same, &id));
}

#[test]
fn compact_data_round_trips_as_ordered_json() {
	let raw = br#" { "z" : [1.0, -0.0, 0.0000001], "a":"private\n" } "#;
	let data = Data::parse(raw).unwrap();
	let text = r#"{"z":[1,-0,1e-7],"a":"private\n"}"#;
	assert_eq!(data.as_str(), text);
	assert_eq!(data.len(), text.len());
	assert_eq!(Data::new(&data.to_json()).unwrap(), data);
	assert!(!format!("{data:?}").contains("private"));
	let answer = Answer(1, Ok(data.clone()));
	let encoded = serde_json::to_string(&answer).unwrap();
	assert_eq!(encoded, format!(r#"{{"Answer":[1,{{"Ok":{}}}]}}"#, text.replace("-0,", "-0.0,")));
	assert_eq!(serde_json::from_str::<Entry>(&encoded).unwrap(), answer);
	assert_eq!(serde_json::from_str::<Data>(text).unwrap(), data);
	assert!(serde_json::from_str::<Data>("9007199254740992").is_err());
	assert_eq!(Data::parse(b"9007199254740992"), Err(Error::InvalidJson));
	assert_eq!(Data::parse(b"9007199254740991").unwrap().len(), 16);
	assert_eq!(Data::parse(b"1.0").unwrap(), data!(1));
	assert_ne!(Data::parse(b"-0").unwrap(), data!(0));
	let h = [ask(1, "x", Data::parse(br#"{"b":-0,"a":1.0}"#).unwrap()), ok(1, 4)];
	assert_eq!(replay(&js("return request('x',{a:1,b:0})"), &h).unwrap().outcome, Done(data!(4)));
}

#[test]
fn binding_identity_includes_nested_property_order() {
	let mut p = js("return 1");
	p.bindings = data!({"outer":{"a":1,"b":2}});
	let id = ENGINE.code_id(&p, Limits::CODE);
	let r = replay(&p, &[]).unwrap();
	p.bindings = data!({"outer":{"b":2,"a":1}});
	let changed = ENGINE.code_id(&p, Limits::CODE);
	assert_ne!(id.bindings_sha256, changed.bindings_sha256);
	assert!(!r.agrees_with(&id, &r, &changed));
}

#[test]
fn compare_program_identity_and_each_fuel_limit() {
	let p = js("return 1");
	let id = ENGINE.code_id(&p, Limits::CODE);
	let r = replay(&p, &[]).unwrap();
	let changed = Replay { steps: r.steps + 1, ..r.clone() };
	for change in [
		|c: &mut CodeId| c.engine.abi.push('2'),
		|c: &mut CodeId| c.engine.profile.push('2'),
		|c: &mut CodeId| c.language = Language::Ts,
		|c: &mut CodeId| c.source_sha256[0] ^= 1,
		|c: &mut CodeId| c.prelude_sha256[0] ^= 1,
		|c: &mut CodeId| c.bindings_sha256[0] ^= 1,
	] {
		let mut other = id.clone();
		change(&mut other);
		assert!(!r.agrees_with(&id, &r, &other));
	}
	for change in [
		|c: &mut CodeId| c.engine.release.push('2'),
		|c: &mut CodeId| c.engine.runtime.push('2'),
		|c: &mut CodeId| c.engine.metering.push('2'),
	] {
		let mut other = id.clone();
		change(&mut other);
		assert!(r.agrees_with(&id, &changed, &other));
		other.limits.fuel = r.steps;
		assert!(!r.agrees_with(&id, &changed, &other));
		assert!(!changed.agrees_with(&other, &r, &id));
	}
}

fn uncaught_at(p: &Program, history: &[Entry], expected: u32) {
	let r = replay(p, history).unwrap();
	let Failed(Fault::Uncaught { line, column, message, .. }) = r.outcome else { panic!("expected an uncaught error") };
	assert_eq!(line, expected, "{message} at {line}:{column}");
}

#[test]
fn finally_keeps_the_failed_call() {
	let p = Program {
		prelude: "function helper(){ throw 'failed' }".into(),
		..js("function f() {\n  helper()\n}\ntry { f() } finally { console.log(0) }")
	};
	uncaught_at(&p, &[], 2);
}

#[test]
fn finally_does_not_move_a_failure_to_the_next_statement() {
	uncaught_at(&js("try {\n missing();\n next();\n} finally { 1 }"), &[], 2);
}

#[test]
fn promise_finally_keeps_the_failed_call() {
	for body in [
		"const p = helper()\nreturn p.finally(() => {})",
		"const p = helper()\nreturn await p.finally(async () => { await 0 })",
		"const p = helper()\nawait p.finally(() => {}).finally(() => {})",
	] {
		let p = Program { prelude: "async function helper(){ await 0; throw 'later' }".into(), ..js(body) };
		uncaught_at(&p, &[], 1);
	}
}

#[test]
fn finally_can_await_another_tool() {
	let h = [ask(1, "a", data!(0)), Answer(1, Err(data!("first"))), ask(2, "b", data!(0)), ok(2, 1)];
	for body in [
		"try {\n await tools.a(0)\n} finally {\n await tools.b(0)\n}",
		"const p =\n tools.a(0)\nreturn await p.finally(() =>\n tools.b(0))",
		"async function* g() {\n  const p = tools.a(0)\n  await p.finally(() =>\n    tools.b(0))\n}\nreturn g().next()",
		"async function* g() {\n  try { await tools.a(0) }\n  finally {\n    await tools.b(0) }\n}\nreturn g().next()",
	] {
		let p = Program::with_tools(Language::Js, body, &["a", "b"]).unwrap();
		assert_eq!(replay(&p, &h[..2]).unwrap().outcome, Waiting(vec![req(2, "b", data!(0))]));
		uncaught_at(&p, &h, 2);
		let mut rejected = h.clone();
		rejected[3] = Answer(2, Err(data!("second")));
		uncaught_at(&p, &rejected, 4);
	}
}

fn check_loop_failure(source: &str, expected_line: u32) -> Replay {
	let r = run(source).unwrap();
	let Failed(Fault::Uncaught { ref message, line, column, .. }) = r.outcome else { panic!() };
	assert!(message.contains("missing"), "{message} at {line}:{column}");
	assert_eq!((line, column), (expected_line, 3));
	r
}

#[test]
fn helpers_can_close_array_iterators_without_return() {
	for helper in ["map(x => x)", "filter(x => x)", "take(2)", "drop(1)", "flatMap(x => [x])"] {
		let source = format!("for (const x of [1, 2].values().{helper}) break; return 42");
		assert_eq!(run(&source).unwrap().outcome, Done(data!(42)), "{helper}");
	}
}

#[test]
fn concat_closes_only_a_live_source_and_returns_a_done_result() {
	let r = run("for (const x of Iterator.concat([1], [2])) break; return Iterator.concat([]).return().done").unwrap();
	assert_eq!(r.outcome, Done(data!(true)));
	for methods in [
		"next() {throw 'failed'}, return() {console.log(1); return {}}",
		"next() {return {value:1}}, return() {throw 'failed'}",
	] {
		let source = format!(
			"const rows = {{ [Symbol.iterator]() {{ return this }}, {methods} }};\n\
			 const it = Iterator.concat(rows);\n\
			 try {{it.next(); it.return()}} catch (e) {{console.log(e)}}\n\
			 return [it.next().done, it.return().done]"
		);
		let r = run(&source).unwrap();
		assert_eq!(r.log, ["\"failed\""]);
		assert_eq!(r.outcome, Done(data!([true, true])));
	}
}

#[test]
fn closing_a_generator_keeps_the_loop_failure() {
	let source = "function* rows() {\n  try {\n    yield 1\n  } finally {\n    closeRows()\n  }\n}\n\
	              for (const row of rows())\n  missing()";
	check_loop_failure(source, 9);
}

fn closing_iterator(close: &str) -> String {
	format!(
		"const rows = {{ [Symbol.iterator]() {{ return this }}, next() {{ return {{done:false}} }},\n\
	         {close} }};\nfor (const row of rows)\n  missing()"
	)
}

#[test]
fn a_failed_body_takes_precedence_over_an_unhandled_close_rejection() {
	for statement in [
		"for (const row of rows) fail()",
		"const [{0: x}] = rows",
		"[target.x] = rows",
		"Array.from(rows, fail)",
		"Object.fromEntries(rows)",
		"new Map(rows)",
		"new (class extends Set { add() { fail() } })(rows)",
		"Object.groupBy(rows, fail)",
		"Map.groupBy(rows, fail)",
		"rows.every(fail)",
		"rows.find(fail)",
		"rows.some(fail)",
		"rows.forEach(fail)",
		"rows.reduce(fail, 0)",
		"rows.map(fail).next()",
		"rows.filter(fail).next()",
		"rows.flatMap(fail).next()",
		"for (const x of rows.flatMap(() => [1])) fail()",
	] {
		for close in [
			"async return() { console.log(1); await 0; return {} }",
			"return() { console.log(1); throw 'closed' }",
			"async return() { console.log(1); await 0; throw 'closed' }",
		] {
			let source = format!(
				"function fail() {{\n  missing()\n}}\n\
				 const target = {{ set x(v) {{ fail() }} }};\n\
				 const rows = {{ __proto__: Iterator.prototype,\n\
				   next() {{ return {{ value: {{ get 0() {{ fail() }} }} }} }},\n\
				   {close} }};\n{statement}"
			);
			assert_eq!(check_loop_failure(&source, 2).log, ["1"], "{statement}, {close}");
		}
	}
}

#[test]
fn a_rejected_request_keeps_its_number_when_close_also_rejects() {
	let source =
		closing_iterator("async return() { await 0; throw 'closed' }").replace("missing()", "await request('read', 0)");
	let h = [ask(1, "read", data!(0)), Answer(1, Err(data!("refused")))];
	let Failed(Fault::Uncaught { message, line, column, answer }) = replay(&js(&source), &h).unwrap().outcome else {
		panic!()
	};
	assert_eq!((message.as_str(), line, column, answer), ("refused", 4, 16, Some(1)));
}

#[test]
fn closing_an_iterator_can_suspend_without_losing_the_loop_failure() {
	let source = closing_iterator("async return() { try { return {} } finally { await 0 } }");
	check_loop_failure(&source, 4);
}

#[test]
fn closing_an_iterator_can_handle_its_own_error() {
	let source = closing_iterator("return() { try { closeRows() } catch {} return {} }");
	check_loop_failure(&source, 4);
}

#[test]
fn closing_after_a_break_reports_the_cleanup_failure() {
	let p = js("function* rows() { try { yield 1 } finally {\n closeRows() } }\nfor (const row of rows()) break");
	uncaught_at(&p, &[], 2);
}

fn check_flat_map_failure(close: &str) {
	let source = format!(
		"const inner = {{ [Symbol.iterator]() {{ return this }},\nnext() {{\n  missing() }},\n{close}\n}};\n\
		 for (const x of [1].values().flatMap(() => inner)) {{}}"
	);
	assert!(check_loop_failure(&source, 3).log.is_empty());
}

#[test]
fn flat_map_keeps_the_inner_failure_when_close_suspends() {
	check_flat_map_failure("async return() { console.log(1); try { return {} } finally { await 0 } }");
}

#[test]
fn flat_map_keeps_the_inner_failure_when_close_throws() {
	check_flat_map_failure("return() { console.log(1); closeRows() }");
}

#[test]
fn flat_map_keeps_the_inner_failure_when_close_catches() {
	check_flat_map_failure("return() { console.log(1); try { closeRows() } catch {} return {} }");
}

#[test]
fn flat_map_skips_return_on_an_exhausted_inner_iterator() {
	let source = "const inner = { next() { return { done: true } },\n\
	              return() { console.log(1); throw 'closed' } };\n\
	              for (const x of [1].values().flatMap(() => inner)) {}\n  missing()";
	assert!(check_loop_failure(source, 4).log.is_empty());
}

#[test]
fn flat_map_closes_inner_then_outer_once() {
	for (inner, outer, expected) in [
		("return {}", "throw 'outer'", Some(("outer", 2))),
		("throw 'inner'", "throw 'outer'", Some(("inner", 4))),
		("return {get done() {throw 'unused'}}", "return {}", None),
	] {
		let source = format!(
			"const outer = {{ __proto__: Iterator.prototype, next() {{return {{value:1}}}},\n\
			 return() {{console.log(1); {outer}}} }};\n\
			 const inner = {{next() {{return {{value:2}}}},\n\
			 return() {{console.log(2); {inner}}} }};\n\
			 for (const x of outer.flatMap(() => inner)) break; return 42"
		);
		let r = run(&source).unwrap();
		assert_eq!(r.log, ["2", "1"], "{inner}, {outer}");
		if let Some(expected) = expected {
			let Failed(Fault::Uncaught { message, line, .. }) = r.outcome else { panic!() };
			assert_eq!((message.as_str(), line), expected);
		} else {
			assert_eq!(r.outcome, Done(data!(42)));
		}
	}
}

#[test]
fn flat_map_issues_one_request_when_an_inner_close_throws() {
	let p = js("let pending;
		const inner = {next() {return {value:1}}, return() {pending = request('close', 0); throw 1}};
		try { for (const x of [1].values().flatMap(() => inner)) break } catch {}
		return await pending");
	assert_eq!(replay(&p, &[]).unwrap().outcome, Waiting(vec![req(1, "close", data!(0))]));
	assert_eq!(replay(&p, &[ask(1, "close", data!(0)), ok(1, 42)]).unwrap().outcome, Done(data!(42)));
}

#[test]
fn flat_map_does_not_resume_after_the_inner_next_fails() {
	let source = "const outer = { __proto__: Iterator.prototype, next() {return {value:1}},
			return() {console.log(1); return {}} };
		const inner = {next() {throw 2}, return() {console.log(3); return {}}};
		const it = outer.flatMap(() => inner);
		try {it.next()} catch(e) {console.log(e)}
		return [it.next().done, it.return().done]";
	let r = run(source).unwrap();
	assert_eq!(r.log, ["1", "2"]);
	assert_eq!(r.outcome, Done(data!([true, true])));
}

#[test]
fn flat_map_reads_inner_next_once() {
	let source = "let n = 0;
		const inner = {get next() {console.log(1); return () => ({done:n++ > 0, value:42})}};
		return [1].values().flatMap(() => inner).toArray()";
	let r = run(source).unwrap();
	assert_eq!(r.log, ["1"]);
	assert_eq!(r.outcome, Done(data!([42])));
}

#[test]
fn invalid_iterator_results_point_to_the_loop_or_its_exit() {
	for (keyword, symbol) in [("for", "iterator"), ("for await", "asyncIterator")] {
		for (value, expected) in [("1", 2), ("{}", 3)] {
			let source = format!(
				"const rows = {{ [Symbol.{symbol}]() {{return this}}, next() {{return {value}}}, return() {{return 1}} }};\n\
				 {keyword} (const x of rows) {{\n  if (!x) break;\n  missing()\n}}"
			);
			uncaught_at(&js(&source), &[], expected);
		}
		uncaught_at(&js(&format!("let y = 1;\n{keyword} (const x of 42) {{}}")), &[], 2);
	}
}

#[test]
fn empty_reduce_throws_without_closing() {
	let r = run("const rows = {__proto__:Iterator.prototype, next(){return {done:true}}, return(){console.log(1)}};
		try {rows.reduce(() => 1)} catch(e) {return e instanceof TypeError}")
	.unwrap();
	assert_eq!(r.outcome, Done(data!(true)));
	assert!(r.log.is_empty());
}

#[test]
fn callers_do_not_close_an_iterator_when_next_fails() {
	for (method, calls) in [
		("get next() {throw 2}", &["Object.fromEntries(rows)", "rows.map(x => x)", "rows.reduce(x => x)"][..]),
		("next() {throw 2}", &["Object.fromEntries(rows)", "[...rows]", "new AggregateError(rows)"][..]),
	] {
		for call in calls {
			let source = format!(
				"const rows = {{__proto__: Iterator.prototype, {method}, return() {{console.log(1); return {{}}}}}};
				 try {{{call}}} catch(e) {{return e}}"
			);
			let r = run(&source).unwrap();
			assert_eq!(r.outcome, Done(data!(2)));
			assert!(r.log.is_empty(), "{method}, {call}");
		}
	}
}

#[test]
fn yield_star_checks_close_before_reporting_a_missing_throw() {
	for (prefix, symbol) in [("", "iterator"), ("async ", "asyncIterator")] {
		let source = format!(
			"const rows = {{[Symbol.{symbol}]() {{return this}}, next() {{return {{value:1}}}},\n\
			 {prefix}return() {{console.log(arguments.length); return 1}} }};\n\
			 {prefix}function* g() {{\n  yield* rows\n}}\n\
			 const it = g(); await it.next(); return it.throw(42)"
		);
		let r = run(&source).unwrap();
		assert_eq!(r.log, ["0"]);
		let Failed(Fault::Uncaught { line, message, .. }) = r.outcome else { panic!() };
		assert_eq!(line, 4);
		assert!(message.starts_with("TypeError") && message.contains("object"), "{message}");
	}
}

fn check_set_close(method: &str, key: i32) {
	let other = format!(
		"const other = {{ size: 1, has() {{}}, keys() {{ return {{\n\
		 next() {{ return {{ done: false, value: {key} }} }},\n\
		 return() {{ throw 'closed' }} }} }} }};"
	);
	let call = format!("new Set([1, 2]).{method}(other)");
	let source = format!("{other}\n{call}\n  missing()");
	let Failed(Fault::Uncaught { message, line, .. }) = run(&source).unwrap().outcome else { panic!() };
	assert_eq!((message.as_str(), line), ("closed", 3));

	let caught = format!("{other}\ntry {{ {call} }} catch {{}}\n  missing()");
	check_loop_failure(&caught, 5);
}

#[test]
fn is_disjoint_from_propagates_close_failure_on_a_shared_key() {
	check_set_close("isDisjointFrom", 1);
}

#[test]
fn is_superset_of_propagates_close_failure_on_a_missing_key() {
	check_set_close("isSupersetOf", 3);
}

#[test]
fn an_async_generator_keeps_the_rejected_call() {
	let p = js("async function* g() {\n  const p = Promise.reject('first')\n  await p\n}\nreturn g().next()");
	uncaught_at(&p, &[], 2);
}

#[test]
fn a_completed_async_generator_keeps_the_rejection_passed_to_return() {
	let p = js(
		"async function* g() {}\nconst it = g(); await it.next()\nconst p = Promise.reject('first')\nreturn it.return(p)",
	);
	uncaught_at(&p, &[], 3);
}

fn async_rows(body: &str) -> Program {
	js(&format!(
		"let done = false;\nasync function* rows() {{\n try {{yield 1}} finally {{\n  await request('close', 0); done = true\n }}\n}}\n{body}"
	))
}

#[test]
fn shared_async_generator_finishes_three_early_exits() {
	let p = js("async function* rows() {
  for (const id of await request('list', 0)) yield id
  await request('list', 1)
}
const it = rows()
await Promise.all([1, 2, 3].map(async () => {
  for await (const id of it) break
}))
return 'done'");
	let h = [ask(1, "list", data!(0)), Answer(1, Ok(data!([7]))), ask(2, "list", data!(1)), Answer(2, Ok(data!([])))];
	assert_eq!(replay(&p, &[]).unwrap().outcome, Waiting(vec![req(1, "list", data!(0))]));
	assert_eq!(replay(&p, &h[..2]).unwrap().outcome, Waiting(vec![req(2, "list", data!(1))]));
	assert_eq!(replay(&p, &h).unwrap().outcome, Done(data!("done")));
}

#[test]
fn shared_async_generator_finishes_three_readers_on_an_empty_page() {
	let p = js("async function* rows() { for (const id of await request('list', 0)) yield id }
const it = rows()
let n = 0
await Promise.all([1, 2, 3].map(async () => { for await (const id of it) n++ }))
return n");
	let h = [ask(1, "list", data!(0)), Answer(1, Ok(data!([])))];
	assert_eq!(replay(&p, &h).unwrap().outcome, Done(data!(0)));
}

#[test]
fn async_generator_drains_queued_reads_after_cleanup() {
	let p = async_rows(
		"async function* g() {for await (const x of rows()) yield x}
		const it = g(); await it.next();
		const [last, a, b] = await Promise.all([it.return(3), it.next(), it.next()])
		return [done, last.value, last.done, a.done, b.done]",
	);
	assert_eq!(replay(&p, &[]).unwrap().outcome, Waiting(vec![req(1, "close", data!(0))]));
	let h = [ask(1, "close", data!(0)), ok(1, 0)];
	assert_eq!(replay(&p, &h).unwrap().outcome, Done(data!([true, 3, true, true, true])));
}

#[test]
fn async_generator_drains_after_return_before_start() {
	let p = "async function* g() {throw 'started'}
		const it = g(); it.return(); return (await it.next()).done";
	assert_eq!(run(p).unwrap().outcome, Done(data!(true)));
}

#[test]
fn async_generator_drains_after_a_rejected_return_and_throw() {
	let p = "async function* g() {}
		const it = g(); await it.next()
		return Promise.all([it.return(Promise.reject('first')).catch(e => e),
			it.throw('second').catch(e => e), it.return(3).then(x => x.value), it.next().then(x => x.done)])";
	assert_eq!(run(p).unwrap().outcome, Done(data!(["first", "second", 3, true])));
}

#[test]
fn for_await_waits_for_cleanup_on_every_exit() {
	let h = [ask(1, "close", data!(0)), ok(1, 0)];
	let refused = [h[0].clone(), Answer(1, Err(data!("closed")))];
	let closed = Failed(Fault::Uncaught { message: "closed".into(), line: 4, column: 16, answer: Some(1) });
	for (body, expected, failed) in [
		("for await (const x of rows()) break; return done", data!(true), closed.clone()),
		("for await (const x of rows()) return x", data!(1), closed.clone()),
		("outer: for (const n of [1]) for await (const x of rows()) continue outer; return done", data!(true), closed),
		(
			"try { for await (const x of rows()) throw 'body' } catch(e) { return [e, done] }",
			data!(["body", true]),
			Done(data!(["body", false])),
		),
	] {
		let p = async_rows(body);
		assert_eq!(replay(&p, &[]).unwrap().outcome, Waiting(vec![req(1, "close", data!(0))]), "{body}");
		assert_eq!(replay(&p, &h).unwrap().outcome, Done(expected), "{body}");
		assert_eq!(replay(&p, &refused).unwrap().outcome, failed, "{body}");
	}
}

#[test]
fn for_await_waits_before_rethrowing_the_original_failure() {
	let p = async_rows("for await (const x of rows())\n  missing()");
	assert_eq!(replay(&p, &[]).unwrap().outcome, Waiting(vec![req(1, "close", data!(0))]));
	for result in [Ok(data!(0)), Err(data!("closed"))] {
		let h = [ask(1, "close", data!(0)), Answer(1, result)];
		let Failed(Fault::Uncaught { message, line, column, answer }) = replay(&p, &h).unwrap().outcome else {
			panic!()
		};
		assert!(message.contains("missing"));
		assert_eq!((line, column, answer), (8, 3, None));
	}
}

#[test]
fn a_detached_close_rejection_waits_for_the_outer_cleanup() {
	let p = async_rows(
		"const inner = { [Symbol.iterator]() {return this}, next() {return {}},
			async return() {await 0; throw 'closed'} };
		for await (const row of rows())
			for (const x of inner)\n  missing()",
	);
	let first = ask(1, "close", data!(0));
	assert_eq!(replay(&p, &[]).unwrap().outcome, Waiting(vec![req(1, "close", data!(0))]));
	assert_eq!(replay(&p, std::slice::from_ref(&first)).unwrap().outcome, Waiting(vec![]));
	for result in [Ok(data!(0)), Err(data!("cleanup"))] {
		let h = [first.clone(), Answer(1, result)];
		let Failed(Fault::Uncaught { message, line, column, answer }) = replay(&p, &h).unwrap().outcome else {
			panic!()
		};
		assert!(message.contains("missing"));
		assert_eq!((line, column, answer), (11, 3, None));
	}
}

#[test]
fn a_detached_rejection_surfaces_when_the_body_cannot_progress() {
	for end in ["return request('a',0)", "await request('a',0); return new Promise(() => {})"] {
		let p = js(&format!("Promise.reject('boom'); {end}"));
		assert_eq!(replay(&p, &[]).unwrap().outcome, Waiting(vec![req(1, "a", data!(0))]));
		let h = [ask(1, "a", data!(0)), ok(1, 0)];
		assert_eq!(replay(&p, &h[..1]).unwrap().outcome, Waiting(vec![]));
		let Failed(Fault::Uncaught { message, line, .. }) = replay(&p, &h).unwrap().outcome else { panic!() };
		assert_eq!((message.as_str(), line), ("boom", 1));
		let refused = [h[0].clone(), Answer(1, Err(data!("refused")))];
		assert!(matches!(
			replay(&p, &refused).unwrap().outcome,
			Failed(Fault::Uncaught { message, answer: Some(1), .. }) if message == "refused"
		));
	}
}

#[test]
fn for_await_keeps_the_first_of_two_refused_requests() {
	let p = async_rows("for await (const x of rows())\n  await request('read', 0)");
	let h = [
		ask(1, "read", data!(0)),
		Answer(1, Err(data!("refused"))),
		ask(2, "close", data!(0)),
		Answer(2, Err(data!("closed"))),
	];
	assert_eq!(replay(&p, &h[..2]).unwrap().outcome, Waiting(vec![req(2, "close", data!(0))]));
	assert_eq!(
		replay(&p, &h).unwrap().outcome,
		Failed(Fault::Uncaught { message: "refused".into(), line: 8, column: 16, answer: Some(1) })
	);
}

#[test]
fn returning_from_an_async_generator_only_awaits_async_closes() {
	let s = "const rows = { [Symbol.iterator]() {return this}, next() {return {}},
		return() {return {then() {throw 1}}} };
		async function* g() {for (const x of rows) return 42}
		return (await g().next()).value";
	assert_eq!(run(s).unwrap().outcome, Done(data!(42)));
	let p = async_rows(
		"async function* g() {for await (const x of rows()) yield x}
		const it = g(); await it.next(); return (await it.return(3)).value",
	);
	assert_eq!(replay(&p, &[]).unwrap().outcome, Waiting(vec![req(1, "close", data!(0))]));
	assert_eq!(replay(&p, &[ask(1, "close", data!(0)), ok(1, 0)]).unwrap().outcome, Done(data!(3)));
}

#[test]
fn returning_during_async_loop_binding_closes_the_iterator() {
	let p = async_rows(
		"async function* g() {for await (const { x = yield 0 } of rows()) {}}
		const it = g()
		const first = await it.next()
		const last = await it.return(3)
		return [first.value, first.done, last.value, last.done, done]",
	);
	assert_eq!(replay(&p, &[]).unwrap().outcome, Waiting(vec![req(1, "close", data!(0))]));
	let h = [ask(1, "close", data!(0)), ok(1, 0)];
	assert_eq!(replay(&p, &h).unwrap().outcome, Done(data!([0, false, 3, true, true])));
	let refused = [h[0].clone(), Answer(1, Err(data!("closed")))];
	assert_eq!(
		replay(&p, &refused).unwrap().outcome,
		Failed(Fault::Uncaught { message: "closed".into(), line: 4, column: 16, answer: Some(1) })
	);

	let before = async_rows(
		"async function* g() {for await (const x of (yield 0)) {}}
		const it = g(); await it.next(); return (await it.return(3)).value",
	);
	assert_eq!(replay(&before, &[]).unwrap().outcome, Done(data!(3)));
}

#[test]
fn for_await_can_catch_a_failed_close() {
	let p = async_rows("try { for await (const x of rows()) break } catch(e) { return e }");
	let h = [ask(1, "close", data!(0)), Answer(1, Err(data!("closed")))];
	assert_eq!(replay(&p, &[]).unwrap().outcome, Waiting(vec![req(1, "close", data!(0))]));
	assert_eq!(replay(&p, &h).unwrap().outcome, Done(data!("closed")));
	for method in ["async return() { await 0; throw 2 }", "get return() { throw 2 }", "return() { throw 2 }"] {
		let rows = format!(
			"const rows = {{[Symbol.asyncIterator]() {{return this}}, next() {{return {{value:1}}}}, {method}}};"
		);
		let caught = format!("{rows}\ntry {{for await (const x of rows) break}} catch(e) {{return e}}");
		assert_eq!(run(&caught).unwrap().outcome, Done(data!(2)));
		check_loop_failure(&format!("{rows}\nfor await (const x of rows)\n  missing()"), 3);
	}
}

#[test]
fn for_await_checks_the_awaited_close_result_at_the_exit() {
	let source = "const rows = { [Symbol.asyncIterator]() {return this}, next() {return {}}, async return() {return 1} };\n\
	              for await (const x of rows)\n  break";
	assert!(
		matches!(run(source).unwrap().outcome, Failed(Fault::Uncaught { line: 3, column: 3, message, .. }) if message.starts_with("TypeError"))
	);
}

#[test]
fn for_await_skips_close_when_next_ends_or_fails() {
	for (next, expected) in [
		("return {done: true, get value() {throw 'unused'}}", "done"),
		("throw 'next'", "next"),
		("return {get value() {throw 'next'}}", "next"),
	] {
		let s = format!(
			"const rows = {{[Symbol.asyncIterator]() {{return this}}, async next() {{{next}}},\n\
			 return() {{throw 'closed'}} }};\n\
			 try {{for await (const x of rows) {{}}}} catch(e) {{return e}} return 'done'"
		);
		assert_eq!(run(&s).unwrap().outcome, Done(data!(expected)));
	}
}

#[test]
fn for_await_keeps_the_rejected_call() {
	let p = js("await 0;\nconst first = request('a', 0)\nfor await (const item of [first]) {}");
	let h = [ask(1, "a", data!(0)), Answer(1, Err(data!("first")))];
	let Failed(Fault::Uncaught { message, line, answer, .. }) = replay(&p, &h).unwrap().outcome else { panic!() };
	assert_eq!((message.as_str(), line, answer), ("first", 2, Some(1)));
}

#[test]
fn nested_cleanup_keeps_the_outer_failure() {
	let p = js(
		"try { try {\n missing()\n } finally {\n try { throw 1 } catch {} finally { await 0 }\n } } finally { await 0 }",
	);
	uncaught_at(&p, &[], 2);
}

#[test]
fn cleanup_can_replace_a_failure() {
	for src in [
		"try { missing() } finally {\n throw 'new' }",
		"try { missing() } finally {\n await Promise.reject('new') }",
		"await Promise.reject(1).finally(() => {\n throw 'new' })",
		"await Promise.reject(1).finally(async () => {\n await Promise.reject('new') })",
	] {
		uncaught_at(&js(src), &[], 2);
	}
}

#[test]
fn a_handler_registered_during_loading_uses_the_program_call() {
	let p = Program {
		prelude:
			"let start;\nconst p = new Promise(resolve => start = resolve);\np.then(() => {\n throw 'later'\n}); void 0"
				.into(),
		..js("await 0;\nstart()")
	};
	uncaught_at(&p, &[], 2);
}

#[test]
fn a_replay_keeps_every_key_of_a_value() {
	let raw = r#"{"$serde_json::private::RawValue":"plain","$serde_json::private::Number":"7"}"#;
	let Done(value) = run(&format!("return {raw}")).unwrap().outcome else { panic!() };
	assert_eq!(value.as_str(), raw);
	assert_eq!(Data::new(&value.to_json()).unwrap(), value);
}

#[test]
fn a_history_keeps_every_key_of_a_value() {
	#[derive(serde::Serialize, serde::Deserialize, Debug, Eq, PartialEq)]
	struct Saved {
		history: Vec<Entry>,
		outcome: program_engine::Outcome,
	}

	let v = Data::parse(br#"{"z":[0,{"$serde_json::private::RawValue":"[1]","$serde_json::private::Number":"plain"},{"$serde_json::private::Number":"7","$serde_json::private::RawValue":"plain"}],"a":[-0,1e-7,9007199254740991,-2,true]}"#).unwrap();
	let saved = Saved {
		history: vec![
			ask(1, "a", v.clone()),
			ask(2, "b", v.clone()),
			Answer(1, Ok(v.clone())),
			Answer(2, Err(v.clone())),
		],
		outcome: Done(v),
	};
	let text = serde_json::to_vec(&saved).unwrap();
	assert_eq!(serde_json::from_slice::<Saved>(&text).unwrap(), saved);
	let tree = serde_json::to_value(&saved).unwrap();
	assert_eq!(serde_json::from_value::<Saved>(tree).unwrap(), saved);
	let text = toml::to_string(&saved).unwrap();
	assert_eq!(toml::from_str::<Saved>(&text).unwrap(), saved);
}

#[test]
fn cleanup_suspended_during_loading_resumes_at_the_program_call() {
	for cleanup in [
		"async function f(){\n try {\n throw 'first'\n } finally { await waiting }\n}\nf();",
		"Promise.reject('first').finally(() => waiting);",
	] {
		let p = Program {
			prelude: format!("let start;\nconst waiting = new Promise(resolve => start = resolve);\n{cleanup} void 0"),
			..js("await 0;\nstart()")
		};
		uncaught_at(&p, &[], 2);
	}
}

#[test]
fn cleanup_control_flow_discards_the_previous_failure() {
	for src in [
		"while (true) { try { throw 1 } finally { break } }\n missing()",
		"for (let i=0;i<2;i++) { try { throw 1 } finally { continue } }\n missing()",
		"function f(){try{throw 1}finally{return 2}} f();\n missing()",
	] {
		uncaught_at(&js(src), &[], 2);
	}
}
