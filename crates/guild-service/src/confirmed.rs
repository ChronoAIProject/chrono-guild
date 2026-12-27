//! A token for one answer that a person confirmed outside Guild. What such a token may do is decided here and in
//! `answer_ask`, and nowhere else.

use guild_contract::error::ErrorCode;

use crate::cx::Call;

/// Whether the token fits the request, if it is one for a single answer. What it says of the revision of the ask
/// can only be compared in the transaction that answers.
pub fn fits(call: &Call) -> Result<(), (ErrorCode, &'static str)> {
	let Some(only) = &call.caller.confirmed else { return Ok(()) };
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
