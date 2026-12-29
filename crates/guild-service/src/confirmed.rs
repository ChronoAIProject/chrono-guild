//! Check the approval before looking up a stored response. The current revision and the person's role
//! in the workspace are checked in the transaction.

use guild_contract::{
	confirmation::{ConfirmedRequest, body_digest},
	error::ErrorCode,
};

use crate::cx::Call;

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
