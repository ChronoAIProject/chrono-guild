//! Private protocol between Guild and the builder. Each response is two JSON lines.

use serde::{Deserialize, Serialize};

use crate::contracts::{ContractVersion, Problem};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
	pub attempt_id: String,
	pub outline: String,
	pub source: String,
}

#[derive(Serialize, Deserialize)]
pub struct Accepted {
	pub accepted: bool,
	pub attempt_id: String,
	pub image_id: String,
}

#[derive(Serialize, Deserialize)]
pub struct ResultLine {
	pub attempt_id: String,
	pub image_id: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub message: Option<String>,
	#[serde(flatten)]
	pub result: Outcome,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
	Built {
		record: Box<Record>,
		module: String,
	},
	Refused {
		refusal: Refusal,
	},
	TooLong,
	TooMuchMemory,
	ToolFault,
	#[serde(other)]
	Unknown,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub enum Refusal {
	Record(Box<Record>),
	Problems { problems: Vec<Problem> },
}

#[derive(Serialize, Deserialize)]
pub struct Record {
	pub outline_sha256: String,
	pub contract_sha256: String,
	#[serde(flatten)]
	pub version: ContractVersion,
}
