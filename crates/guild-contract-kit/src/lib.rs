//! Rules shared by a workflow contract and its caller.

#![cfg_attr(verus_only, feature(proc_macro_hygiene))]

pub mod kit;
pub mod reviewed;
pub mod state;
pub mod trace;
pub mod validate;
pub mod wire;

/// Fuel shared by input and one start or next invocation of a Guild contract.
pub const FUEL_PER_CALL: u64 = 25_000_000;

#[cfg(verus_only)]
use vstd::prelude::*;

// Check the trace against the two built-ins' state shape. A contract supplies its own generated outline.
#[cfg(verus_only)]
verus! {
pub mod outline {
	use crate::kit::{Gate, OrderNo, Rounds};

	pub enum Phase {
		Planning,
		Challenging(OrderNo),
		PlanDecision(OrderNo),
		RiskChecks(Gate),
		Judging(OrderNo),
		Reviewing(Gate),
		Trying(OrderNo),
		Draining(Gate),
		Building,
		Checking(Gate),
		Repairing,
		Deciding(OrderNo),
		Weighing(OrderNo),
		Merging(OrderNo),
		Confirming(Gate),
		Asking,
		Done,
		Stopped,
	}

	pub open spec fn plan_phase(p: Phase) -> Option<OrderNo> {
		match p { Phase::PlanDecision(q) => Some(q), _ => None }
	}

	pub open spec fn risk_phase(p: Phase) -> Option<Gate> {
		match p { Phase::RiskChecks(g) => Some(g), _ => None }
	}

	pub open spec fn judge_phase(p: Phase) -> Option<OrderNo> {
		match p { Phase::Judging(q) => Some(q), _ => None }
	}

	pub open spec fn weighing_phase(p: Phase) -> Option<OrderNo> {
		match p { Phase::Weighing(q) => Some(q), _ => None }
	}

	pub open spec fn confirming_phase(p: Phase) -> Option<Gate> {
		match p { Phase::Confirming(g) => Some(g), _ => None }
	}

	pub struct State {
		pub phase: Phase,
		pub rounds: Rounds,
	}
}
}
