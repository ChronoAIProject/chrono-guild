//! Who can switch an agent or a trigger on again.
//!
//! Everyone who switched it off keeps their own say. It is on again only after each of them has taken it back.

#[cfg(verus_only)]
use vstd::prelude::*;

use crate::roles::{Role, level};

/// What someone can switch off.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switched {
	/// It works at the cost of the person who owns it.
	AgentOfPerson,
	/// It works at the cost of whoever the workspace belongs to.
	AgentOfWorkspace,
	/// It gives work in the name of its originator.
	Trigger,
}

/// As in the contract. `Other` stands for a value that is newer than this build.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
	NewOwner,
	Admin,
	Owner,
	OriginatorGone,
	Other,
}

/// All that keeps it off. Without any, it is on.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reasons {
	pub new_owner: bool,
	pub admin: bool,
	pub owner: bool,
	pub originator_gone: bool,
	pub other: bool,
}

/// Someone who may change it, because it is theirs or they are an admin.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caller {
	pub own: bool,
	pub admin: bool,
	/// The workspace belongs to this person.
	pub pays: bool,
}

/// Whether this person may change it, and as whom. A viewer changes nothing, not even what is theirs.
#[cfg_attr(verus_only, verus_spec(caller =>
	ensures
		caller is None <==> role is Viewer || role is Member && !theirs,
		caller matches Some(caller) ==> {
			&&& may_change(caller)
			&&& caller.own == theirs
			&&& caller.admin == (role is Admin || role is Owner)
			&&& caller.pays == pays
		},
))]
pub fn caller(role: Role, theirs: bool, pays: bool) -> Option<Caller> {
	let own = theirs && level(role) >= level(Role::Member);
	let admin = level(role) >= level(Role::Admin);
	if own || admin { Some(Caller { own, admin, pays }) } else { None }
}

/// Whether this one keeps it off.
#[cfg_attr(verus_only, verus_verify(dual_spec(holds)))]
#[cfg_attr(verus_only, verus_spec(has => ensures has == holds(off, reason)))]
pub fn has(off: Reasons, reason: Reason) -> bool {
	match reason {
		Reason::NewOwner => off.new_owner,
		Reason::Admin => off.admin,
		Reason::Owner => off.owner,
		Reason::OriginatorGone => off.originator_gone,
		Reason::Other => off.other,
	}
}

/// Whose turn it is. The one with the lowest number is what everyone sees.
#[cfg_attr(verus_only, verus_verify(dual_spec(place)))]
#[cfg_attr(verus_only, verus_spec(turn =>
	ensures
		turn == place(reason),
		place(Reason::NewOwner) < place(Reason::Admin) < place(Reason::Owner),
		!(reason is NewOwner || reason is Admin || reason is Owner) ==> turn > place(Reason::Owner),
))]
pub fn turn(reason: Reason) -> u8 {
	match reason {
		Reason::NewOwner => 0,
		Reason::Admin => 1,
		Reason::Owner => 2,
		Reason::OriginatorGone => 3,
		Reason::Other => 4,
	}
}

/// The one that everyone sees, and that has to be taken back first. None if it is on.
#[cfg_attr(verus_only, verus_spec(first =>
	ensures
		first matches Some(first) ==> shows(off, first),
		first is None ==> is_on(off),
))]
pub fn first(off: Reasons) -> Option<Reason> {
	if off.new_owner {
		Some(Reason::NewOwner)
	} else if off.admin {
		Some(Reason::Admin)
	} else if off.owner {
		Some(Reason::Owner)
	} else if off.originator_gone {
		Some(Reason::OriginatorGone)
	} else if off.other {
		Some(Reason::Other)
	} else {
		None
	}
}

/// Whose say this is.
///
/// - Only the new owner of the workspace takes back `NewOwner`, because they pay from then on.
/// - Only an admin takes back what an admin did.
/// - Only the owner of an agent or the originator of a trigger takes back what they did. An agent of the workspace
///   has no such person, so every admin can.
/// - Nobody said the others, so whoever may change it takes them back.
#[cfg_attr(verus_only, verus_verify(dual_spec(theirs)))]
#[cfg_attr(verus_only, verus_spec(can => ensures can == theirs(what, by, reason)))]
pub fn can_take_back(what: Switched, by: Caller, reason: Reason) -> bool {
	match reason {
		Reason::NewOwner => match what {
			Switched::AgentOfWorkspace => by.pays,
			Switched::AgentOfPerson => false,
			// Guild gives a trigger no such reason. An older build could read one that a newer build gives.
			Switched::Trigger => by.admin,
		},
		Reason::Admin => by.admin,
		Reason::Owner => by.own || matches!(what, Switched::AgentOfWorkspace) && by.admin,
		Reason::OriginatorGone | Reason::Other => true,
	}
}

/// What keeps it off after one more reason. To say the same again changes nothing, and nobody else loses their say.
#[cfg_attr(verus_only, verus_spec(to =>
	ensures added(off, reason, to),
))]
pub fn add(off: Reasons, reason: Reason) -> Reasons {
	match reason {
		Reason::NewOwner => Reasons { new_owner: true, ..off },
		Reason::Admin => Reasons { admin: true, ..off },
		Reason::Owner => Reasons { owner: true, ..off },
		Reason::OriginatorGone => Reasons { originator_gone: true, ..off },
		Reason::Other => Reasons { other: true, ..off },
	}
}

/// What keeps it off after this person switched it off. [`caller`] lets nobody else come.
#[cfg_attr(verus_only, verus_spec(to =>
	requires may_change(by),
	ensures
		added(off, says(by), to),
		holds(to, says(by)) && !is_on(to),
))]
pub fn switch_off(by: Caller, off: Reasons) -> Reasons {
	add(off, if by.own { Reason::Owner } else { Reason::Admin })
}

/// What still keeps it off after this person switched it on. Nothing changes and there is no result if it is the
/// turn of someone else.
#[cfg_attr(verus_only, verus_spec(left =>
	ensures
		left is Some <==> their_turn(what, by, off),
		left matches Some(left) ==> taken_back(what, by, off, left),
))]
pub fn switch_on(what: Switched, by: Caller, off: Reasons) -> Option<Reasons> {
	match first(off) {
		Some(first) if !can_take_back(what, by, first) => return None,
		_ => {}
	}
	Some(Reasons {
		new_owner: off.new_owner && !can_take_back(what, by, Reason::NewOwner),
		admin: off.admin && !can_take_back(what, by, Reason::Admin),
		owner: off.owner && !can_take_back(what, by, Reason::Owner),
		originator_gone: off.originator_gone && !can_take_back(what, by, Reason::OriginatorGone),
		other: off.other && !can_take_back(what, by, Reason::Other),
	})
}

/// Whether the new owner of the workspace has agreed with this to pay for its agents.
#[cfg_attr(verus_only, verus_spec(agrees => ensures agrees == agreed(what, by, left)))]
pub fn agrees(what: Switched, by: Caller, left: Reasons) -> bool {
	by.pays && matches!(what, Switched::AgentOfWorkspace) && first(left).is_none()
}

/// What keeps an agent off after its runtime registered it for `is`. `was` is what it was before, if it was there.
/// `unasked` says that the workspace has a new owner who has not agreed to pay for any of its agents.
///
/// A runtime only says whose the agent is. So this switches nothing on. Only an agent of the workspace can wait for a
/// new owner, because the service gives this reason to no other one, and this function takes it away with the agent.
#[cfg_attr(verus_only, verus_spec(to =>
	requires fits(was, off),
	ensures
		registered(was, is, unasked, off, to),
))]
pub fn register(was: Option<Switched>, is: Switched, unasked: bool, off: Reasons) -> Reasons {
	let of_workspace = matches!(is, Switched::AgentOfWorkspace);
	let was_of_workspace = matches!(was, Some(Switched::AgentOfWorkspace));
	let new_owner = of_workspace && if was_of_workspace { off.new_owner } else { unasked };
	let to = Reasons { new_owner, ..off };
	// The person who pays now has to agree if nobody else has a say.
	let to = if off.new_owner && first(to).is_none() { add(to, Reason::Owner) } else { to };
	#[cfg(verus_only)]
	proof! {
		assert(holds(off, Reason::NewOwner) == off.new_owner);
		assert(is_on(to) ==> !holds(to, Reason::NewOwner) && !holds(to, Reason::Owner));
	}
	to
}

#[cfg(verus_only)]
verus! {

pub open spec fn may_change(by: Caller) -> bool {
	by.own || by.admin
}

pub open spec fn is_on(off: Reasons) -> bool {
	forall|reason: Reason| !#[trigger] holds(off, reason)
}

/// Only an agent of the workspace waits for a new owner.
pub open spec fn fits(what: Option<Switched>, off: Reasons) -> bool {
	holds(off, Reason::NewOwner) ==> what == Some(Switched::AgentOfWorkspace)
}

/// Whether everyone sees this one.
pub open spec fn shows(off: Reasons, reason: Reason) -> bool {
	holds(off, reason) && forall|other: Reason| #[trigger] holds(off, other) ==> place(reason) <= place(other)
}

/// The reason that someone gives who switches it off.
pub open spec fn says(by: Caller) -> Reason {
	if by.own { Reason::Owner } else { Reason::Admin }
}

/// What `add` promises. Nobody else loses their say.
pub open spec fn added(off: Reasons, reason: Reason, to: Reasons) -> bool {
	forall|other: Reason| #[trigger] holds(to, other) == (holds(off, other) || other == reason)
}

pub open spec fn their_turn(what: Switched, by: Caller, off: Reasons) -> bool {
	forall|reason: Reason| #[trigger] shows(off, reason) ==> theirs(what, by, reason)
}

/// What `switch_on` promises. Everything that this person may take back is gone, and nothing else.
pub open spec fn taken_back(what: Switched, by: Caller, off: Reasons, left: Reasons) -> bool {
	forall|reason: Reason| #[trigger] holds(left, reason) == (holds(off, reason) && !theirs(what, by, reason))
}

/// What `agrees` promises.
pub open spec fn agreed(what: Switched, by: Caller, left: Reasons) -> bool {
	by.pays && what is AgentOfWorkspace && is_on(left)
}

/// What `register` promises. Only the wait for a new owner can end, and only if the agent belongs to a person now.
pub open spec fn registered(was: Option<Switched>, is: Switched, unasked: bool, off: Reasons, to: Reasons) -> bool {
	&&& fits(Some(is), to)
	&&& is_on(to) ==> is_on(off)
	&&& forall|reason: Reason| #[trigger] holds(off, reason) && !holds(to, reason)
		==> reason is NewOwner && !(is is AgentOfWorkspace)
	&&& is is AgentOfWorkspace && was != Some(is) && unasked ==> holds(to, Reason::NewOwner)
}

/// An agent or a trigger, and whether the workspace has a new owner who has agreed to pay for none of its agents.
pub struct Switch {
	pub what: Switched,
	pub off: Reasons,
	pub unasked: bool,
}

/// All that can happen to a switch.
pub enum Step {
	Off(Caller),
	On(Caller),
	/// The runtime registers the agent again, for a person or for the workspace.
	Registered(Switched),
	WorkspaceGoesToNewOwner,
	/// The new owner switched on another agent of the workspace.
	NewOwnerAgrees,
	/// The originator of a trigger may no longer give work.
	OriginatorGoes,
}

/// Who can come. The service gives nobody an agent of the workspace as their own. A workspace always belongs to one
/// of its owners, and an owner is an admin too.
pub open spec fn can_come(what: Switched, by: Caller) -> bool {
	&&& may_change(by)
	&&& by.own ==> !(what is AgentOfWorkspace)
	&&& by.pays ==> by.admin
}

/// What the rules above promise about one step.
pub open spec fn steps(from: Switch, step: Step, to: Switch) -> bool {
	match step {
		Step::Off(by) => {
			&&& can_come(from.what, by)
			&&& added(from.off, says(by), to.off)
			&&& to.what == from.what && to.unasked == from.unasked
		},
		Step::On(by) => {
			&&& can_come(from.what, by)
			&&& if their_turn(from.what, by, from.off) {
				&&& taken_back(from.what, by, from.off, to.off)
				&&& to.what == from.what && to.unasked == (from.unasked && !agreed(from.what, by, to.off))
			} else {
				to == from
			}
		},
		Step::Registered(is) => {
			&&& !(from.what is Trigger) && !(is is Trigger)
			&&& registered(Some(from.what), is, from.unasked, from.off, to.off)
			&&& to.what == is && to.unasked == from.unasked
		},
		Step::WorkspaceGoesToNewOwner => {
			&&& if from.what is AgentOfWorkspace { added(from.off, Reason::NewOwner, to.off) } else { to.off == from.off }
			&&& to.what == from.what && to.unasked
		},
		Step::NewOwnerAgrees => to == Switch { unasked: false, ..from },
		Step::OriginatorGoes => {
			&&& from.what is Trigger && added(from.off, Reason::OriginatorGone, to.off)
			&&& to.what == from.what && to.unasked == from.unasked
		},
	}
}

/// Any number of steps, one after the other.
pub open spec fn history(states: Seq<Switch>, all: Seq<Step>) -> bool {
	&&& states.len() == all.len() + 1
	&&& forall|i: int| 0 <= i < all.len() ==> #[trigger] steps(states[i], all[i], states[i + 1])
}

/// A new switch has this, and every step keeps it.
pub open spec fn sound(switch: Switch) -> bool {
	&&& fits(Some(switch.what), switch.off)
	&&& switch.unasked && switch.what is AgentOfWorkspace ==> holds(switch.off, Reason::NewOwner)
}

/// Whose say it is, as the contract publishes it.
pub open spec fn has_the_say(what: Switched, by: Caller, reason: Reason) -> bool {
	match reason {
		Reason::NewOwner => by.pays && what is AgentOfWorkspace,
		Reason::Admin => by.admin,
		Reason::Owner => if what is AgentOfWorkspace { by.admin } else { by.own },
		Reason::OriginatorGone | Reason::Other => may_change(by),
	}
}

/// Whether this step takes this reason back.
pub open spec fn takes_back(from: Switch, step: Step, reason: Reason) -> bool {
	match step {
		Step::On(by) => their_turn(from.what, by, from.off) && has_the_say(from.what, by, reason),
		// The agent does not work at the cost of the new owner any more.
		Step::Registered(is) => reason is NewOwner && !(is is AgentOfWorkspace),
		_ => false,
	}
}

/// After any number of steps, a reason is gone only if someone took it back whose say it is.
proof fn everyone_keeps_their_say(states: Seq<Switch>, all: Seq<Step>, reason: Reason)
	requires
		history(states, all),
		sound(states[0]),
		holds(states[0].off, reason),
		!holds(states.last().off, reason),
	ensures
		exists|i: int| 0 <= i < all.len() && takes_back(states[i], #[trigger] all[i], reason),
	decreases all.len(),
{
	let last = all.len() - 1;
	if last >= 0 {
		assert(steps(states[last], all[last], states[last + 1]));
		let (before, earlier) = (states.drop_last(), all.drop_last());
		assert forall|i: int| 0 <= i < last implies #[trigger] steps(before[i], earlier[i], before[i + 1]) by {
			assert(steps(states[i], all[i], states[i + 1]));
		}
		a_new_owner_pays_for_nothing_unasked(before, earlier);
		if holds(states[last].off, reason) {
			assert(takes_back(states[last], all[last], reason));
		} else {
			everyone_keeps_their_say(before, earlier, reason);
			let i = choose|i: int| 0 <= i < last && takes_back(before[i], #[trigger] earlier[i], reason);
			assert(takes_back(states[i], all[i], reason));
		}
	}
}

/// It is on only if everyone who ever switched it off has taken that back later, or someone else who has the same say.
proof fn every_no_was_taken_back(states: Seq<Switch>, all: Seq<Step>, off: int, by: Caller)
	requires
		history(states, all),
		sound(states[0]),
		0 <= off < all.len(),
		all[off] == Step::Off(by),
		is_on(states.last().off),
	ensures
		exists|i: int| off < i < all.len() && takes_back(states[i], #[trigger] all[i], says(by)),
{
	let (after, later) = (states.subrange(off + 1, states.len() as int), all.subrange(off + 1, all.len() as int));
	let (before, earlier) = (states.subrange(0, off + 1), all.subrange(0, off));
	assert forall|i: int| 0 <= i < off implies #[trigger] steps(before[i], earlier[i], before[i + 1]) by {
		assert(steps(states[i], all[i], states[i + 1]));
	}
	a_new_owner_pays_for_nothing_unasked(before, earlier);
	assert(steps(states[off], all[off], states[off + 1]));
	assert(sound(after[0]) && holds(after[0].off, says(by)));
	assert forall|i: int| 0 <= i < later.len() implies #[trigger] steps(after[i], later[i], after[i + 1]) by {
		assert(steps(states[off + 1 + i], all[off + 1 + i], states[off + 1 + i + 1]));
	}
	everyone_keeps_their_say(after, later, says(by));
	let i = choose|i: int| 0 <= i < later.len() && takes_back(after[i], #[trigger] later[i], says(by));
	assert(takes_back(states[off + 1 + i], all[off + 1 + i], says(by)));
}

/// While the new owner of a workspace has agreed to nothing, none of its agents is on. No order of steps gets around
/// that, also not one that gives the agent to a person in between.
proof fn a_new_owner_pays_for_nothing_unasked(states: Seq<Switch>, all: Seq<Step>)
	requires
		history(states, all),
		sound(states[0]),
	ensures
		sound(states.last()),
		states.last().unasked && states.last().what is AgentOfWorkspace ==> !is_on(states.last().off),
	decreases all.len(),
{
	let last = all.len() - 1;
	if last >= 0 {
		assert(steps(states[last], all[last], states[last + 1]));
		let (before, earlier) = (states.drop_last(), all.drop_last());
		assert forall|i: int| 0 <= i < last implies #[trigger] steps(before[i], earlier[i], before[i + 1]) by {
			assert(steps(states[i], all[i], states[i + 1]));
		}
		a_new_owner_pays_for_nothing_unasked(before, earlier);
	}
	assert(sound(states.last()));
}

/// Nothing stays off for good. For what belongs to a person, an admin and then this person are enough.
proof fn an_admin_and_then_the_owner_are_enough(from: Switch, admin: Caller, between: Switch, owner: Caller, to: Switch)
	requires
		sound(from),
		!(from.what is AgentOfWorkspace),
		admin.admin,
		owner.own,
		steps(from, Step::On(admin), between),
		steps(between, Step::On(owner), to),
	ensures
		is_on(to.off),
{
}

/// For an agent of the workspace one person is enough. It is any admin, or whoever the workspace belongs to while the
/// agent waits for them.
proof fn one_person_is_enough_for_an_agent_of_the_workspace(from: Switch, by: Caller, to: Switch)
	requires
		from.what is AgentOfWorkspace,
		by.admin,
		holds(from.off, Reason::NewOwner) ==> by.pays,
		steps(from, Step::On(by), to),
	ensures
		is_on(to.off),
{
}

} // verus!
