//! Which role counts in a workspace, and whose agents may work there.

#[cfg(verus_only)]
use vstd::prelude::*;

/// As in the contract. Whoever has one may do all that the ones before it may.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
	Viewer,
	Member,
	Admin,
	Owner,
}

/// How much a role may do. The contract sorts roles in this order.
#[cfg_attr(verus_only, verus_verify(dual_spec(rank)))]
#[cfg_attr(verus_only, verus_spec(level =>
	ensures
		level == rank(role),
		level >= rank(Role::Member) <==> !(role is Viewer),
		level >= rank(Role::Admin) <==> role is Admin || role is Owner,
		level >= rank(Role::Owner) <==> role is Owner,
))]
pub fn level(role: Role) -> u8 {
	match role {
		Role::Viewer => 0,
		Role::Member => 1,
		Role::Admin => 2,
		Role::Owner => 3,
	}
}

/// Whether someone with this role can do work and give it, and own agents that do. None is no access.
#[cfg_attr(verus_only, verus_verify(dual_spec(may_work)))]
#[cfg_attr(verus_only, verus_spec(can =>
	ensures
		can == may_work(role),
		can ==> role is Some && !(role->0 is Viewer),
))]
pub fn can_work(role: Option<Role>) -> bool {
	match role {
		Some(role) => level(role) >= level(Role::Member),
		None => false,
	}
}

/// The role that counts now. It is the lower one of what Guild stores and `most`, which is the highest that an
/// organization allows. None is no access. Where no organization has a say, or NyxID gives no answer, `most` is
/// `Owner`, and then Guild's own role counts alone.
///
/// So an agent whose owner may not work by the stored role stays idle whatever NyxID says. Guild can stop it without
/// a question.
#[cfg_attr(verus_only, verus_spec(role =>
	ensures
		role == lower(stored, most),
		role matches Some(role) ==> {
			&&& stored matches Some(stored) && rank(role) <= rank(stored)
			&&& most matches Some(most) && rank(role) <= rank(most)
		},
		most == Some(Role::Owner) ==> role == stored,
		may_work(role) == (may_work(stored) && may_work(most)),
))]
pub fn role_here(stored: Option<Role>, most: Option<Role>) -> Option<Role> {
	match (stored, most) {
		(Some(stored), Some(most)) => Some(if level(stored) <= level(most) { stored } else { most }),
		_ => None,
	}
}

#[cfg(verus_only)]
verus! {

/// Whether the first may do no more than the second.
pub open spec fn no_more(one: Option<Role>, other: Option<Role>) -> bool {
	one matches Some(one) ==> other matches Some(other) && rank(one) <= rank(other)
}

pub open spec fn lower(one: Option<Role>, other: Option<Role>) -> Option<Role> {
	if no_more(one, other) { one } else { other }
}

/// The order of the roles, for proofs in other files.
pub proof fn order()
	ensures
		rank(Role::Viewer) == 0,
		rank(Role::Member) == 1,
		rank(Role::Admin) == 2,
		rank(Role::Owner) == 3,
{
}

/// A lower role on either side never gives a right, and a higher one never takes one away.
proof fn less_never_gives_more(
	stored: Option<Role>,
	most: Option<Role>,
	less_stored: Option<Role>,
	less: Option<Role>,
)
	requires
		no_more(less_stored, stored),
		no_more(less, most),
	ensures
		no_more(lower(less_stored, less), lower(stored, most)),
		may_work(lower(less_stored, less)) ==> may_work(lower(stored, most)),
{
}

} // verus!
