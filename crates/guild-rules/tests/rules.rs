//! Check the boundaries in the ordinary Rust build.

use guild_rules::{
	Cause, Kind, Part, Status, Work, accepts_outcome, accepts_run, add,
	leases::{Contact, Due, Earlier, Extra, Lease, Outage, Record, due, learn, total_ms},
	limits::used_up,
	may_claim,
	members::{Answer, By, change, may_offer},
	next_room_at,
	positions::{Position, Room, Taken, look, reach, waits},
	rates::{Found, Share, find, refusing, share},
	roles::{Role, can_work, role_here},
	room_at,
	spend::{goes_on, raise, root_is_spent, spent_since},
	step,
	switches::{self, Caller, Reason, Reasons, Switched, agrees, caller, register, switch_off, switch_on},
	used,
};

const NONE: Earlier = Earlier { sum_ms: 0, to_ms: None };
const NEW: Work = Work { status: Status::Queued, held: false, fence: 0 };

#[test]
fn a_new_holder_gets_a_new_fence() {
	assert!(may_claim(true, true));
	assert!(!may_claim(false, true));
	assert!(!may_claim(true, false));
	let first = step(NEW, Cause::Claim).unwrap();
	assert_eq!(first, Work { status: Status::Working, held: true, fence: 1 });
	let free = step(first, Cause::LeaseExpired).unwrap();
	assert_eq!(free, Work { fence: 1, ..NEW });
	let second = step(free, Cause::Claim).unwrap();
	assert_eq!(second.fence, 2);
	assert!(!accepts_run(second.fence, first.fence, true, 0, 0, 1000));
	assert!(accepts_run(second.fence, second.fence, true, 0, 0, 1000));
}

#[test]
fn a_step_that_the_table_lacks_changes_nothing() {
	assert_eq!(step(step(NEW, Cause::Claim).unwrap(), Cause::Claim), None);
	assert_eq!(step(NEW, Cause::Pause), None);
	let done = Work { status: Status::Completed, held: false, fence: 3 };
	assert_eq!(step(done, Cause::Start), None);
	assert_eq!(step(done, Cause::Cancel), None);
	let failed = Work { status: Status::Failed, ..done };
	assert_eq!(step(failed, Cause::Start), Some(Work { fence: 3, ..NEW }));
}

#[test]
fn without_a_fence_left_nobody_can_claim() {
	assert_eq!(step(Work { fence: u64::MAX, ..NEW }, Cause::Claim), None);
	assert!(step(Work { fence: u64::MAX, ..NEW }, Cause::Shelve).is_some());
}

#[test]
fn even_a_late_log_needs_the_right_fence() {
	assert!(!accepts_run(2, 2, false, 1000, 0, 1000));
	assert!(!accepts_run(2, 1, false, 1000, 60, 60_999));
	assert!(accepts_run(2, 2, false, 1000, 60, 60_999));
	assert!(!accepts_run(2, 2, false, 1000, 60, 61_000));
}

#[test]
fn an_outcome_after_a_stop_is_from_the_latest_run() {
	assert!(accepts_outcome(true, true, 2, 2, 2));
	assert!(!accepts_outcome(false, true, 2, 2, 2), "this stop did not end the run");
	assert!(!accepts_outcome(true, false, 2, 2, 2), "somebody has the work or it is over");
	assert!(!accepts_outcome(true, true, 3, 2, 2), "somebody had the work since");
	assert!(!accepts_outcome(true, true, 2, 2, 1), "the caller sent an older fence");
	let ended = Work { status: Status::Queued, held: false, fence: 2 };
	let done = Work { status: Status::Completed, ..ended };
	assert_eq!(step(ended, Cause::Submit), Some(done));
}

#[test]
fn a_second_outage_needs_a_heartbeat() {
	let latest = Some(Outage { from_ms: 100_000, to_ms: Some(120_000) });
	let looks = |extra, now_ms| {
		let record = Record { reached_ms: Some(now_ms - 10_000), nyxid_ms: None, latest, earlier: NONE };
		due(Lease { until_ms: 130_000, seconds: 30, extra }, record, now_ms)
	};
	assert_eq!(looks(Extra::None, 129_999), Due::Wait);
	assert_eq!(looks(Extra::None, 130_000), Due::Extend { left_ms: 20_000 });
	assert_eq!(looks(Extra::Latest, 149_999), Due::Extend { left_ms: 1 }, "the same outage ended later");
	assert_eq!(looks(Extra::None, 150_000), Due::End);
	assert_eq!(looks(Extra::Earlier, 130_000), Due::End);
}

#[test]
fn no_lease_ends_while_the_record_is_old_or_an_outage_lasts() {
	let lease = Lease { until_ms: 130_000, seconds: 30, extra: Extra::Earlier };
	let looks = |reached_ms, latest| due(lease, Record { reached_ms, nyxid_ms: None, latest, earlier: NONE }, 200_000);
	assert_eq!(looks(None, None), Due::Wait);
	assert_eq!(looks(Some(189_999), None), Due::Wait);
	assert_eq!(looks(Some(190_000), None), Due::End);
	assert_eq!(looks(Some(200_000), Some(Outage { from_ms: 180_000, to_ms: None })), Due::Wait);
}

#[test]
fn a_late_report_never_reaches_into_an_earlier_outage() {
	let latest = Some(Outage { from_ms: 161_000, to_ms: Some(200_000) });
	let after = |earlier, for_ms| {
		let record = Record { reached_ms: Some(200_000), nyxid_ms: Some(90_000), latest, earlier };
		let learned = learn(record, 201_000, Some(Contact::Silent { for_ms }));
		assert!(!learned.another && learned.record.earlier == earlier);
		(learned.record.latest.unwrap().from_ms, total_ms(learned.record, 201_000))
	};
	let earlier = Earlier { sum_ms: 20_000, to_ms: Some(120_000) };
	assert_eq!(after(earlier, 80_999), (120_001, 20_000 + 80_999));
	assert_eq!(after(earlier, 81_001), (120_000, 20_000 + 81_000));
	assert_eq!(after(NONE, 106_000), (95_000, 106_000), "there was no earlier one");
	assert_eq!(after(Earlier { to_ms: None, ..earlier }, 81_000), (161_000, 60_000), "nobody noted when it ended");
}

#[test]
fn a_part_counts_until_all_of_it_is_over() {
	let parts = add(&[], 1, 10, 0, 60_000);
	assert_eq!(parts, [Part { end_ms: 1_000, runs: 1, spend: 10 }]);
	let parts = add(&parts, 1, 5, 999, 60_000);
	assert_eq!(parts, [Part { end_ms: 1_000, runs: 2, spend: 15 }]);
	let parts = add(&parts, 0, 5, 1_000, 60_000);
	assert_eq!(parts.len(), 2);
	assert_eq!((used(&parts, Kind::Runs, 60_999, 60_000), used(&parts, Kind::Runs, 61_000, 60_000)), (2, 0));
	assert_eq!(add(&parts, 1, 0, 61_000, 60_000).len(), 2, "the first part is gone");
}

#[test]
fn room_comes_back_with_the_part_that_makes_the_difference() {
	let parts = add(&add(&[], 1, 10, 0, 60_000), 1, 5, 5_000, 60_000);
	assert_eq!(room_at(&parts, Kind::Spend, 15, 5_000, 60_000), Some(61_000));
	assert_eq!(room_at(&parts, Kind::Spend, 5, 5_000, 60_000), Some(66_000));
	assert_eq!(room_at(&parts, Kind::Spend, 0, 5_000, 60_000), None);
	assert_eq!(next_room_at(&parts, Kind::Runs, 5_000, 60_000), Some(61_000));
	assert_eq!(next_room_at(&parts, Kind::Runs, 66_000, 60_000), None);
}

const ON: Reasons = Reasons { new_owner: false, admin: false, owner: false, originator_gone: false, other: false };

#[test]
fn a_viewer_changes_nothing_and_a_member_only_what_is_theirs() {
	assert_eq!(caller(Role::Viewer, true, false), None);
	assert_eq!(caller(Role::Member, false, false), None);
	assert_eq!(caller(Role::Member, true, false), Some(Caller { own: true, admin: false, pays: false }));
	assert_eq!(caller(Role::Admin, false, false), Some(Caller { own: false, admin: true, pays: false }));
}

#[test]
fn both_must_take_back_what_they_said() {
	let what = Switched::AgentOfPerson;
	let owner = caller(Role::Member, true, false).unwrap();
	let admin = caller(Role::Admin, false, false).unwrap();
	let both = switch_off(admin, switch_off(owner, ON));
	assert_eq!(both, Reasons { admin: true, owner: true, ..ON });
	assert_eq!(switch_off(owner, both), both);
	assert_eq!(switches::first(both), Some(Reason::Admin));
	assert_eq!(switch_on(what, owner, both), None, "it is the turn of an admin");
	let left = switch_on(what, admin, both).unwrap();
	assert_eq!(left, Reasons { owner: true, ..ON });
	assert_eq!(switch_on(what, admin, left), None, "it is the turn of the owner");
	assert_eq!(switch_on(what, owner, left), Some(ON));
}

#[test]
fn only_the_new_owner_agrees_to_pay() {
	let what = Switched::AgentOfWorkspace;
	let admin = caller(Role::Admin, false, false).unwrap();
	let pays = caller(Role::Owner, false, true).unwrap();
	let off = switches::add(switch_off(admin, ON), Reason::NewOwner);
	assert_eq!(switch_on(what, admin, off), None);
	assert_eq!(switch_on(what, pays, off), Some(ON));
	assert!(agrees(what, pays, ON) && !agrees(what, admin, ON) && !agrees(what, pays, off));
	assert!(!agrees(Switched::AgentOfPerson, pays, ON), "it does not work at the cost of the workspace");
}

#[test]
fn an_agent_that_a_person_gets_in_between_waits_again_for_the_new_owner() {
	let (person, workspace) = (Switched::AgentOfPerson, Switched::AgentOfWorkspace);
	let waits = Reasons { new_owner: true, ..ON };
	assert_eq!(register(Some(workspace), workspace, true, waits), waits);
	let theirs = register(Some(workspace), person, true, waits);
	assert_eq!(theirs, Reasons { owner: true, ..ON }, "this person has to agree now");
	let on = switch_on(person, caller(Role::Member, true, false).unwrap(), theirs).unwrap();
	assert_eq!(register(Some(person), workspace, true, on), waits);
	assert_eq!(register(None, workspace, true, ON), waits);
	assert_eq!(register(None, workspace, false, ON), ON);
}

#[test]
fn the_lower_role_counts_and_silence_takes_nothing() {
	assert_eq!(role_here(Some(Role::Owner), Some(Role::Viewer)), Some(Role::Viewer));
	assert_eq!(role_here(Some(Role::Viewer), Some(Role::Owner)), Some(Role::Viewer));
	assert_eq!(role_here(Some(Role::Admin), Some(Role::Owner)), Some(Role::Admin));
	assert_eq!(role_here(Some(Role::Owner), None), None);
	assert_eq!(role_here(None, Some(Role::Owner)), None);
	assert!(can_work(Some(Role::Member)) && !can_work(Some(Role::Viewer)) && !can_work(None));
}

const ROLES: [Role; 4] = [Role::Viewer, Role::Member, Role::Admin, Role::Owner];

#[test]
fn only_an_owner_gives_or_takes_the_highest_roles() {
	let admin = By { role: Role::Admin, leads: false, own: false };
	assert_eq!(change(admin, None, Some(Role::Member)), Answer::Yes);
	assert_eq!(change(admin, Some(Role::Member), Some(Role::Admin)), Answer::NeedsOwnerForAdmin);
	assert_eq!(change(admin, Some(Role::Admin), None), Answer::NeedsOwnerForAdmin);
	assert_eq!(change(admin, Some(Role::Owner), None), Answer::NeedsOwner);
	assert_eq!(change(admin, Some(Role::Admin), Some(Role::Owner)), Answer::NeedsOwner);
	assert_eq!(change(admin, Some(Role::Admin), Some(Role::Admin)), Answer::Yes, "only the name is new");
	let leads = By { leads: true, ..admin };
	assert_eq!(change(leads, Some(Role::Member), Some(Role::Admin)), Answer::Yes);
	assert_eq!(change(leads, Some(Role::Member), Some(Role::Owner)), Answer::NeedsOwner);
	assert_eq!(change(By { role: Role::Member, ..leads }, None, Some(Role::Viewer)), Answer::NeedsAdmin);
	let owner = By { role: Role::Owner, ..admin };
	assert_eq!(change(owner, Some(Role::Owner), None), Answer::IfAnotherOwner);
	assert_eq!(change(owner, Some(Role::Admin), Some(Role::Owner)), Answer::Yes);
}

#[test]
fn everyone_can_leave_and_an_admin_can_step_down() {
	for stored in ROLES {
		// Whichever role counts now.
		for role in ROLES {
			let answer = change(By { role, leads: false, own: true }, Some(stored), None);
			assert_eq!(answer, if stored == Role::Owner { Answer::IfAnotherOwner } else { Answer::Yes });
		}
	}
	let own = By { role: Role::Admin, leads: false, own: true };
	assert_eq!(change(own, Some(Role::Admin), Some(Role::Member)), Answer::Yes);
	assert_eq!(change(own, Some(Role::Admin), Some(Role::Owner)), Answer::NeedsOwner);
	assert_eq!(change(By { role: Role::Member, ..own }, Some(Role::Member), Some(Role::Viewer)), Answer::NeedsAdmin);
	assert_eq!(change(By { role: Role::Owner, ..own }, Some(Role::Owner), Some(Role::Admin)), Answer::IfAnotherOwner);
}

#[test]
fn a_link_offers_less_than_its_maker_has() {
	let offers = |maker: Role| ROLES.into_iter().filter(|role| may_offer(maker, *role)).collect::<Vec<_>>();
	assert_eq!(offers(Role::Owner), [Role::Viewer, Role::Member, Role::Admin]);
	assert_eq!(offers(Role::Admin), [Role::Viewer, Role::Member]);
	assert_eq!(offers(Role::Member), []);
}

#[test]
fn a_report_counts_only_what_is_new() {
	assert_eq!(raise(0, 5), (5, 5));
	assert_eq!(raise(5, 5), (5, 0), "the same report again");
	assert_eq!(raise(5, 3), (5, 0), "an older report comes late");
	assert_eq!(raise(5, u64::MAX), (u64::MAX, u64::MAX - 5));
}

#[test]
fn a_yes_gives_a_root_the_whole_limit_once_more() {
	assert!(!root_is_spent(99, 100, None, 0) && root_is_spent(100, 100, None, 0));
	// What an older version stored gives twice the limit.
	assert!(!root_is_spent(199, 100, None, 1) && root_is_spent(200, 100, None, 1));
	assert!(!root_is_spent(349, 100, Some(250), 1) && root_is_spent(350, 100, Some(250), 1));
	assert!(root_is_spent(250, 0, Some(250), 1), "a limit of nothing");
	assert!(!root_is_spent(u64::MAX - 1, 100, Some(u64::MAX - 1), 1), "near the end of the numbers");
}

#[test]
fn a_yes_lasts_one_period() {
	let (at, period) = (10_000, 60_000);
	let parts = add(&[], 1, 250, at - 1, period);
	let before = spent_since(&parts, at);
	assert_eq!(before, 250, "the part is still open");
	assert!(goes_on(&parts, at, before, 100, at, period));
	let more = |spend, now| add(&parts, 0, spend, now, period);
	assert!(goes_on(&more(99, at), at, before, 100, at, period));
	assert!(!goes_on(&more(100, at), at, before, 100, at, period));
	let last = at + period - 1;
	assert!(goes_on(&more(99, last), at, before, 100, last, period));
	assert!(!goes_on(&more(100, last), at, before, 100, last, period));
	assert!(!goes_on(&parts, at, before, 100, last + 1, period), "the next period has begun");
	assert!(!goes_on(&parts, at, before, 0, at, period), "a limit of nothing");
}

#[test]
fn work_stops_at_the_limit_and_once_more_after_each_yes() {
	let period = 60_000;
	let at = |parts: &[Part], yes, passes, now| used_up(parts, Kind::Spend, 100, yes, passes, now, period);
	let one = add(&[], 1, 99, 0, period);
	assert_eq!(at(&one, None, 0, 0), None);
	let full = add(&one, 0, 1, 10, period);
	assert_eq!(at(&full, None, 0, 10), Some(100));
	assert_eq!(at(&full, None, 1, 10), None, "an older version stored one yes");
	assert_eq!(at(&add(&full, 0, 100, 10, period), None, 1, 10), Some(200));

	let yes = Some((20, spent_since(&full, 20)));
	assert_eq!(at(&full, yes, 0, 20), None);
	let more = add(&full, 0, 100, 30, period);
	assert_eq!(at(&more, yes, 0, 30), Some(100), "not twice the limit");
	let again = Some((40, spent_since(&more, 40)));
	assert_eq!(at(&add(&more, 0, 99, 50, period), again, 0, 50), None);
	assert_eq!(at(&add(&more, 0, 100, 50, period), again, 0, 50), Some(100));

	assert_eq!(used_up(&full, Kind::Runs, 2, None, 0, 10, period), None);
	assert_eq!(used_up(&[], Kind::Spend, 0, None, 0, 10, period), Some(0), "a limit of nothing");
}

#[test]
fn a_batch_ends_where_the_next_event_does_not_fit() {
	let (room, nothing) = (Room { count: 2, bytes: 10 }, Taken { through: 7, count: 0, bytes: 0 });
	let one = look(nothing, 8, Some(99), room, None);
	assert_eq!(one, Some(Taken { through: 8, count: 1, bytes: 99 }), "a large one goes alone");
	assert_eq!(look(one.unwrap(), 9, Some(1), room, None), None);
	assert_eq!(look(one.unwrap(), 9, None, room, None), Some(Taken { through: 9, count: 1, bytes: 99 }));
	let half = Taken { through: 8, count: 1, bytes: 5 };
	assert_eq!(look(half, 12, Some(5), room, None), Some(Taken { through: 12, count: 2, bytes: 10 }));
	assert_eq!(look(half, 12, Some(6), room, None), None);
	assert_eq!(look(Taken { count: 2, ..half }, 12, Some(1), room, None), None);
	assert_eq!(look(half, 12, None, room, Some(12)), Some(Taken { through: 12, ..half }));
	assert_eq!(look(half, 13, None, room, Some(12)), None, "after the disconnection");
	let all = Room { count: usize::MAX, bytes: usize::MAX };
	assert!(look(Taken { bytes: usize::MAX, ..half }, 9, Some(1), all, None).is_some());
}

#[test]
fn a_late_answer_takes_no_position_back() {
	let at = |acknowledged, batch, closing| Position { acknowledged, batch, closing };
	assert_eq!(reach(at(5, Some(8), None), 8), at(8, None, None));
	assert_eq!(reach(at(5, Some(8), None), 7), at(7, None, None), "the batch began before 7");
	assert_eq!(reach(at(5, Some(8), Some(9)), 5), at(5, Some(8), Some(9)), "nothing new");
	assert_eq!(reach(at(9, Some(8), None), 8), at(9, None, None), "from an older version");
	assert_eq!(reach(at(5, None, Some(8)), 7).closing, Some(8));
	assert_eq!(reach(at(5, None, Some(8)), 8).closing, None);
	assert!(waits(at(5, Some(6), None)) && !waits(at(6, Some(6), None)) && !waits(at(5, None, None)));
}

#[test]
fn replicas_that_count_alone_have_equal_parts_of_a_limit() {
	assert_eq!(share(50, 200, 1), Share { every_us: 20_000, burst: 200 });
	assert_eq!(share(50, 200, 3), Share { every_us: 60_000, burst: 66 });
	assert_eq!(share(3, 2, 5), Share { every_us: 333_333 * 5, burst: 1 }, "each lets one in");
	assert_eq!(share(0, 0, 1), Share { every_us: 1_000_000, burst: 1 });
	assert_eq!(share(u32::MAX, u32::MAX, u32::MAX), Share { every_us: u64::from(u32::MAX), burst: 1 });
}

#[test]
fn a_request_waits_exactly_until_there_is_room() {
	let two = Share { every_us: 10, burst: 2 };
	assert_eq!(find(None, 100, two), Found { full_us: 110, wait_us: 0 });
	assert_eq!(find(Some(110), 100, two), Found { full_us: 120, wait_us: 0 });
	assert_eq!(find(Some(120), 100, two), Found { full_us: 130, wait_us: 10 });
	assert_eq!(find(Some(120), 109, two).wait_us, 1);
	assert_eq!(find(Some(120), 110, two).wait_us, 0);
	assert_eq!(find(Some(120), 500, two).full_us, 510, "nobody saves up more than the burst");
	let waits = |of: &[u64]| refusing(&of.iter().map(|&wait_us| Found { full_us: 0, wait_us }).collect::<Vec<_>>());
	assert_eq!((waits(&[]), waits(&[0, 0])), (None, None));
	assert_eq!((waits(&[0, 3, 5, 5]), waits(&[1, 0])), (Some(2), Some(0)));
}
