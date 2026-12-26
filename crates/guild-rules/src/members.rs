//! Who can give someone a role in a workspace, and who can take it away.

#[cfg(verus_only)]
use vstd::prelude::*;

use crate::roles::{Role, level};

/// Someone who asks for a change of a role.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct By {
	/// The one that counts now. It does not matter for whoever leaves.
	pub role: Role,
	/// NyxID names them as an admin of the organization that the workspace belongs to.
	pub leads: bool,
	/// It is their own role.
	pub own: bool,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
	Yes,
	/// Yes, if someone else is an owner too.
	IfAnotherOwner,
	/// Only an admin can do this.
	NeedsAdmin,
	/// Only an owner can, because it is about `owner`.
	NeedsOwner,
	/// Only an owner can, because it is about `admin`. In a workspace of an organization, its admins can too.
	NeedsOwnerForAdmin,
}

/// How high a role is. None is no member.
#[cfg_attr(verus_only, verus_verify(dual_spec(tall)))]
#[cfg_attr(verus_only, verus_spec(height =>
	ensures
		height == tall(role),
		tall(None) < tall(Some(Role::Viewer)) < tall(Some(Role::Member)),
		tall(Some(Role::Member)) < tall(Some(Role::Admin)) < tall(Some(Role::Owner)),
))]
pub fn height(role: Option<Role>) -> u8 {
	#[cfg(verus_only)]
	proof! {
		order();
	}
	match role {
		Some(role) => level(role) + 1,
		None => 0,
	}
}

/// Whether someone may change a role from `held` to `wanted`. None is no member, so this is also how people come and
/// go. What the organization allows the person who gets the role is a check of its own.
#[cfg_attr(verus_only, verus_verify(dual_spec(ruling)))]
#[cfg_attr(verus_only, verus_spec(answer =>
	ensures
		answer == ruling(by, held, wanted),
		allows(answer) == published(by, held, wanted),
		answer is IfAnotherOwner <==> allows(answer) && held == Some(Role::Owner) && wanted != Some(Role::Owner),
		allows(answer) ==> leaves(by, wanted) || tall(wanted) <= tall(held) || tall(wanted) <= tall(Some(by.role)),
))]
pub fn change(by: By, held: Option<Role>, wanted: Option<Role>) -> Answer {
	#[cfg(verus_only)]
	proof! {
		order();
	}
	let owner = matches!(by.role, Role::Owner);
	let leaves = by.own && wanted.is_none();
	let about_owner = matches!(held, Some(Role::Owner)) || matches!(wanted, Some(Role::Owner));
	let about_admin = matches!(held, Some(Role::Admin)) != matches!(wanted, Some(Role::Admin));
	// Whoever leaves does that too.
	let steps_down = by.own && height(wanted) < height(Some(by.role));
	if !leaves && level(by.role) < level(Role::Admin) {
		Answer::NeedsAdmin
	} else if !leaves && about_owner && !owner {
		Answer::NeedsOwner
	} else if about_admin && !steps_down && !owner && !by.leads {
		Answer::NeedsOwnerForAdmin
	} else if matches!(held, Some(Role::Owner)) && !matches!(wanted, Some(Role::Owner)) {
		Answer::IfAnotherOwner
	} else {
		Answer::Yes
	}
}

/// Whether someone with the role `maker` may offer this one with an invitation link. The link works only while that
/// is so.
#[cfg_attr(verus_only, verus_verify(dual_spec(offers)))]
#[cfg_attr(verus_only, verus_spec(may =>
	ensures
		may == offers(maker, role),
		may <==> (maker is Owner && !(role is Owner)) || (maker is Admin && (role is Member || role is Viewer)),
))]
pub fn may_offer(maker: Role, role: Role) -> bool {
	#[cfg(verus_only)]
	proof! {
		order();
	}
	level(maker) >= level(Role::Admin) && level(role) < level(maker)
}

#[cfg(verus_only)]
verus! {

use crate::roles::{lower, order};

pub open spec fn allows(answer: Answer) -> bool {
	answer is Yes || answer is IfAnotherOwner
}

pub open spec fn leaves(by: By, wanted: Option<Role>) -> bool {
	by.own && wanted is None
}

/// Who can change what, as the contract publishes it. Whether another owner is there is not part of it.
///
/// - Everyone can leave.
/// - An owner can make every other change.
/// - An admin manages everyone below `admin`, and can step down. An admin who is an admin of the organization too can
///   also make someone an admin and take that back.
/// - Nobody else changes a role.
pub open spec fn published(by: By, held: Option<Role>, wanted: Option<Role>) -> bool {
	||| leaves(by, wanted)
	||| by.role is Owner
	||| by.role is Admin && below_admin(held) && below_admin(wanted)
	||| by.role is Admin && held == Some(Role::Admin) && wanted == Some(Role::Admin)
	||| by.role is Admin && by.own && held != Some(Role::Owner) && below_admin(wanted)
	||| by.role is Admin && by.leads && held != Some(Role::Owner) && wanted != Some(Role::Owner)
}

pub open spec fn below_admin(role: Option<Role>) -> bool {
	role is None || role == Some(Role::Member) || role == Some(Role::Viewer)
}

/// The members of a workspace, with the role that Guild stores. Each person is a number here.
pub struct Members {
	pub all: Map<nat, Role>,
}

impl Members {
	pub open spec fn role(self, who: nat) -> Option<Role> {
		if self.all.dom().contains(who) { Some(self.all[who]) } else { None }
	}

	pub open spec fn owner(self, who: nat) -> bool {
		self.role(who) == Some(Role::Owner)
	}

	pub open spec fn has_owner(self) -> bool {
		exists|who: nat| #[trigger] self.owner(who)
	}

	pub open spec fn has_owner_beside(self, one: nat) -> bool {
		exists|who: nat| who != one && #[trigger] self.owner(who)
	}

	pub open spec fn with(self, who: nat, role: Option<Role>) -> Members {
		match role {
			Some(role) => Members { all: self.all.insert(who, role) },
			None => Members { all: self.all.remove(who) },
		}
	}
}

/// All that can change who is in a workspace, and as what. `most` is the highest role that the organization allows
/// the person who acts, at that moment. It can be another one at each step.
pub enum Step {
	/// `by` changes the role of `who`, brings them in or takes them out. They can be the same person.
	Change { by: nat, most: Option<Role>, leads: bool, who: nat, to: Option<Role> },
	/// `who` comes in with a link that `by` made.
	Link { by: nat, most: Option<Role>, who: nat, role: Role },
	/// Someone new enters a workspace that is open to everyone in its organization.
	Enter { who: nat },
	/// `recoverWorkspace`, by an admin of the organization.
	Recover { who: nat },
	/// A platform administrator erases the only owner and names the next one.
	Replace { gone: nat, next: nat },
}

/// Whoever asks, as the service passes them to `change`. None if they have no access. Whoever leaves needs none.
pub open spec fn asks(members: Members, step: Step) -> Option<By> {
	match step {
		Step::Change { by, most, leads, who, to } => match members.role(by) {
			Some(role) if by == who && to is None => Some(By { role, leads: false, own: true }),
			held => match lower(held, most) {
				Some(role) => Some(By { role, leads, own: by == who }),
				None => None,
			},
		},
		_ => None,
	}
}

/// Whether the service takes this step.
pub open spec fn taken(members: Members, step: Step) -> bool {
	match step {
		Step::Change { who, to, .. } => match asks(members, step) {
			Some(by) => match ruling(by, members.role(who), to) {
				Answer::Yes => true,
				Answer::IfAnotherOwner => members.has_owner_beside(who),
				_ => false,
			},
			None => false,
		},
		Step::Link { by, most, who, role } => {
			&&& members.role(who) is None
			&&& lower(members.role(by), most) matches Some(maker) && offers(maker, role)
		},
		Step::Enter { who } => members.role(who) is None,
		Step::Recover { .. } => true,
		Step::Replace { gone, next } => gone != next && members.role(next) is Some,
	}
}

/// The members after this step. A step that is refused changes nothing.
pub open spec fn after(members: Members, step: Step) -> Members {
	if !taken(members, step) {
		members
	} else {
		match step {
			Step::Change { who, to, .. } => members.with(who, to),
			Step::Link { who, role, .. } => members.with(who, Some(role)),
			Step::Enter { who } => members.with(who, Some(Role::Member)),
			Step::Recover { who } => members.with(who, Some(Role::Owner)),
			Step::Replace { gone, next } => members.with(next, Some(Role::Owner)).with(gone, None),
		}
	}
}

/// The members after all these steps, one after the other.
pub open spec fn at_last(members: Members, all: Seq<Step>) -> Members
	decreases all.len(),
{
	if all.len() == 0 { members } else { after(at_last(members, all.drop_last()), all.last()) }
}

/// Whether an owner acts here, or one of the two who can put an owner in without one.
pub open spec fn an_owner_acts(members: Members, step: Step) -> bool {
	match step {
		Step::Change { by, .. } | Step::Link { by, .. } => members.owner(by),
		Step::Enter { .. } => false,
		Step::Recover { .. } | Step::Replace { .. } => true,
	}
}

/// Whether an owner acts in any of these steps.
pub open spec fn an_owner_acted(members: Members, all: Seq<Step>) -> bool {
	exists|i: int| 0 <= i < all.len() && #[trigger] an_owner_acts(at_last(members, all.take(i)), all[i])
}

/// A workspace always has an owner, whatever anyone does in any order, and whatever NyxID says about them.
proof fn there_is_always_an_owner(members: Members, all: Seq<Step>)
	requires
		members.has_owner(),
	ensures
		at_last(members, all).has_owner(),
	decreases all.len(),
{
	order();
	if all.len() > 0 {
		let (before, step) = (at_last(members, all.drop_last()), all.last());
		there_is_always_an_owner(members, all.drop_last());
		let now = after(before, step);
		if taken(before, step) {
			match step {
				Step::Change { who, to, .. } => {
					let one = choose|one: nat| #[trigger] before.owner(one);
					if before.has_owner_beside(who) {
						let other = choose|other: nat| other != who && #[trigger] before.owner(other);
						assert(now.owner(other));
					} else {
						assert(one == who);
						assert(now.owner(one));
					}
				},
				Step::Recover { who } => assert(now.owner(who)),
				Step::Replace { next, .. } => assert(now.owner(next)),
				Step::Link { .. } | Step::Enter { .. } => {
					let one = choose|one: nat| #[trigger] before.owner(one);
					assert(now.owner(one));
				},
			}
		}
	}
}

/// Who the owners are changes only when an owner acts. Without one, no number of steps by any number of people makes
/// someone an owner or takes that away. Only an admin of the organization and a platform administrator are above that.
proof fn only_an_owner_changes_the_owners(members: Members, all: Seq<Step>, who: nat)
	requires
		!an_owner_acted(members, all),
	ensures
		at_last(members, all).owner(who) == members.owner(who),
	decreases all.len(),
{
	order();
	if all.len() > 0 {
		earlier_steps_are_the_same(members, all);
		only_an_owner_changes_the_owners(members, all.drop_last(), who);
		let last = all.len() - 1;
		assert(all.take(last) == all.drop_last());
		assert(!an_owner_acts(at_last(members, all.take(last)), all[last]));
	}
}

/// In a workspace of a person, the same holds for admins. Nobody becomes one without an owner, and nobody else takes
/// it from them. An admin can still step down and leave.
proof fn only_an_owner_appoints_admins(members: Members, all: Seq<Step>, who: nat)
	requires
		!an_owner_acted(members, all),
		forall|i: int| 0 <= i < all.len() ==> !(#[trigger] all[i] matches Step::Change { leads, .. } && leads),
	ensures
		at_last(members, all).role(who) == Some(Role::Admin) ==> members.role(who) == Some(Role::Admin),
		members.role(who) == Some(Role::Admin) && at_last(members, all).role(who) != Some(Role::Admin)
			==> exists|i: int| 0 <= i < all.len() && did_it_alone(#[trigger] all[i], who),
	decreases all.len(),
{
	order();
	if all.len() > 0 {
		let (earlier, last) = (all.drop_last(), all.len() - 1);
		earlier_steps_are_the_same(members, all);
		assert forall|i: int| 0 <= i < earlier.len() implies
			!(#[trigger] earlier[i] matches Step::Change { leads, .. } && leads) by {
			assert(earlier[i] == all[i]);
		}
		only_an_owner_appoints_admins(members, earlier, who);
		assert(all.take(last) == earlier);
		let before = at_last(members, earlier);
		assert(!an_owner_acts(at_last(members, all.take(last)), all[last]));
		if members.role(who) == Some(Role::Admin) && at_last(members, all).role(who) != Some(Role::Admin) {
			if before.role(who) == Some(Role::Admin) {
				assert(did_it_alone(all[last], who));
			} else {
				let i = choose|i: int| 0 <= i < earlier.len() && did_it_alone(#[trigger] earlier[i], who);
				assert(did_it_alone(all[i], who));
			}
		}
	}
}

/// Whether this person changed their own role.
pub open spec fn did_it_alone(step: Step, one: nat) -> bool {
	step matches Step::Change { by, who, .. } && by == one && who == one
}

proof fn earlier_steps_are_the_same(members: Members, all: Seq<Step>)
	requires
		all.len() > 0,
		!an_owner_acted(members, all),
	ensures
		!an_owner_acted(members, all.drop_last()),
{
	let earlier = all.drop_last();
	assert forall|i: int| 0 <= i < earlier.len() implies
		!(#[trigger] an_owner_acts(at_last(members, earlier.take(i)), earlier[i])) by {
		assert(earlier.take(i) == all.take(i));
		assert(!an_owner_acts(at_last(members, all.take(i)), all[i]));
	}
}

/// Every member can leave, whatever NyxID says about them. The one exception is the last owner. Nobody else changes.
proof fn everyone_can_leave(members: Members, one: nat, most: Option<Role>, leads: bool)
	requires
		members.role(one) is Some,
	ensures
		({
			let step = Step::Change { by: one, most, leads, who: one, to: None };
			&&& taken(members, step) <==> (members.owner(one) ==> members.has_owner_beside(one))
			&&& taken(members, step) ==> after(members, step) == members.with(one, None)
		}),
{
	order();
}

/// A link gives nothing that its maker could not give without one, and never `owner`.
proof fn a_link_is_no_way_around(maker: Role, role: Role)
	requires
		offers(maker, role),
	ensures
		ruling(By { role: maker, leads: false, own: false }, None, Some(role)) is Yes,
		!(role is Owner),
{
	order();
}

} // verus!
