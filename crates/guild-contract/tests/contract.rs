use std::collections::HashSet;

use guild_contract::{
	ask::*,
	common::{Actor, Leader, OffReason, Participant, UpdateLimits, UpdateWorkspaceLimits},
	confirmation::ConfirmedBy,
	erasure::{ErasureNeed, ErasureState},
	error::ErrorCode,
	event::{ActorType, AskKind, CORE_EVENTS, EVENT_TYPES, Event, EventSlice, WaitKind},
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

/// Every list that a client reads is either complete, which the schema says, or read with room for what comes later.
#[test]
fn a_value_that_can_grow_reads_as_unknown() {
	macro_rules! grows {
		($($word:ident)* ; $($tagged:ident)*) => {{
			$(assert!(matches!(serde_json::from_str(r#""new_in_v1_9""#), Ok($word::Unknown)), stringify!($word));)*
			$(for sent in [r#"{"type":"new","kind":"new"}"#, r#"{"type":"new","kind":"new","id":"x_1","x":1}"#] {
				assert!(matches!(serde_json::from_str(sent), Ok($tagged::Unknown)), "{}: {sent}", stringify!($tagged));
			})*
			HashSet::from([$(stringify!($word),)* $(stringify!($tagged)),*])
		}};
	}
	let grows = grows! {
		BlockerFailed OnFailure
		Status Cause Hold RunState WaitKind AskKind StopReason Choice Verdict AskState PassReason DeliveryState Scope AgentState
		AgentAccess Lifecycle Routing RuntimeVisibility InboxReason InboxState AuditOutcome ReadinessStatus Missed Overlap
		FiringOutcome LogKind GuidanceState ActorType OrganizationAccess StartObstacle SpendSource ErasureNeed ErasureState
		Recipient OrganizationRole ValueType OffReason GithubEvent GithubAuthor GithubOthers LeftOut ConfirmedBy
		KeyState KeyRefusal QuestionsToPeople ErrorCode;
		WaitFor AskBody Answer Delivery TriggerSource HistoryChange ReviewPolicy Actor Leader Participant
	};
	// A client reads an unknown event through `Received`.
	let otherwise = HashSet::from(["Event"]);
	for (name, schema) in answers() {
		let says = |text: &str| schema["description"].as_str().is_some_and(|about| about.ends_with(text));
		if schema["x-complete"] == true {
			assert!(says("This list is complete in v1.") && !grows.contains(name.as_str()), "{name}");
		} else if says("This list can grow in v1.") {
			assert!(grows.contains(name.as_str()) || otherwise.contains(name.as_str()), "nobody can read a new {name}");
		}
	}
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
		let ends =
			has(&["maxLength"]) || has(&fixed) || schema["format"].as_str().is_some_and(|it| it.starts_with("date"));
		assert!(!is("string") || ends, "a text without `maxLength`: {place}");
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
