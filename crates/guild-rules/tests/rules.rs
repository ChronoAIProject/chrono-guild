//! Check the boundaries in the ordinary Rust build.

use guild_rules::{accepts_run, database_away, extra_lease_ms, may_claim, next_fence};

#[test]
fn a_new_holder_gets_a_new_fence() {
	assert!(may_claim(true, true));
	assert!(!may_claim(false, true));
	assert!(!may_claim(true, false));
	let first = next_fence(0);
	let second = next_fence(first);
	assert_eq!((first, second), (1, 2));
	assert!(!accepts_run(second, first, true, 0, 0, 1000));
	assert!(accepts_run(second, second, true, 0, 0, 1000));
}

#[test]
fn even_a_late_log_needs_the_right_fence() {
	assert!(!accepts_run(2, 2, false, 1000, 0, 1000));
	assert!(!accepts_run(2, 1, false, 1000, 60, 60_999));
	assert!(accepts_run(2, 2, false, 1000, 60, 60_999));
	assert!(!accepts_run(2, 2, false, 1000, 60, 61_000));
}

#[test]
fn silence_has_a_start_and_a_cutoff() {
	assert!(!database_away(10));
	assert!(database_away(11));
	assert!(database_away(3599));
	assert!(!database_away(3600));
}

#[test]
fn a_second_outage_needs_a_heartbeat() {
	assert_eq!(extra_lease_ms(1000, 30, 30_999, false, false), Some(1));
	assert_eq!(extra_lease_ms(1000, 30, 30_999, true, false), None);
	assert_eq!(extra_lease_ms(1000, 30, 30_999, true, true), Some(1));
	assert_eq!(extra_lease_ms(1000, 30, 31_000, true, true), None);
}
