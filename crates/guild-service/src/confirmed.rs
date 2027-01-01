//! Check the approval before looking up a stored response. The current revision and the person's role
//! in the workspace are checked in the transaction.

use guild_contract::{
	confirmation::{ConfirmedRequest, RequestOperation, body_digest},
	error::ErrorCode,
	org::UpdateWorkspace,
	runtime::{CreateAgent, NewAgentOwner},
	trigger::{CreateTrigger, TriggerSource, UpdateTrigger},
};

use crate::{
	cx::{Call, Cx},
	fault::Fault,
};

type Refusal = (ErrorCode, &'static str);

pub fn fits(call: &Call) -> Result<(), Refusal> {
	if let Some(request) = call.caller.approved_request() {
		return exact(call, request);
	}
	let Some(only) = call.caller.approved_answer() else { return Ok(()) };
	if call.operation.id != "answerAsk" {
		return Err((ErrorCode::Forbidden, "This token is for one confirmed answer and for nothing else."));
	}
	let named = |name: &str, id: &str| call.path.get(name).is_some_and(|sent| sent == id);
	let why = if call.headers.contains_key("acting-as") {
		"A person confirmed this answer, so it cannot come from an agent. Leave out `Acting-As`."
	} else if !named("workspace_id", only.workspace_id.as_str()) || !named("ask_id", only.ask_id.as_str()) {
		"The person confirmed an answer to another ask."
	} else if !only.is_for(&call.body) {
		"The person confirmed another answer. The body must be the same, byte for byte."
	} else {
		return Ok(());
	};
	Err((ErrorCode::PersonRequired, why))
}

fn exact(call: &Call, request: &ConfirmedRequest) -> Result<(), Refusal> {
	if call.operation.id != request.operation.id() {
		let code = if call.operation.person { ErrorCode::PersonRequired } else { ErrorCode::Forbidden };
		return Err((code, "This token is for another operation."));
	}
	// Compare the path as sent. The route parameters alone would lose the spelling and the query.
	if call.uri.path() != request.path || call.uri.query().is_some() {
		return Err((ErrorCode::PersonRequired, "Send the approved path without a query."));
	}
	if ["acting-as", "acting-run", "fencing-token"].iter().any(|name| call.headers.contains_key(*name)) {
		return Err((ErrorCode::PersonRequired, "An approved request cannot act for an agent, a runtime or a run."));
	}
	let matches = |name: &str, value: Option<&str>| {
		call.headers.get_all(name).iter().map(|h| h.as_bytes()).eq(value.into_iter().map(str::as_bytes))
	};
	let revision = request.revision.map(|r| format!("\"{}\"", r.0));
	if !matches("if-match", revision.as_deref()) {
		return Err((ErrorCode::PersonRequired, "Send If-Match only for the exact revision the person approved."));
	}
	if !matches("idempotency-key", Some(&request.confirmation_id)) {
		return Err((ErrorCode::PersonRequired, "Use the confirmation_id as the Idempotency-Key."));
	}
	if request.body_sha256 != body_digest(&call.body) {
		return Err((ErrorCode::PersonRequired, "Send the approved body byte for byte."));
	}
	Ok(())
}

/// A signed-in person can have a stored response under the same key. Check the scope before replay too.
pub fn body(cx: &Cx<'_>) -> Result<(), Fault> {
	let call = cx.call();
	let Some(request) = call.caller.approved_request() else { return Ok(()) };
	let allowed = match request.operation {
		RequestOperation::UpdateWorkspace => cx.body_with_fields::<UpdateWorkspace>().is_ok_and(|(patch, fields)| {
			let Some(fields) = fields.as_object() else { return false };
			!fields.is_empty()
				&& fields.iter().all(|(key, value)| match key.as_str() {
					"coordinator" => {
						patch.coordinator.as_ref().is_some_and(|id| id.is_none() || patch.coordinator_reads_all)
					}
					"coordinator_reads_all" => patch.coordinator.is_some(),
					"limits" => value.as_object().is_some_and(|limits| !limits.is_empty()),
					_ => false,
				})
		}),
		RequestOperation::CreateTrigger => {
			cx.body::<CreateTrigger>().is_ok_and(|body| matches!(body.source, TriggerSource::Schedule { .. }))
		}
		RequestOperation::UpdateTrigger => cx
			.body::<UpdateTrigger>()
			.is_ok_and(|patch| matches!(patch.source, None | Some(TriggerSource::Schedule { .. }))),
		RequestOperation::CreateAgent => cx.body::<CreateAgent>().is_ok_and(
			|body| matches!(body.agent.owner, NewAgentOwner::Person(subject) if subject == call.caller.subject),
		),
		RequestOperation::CreateRuntime
		| RequestOperation::RotateRuntimeSecret
		| RequestOperation::PutConnection
		| RequestOperation::CreateDepartment
		| RequestOperation::UpdateDepartment => return Ok(()),
	};
	if !allowed || serde_json::from_slice::<UniqueFields>(&call.body).is_err() {
		cx.need_person()?;
	}
	Ok(())
}

/// Structures reject repeated fields when read from bytes. Maps, including agent extensions, keep the last value.
struct UniqueFields;

impl<'de> serde::Deserialize<'de> for UniqueFields {
	fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		deserializer.deserialize_any(Self)
	}
}

impl<'de> serde::de::Visitor<'de> for UniqueFields {
	type Value = Self;

	fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("a JSON value with distinct field names")
	}

	fn visit_map<M: serde::de::MapAccess<'de>>(self, mut map: M) -> Result<Self, M::Error> {
		let mut keys = std::collections::HashSet::new();
		while let Some(name) = map.next_key::<String>()? {
			if !keys.insert(name) {
				return Err(serde::de::Error::custom("repeated field"));
			}
			map.next_value::<Self>()?;
		}
		Ok(self)
	}

	fn visit_seq<S: serde::de::SeqAccess<'de>>(self, mut seq: S) -> Result<Self, S::Error> {
		while seq.next_element::<Self>()?.is_some() {}
		Ok(self)
	}

	fn visit_str<E>(self, _: &str) -> Result<Self, E> {
		Ok(self)
	}

	fn visit_bool<E>(self, _: bool) -> Result<Self, E> {
		Ok(self)
	}

	fn visit_u64<E>(self, _: u64) -> Result<Self, E> {
		Ok(self)
	}

	fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
		Ok(self)
	}

	fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
		Ok(self)
	}

	fn visit_unit<E>(self) -> Result<Self, E> {
		Ok(self)
	}
}
