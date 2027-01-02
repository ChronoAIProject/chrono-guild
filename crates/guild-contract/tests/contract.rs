use std::collections::HashSet;

use guild_contract::{
	ask::*,
	common::{Actor, Leader, OffReason, Participant, UpdateLimits, UpdateWorkspaceLimits},
	confirmation::ConfirmedBy,
	contracts::*,
	erasure::{ErasureNeed, ErasureState},
	error::{ErrorCode, Problem as HttpProblem},
	event::{ActorType, AskKind, CORE_EVENTS, ContractChanged, EVENT_TYPES, Event, EventSlice, WaitKind},
	identity::*,
	inbox::*,
	lifecycle::{Cause, Status, next},
	openapi,
	operation::{Access, CORE_OPERATIONS, OPERATIONS, PEOPLE_OPERATIONS},
	org::*,
	request::{Received, parse, parse_patch},
	runtime::*,
	signing::{Secret, SigningError, verify},
	spec,
	trigger::*,
	usage::WorkStatsReport,
	values::ValueType,
	work::*,
};
use schemars::{JsonSchema, schema_for};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// Builds a value that a schema allows. `full` includes the optional fields.
fn sample(schema: &Value, root: &Value, full: bool) -> Value {
	if let Some(path) = schema["$ref"].as_str() {
		return sample(root.pointer(&path[1..]).expect("the reference resolves"), root, full);
	}
	if let Some(value) = schema.get("const") {
		return value.clone();
	}
	if let Some(values) = schema["enum"].as_array() {
		return values[0].clone();
	}
	if let (Some(_), Some(options)) = (schema.get("properties"), schema["oneOf"].as_array()) {
		let mut shared = schema.clone();
		shared.as_object_mut().unwrap().remove("oneOf");
		let mut value = sample(&shared, root, full);
		value.as_object_mut().unwrap().extend(sample(&options[0], root, full).as_object().unwrap().clone());
		return value;
	}
	for key in ["oneOf", "anyOf"] {
		if let Some(options) = schema[key].as_array() {
			let null = options.iter().any(|o| o["type"] == "null");
			return if null && !full { Value::Null } else { sample(&options[0], root, full) };
		}
	}
	let kind = match &schema["type"] {
		Value::Array(kinds) if !full && kinds.contains(&json!("null")) => return Value::Null,
		Value::Array(kinds) => kinds[0].as_str(),
		other => other.as_str(),
	};
	match kind {
		Some("object") => {
			let required: Vec<_> = schema["required"].as_array().into_iter().flatten().collect();
			let fields = schema["properties"].as_object().into_iter().flatten();
			let chosen = fields.filter(|(name, _)| full || required.contains(&&json!(name)));
			Value::Object(chosen.map(|(name, field)| (name.clone(), sample(field, root, full))).collect::<Map<_, _>>())
		}
		Some("array") => json!([sample(&schema["items"], root, full)]),
		Some("integer") => schema.get("minimum").cloned().unwrap_or(json!(1)),
		Some("boolean") => json!(true),
		Some("string") => json!(text(schema)),
		_ => json!({ "any": "value" }),
	}
}

fn text(schema: &Value) -> String {
	if schema["format"] == "date-time" {
		return "2026-12-22T10:00:00Z".into();
	}
	if schema["format"] == "uri" {
		return "https://example.com/a".into();
	}
	let Some(pattern) = schema["pattern"].as_str() else {
		return "x".repeat(schema["minLength"].as_u64().unwrap_or(1) as usize);
	};
	let ulid = "01kd2yq6v8w3x5z7a9b1c2d3e4";
	if let Some(prefix) = pattern.strip_suffix("_[0-7][0-9a-hjkmnp-tv-z]{25}$") {
		return format!("{}_{ulid}", &prefix[1..]);
	}
	match pattern {
		"^[0-9]{19}$" => "0000000000000000042".into(),
		"^[A-Z][A-Z0-9]{1,9}$" => "OPS".into(),
		"^[0-9a-f]{64}$" => "ab".repeat(32),
		_ => "example".into(),
	}
}

fn check(schema: &Value, value: &Value, name: &str) {
	let validator = jsonschema::validator_for(schema).unwrap_or_else(|e| panic!("{name} is not a valid schema: {e}"));
	let errors: Vec<_> = validator.iter_errors(value).map(|e| format!("{e} at {}", e.instance_path())).collect();
	assert!(errors.is_empty(), "{name}: {errors:?}\n{value:#}");
}

#[test]
fn every_event_matches_its_published_schema() {
	let files = spec::files();
	for event in EVENT_TYPES {
		let schema: Value = serde_json::from_str(&files[&format!("events/{}.json", event.name)]).unwrap();
		for full in [false, true] {
			let value = sample(&schema, &schema, full);
			check(&schema, &value, event.name);
			let parsed: Event = serde_json::from_value(value).unwrap_or_else(|e| panic!("{}: {e}", event.name));
			let sent = serde_json::to_value(&parsed).unwrap();
			assert_eq!(sent["type"], event.name);
			check(&schema, &sent, event.name);
		}
	}
}

fn round_trip<T: JsonSchema + Serialize + DeserializeOwned>() {
	let schema = schema_for!(T).to_value();
	let name = std::any::type_name::<T>();
	for full in [false, true] {
		let value = sample(&schema, &schema, full);
		check(&schema, &value, name);
		let parsed: T = serde_json::from_value(value).unwrap_or_else(|e| panic!("{name}: {e}"));
		check(&schema, &serde_json::to_value(&parsed).unwrap(), name);
	}
}

#[test]
fn url_and_commit_are_expected_value_types() {
	let schema = schema_for!(ValueType).to_value();
	assert!(schema["oneOf"].is_array());
	for name in ["url", "commit"] {
		let value = json!(name);
		let kind: ValueType = serde_json::from_value(value.clone()).unwrap();
		assert!(!matches!(kind, ValueType::Unknown(_)));
		assert_eq!(serde_json::to_value(kind).unwrap(), value);
		check(&schema, &value, name);
	}
}

#[test]
fn a_role_name_has_the_same_limit_wherever_it_is_used() {
	let team = schema_for!(DepartmentRole).to_value();
	let assign = schema_for!(guild_contract::common::Assignee).to_value();
	let review = schema_for!(ReviewPolicy).to_value();
	for (n, fits) in [(100, true), (101, false)] {
		let name = "é".repeat(n);
		for (schema, request) in [
			(&team, json!({"name": name})),
			(&assign, json!({"type": "department", "id": "dep_01kd2yq6v8w3x5z7a9b1c2d3e4", "role": name})),
			(&review, json!({"type": "leader", "role": name})),
		] {
			assert_eq!(jsonschema::validator_for(schema).unwrap().is_valid(&request), fits, "{request}");
		}
	}
}

#[test]
fn the_published_review_policy_names_the_coordinator() {
	let schema = schema_for!(ReviewPolicy).to_value();
	let leader = schema["oneOf"]
		.as_array()
		.unwrap()
		.iter()
		.find(|entry| entry["properties"]["type"]["const"] == "leader")
		.unwrap();
	let rule = leader["description"].as_str().unwrap();
	assert!(rule.contains("coordinator") && rule.contains("escalation contact"), "{rule}");
}

#[test]
fn bodies_match_their_published_schemas() {
	round_trip::<CreateWorkspace>();
	round_trip::<CreateDepartment>();
	round_trip::<UpdateProject>();
	round_trip::<CreateRuntime>();
	round_trip::<PutConnection>();
	round_trip::<PutAgent>();
	round_trip::<CreateWorkItem>();
	round_trip::<UpdateWorkItem>();
	round_trip::<Submit>();
	round_trip::<Pause>();
	round_trip::<HandOff>();
	round_trip::<Fail>();
	round_trip::<AppendLog>();
	round_trip::<AnswerAsk>();
	round_trip::<CreateTrigger>();
	round_trip::<Briefing>();
	round_trip::<IdentityEvent>();
	round_trip::<ClearIdentity>();
	round_trip::<HistoryEntry>();
	round_trip::<Assign>();
}

fn wire<T: JsonSchema + Serialize + DeserializeOwned>(value: Value) {
	let schema = schema_for!(T).to_value();
	check(&schema, &value, std::any::type_name::<T>());
	json_wire::<T>(value);
}

fn json_wire<T: Serialize + DeserializeOwned>(value: Value) {
	let parsed: T = serde_json::from_value(value.clone()).unwrap();
	assert_eq!(serde_json::to_value(parsed).unwrap(), value);
}

#[test]
fn plan_feedback_leaves_the_choice_unchanged() {
	wire::<AnswerAsk>(json!({"answer":{"kind":"question","text":"Plan again"}}));
	wire::<AnswerAsk>(json!({"answer":{"kind":"question","text":"Plan again","note":"Include a test"}}));
}

#[test]
fn person_required_reads_old_answers_and_preserves_the_page_hint() {
	let mut problem = json!({
		"type":"about:blank", "title":"Sign in", "status":403, "detail":"Sign in as a person.",
		"code":"person_required", "request_id":"one"
	});
	wire::<HttpProblem>(problem.clone());
	for allowed in [false, true] {
		problem["approvable_on_page"] = json!(allowed);
		wire::<HttpProblem>(problem.clone());
	}
}

const CONTRACT: &str = "ctr_01kd2yq6v8w3x5z7a9b1c2d3e4";
const ITEM: &str = "wrk_01kd2yq6v8w3x5z7a9b1c2d3e4";
const MEMBER: &str = "mem_01kd2yq6v8w3x5z7a9b1c2d3e4";
const AT: &str = "2026-12-22T10:00:00Z";

#[test]
fn a_contract_version_carries_its_outline_build_and_examples() {
	let by = json!({"type":"member","id":MEMBER});
	let hash = "ab".repeat(32);
	wire::<Contract>(json!({
		"id":CONTRACT,"workspace_id":"wsp_01kd2yq6v8w3x5z7a9b1c2d3e4","revision":2,"name":"Check",
		"state":"active","built_in":"check","newest_version":1,"approved_version":1,
		"created_by":by,"created_at":AT,"updated_at":AT
	}));
	let outline = json!({
		"name":"Check","needs":[
			{"name":"level","type":"choice","required":true,"about":"How much to check","choices":["all","some"]},
			{"name":"fast","type":"yes_no","required":false}
		],
		"roles":[{"name":"reader","about":"Read the result","never":["writer"],"apart":"owners","person":true},
			{"name":"writer","about":"Write the result"}],
		"limits":{"steps":200,"at_once":20,"days":30},
		"steps":[{"number":1,"kind":"check","name":"Test","role":"writer","run":"test",
				"gives":[{"name":"count","type":"number","required":true}]},
			{"number":2,"kind":"decide","name":"Decide","role":"reader","options":["all","some"],"release":"all"}],
		"states":[{"number":1,"name":"Start","steps":[1,2],"next":[{"to":1,"when":"again"}]}],
		"commands":["test"]
	});
	let roles = json!({"reader":by});
	let checks = json!({"test":"agt_01kd2yq6v8w3x5z7a9b1c2d3e4"});
	let approval =
		json!({"hash":hash,"roles":roles,"checks":checks,"approved_by":MEMBER,"approved_at":AT,"revision":2});
	wire::<ApproveContract>(json!({"hash":hash,"roles":roles,"checks":checks}));
	let graph = json!({
		"contract":{"version":1,"hash":hash,"name":"Check"},"example":"all_good","partial":false,
		"nodes":[{"id":"first","number":1,"kind":"start","name":"Start","wave":0,"state":"planned"}],"edges":[]
	});
	let mut version = json!({
		"number":1,"hash":hash,"state":"built","outline":outline,
		"promises":[{"id":"checks_all","text":"Every change gets a check.","proven":true}],"proven":true,
		"build":{"source_sha256":hash,"module_sha256":hash,"compiler":"1","verus":"2","library":"3",
			"built_by":by,"built_at":AT},
		"examples":[{"example":"all_good","needs":{"level":"all"},"graph":graph}],"published_by":by,"published_at":AT
	});
	wire::<BuiltInContract>(json!({"key":"check","name":"Check","version":version}));
	wire::<BuiltInContract>(json!({
		"key":"check-v2","name":"Check","description":"Check a change.","replaces":"check","version":version
	}));
	version["build"]["logic_sha256"] = json!("cd".repeat(32));
	version["outline"]["steps"][0]["report"] = json!(true);
	version["outline"]["states"][0]["phase"] = json!("Challenging");
	let legacy: Outline = serde_json::from_value(version["outline"].clone()).unwrap();
	assert_eq!(legacy.library_phase(&legacy.states[0]), None);
	version["outline"]["reviewed"] = json!({"replans":2,"repairs":3,"vote_input":"ask_before_merge"});
	let reviewed: Outline = serde_json::from_value(version["outline"].clone()).unwrap();
	assert_eq!(reviewed.library_phase(&reviewed.states[0]), Some("Challenging"));
	wire::<Outline>(version["outline"].clone());
	version["outline"]["reviewed"]["plan_input"] = json!("show_plan");
	version["outline"]["reviewed"]["delegate_input"] = json!("agents_decide");
	version["outline"]["reviewed"]["replan_choice"] = json!("Plan again");
	version["contract_id"] = json!(CONTRACT);
	version["source"] = json!({"outline":version["outline"].to_string(),"rust":"fn check() {}"});
	version["approval"] = approval;
	wire::<ContractVersion>(version);
	wire::<Problem>(json!({"file":"source.rs","line":1,"column":2,"text":"Missing step"}));
}

#[test]
fn builder_messages_and_future_outcomes() {
	use guild_contract::builder::*;
	json_wire::<Request>(json!({"attempt_id":"try","outline":"{}","source":"code"}));
	json_wire::<Accepted>(json!({"attempt_id":"try","image_id":"image","accepted":true}));
	let record = json!({
		"outline_sha256":"outline","contract_sha256":"contract","number":1,"hash":"hash","state":"built",
		"outline":{"name":"Check","needs":[],"roles":[],"limits":{"steps":1,"at_once":1,"days":1},
			"steps":[],"states":[],"commands":[]},
		"promises":[],"proven":false,"examples":[],"published_by":{"type":"system"},"published_at":AT
	});
	let problems = json!({"problems":[{"file":"contract.rs","line":1,"column":2,"text":"Missing step"}]});
	json_wire::<Record>(record.clone());
	json_wire::<Refusal>(record.clone());
	json_wire::<Refusal>(problems.clone());
	for mut value in [
		json!({"outcome":"built","module":"AQ==","record":record}),
		json!({"outcome":"refused","refusal":record}),
		json!({"outcome":"refused","refusal":problems}),
		json!({"outcome":"too_long"}),
		json!({"outcome":"too_much_memory"}),
		json!({"outcome":"tool_fault"}),
	] {
		json_wire::<Outcome>(value.clone());
		value["attempt_id"] = json!("try");
		value["image_id"] = json!("image");
		json_wire::<ResultLine>(value);
	}
	let future = json!({"attempt_id":"try","image_id":"image","outcome":"future","detail":1});
	let line: ResultLine = serde_json::from_value(future).unwrap();
	assert_eq!(json!(line.result), json!({"outcome":"unknown"}));
}

#[test]
fn the_outline_limits_step_outputs_and_phase_names() {
	let gives = (1..=30).map(|i| json!({"name":format!("v{i}"),"type":"number","required":true})).collect::<Vec<_>>();
	let mut step = json!({"number":1,"kind":"work","name":"Write","gives":gives});
	wire::<StepOutline>(step.clone());
	step["gives"].as_array_mut().unwrap().push(json!({"name":"extra","type":"text","required":false}));
	assert!(!jsonschema::is_valid(&schema_for!(StepOutline).to_value(), &step));
	let mut state = json!({"number":1,"name":"Writing","phase":"é".repeat(100),"steps":[1],"next":[]});
	wire::<StateOutline>(state.clone());
	state["phase"] = json!("é".repeat(101));
	assert!(!jsonschema::is_valid(&schema_for!(StateOutline).to_value(), &state));
}

#[test]
fn contract_requests_accept_only_the_declared_fields() {
	wire::<CreateContract>(json!({"built_in":"check"}));
	wire::<PublishContractVersion>(json!({"outline":"{}","source":"fn check() {}"}));
	for bad in [
		json!({}),
		json!({"outline":"{}"}),
		json!({"source":"text"}),
		json!({"built_in":"check","outline":"{}","source":"text"}),
		json!({"built_in":"check","extra":true}),
	] {
		assert!(serde_json::from_value::<CreateContract>(bad).is_err());
	}
	wire::<ContractQuery>(json!({"state":"active","q":"check","limit":4,"cursor":"next"}));
	wire::<ContractQuery>(json!({}));
	wire::<StartContract>(json!({"needs":{}}));
	wire::<StartContract>(json!({
		"version":1,"needs":{"level":"all"},"title":"Test","department_id":"dep_01kd2yq6v8w3x5z7a9b1c2d3e4",
		"project_id":"prj_01kd2yq6v8w3x5z7a9b1c2d3e4","priority":"high","labels":["test"],
		"originator_subject":"person","creator_ref":"chat","follows_id":ITEM
	}));
	wire::<MoveContractRun>(json!({"to_version":2}));
	assert!(serde_json::from_value::<ContractQuery>(json!({"extra":1})).is_err());
	assert!(serde_json::from_value::<StartContract>(json!({"needs":{},"extra":1})).is_err());
	assert!(serde_json::from_value::<MoveContractRun>(json!({"to_version":1,"extra":1})).is_err());
	assert!(
		serde_json::from_value::<ApproveContract>(json!({"hash":"ab".repeat(32),"roles":{},"checks":{},"extra":1}))
			.is_err()
	);
}

/// The example in `spec/contracts.md`, computed from its rules alone.
#[test]
fn the_guide_example_has_these_hashes() {
	let guide = include_str!("../../../spec/contracts.md");
	let example = guide.split("```json\n").nth(1).unwrap().split("```").next().unwrap();
	let entries: Vec<ChainEntry> = serde_json::from_str(example).unwrap();
	let sha = |parts: &[&[u8]]| -> [u8; 32] { Sha256::digest(parts.concat()).into() };
	let hex = |bytes: [u8; 32]| bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
	let length = |text: &str| (text.len() as u64).to_be_bytes();
	let outline = include_str!("../../../contracts/builder/tests/small/outline.json");
	let source = include_str!("../../../contracts/builder/tests/small/contract.rs");
	let contract = sha(&[&length(outline), outline.as_bytes(), &length(source), source.as_bytes()]);
	let mut prev = [0; 32];
	let kinds = ["started", "turn", "event", "turn", "event", "turn", "ended"];
	assert_eq!(entries.len(), kinds.len());
	for (i, entry) in entries.iter().enumerate() {
		assert_eq!(entry.number, i as u64 + 1);
		assert_eq!(entry.contract, hex(contract));
		assert_eq!(entry.prev, hex(prev));
		let kind = kinds[i];
		assert_eq!(serde_json::to_value(&entry.kind).unwrap(), kind);
		// This example has ASCII keys, ordinary strings and small integers.
		let mut body = serde_json::to_value(&entry.body).unwrap();
		body.sort_all_objects();
		let body = sha(&[&serde_json::to_vec(&body).unwrap()]);
		assert_eq!(entry.body_sha256, hex(body));
		let at = entry.at.0.as_millisecond() as u64;
		let hash = |kind: &str| {
			sha(&[
				b"guild-contract-history-1\n",
				&entry.number.to_be_bytes(),
				&prev,
				&contract,
				&length(kind),
				kind.as_bytes(),
				&at.to_be_bytes(),
				&body,
			])
		};
		let mut future = serde_json::to_value(entry).unwrap();
		future["kind"] = json!("future_kind");
		future["hash"] = json!(hex(hash("future_kind")));
		let parsed: ChainEntry = serde_json::from_value(future.clone()).unwrap();
		let sent = serde_json::to_value(parsed).unwrap();
		assert_eq!(sent["hash"], hex(hash(sent["kind"].as_str().unwrap())));
		assert_eq!(sent, future);
		prev = hash(kind);
		assert_eq!(entry.hash, hex(prev));
	}
	let approval: Approval = serde_json::from_value(entries[0].body.as_ref().unwrap()["approval"].clone()).unwrap();
	assert_eq!(approval.hash, hex(contract));
}

/// These bounds cannot be raised once a version is out.
#[test]
fn contract_requests_have_their_lower_bounds() {
	let spec = openapi::document();
	let schema = |name: &str| &spec["components"]["schemas"][name]["properties"];
	assert_eq!(schema("StartContract")["version"]["minimum"], 1);
	assert_eq!(schema("MoveContractRun")["to_version"]["minimum"], 1);
	assert_eq!(schema("CreateContract")["built_in"]["pattern"], "^[a-z0-9_][a-z0-9_-]*$");
	assert_eq!(schema("CreateContract")["built_in"]["maxLength"], 64);
	for (file, bytes) in [("outline", 32_768), ("source", 98_304)] {
		let field = &schema("CreateContract")[file];
		assert_eq!(field["x-max-bytes"], bytes);
		assert!(field.get("maxLength").is_none());
	}
	for (name, field) in [("StepOutline", "options"), ("GraphNode", "options"), ("Need", "choices")] {
		assert_eq!(schema(name)[field]["items"]["minLength"], 1, "{name}.{field}");
	}
	assert_eq!(schema("NodeSubject")["digest"]["pattern"], "^[0-9a-f]{64}$");
	assert_eq!(schema("BuildRecord")["logic_sha256"]["pattern"], "^[0-9a-f]{64}$");
	let mut paths = 0;
	for (path, calls) in spec["paths"].as_object().unwrap() {
		if !path.contains("{number}") {
			continue;
		}
		let shared = calls["parameters"].as_array().into_iter().flatten();
		let own = calls.as_object().unwrap().values().filter_map(|call| call["parameters"].as_array()).flatten();
		for parameter in shared.chain(own).filter(|parameter| parameter["name"] == "number") {
			paths += 1;
			assert_eq!((&parameter["schema"]["type"], &parameter["schema"]["minimum"]), (&json!("integer"), &json!(1)));
		}
	}
	assert!(paths >= 2);
}

#[test]
fn an_order_identifies_the_outline_step_and_version_that_issued_it() {
	wire::<GraphNode>(json!({"id":"5","number":5,"step":2,"version":1,"kind":"work","name":"Write",
		"wave":3,"state":"done","outcome":"done"}));
	wire::<WorkItemStep>(json!({"run_item_id":ITEM,"number":5,"step":2,"version":1,"kind":"work","name":"Write"}));
}

#[test]
fn a_check_distinguishes_exit_124_from_a_timeout() {
	let mut check = json!({"kind":"check","command":"test","exit_code":124,"duration_ms":100,
		"output_sha256":"ab".repeat(32),"passed":false});
	wire::<Evidence>(check.clone());
	check["timed_out"] = json!(false);
	let parsed: Evidence = serde_json::from_value(check.clone()).unwrap();
	assert!(serde_json::to_value(parsed).unwrap().get("timed_out").is_none());
	check["timed_out"] = json!(true);
	check["argv_sha256"] = json!("cd".repeat(32));
	check["output_bytes"] = json!(0);
	wire::<Evidence>(check.clone());
	check["argv_sha256"] = json!("x".repeat(64));
	assert!(!jsonschema::is_valid(&schema_for!(Evidence).to_value(), &check));
}

#[test]
fn decision_evidence_requires_a_time() {
	let decision = json!({"kind":"decide","choice":"again"});
	assert!(serde_json::from_value::<Evidence>(decision.clone()).is_err());
	assert!(!jsonschema::is_valid(&schema_for!(Evidence).to_value(), &decision));
	wire::<Evidence>(json!({"kind":"decide","choice":"again","at":AT}));
}

#[test]
fn a_promise_reads_old_and_unfamiliar_reasons() {
	let mut record = json!({"id":"example","text":"A claim.","proven":false});
	wire::<Promise>(record.clone());
	record["reason"] = json!("future_reason");
	let parsed: Promise = serde_json::from_value(record).unwrap();
	assert_eq!(json!(parsed)["reason"], "unknown");
}

#[test]
fn a_run_links_its_steps_evidence_and_history() {
	let hash = "ab".repeat(32);
	let head = json!({"number":3,"hash":hash});
	let by = json!({"type":"member","id":MEMBER});
	let run = "run_01kd2yq6v8w3x5z7a9b1c2d3e4";
	let mut record = json!({
		"work_item_id":ITEM,"contract_id":CONTRACT,"version":1,"hash":hash,"state":"done","head":head,
		"steps":{"ordered":2,"open":0,"limit":10},"ordered_in":1,"started_by":by,"started_at":AT,"ended_at":AT
	});
	wire::<ContractRun>(record.clone());
	record["ended"] = json!({"reason":"future_end","code":"future_code"});
	let parsed: ContractRun = serde_json::from_value(record).unwrap();
	assert_eq!(json!(parsed)["ended"], json!({"reason":"unknown","code":"unknown"}));
	let evidence = json!({"kind":"check","command":"test","exit_code":0,"duration_ms":100,
		"output_sha256":hash,"commit":"0123456789abcdef0123456789abcdef01234567","passed":true,"run_id":run,"by":by});
	wire::<ContractGraph>(json!({
		"contract":{"id":CONTRACT,"version":1,"hash":hash,"name":"Test"},
		"run":{"work_item_id":ITEM,"state":"done","head":3},"partial":false,
		"nodes":[{"id":"a","number":1,"kind":"work","name":"Write","wave":1,"state":"done"},
			{"id":"b","number":2,"kind":"check","name":"Test","wave":2,"ordered_in":1,"state":"done",
			"outcome":"passed","role":"reader","who":by,"waits_for":"place","work_item_id":ITEM,"key":"EX-2",
			"ask_id":"ask_01kd2yq6v8w3x5z7a9b1c2d3e4","options":["again"],"subject":{"of":"a","digest":hash,"commit":"abc"},
			"evidence":evidence,"replaced_by":"c","started_at":AT,"ended_at":AT}],
		"edges":[{"from":"a","to":"b","kind":"result"}]
	}));
	wire::<Evidence>(json!({"kind":"work","values":{"count":3},"run_id":run,"by":by}));
	wire::<Evidence>(json!({"kind":"review","approved":false,"findings":"Try again","cut":true,"by":by,"run_id":run}));
	wire::<Evidence>(json!({"kind":"decide","choice":"again","by":by,"at":AT}));
	let mut entry =
		json!({"number":3,"prev":hash,"contract":hash,"kind":"turn","at":AT,"body_sha256":hash,"hash":hash});
	wire::<ChainEntry>(entry.clone());
	entry["erased"] = json!(true);
	wire::<ChainEntry>(entry.clone());
	entry.as_object_mut().unwrap().remove("erased");
	entry["kind"] = json!("event");
	entry["evidence"] = evidence;
	entry["evidence"]["report"] = json!("Ran two cases");
	entry["body"] = json!({"action":"again"});
	wire::<ChainEntry>(entry.clone());
	for body in [json!([1]), json!("text"), json!(1)] {
		entry["body"] = body;
		assert!(serde_json::from_value::<ChainEntry>(entry.clone()).is_err());
	}
	wire::<Verification>(json!({"ok":false,"head":head,"entries":[{"number":1,"result":"follows"},
		{"number":2,"result":"erased"},{"number":3,"result":"differs","problem":"Hash differs"}]}));
}

#[test]
fn work_items_and_questions_keep_their_old_shape() {
	let mut question = json!({"kind":"question","text":"Which?","choices":["one","two"]});
	let old: AskBody = serde_json::from_value(question.clone()).unwrap();
	assert!(matches!(old, AskBody::Question { closed: false, .. }));
	wire::<AskBody>(question.clone());
	question["closed"] = json!(true);
	wire::<AskBody>(question);
	let mut item = json!({
		"id":ITEM,"key":"EX-1","workspace_id":"wsp_01kd2yq6v8w3x5z7a9b1c2d3e4","revision":1,"title":"Test",
		"goal":"Check","acceptance_criteria":[],"status":"backlog","holds":[],"priority":"normal","labels":[],
		"department_id":null,"project_id":null,"parent_id":null,"root_id":ITEM,"depth":0,"blocked_by":[],
		"assignee":null,"originator":MEMBER,"created_by":{"type":"member","id":MEMBER},"review":{"type":"none"},
		"due_at":null,"not_before":null,"resources":[],"limits":{},"run_id":null,"fence":null,"attempts":0,
		"revisions_requested":0,"returns":0,"handoffs":0,"usage":{"input_tokens":0,"output_tokens":0},
		"created_at":AT,"updated_at":AT,"closed_at":null
	});
	let old: WorkItem = serde_json::from_value(item.clone()).unwrap();
	assert!(old.contract.is_none() && old.step.is_none());
	wire::<WorkItem>(item.clone());
	item["contract"] = json!({"contract_id":CONTRACT,"version":1,"hash":"ab".repeat(32),"state":"running","head":3});
	wire::<WorkItem>(item.clone());
	item.as_object_mut().unwrap().remove("contract");
	item["step"] = json!({"run_item_id":ITEM,"number":1,"kind":"work","name":"Write","role":"writer"});
	wire::<WorkItem>(item);
}

#[test]
fn reviews_and_notes_allow_older_and_newer_answers() {
	wire::<ItemReview>(json!({"kind":"work_item","work_item_id":ITEM,"since":AT,"open":true,"status":"queued"}));
	let schema = schema_for!(WorkItem).to_value();
	let mut item = sample(&schema, &schema, false);
	let mut related = json!({"work_item_id":ITEM,"key":"EX-1","title":"Test","status":"working"});
	let old: WorkItem = serde_json::from_value(item.clone()).unwrap();
	assert!(json!(old).get("reviews").is_none() && json!(old).get("notes").is_none());
	wire::<RelatedResult>(related.clone());
	let reviews = json!([{"kind":"future","since":AT,"open":true}]);
	item["reviews"] = reviews.clone();
	related["reviews"] = reviews;
	item["notes"] = json!([{"code":"future","detail":"Check this."}]);
	let item: WorkItem = serde_json::from_value(item).unwrap();
	let related: RelatedResult = serde_json::from_value(related).unwrap();
	assert_eq!(json!(item)["reviews"][0]["kind"], "unknown");
	assert_eq!(json!(item)["notes"][0]["code"], "unknown");
	assert_eq!(json!(related)["reviews"][0]["kind"], "unknown");
}

#[test]
fn contracts_have_one_event_and_three_person_only_changes() {
	wire::<ContractChanged>(json!({"id":CONTRACT,"revision":2,"fields":["approved_version"],
		"newest_version":1,"approved_version":1}));
	let operations: Vec<_> = OPERATIONS.iter().filter(|op| op.tag == "Contracts").collect();
	assert_eq!(operations.len(), 15);
	for op in operations {
		let admin = matches!(op.id, "approveContract" | "revokeContractApproval" | "moveContractRun");
		assert_eq!(op.person, admin, "{}", op.id);
		assert_eq!(op.access == Access::Admin, admin, "{}", op.id);
		assert!(!op.acting_run, "{}", op.id);
		assert!(!op.summary.contains("Guild") && !op.notes.contains("Guild"));
	}
}

#[test]
fn work_without_failure_policies_keeps_the_original_defaults() {
	let body = br#"{"title":"Check","goal":"Read the result"}"#;
	let create = parse::<CreateWorkItem>(body).unwrap();
	let template = parse::<WorkTemplate>(body).unwrap();
	for request in [serde_json::to_value(create).unwrap(), serde_json::to_value(template).unwrap()] {
		assert!(request.get("blocker_failed").is_none() && request.get("on_failure").is_none());
	}
	let schema = schema_for!(WorkItem).to_value();
	let old = sample(&schema, &schema, false);
	assert!(old.get("blocker_failed").is_none() && old.get("on_failure").is_none());
	let item: WorkItem = serde_json::from_value(old).unwrap();
	assert_eq!((item.blocker_failed, item.on_failure), (BlockerFailed::Ask, OnFailure::Ask));
	let failure = br#"{"failure":{"code":"lost","message":"No result"}}"#;
	assert!(!parse::<Fail>(failure).unwrap().retryable);
	assert!(parse::<Release>(b"{}").unwrap().counts);
}

#[test]
fn an_unknown_request_field_is_refused_at_any_depth() {
	let member = "mem_01kd2yq6v8w3x5z7a9b1c2d3e4";
	let good = json!({
		"title": "t", "goal": "g", "input": { "anything": { "goes": 1 } }, "extensions": { "example.com/a": { "b": 1 } },
		"assignee": { "type": "member", "id": member }, "limits": { "max_depth": 1 }, "due_at": null, "labels": [],
		"resources": [{ "kind": "url", "name": "n", "uri": "https://example.com/a" }],
	});
	parse::<CreateWorkItem>(good.to_string().as_bytes()).unwrap();
	for at in ["", "/assignee", "/limits", "/resources/0"] {
		let mut bad = good.clone();
		bad.pointer_mut(at).unwrap()["surprise"] = json!(1);
		let refused = parse::<CreateWorkItem>(bad.to_string().as_bytes()).unwrap_err().to_string();
		assert!(refused.contains("surprise"), "{at}: {refused}");
	}
}

/// The schemas of everything that Guild sends, by name.
fn answers() -> Vec<(String, Value)> {
	let document = openapi::document();
	let mut open = Vec::new();
	for operation in document["paths"].as_object().unwrap().values().flat_map(|p| p.as_object().unwrap().values()) {
		open.extend(operation["responses"].as_object().unwrap().values());
	}
	let files = spec::files();
	let events: Vec<Value> =
		files.iter().filter(|(p, _)| p.starts_with("events/")).map(|(_, f)| serde_json::from_str(f).unwrap()).collect();
	open.extend(&events);
	let mut seen = HashSet::new();
	let mut found = Vec::new();
	while let Some(value) = open.pop() {
		assert_ne!(value["additionalProperties"], false, "a response type is closed: {value:#}");
		match value {
			Value::Object(fields) => {
				let path = fields.get("$ref").and_then(Value::as_str).filter(|p| p.starts_with("#/components"));
				if let Some(path) = path.filter(|p| seen.insert(*p)) {
					let schema = document.pointer(&path[1..]).unwrap();
					found.push((path.rsplit('/').next().unwrap().to_owned(), schema.clone()));
					open.push(schema);
				}
				open.extend(fields.values());
			}
			Value::Array(items) => open.extend(items),
			_ => {}
		}
	}
	found.extend(events.iter().flat_map(|e| e["$defs"].as_object().unwrap().clone()));
	found
}

#[test]
fn a_client_can_read_what_a_newer_server_sends() {
	assert!(answers().len() > 100);
	let files = spec::files();
	let schema: Value = serde_json::from_str(&files["events/work_item.moved.json"]).unwrap();
	let mut known = sample(&schema, &schema, true);
	known["data"]["run"]["usage"]["cached_tokens"] = json!(25);
	let mut unknown = known.clone();
	unknown["type"] = json!("work_item.invented");
	let batch: Vec<Received<Event>> = serde_json::from_value(json!([known, unknown])).unwrap();
	assert!(matches!(batch.as_slice(), [Received::Known(_), Received::Unknown(_)]), "{batch:?}");
	assert!(batch[0].position().is_some() && batch[0].position() == batch[1].position(), "{batch:?}");
	assert_eq!(Received::<Event>::Unknown(json!({ "type": "x", "sequence": 7 })).position(), None);
	for id in [None, Some("adm_1")] {
		let mut by_new_kind = known.clone();
		by_new_kind["actortype"] = json!("administrator");
		by_new_kind.as_object_mut().unwrap().remove("actorid");
		if let Some(id) = id {
			by_new_kind["actorid"] = json!(id);
		}
		let event: Event = serde_json::from_value(by_new_kind).unwrap();
		assert_eq!((event.actortype, event.actorid.as_deref()), (ActorType::Unknown, id));
	}
	let page = json!({ "items": batch, "through": "0000000000000000009", "more": false, "new_field": 1 });
	let page: EventSlice = serde_json::from_value(page).unwrap();
	assert_eq!((page.items.len(), page.unknown.len(), page.work_items.len(), page.more), (1, 1, 0, false));
	assert!(serde_json::to_value(&page).unwrap().get("unknown").is_none());
}

fn nulls_mean_what_the_schema_says<T: JsonSchema + Serialize + DeserializeOwned + PartialEq>() {
	let schema = schema_for!(T).to_value();
	for (name, field) in schema["properties"].as_object().unwrap() {
		let published = field["type"].as_array().is_some_and(|kinds| kinds.contains(&json!("null")))
			|| field["anyOf"].as_array().is_some_and(|options| options.iter().any(|o| o["type"] == "null"));
		let accepted = parse_patch::<T>(json!({ name: null }).to_string().as_bytes()).is_ok();
		assert_eq!(published, accepted, "{}.{name}", std::any::type_name::<T>());
	}
}

#[test]
fn a_patch_accepts_null_exactly_where_it_clears_something() {
	nulls_mean_what_the_schema_says::<UpdateWorkspace>();
	nulls_mean_what_the_schema_says::<UpdateDepartment>();
	nulls_mean_what_the_schema_says::<UpdateProject>();
	nulls_mean_what_the_schema_says::<UpdateRuntime>();
	nulls_mean_what_the_schema_says::<UpdateWorkItem>();
	nulls_mean_what_the_schema_says::<UpdateTrigger>();
	nulls_mean_what_the_schema_says::<UpdateLimits>();
	nulls_mean_what_the_schema_says::<UpdateWorkspaceLimits>();
}

#[test]
fn an_agent_from_before_removals_has_no_removal() {
	let schema = schema_for!(Agent).to_value();
	let old = sample(&schema, &schema, false);
	assert!(old.get("removed").is_none());
	let agent: Agent = serde_json::from_value(old).unwrap();
	assert!(agent.removed.is_none());
	assert!(json!(agent).get("removed").is_none());
	assert_eq!(json!(ArchiveAgentQuery::default()), json!({}));
}

#[test]
fn an_empty_assignment_is_refused() {
	assert!(parse::<Assign>(b"{}").is_err());
	assert_eq!(parse::<Assign>(br#"{"assignee":null}"#).unwrap().assignee, None);
}

#[test]
fn work_item_changes_accept_an_optional_revision() {
	let document = openapi::document();
	for id in [
		"assignWorkItem",
		"startWorkItem",
		"shelveWorkItem",
		"declineWorkItem",
		"resumeWorkItem",
		"closeWorkItem",
		"putBlocker",
		"removeBlocker",
		"putParticipant",
		"removeParticipant",
		"claimWorkItem",
	] {
		let op = OPERATIONS.iter().find(|op| op.id == id).unwrap();
		let method = format!("{:?}", op.method).to_lowercase();
		let described = &document["paths"][op.path][method];
		let headers = described["parameters"].as_array().unwrap();
		let header = headers.iter().find(|p| p["name"] == "If-Match").unwrap_or_else(|| panic!("{id}"));
		assert_eq!(header["in"], "header", "{id}");
		assert_eq!(header["required"], false, "{id}");
		assert!(described["responses"]["412"].is_object(), "{id}");
		assert!(op.all_errors().contains(&ErrorCode::RevisionMismatch), "{id}");
	}
}

#[test]
fn every_write_by_a_holder_names_its_run() {
	let document = openapi::document();
	for operation in OPERATIONS {
		let method = format!("{:?}", operation.method).to_lowercase();
		let described = &document["paths"][operation.path][method];
		let headers: Vec<_> =
			described["parameters"].as_array().unwrap().iter().filter_map(|p| p["name"].as_str()).collect();
		let holds = operation.access == Access::Holder && headers.contains(&"Fencing-Token")
			|| operation.acting_run && headers.contains(&"Acting-Run");
		let refuses = operation.all_errors().iter().any(|e| e.as_str() == "stale_fence");
		let prose = described["description"].as_str().unwrap();
		let says_holder = ["holder", "it holds", "must hold", "asked may"].iter().any(|words| prose.contains(words));
		assert!(!says_holder || holds && refuses, "{} mentions a holder and has no fence", operation.id);
	}
}

#[test]
fn operations_for_a_person_never_act_for_an_agent() {
	let document = openapi::document();
	for operation in OPERATIONS.iter().filter(|o| o.person) {
		let method = format!("{:?}", operation.method).to_lowercase();
		let text = document["paths"][operation.path][method].to_string();
		assert!(!text.contains("Acting-As") && text.contains("person_required"), "{}", operation.id);
	}
	let guarded = [
		"createTrigger",
		"updateTrigger",
		"rotateTriggerSecret",
		"updateRuntime",
		"updateDepartment",
		"updateWorkspace",
		"recoverWorkspace",
		"updateAgent",
		"restoreAgent",
		"moveAgent",
		"putAgentKey",
		"removeAgentKey",
	];
	for id in guarded {
		assert!(OPERATIONS.iter().any(|o| o.id == id && o.person), "{id} can lift a limit or redirect events");
	}
}

#[test]
fn core_can_go_on_after_guild_stops_work() {
	for id in ["getAsk", "answerAsk", "assignWorkItem"] {
		assert!(CORE_OPERATIONS.contains(&id), "core stops work, and {id} is needed to go on");
	}
}

#[test]
fn a_public_runtime_can_be_made_with_core_alone() {
	let schema = schema_for!(CreateRuntime).to_value();
	assert!(schema["properties"]["visibility"].is_object());
}

#[test]
fn a_stopped_review_or_offer_reaches_a_person() {
	assert_eq!(next(Status::InReview, Cause::NoReviewer).unwrap(), Status::Waiting);
	assert_eq!(next(Status::Queued, Cause::Unclaimed).unwrap(), Status::Waiting);
	assert_eq!(next(Status::Queued, Cause::AssigneeGone).unwrap(), Status::Waiting);
	assert_eq!(next(Status::Queued, Cause::LimitReached).unwrap(), Status::Waiting);
	assert!(next(Status::Completed, Cause::Claim).is_err());
}

#[test]
fn null_clears_a_date_and_absence_keeps_it() {
	let cleared: UpdateWorkItem = serde_json::from_value(json!({ "due_at": null })).unwrap();
	let kept: UpdateWorkItem = serde_json::from_value(json!({})).unwrap();
	assert_eq!(cleared.due_at, Some(None));
	assert_eq!(kept.due_at, None);
}

#[test]
fn openapi_references_resolve_and_operations_are_unique() {
	let document = openapi::document();
	let mut open = vec![&document];
	while let Some(value) = open.pop() {
		match value {
			Value::Object(fields) => {
				if let Some(path) = fields.get("$ref").and_then(Value::as_str) {
					assert!(document.pointer(&path[1..]).is_some(), "{path} does not resolve");
				}
				open.extend(fields.values());
			}
			Value::Array(items) => open.extend(items),
			_ => {}
		}
	}
	let ids: HashSet<_> = OPERATIONS.iter().map(|o| o.id).collect();
	let routes: HashSet<_> = OPERATIONS.iter().map(|o| (format!("{:?}", o.method), o.path)).collect();
	assert_eq!((ids.len(), routes.len()), (OPERATIONS.len(), OPERATIONS.len()));
}

#[test]
fn the_contract_says_which_parameters_a_call_needs() {
	let document = openapi::document();
	for operation in OPERATIONS.iter().filter(|operation| operation.query.is_some()) {
		let method = format!("{:?}", operation.method).to_lowercase();
		let parameters = document["paths"][operation.path][&method]["parameters"].as_array().unwrap();
		let needed = parameters.iter().filter(|p| p["in"] == "query" && p["required"] == true);
		let needed: Vec<_> = needed.map(|p| p["name"].as_str().unwrap()).collect();
		let expected: &[&str] = match operation.id {
			"getUsage" => &["by", "from", "to"],
			"getWorkStats" => &["by"],
			_ => &[],
		};
		assert_eq!(needed, expected, "{}", operation.id);
	}
}

/// The service still sends it to the clients of the drafts, and no new client should begin to read it.
#[test]
fn the_contract_does_not_name_what_only_drafts_read() {
	let problem = &openapi::document()["components"]["schemas"]["Problem"]["properties"];
	assert!(problem["conflict"].is_object() && problem.get("current").is_none(), "{problem}");
}

#[test]
fn schema_names_do_not_depend_on_order() {
	let document = openapi::document();
	for name in document["components"]["schemas"].as_object().unwrap().keys() {
		assert!(!name.ends_with(|c: char| c.is_ascii_digit()), "{name} was numbered to avoid a clash");
	}
}

#[test]
fn published_signing_vectors_verify() {
	let vectors: Value = serde_json::from_str(&spec::files()["signing/vectors.json"]).unwrap();
	for case in vectors["cases"].as_array().unwrap() {
		let field = |name: &str| case[name].as_str().unwrap();
		let secrets: Vec<_> =
			case["secrets"].as_array().unwrap().iter().map(|s| Secret::parse(s.as_str().unwrap()).unwrap()).collect();
		let result = verify(
			&secrets,
			field("webhook_id"),
			field("webhook_timestamp"),
			field("webhook_signature"),
			field("body").as_bytes(),
			case["now"].as_i64().unwrap(),
		);
		let expected = match field("result") {
			"valid" => Ok(()),
			"outside_tolerance" => Err(SigningError::OutsideTolerance),
			"no_match" => Err(SigningError::NoMatch),
			"malformed_timestamp" => Err(SigningError::MalformedTimestamp),
			other => panic!("unknown result {other}"),
		};
		assert_eq!(result, expected, "{}", field("name"));
	}
}

#[test]
fn the_documented_event_is_valid() {
	let page = include_str!("../../../spec/delivery.md");
	let example =
		page.split("```json\n").nth(1).and_then(|rest| rest.split("```").next()).expect("the page has an example");
	let value: Value = serde_json::from_str(example).unwrap();
	let schema: Value = serde_json::from_str(&spec::files()["events/work_item.offered.json"]).unwrap();
	check(&schema, &value, "delivery.md");
	serde_json::from_value::<Event>(value).unwrap();
}

#[test]
fn the_documented_work_report_matches_the_wire_format() {
	let page = include_str!("../../../spec/coordination.md");
	let section = page.split_once("## Finished tasks").unwrap().1;
	let example = section.split_once("```json\n").unwrap().1.split("```").next().unwrap();
	let value: Value = serde_json::from_str(example).unwrap();
	let schema = schema_for!(WorkStatsReport).to_value();
	check(&schema, &value, "coordination.md");
	let mut report: WorkStatsReport = serde_json::from_value(value).unwrap();
	let row = &mut report.items[0];
	row.timed = 0;
	row.mean_ms = None;
	row.median_ms = None;
	let empty = json!(report);
	check(&schema, &empty, "a report without times");
	for field in ["mean_ms", "median_ms"] {
		assert_eq!(empty["items"][0].get(field), Some(&Value::Null));
	}
}

#[test]
fn every_core_name_exists() {
	for name in CORE_OPERATIONS.iter().chain(PEOPLE_OPERATIONS) {
		assert!(OPERATIONS.iter().any(|o| o.id == *name), "{name} is not an operation");
	}
	let both: HashSet<_> = CORE_OPERATIONS.iter().chain(PEOPLE_OPERATIONS).collect();
	assert_eq!(both.len(), CORE_OPERATIONS.len() + PEOPLE_OPERATIONS.len(), "a name is in both sets or twice in one");
	for name in CORE_EVENTS {
		assert!(EVENT_TYPES.iter().any(|e| e.name == *name), "{name} is not an event type");
	}
}

#[test]
fn only_the_send_reply_has_a_guidance_effect() {
	let schema = schema_for!(Guidance).to_value();
	let mut message = sample(&schema, &schema, false);
	let old: SentGuidance = serde_json::from_value(message.clone()).unwrap();
	assert_eq!(old.effect, None);
	assert_eq!(json!(old), message);

	for (effect, name) in [
		(GuidanceEffect::Woken, "woken"),
		(GuidanceEffect::Told, "told"),
		(GuidanceEffect::Restarted, "restarted"),
		(GuidanceEffect::NextStart, "next_start"),
	] {
		message["effect"] = json!(name);
		assert_eq!(json!(SentGuidance { guidance: old.guidance.clone(), effect: Some(effect) }), message);
	}
	message["effect"] = json!("new_in_v1_9");
	let new: SentGuidance = serde_json::from_value(message.clone()).unwrap();
	assert_eq!(new.effect, Some(GuidanceEffect::Unknown));
	let stored: Guidance = serde_json::from_value(message).unwrap();
	assert_eq!(json!(stored), json!(old));
}

/// Every list that a client reads is either complete, which the schema says, or read with room for what comes later.
#[test]
fn a_value_that_can_grow_reads_as_unknown() {
	macro_rules! grows {
		($($word:ident)* ; $($tagged:ident)*) => {{
			$(assert!(matches!(serde_json::from_str(r#""new_in_v1_9""#), Ok($word::Unknown { .. })), stringify!($word));)*
			$(for sent in [r#"{"type":"new","kind":"new"}"#, r#"{"type":"new","kind":"new","id":"x_1","x":1}"#] {
				assert!(matches!(serde_json::from_str(sent), Ok($tagged::Unknown)), "{}: {sent}", stringify!($tagged));
			})*
			HashSet::from([$(stringify!($word),)* $(stringify!($tagged)),*])
		}};
	}
	let grows = grows! {
		BlockerFailed OnFailure ReviewKind NoteCode
		Status Cause Hold RunState WaitKind AskKind StopReason Choice Verdict AskState PassReason DeliveryState Scope AgentState
		AgentAccess Lifecycle Routing RuntimeVisibility InboxReason InboxState AuditOutcome ReadinessStatus Missed Overlap
		FiringOutcome LogKind GuidanceState GuidanceEffect ActorType OrganizationAccess StartObstacle SpendSource ErasureNeed ErasureState
		Recipient OrganizationRole OffReason GithubEvent GithubAuthor GithubOthers LeftOut ConfirmedBy
		KeyState KeyRefusal QuestionsToPeople ErrorCode VersionState PromiseReason ExampleKind NeedType Apart StepKind ContractRunState
		ContractEndReason InvalidTurnCode
		NodeKind NodeState NodeOutcome WaitReason EdgeKind ChainKind VerificationResult;
		Evidence WaitFor AskBody Answer Delivery TriggerSource HistoryChange ReviewPolicy Actor Leader Participant
	};
	// A client also keeps the original name of a new value type.
	let new = json!("new_in_v1_9");
	let kind: ValueType = serde_json::from_value(new.clone()).unwrap();
	assert_eq!(kind, ValueType::Unknown("new_in_v1_9".into()));
	assert_eq!(serde_json::to_value(kind).unwrap(), new);
	// A client reads an unknown event through `Received`.
	let otherwise = HashSet::from(["Event", "ValueType"]);
	for (name, schema) in answers() {
		let says = |text: &str| schema["description"].as_str().is_some_and(|about| about.ends_with(text));
		if schema["x-complete"] == true {
			assert!(says("This list is complete in v1.") && !grows.contains(name.as_str()), "{name}");
		} else if says("This list can grow in v1.") {
			assert!(grows.contains(name.as_str()) || otherwise.contains(name.as_str()), "nobody can read a new {name}");
		}
	}
}

#[test]
fn a_step_outside_the_approval_refuses_the_agent() {
	let reason = StartObstacle::NotApprovedForStep;
	assert_eq!(json!(reason), "not_approved_for_step");
	assert!(reason.refuses());
}

/// v1 can allow more later, and never less.
#[test]
fn everything_that_a_caller_sends_has_a_highest_size() {
	fn look(schema: &Value, root: &Value, place: &str, seen: &mut HashSet<String>) {
		if let Some(path) = schema["$ref"].as_str() {
			// NyxID defines this one.
			if !path.ends_with("/IdentityEvent") && seen.insert(path.to_owned()) {
				look(root.pointer(&path[1..]).unwrap(), root, path, seen);
			}
			return;
		}
		if !schema.is_object() {
			return;
		}
		let has = |names: &[&str]| names.iter().any(|name| schema.get(name).is_some());
		let is = |kind: &str| schema["type"] == kind || schema["type"].as_array().is_some_and(|all| all[0] == kind);
		let fixed = ["enum", "const", "pattern"];
		assert!(!is("integer") || has(&["maximum"]), "a number without `maximum`: {place}");
		assert!(!is("array") || has(&["maxItems"]), "a list without `maxItems`: {place}");
		let ends = has(&["maxLength"])
			|| schema["x-max-bytes"].as_u64().is_some_and(|n| n > 0)
			|| has(&fixed)
			|| schema["format"].as_str().is_some_and(|it| it.starts_with("date"));
		assert!(!is("string") || ends, "a text without a size limit: {place}");
		for (name, inner) in schema["properties"].as_object().into_iter().flatten() {
			look(inner, root, &format!("{place}.{name}"), seen);
		}
		for name in ["items", "additionalProperties"] {
			look(&schema[name], root, place, seen);
		}
		for choice in ["oneOf", "anyOf"].iter().flat_map(|name| schema[name].as_array().into_iter().flatten()) {
			look(choice, root, place, seen);
		}
	}
	let document = openapi::document();
	let mut seen = HashSet::new();
	for operation in document["paths"].as_object().unwrap().values().flat_map(|path| path.as_object().unwrap().values())
	{
		let id = operation["operationId"].as_str().unwrap();
		for parameter in operation["parameters"].as_array().unwrap() {
			look(&parameter["schema"], &document, &format!("{id} {}", parameter["name"]), &mut seen);
		}
		look(&operation["requestBody"]["content"]["application/json"]["schema"], &document, id, &mut seen);
	}
	assert!(seen.len() > 40, "{}", seen.len());
}

#[test]
fn an_actor_of_a_known_kind_still_needs_its_id() {
	let agent = json!({ "type": "agent", "id": "agt_01jz0000000000000000000000" });
	assert_eq!(json!(serde_json::from_value::<Actor>(agent.clone()).unwrap()), agent);
	assert_eq!(serde_json::from_value::<Actor>(json!({ "type": "system" })).unwrap(), Actor::System);
	for sent in [json!({ "type": "agent" }), json!({ "type": "agent", "id": "mem_1" }), json!({ "id": "x" })] {
		assert!(serde_json::from_value::<Actor>(sent.clone()).is_err(), "{sent}");
	}
}

/// A product can use a newer client than its Guild, which refuses a field that it does not know.
#[test]
fn a_model_that_nobody_named_is_not_sent() {
	let result = Submission { summary: "Done".into(), output: None };
	let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	let agent = PutAgent {
		name: "One".into(),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Workspace,
		access: None,
		state: None,
		takes_work: None,
		scopes: None,
		max_concurrent_runs: None,
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	for sent in [json!(Heartbeat::default()), json!(submit), json!(agent)] {
		assert!(sent.get("model").is_none(), "{sent}");
	}
}

#[test]
fn only_these_operations_take_a_request_confirmed_on_a_page() {
	let mut found = vec![];
	let document = openapi::document();
	for operation in OPERATIONS {
		let method = format!("{:?}", operation.method).to_lowercase();
		let call = &document["paths"][operation.path][method];
		if call["x-guild-request"] == true {
			assert!(operation.person);
			let headers = call["parameters"].as_array().unwrap();
			let key = headers.iter().find(|h| h["name"] == "Idempotency-Key").unwrap();
			assert_eq!(key["required"], operation.id != "putConnection");
			found.push(operation.id);
		}
	}
	found.sort();
	assert_eq!(
		found,
		[
			"createAgent",
			"createDepartment",
			"createRuntime",
			"createTrigger",
			"putConnection",
			"rotateRuntimeSecret",
			"updateDepartment",
			"updateTrigger",
			"updateWorkspace",
		]
	);
	let schema = &document["components"]["schemas"]["ConfirmedRequest"];
	assert_eq!(schema["additionalProperties"], false);
	let names = schema["properties"]["operation"]["enum"].as_array().unwrap();
	let mut operations: Vec<_> = names.iter().map(|name| name.as_str().unwrap()).collect();
	operations.sort();
	assert_eq!(operations, found);
	assert_eq!(schema["properties"]["confirmed_by"]["enum"], serde_json::json!(["page"]));
	let schemas = &document["components"]["schemas"];
	assert_eq!(schemas["ConfirmedAnswer"]["properties"]["confirmed_by"]["const"], "private_chat");
	assert_eq!(
		schema["if"]["properties"]["operation"]["enum"],
		json!(["updateDepartment", "updateTrigger", "updateWorkspace"])
	);
	assert_eq!(schema["then"]["required"], json!(["revision"]));
	assert_eq!(schema["else"]["not"]["required"], json!(["revision"]));
}

#[test]
fn contract_run_errors_are_documented_on_the_calls_that_return_them() {
	for (id, code) in [
		("claimWorkItem", ErrorCode::NotIndependent),
		("submitRun", ErrorCode::InvalidState),
		("submitRun", ErrorCode::NotIndependent),
		("getContractGraph", ErrorCode::InvalidState),
	] {
		let operation = OPERATIONS.iter().find(|op| op.id == id).unwrap();
		assert!(operation.errors.contains(&code), "{id} {code:?}");
	}
}
