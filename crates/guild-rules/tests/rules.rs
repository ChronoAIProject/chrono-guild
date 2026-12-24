//! Check the boundaries in the ordinary Rust build.

use guild_rules::{
	Cause, FORGOTTEN_S, Kind, Lists, Part, Status, Work, accepts_outcome, accepts_run, add, after_read, extra_lease_ms,
	may_answer, may_claim, may_end, may_speak, next_room_at, renew, room_at, step, used,
};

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
fn a_replica_speaks_after_a_silence_and_not_for_ever() {
	assert!(!may_speak(3, 2, 10, 60));
	assert!(may_speak(3, 2, 11, 60));
	assert!(may_speak(3, 2, 11, 3599));
	assert!(!may_speak(3, 2, 11, 3600));
	assert!(!may_speak(2, 2, 11, 60), "it is silent for this list");
	assert_eq!((after_read(0, 0), after_read(0, 3), after_read(5, 3)), (0, 2, 5));
}

#[test]
fn an_answer_leaves_soon_or_not_at_all() {
	assert!(may_answer(3609, 9));
	assert!(!may_answer(3610, 9));
	assert!(!may_answer(60, 10));
}

#[test]
fn whoever_waits_long_enough_may_end_runs() {
	assert!(may_end(2, 2, None) && !may_end(1, 2, None));
	assert!(!may_end(1, 2, Some(FORGOTTEN_S)) && may_end(1, 2, Some(FORGOTTEN_S + 1)));
}

#[test]
fn a_second_outage_needs_a_heartbeat() {
	assert_eq!(extra_lease_ms(1000, 30, 30_999, false, false), Some(1));
	assert_eq!(extra_lease_ms(1000, 30, 30_999, true, false), None);
	assert_eq!(extra_lease_ms(1000, 30, 30_999, true, true), Some(1));
	assert_eq!(extra_lease_ms(1000, 30, 31_000, true, true), None);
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

#[test]
fn a_new_list_ends_the_older_ones_only_with_a_reason() {
	let lists = Lists { number: 4, dead_below: 3 };
	assert_eq!(renew(lists, false, false), Lists { number: 5, dead_below: 3 });
	assert_eq!(renew(lists, true, false), Lists { number: 5, dead_below: 5 });
	assert_eq!(renew(lists, false, true), Lists { number: 5, dead_below: 3 }, "list 3 can still confirm");
	let lists = Lists { number: 4, dead_below: 4 };
	assert_eq!(renew(lists, false, true), Lists { number: 5, dead_below: 5 });
}
