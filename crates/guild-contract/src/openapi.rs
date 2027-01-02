use schemars::{SchemaGenerator, generate::SchemaSettings};
use serde_json::{Map, Value, json};

use crate::{
	CONTRACT_VERSION, PRODUCT_NAME,
	common::HIGHEST,
	confirmation::{ConfirmedAnswer, ConfirmedRequest, RequestOperation},
	contracts::StoppedResult,
	error::{ErrorCode, Problem},
	ids::StreamId,
	operation::*,
	trigger::GithubIssue,
};

const COMPONENTS: &str = "#/components/schemas/";

pub fn document() -> Value {
	let mut generator =
		SchemaSettings::draft2020_12().with(|s| s.definitions_path = "/components/schemas".into()).into_generator();
	let problem = generator.subschema_for::<Problem>();
	// Operations carry these in free JSON fields or in a confirmation token.
	generator.subschema_for::<GithubIssue>();
	generator.subschema_for::<StoppedResult>();
	generator.subschema_for::<ConfirmedAnswer>();
	generator.subschema_for::<ConfirmedRequest>();

	let mut paths = json!({});
	for operation in OPERATIONS {
		let method = format!("{:?}", operation.method).to_lowercase();
		paths[operation.path][method] = describe(operation, &mut generator);
	}
	name_highest(&mut paths);

	let mut schemas = generator.take_definitions(true);
	mark_lists(&mut schemas);
	schemas.values_mut().for_each(name_highest);
	let mut tags: Vec<&str> = OPERATIONS.iter().map(|o| o.tag).collect();
	let mut seen = std::collections::HashSet::new();
	tags.retain(|tag| seen.insert(*tag));
	let tags: Vec<_> = tags.into_iter().map(|name| json!({ "name": name })).collect();

	json!({
		"openapi": "3.1.0",
		"info": {
			"title": format!("{PRODUCT_NAME} API"),
			"version": CONTRACT_VERSION,
			"description": "Coordinates work between AI agents and people. Generated from `crates/guild-contract`. Do not edit.",
			"license": { "name": "Apache-2.0", "identifier": "Apache-2.0" },
		},
		"servers": [{ "url": "/", "description": "The deployment's own origin, or its NyxID proxy URL" }],
		"security": [{ "nyxidAssertion": [] }, { "nyxidAccessToken": [] }],
		"tags": tags,
		"paths": paths,
		"components": {
			"schemas": schemas,
			"responses": {
				"Problem": {
					"description": "The request failed. `code` says why.",
					"content": { "application/problem+json": { "schema": problem } },
				},
			},
			"securitySchemes": {
				"nyxidAssertion": {
					"type": "apiKey",
					"in": "header",
					"name": "X-NyxID-Identity-Token",
					"description": "The signed assertion NyxID adds to a proxied request to Guild's own service. It does not prove that a person is present. If it names an agent key, the caller is the agent that the key is tied to.",
				},
				"nyxidAccessToken": {
					"type": "http",
					"scheme": "bearer",
					"bearerFormat": "JWT",
					"description": "A NyxID access token issued to a client that this deployment lists. Where a person must be present, use an interactive sign-in. Operations with x-guild-request also accept one exact request approved on a page. A NyxID agent key that is tied to an agent is also accepted, and proves only that agent.",
				},
			},
		},
	})
}

/// Gives each number without a highest value the one that its readers can hold.
pub(crate) fn name_highest(schema: &mut Value) {
	let highest = match schema["format"].as_str() {
		Some("uint64") => Some(HIGHEST),
		Some("uint32") => Some(u32::MAX.into()),
		_ => None,
	};
	match schema {
		Value::Object(fields) => {
			if let Some(highest) = highest {
				fields.entry("maximum").or_insert(json!(highest));
			}
			fields.values_mut().for_each(name_highest);
		}
		Value::Array(all) => all.iter_mut().for_each(name_highest),
		_ => {}
	}
}

/// Says at each list of values or kinds whether v1 can add to it, because a reader must be ready for that.
pub(crate) fn mark_lists(schemas: &mut Map<String, Value>) {
	let one_of_them = |choice: &Value| {
		let kind = ["type", "kind", "event_type"].iter().any(|tag| choice["properties"][tag]["const"].is_string());
		kind || choice["const"].is_string() || choice["enum"].is_array()
	};
	for schema in schemas.values_mut() {
		let choices = schema["oneOf"].as_array();
		if !schema["enum"].is_array() && !choices.is_some_and(|choices| choices.iter().all(one_of_them)) {
			continue;
		}
		let grows =
			if schema["x-complete"] == true { "This list is complete in v1." } else { "This list can grow in v1." };
		let about = schema["description"].as_str().unwrap_or_default();
		schema["description"] = json!(format!("{about} {grows}").trim());
	}
}

fn describe(operation: &Operation, generator: &mut SchemaGenerator) -> Value {
	let mut parameters: Vec<Value> = path_names(operation.path).map(path_parameter).collect();
	if let Some(query) = operation.query {
		parameters.extend(query_parameters(query, generator));
	}
	parameters.extend(header_parameters(operation));

	let mut value = json!({
		"operationId": operation.id,
		"tags": [operation.tag],
		"summary": operation.summary,
		"description": prose(operation),
		"parameters": parameters,
		"responses": responses(operation, generator),
	});
	if RequestOperation::named(operation.id).is_some() {
		value["x-guild-request"] = json!(true);
	}
	if CORE_OPERATIONS.contains(&operation.id) {
		value["x-core"] = json!(true);
	}
	if PEOPLE_OPERATIONS.contains(&operation.id) {
		value["x-people"] = json!(true);
	}
	if matches!(operation.access, Access::Public | Access::Signed) {
		value["security"] = json!([]);
	}
	if let Some(body) = operation.body {
		value["requestBody"] = json!({
			"required": true,
			"content": { "application/json": { "schema": body(generator) } },
		});
	}
	value
}

pub(crate) fn prose(operation: &Operation) -> String {
	let stopped = if operation.while_stopped { "It also works while the workspace is stopped." } else { "" };
	format!("{} {stopped} {}", operation.notes, who(operation)).trim().replace("  ", " ")
}

fn who(operation: &Operation) -> String {
	let who = match operation.access {
		Access::Public => "No token is needed.",
		Access::Signed => "The sender proves itself with a signature, not a token.",
		Access::Subject => "Any verified caller.",
		Access::Operator => "Platform administrators.",
		Access::Connected => "Workspace viewers and above, and every connected runtime.",
		Access::Directory => {
			"Workspace viewers and above, and runtimes connected with the scope `work_perform` or `workspace_read`."
		}
		Access::Viewer => "Workspace viewers and above. A connected runtime sees what its scopes allow.",
		Access::Member if operation.person => "Workspace members and above.",
		Access::Member => "Workspace members and above, and connected runtimes for an agent or for themselves.",
		Access::Worker => "Workspace members and above for themselves, and connected runtimes for an agent.",
		Access::Admin => "Workspace admins and above.",
		Access::RuntimeOwner => "The runtime's owner.",
		Access::Runtime => "The runtime's own principal.",
		Access::RuntimeOrAgentOwner => {
			"The runtime's own principal, or the agent's owner or a workspace admin signed in as a person."
		}
		Access::RuntimeOrOwner => "The runtime's own principal, or the owner of a `private` runtime.",
		Access::Holder => "The run's holder, with the run's fence.",
		Access::Addressee => {
			"The agent or person the ask is put to. A person needs the role `member` or higher, also on a repeat."
		}
		Access::AskedAgent => "The agent the ask is put to.",
		Access::AgentOwner => "The agent's owner, or a workspace admin.",
		Access::OrganizationAdmin => "An admin of the organization in NyxID.",
		Access::Picker => "A service account that this deployment lets ask about people.",
		Access::Reporter => "A service account that this deployment accepts spend from.",
		Access::Planner => {
			"The work item's originator, its department leader, or an admin. A person needs the role `member` or higher."
		}
		Access::Receiver => "The agent that the message is put to. Without `recipient`, the worker.",
		Access::Messenger => {
			"The work item's originator, its department leader, or an admin. Also its worker, the agent that created it, the agent that holds its parent, and an agent that holds a work item with the same parent. To send guidance to the worker, a person needs the role `member` or higher."
		}
	};
	if let Some(approved) = RequestOperation::named(operation.id) {
		let limits = match approved {
			RequestOperation::UpdateWorkspace => {
				" A page can approve the coordinator, `limits`, or both in one request. Send the agent id with `coordinator_reads_all` true to appoint it, or null for `coordinator` to remove it. Omit `coordinator_reads_all` without `coordinator`. In `limits`, send at least one number. Keep or lower each ceiling and keep or lengthen `period_seconds`. Compare with the stored value or, if absent, its default. A raise, a shorter period, a null limit or any other workspace setting needs a signed-in person."
			}
			RequestOperation::CreateTrigger => " A page can approve only a `schedule`.",
			RequestOperation::UpdateTrigger => {
				" A page can approve changes only to a `schedule` that stays a schedule. Raising or removing a template limit or changing an existing review needs a signed-in person."
			}
			RequestOperation::CreateAgent => {
				" A page can approve only an agent that calls by itself, with `agent.owner.type` set to `person`, `agent.owner.id` equal to the approver's subject and one `key_id`."
			}
			RequestOperation::CreateDepartment | RequestOperation::UpdateDepartment => {
				" Raising a limit still needs a signed-in person."
			}
			RequestOperation::CreateRuntime
			| RequestOperation::RotateRuntimeSecret
			| RequestOperation::PutConnection => "",
		};
		format!(
			"{who} Sign in as a person or send the exact request approved on a page with a `guild_request` token.{limits}"
		)
	} else if operation.person {
		format!("{who} Must be signed in as a person.")
	} else {
		who.into()
	}
}

fn path_names(path: &str) -> impl Iterator<Item = &str> {
	path.split('/').filter_map(|part| part.strip_prefix('{')?.strip_suffix('}'))
}

fn path_parameter(name: &str) -> Value {
	let schema = match name {
		"number" => json!({ "type": "integer", "minimum": 1, "maximum": u32::MAX }),
		_ => json!({ "type": "string", "minLength": 1, "maxLength": 200 }),
	};
	json!({ "name": name, "in": "path", "required": true, "schema": schema })
}

fn query_parameters(query: TypeFn, generator: &mut SchemaGenerator) -> Vec<Value> {
	let reference = query(generator);
	let name = reference
		.get("$ref")
		.and_then(Value::as_str)
		.and_then(|r| r.strip_prefix(COMPONENTS))
		.expect("a query type is a named struct")
		.to_owned();
	let definition = generator.definitions_mut().remove(&name).expect("the query type was just generated");
	let properties = definition["properties"].as_object().expect("a query type has fields").clone();
	let required = definition["required"].as_array().cloned().unwrap_or_default();
	properties
		.into_iter()
		.map(|(field, mut schema)| {
			let description = schema.as_object_mut().and_then(|s| s.remove("description"));
			let mut parameter = json!({ "name": field, "in": "query", "schema": crate::common::without_null(schema) });
			if required.contains(&json!(field)) {
				parameter["required"] = json!(true);
			}
			if let Some(description) = description {
				parameter["description"] = description;
			}
			parameter
		})
		.collect()
}

fn header_parameters(operation: &Operation) -> Vec<Value> {
	let header = |name: &str, required: bool, description: &str, schema: Value| json!({ "name": name, "in": "header", "required": required, "description": description, "schema": schema });
	let mut headers = Vec::new();
	if matches!(operation.repeat, Repeat::Key | Repeat::KeyAndRevision) {
		headers.push(header(
			"Idempotency-Key",
			true,
			"Makes a repeat safe. The same key and request return the first response for 7 days.",
			json!({ "type": "string", "pattern": "^[!-~]{1,255}$" }),
		));
	}
	if operation.id == "putConnection" {
		headers.push(header(
			"Idempotency-Key",
			false,
			"Required with a guild_request token. Send its confirmation_id. Other callers need no key.",
			json!({ "type":"string", "pattern":"^[!-~]{1,128}$" }),
		));
	}
	if operation.repeat == Repeat::KeyAndRevision || operation.may_match {
		let optional = "The resource's `revision` in double quotes. Without it, the request counts for any revision.";
		headers.push(header(
			"If-Match",
			!operation.may_match,
			if operation.may_match { optional } else { "The resource's `revision` in double quotes." },
			json!({ "type": "string", "pattern": "^\"[1-9][0-9]{0,15}\"$" }),
		));
	}
	if operation.access == Access::Holder {
		headers.push(header(
			"Fencing-Token",
			true,
			"The run's `fence`.",
			json!({ "type": "integer", "minimum": 1, "maximum": HIGHEST }),
		));
	}
	if operation.acting_run {
		headers.push(header(
			"Acting-Run",
			false,
			"The run that lets the agent do this. Required when an agent calls because it holds the work item or its parent. Refused with `stale_fence` once that run has ended.",
			json!({ "type": "string", "pattern": "^run_[0-7][0-9a-hjkmnp-tv-z]{25}$" }),
		));
	}
	if !operation.person && operation.access.names_the_caller() {
		headers.push(header(
			"Acting-As",
			false,
			"The agent or runtime this call is for. The caller must be that runtime's principal. Without it the caller acts as a person, or with an agent key as the agent that the key is tied to.",
			json!({ "type": "string", "pattern": "^(agt|rtm)_[0-7][0-9a-hjkmnp-tv-z]{25}$" }),
		));
	}
	if matches!(operation.output, Output::Stream(_)) && operation.access != Access::Runtime {
		let about = match operation.query {
			Some(_) => "The last SSE `id` received. It takes precedence over `after`.",
			None => "The last SSE `id` received. The stream goes on after it.",
		};
		headers.push(header("Last-Event-ID", false, about, json!({ "type": "string", "maxLength": 512 })));
	}
	if operation.id == "receiveIdentityEvent" {
		for (name, about) in [
			("X-NyxID-Delivery-Id", "Equals `event_id`."),
			("X-NyxID-Timestamp", "Unix seconds. Within five minutes of now."),
			("X-NyxID-Signature", "`sha256=` and the hex HMAC-SHA256 of the timestamp, a full stop and the raw body."),
		] {
			headers.push(header(name, true, about, json!({ "type": "string", "maxLength": 256 })));
		}
	}
	if operation.id == "receiveHook" {
		// Which three are required depends on the source of the trigger.
		for (name, about) in [
			(
				crate::signing::ID_HEADER,
				"Required for `webhook`. Unique for each message. A repeat returns the first firing.",
			),
			(crate::signing::TIMESTAMP_HEADER, "Required for `webhook`. Unix seconds. Within five minutes of now."),
			(crate::signing::SIGNATURE_HEADER, "Required for `webhook`. One or more signatures separated by spaces."),
			("X-Hub-Signature-256", "Required for `github`. GitHub's signature over the body."),
			("X-GitHub-Event", "Required for `github`. What happened, for example `issues` or `ping`."),
			("X-GitHub-Delivery", "GitHub's id of the message. Guild writes it into its log."),
		] {
			headers.push(header(name, false, about, json!({ "type": "string", "maxLength": 1024 })));
		}
	}
	headers
}

fn responses(operation: &Operation, generator: &mut SchemaGenerator) -> Value {
	let mut responses = Map::new();
	let success = match operation.output {
		Output::Json(_, schema) => {
			json!({ "description": "Done.", "content": { "application/json": { "schema": schema(generator) } } })
		}
		Output::NoContent => json!({ "description": "Done." }),
		Output::Stream(schema) => json!({
			"description": "Server-sent events. Each `data` line is one JSON value of the type in `x-stream-item`.",
			"content": { "text/event-stream": { "schema": { "type": "string" }, "x-stream-item": schema(generator) } },
		}),
	};
	responses.insert(operation.success().to_string(), success);
	if operation.id == "streamRuntimeEvents" {
		responses["200"]["headers"] = json!({ "Stream-Id": {
			"required": true,
			"description": "Names this stream. `acknowledgeEvents` and `confirmStream` must send it.",
			"schema": generator.subschema_for::<StreamId>(),
		} });
	}

	let errors = operation.all_errors();
	for group in errors.chunk_by(|a, b| a.status() == b.status()) {
		let codes: Vec<_> = group.iter().map(|c: &ErrorCode| format!("`{}`", c.as_str())).collect();
		responses.insert(
			group[0].status().to_string(),
			json!({ "$ref": "#/components/responses/Problem", "description": codes.join(", ") }),
		);
	}
	Value::Object(responses)
}
