//! The values that a work item expects from its result: who can return them, and whether they are there.

use std::collections::BTreeSet;

use guild_contract::{common::*, error::ErrorCode, values::*, work::*};

use crate::{
	cx::Cx,
	docs::*,
	fault::{Fault, Refusal},
	work::small,
};

/// What the schema cannot say about a list.
pub fn check_list(expected: &[ExpectedValue]) -> Result<(), Fault> {
	let mut names = BTreeSet::new();
	for (i, value) in expected.iter().enumerate() {
		let wrong = |field: &str, message: &str| Err(Fault::field(format!("/expected_values/{i}/{field}"), message));
		if !names.insert(&value.name) {
			return wrong("name", "is there twice");
		}
		match value.kind {
			ValueType::Unknown(_) => return wrong("type", "is not known"),
			ValueType::Choice if value.choices.is_empty() => return wrong("choices", "is required for a `choice`"),
			ValueType::Choice => {}
			_ if !value.choices.is_empty() => return wrong("choices", "goes only with the type `choice`"),
			_ => {}
		}
	}
	let all = serde_json::to_value(expected).map_err(Fault::internal)?;
	small("expected_values", Some(&all))
}

impl Cx<'_> {
	/// Whether the assignee is an agent that cannot return what this work requires.
	pub async fn lacks_values(&mut self, assignee: &Assignee, expected: &[ExpectedValue]) -> Result<bool, Fault> {
		let Assignee::Agent(id) = assignee else { return Ok(false) };
		Ok(requires_values(expected) && !self.agent(id).await?.agent.returns_values())
	}

	pub async fn can_return(
		&mut self,
		assignee: &Assignee,
		expected: &[ExpectedValue],
		field: &str,
	) -> Result<(), Fault> {
		if !self.lacks_values(assignee, expected).await? {
			return Ok(());
		}
		let why = "is an agent that returns text only, and this work requires a value. Its `supports` has no \
			`expected_values`";
		Err(Fault::field(field, why))
	}

	/// Whether the work can expect this from now on. Nobody who has the work already may come to need something
	/// that they cannot give.
	pub async fn check_new_list(&mut self, doc: &ItemDoc, expected: &[ExpectedValue]) -> Result<(), Fault> {
		check_list(expected)?;
		if requires_values(&doc.item.expected_values) {
			return Ok(());
		}
		let mut have: Vec<Assignee> = doc.item.assignee.iter().cloned().collect();
		if let Some(run) = &doc.item.run_id
			&& let Party::Agent(id) = self.run(run).await?.run.holder.clone()
		{
			have.push(Assignee::Agent(id));
		}
		for assignee in have {
			if self.lacks_values(&assignee, expected).await? {
				let why = "requires a value, and the agent that has this work returns text only. Give the work to \
					someone else first";
				return Err(Fault::field("/expected_values", why));
			}
		}
		Ok(())
	}

	/// Refuses a result whose values do not fit the list. The run goes on, so nothing of it is lost. An agent
	/// that returns text only never heard of the list, so it is asked for nothing unless a value is required.
	pub async fn check_values(&mut self, doc: &ItemDoc, holder: &Party, result: &Submission) -> Result<(), Fault> {
		let expected = &doc.item.expected_values;
		if expected.is_empty() {
			return Ok(());
		}
		let knows = match holder {
			Party::Agent(id) => self.agent(id).await?.agent.returns_values(),
			Party::Member(_) => true,
		};
		let errors = if knows || requires_values(expected) {
			wrong_values(expected, result.output.as_ref())
		} else {
			// Keep the exemption for known optional values. Never accept one whose type we lost.
			expected
				.iter()
				.filter(|v| matches!(v.kind, ValueType::Unknown(_)))
				.flat_map(|v| wrong_values(std::slice::from_ref(v), result.output.as_ref()))
				.collect()
		};
		if errors.is_empty() {
			return Ok(());
		}
		let named: Vec<_> = errors.iter().map(|error| format!("{}: {}", error.field, error.message)).collect();
		Err(Fault::Refused(Box::new(Refusal {
			code: ErrorCode::InvalidRequest,
			detail: format!("{}. The run goes on", named.join(", ")),
			errors,
			conflict: None,
			limit: None,
			approvable_on_page: None,
			run_ended: false,
		})))
	}
}
