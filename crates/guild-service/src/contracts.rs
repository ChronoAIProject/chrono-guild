use axum::{extract::State, response::Response};
use guild_contract::error::ErrorCode;

use crate::{app::Shared, fault::refuse, http};

// A format change needs a reader for runs pinned to the earlier version.
const _: () = assert!(guild_contract_kit::wire::FORMAT_VERSION == 1);

pub const CALLS: &[&str] = &[
	"listBuiltInContracts",
	"listContracts",
	"createContract",
	"getContract",
	"listContractVersions",
	"publishContractVersion",
	"getContractVersion",
	"approveContract",
	"revokeContractApproval",
	"startContract",
	"getContractRun",
	"getContractGraph",
	"listContractHistory",
	"verifyContractRun",
	"moveContractRun",
];

pub async fn unavailable(State(app): State<Shared>) -> Response {
	let why = if app.contracts { "Contracts are not available yet." } else { "Contracts are switched off." };
	http::answer(Err(refuse(ErrorCode::NotFound, why)))
}
