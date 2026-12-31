//! Rules shared by a workflow contract and its caller.

#![cfg_attr(verus_only, feature(proc_macro_hygiene))]

pub mod kit;
pub mod state;
pub mod trace;
pub mod validate;
pub mod wire;

#[cfg(verus_only)]
use vstd::prelude::*;

// Check the trace against the two built-ins' state shape. A contract supplies its own generated outline.
#[cfg(verus_only)]
verus! {
pub mod outline {
	use crate::kit::{Gate, OrderNo, Rounds};

	pub enum Phase {
		Planning,
		Building,
		Checking(Gate),
		Repairing,
		Deciding(OrderNo),
		Merging(OrderNo),
		Asking,
		Done,
		Stopped,
	}

	pub struct State {
		pub phase: Phase,
		pub rounds: Rounds,
	}
}
}
