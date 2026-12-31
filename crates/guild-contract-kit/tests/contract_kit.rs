use guild_contract_kit::kit::*;

const BATCH: Batch = Batch { of: OrderNo(1), test: Some(OrderNo(2)), first: OrderNo(3), second: Some(OrderNo(4)) };

fn review(order: u32, of: u32, by: u32) -> Event {
	Event { order: OrderNo(order), issued: 4, what: What::Reviewed { of: OrderNo(of), approved: true, by: Who(by) } }
}

#[test]
fn all_answer_orders_need_a_check_and_two_distinct_reviewers() {
	let check = Event { order: OrderNo(2), issued: 4, what: What::Checked { of: OrderNo(1), passed: true } };
	let first = review(3, 1, 7);
	let second = review(4, 1, 8);
	for [a, b, c] in [
		[&check, &first, &second],
		[&check, &second, &first],
		[&first, &check, &second],
		[&second, &check, &first],
		[&first, &second, &check],
		[&second, &first, &check],
	] {
		let g = record(record(begin(BATCH), a), b);
		assert!(!settled(g));
		assert!(!opens(g));
		let answered = record(g, c);
		assert!(settled(answered));
		assert!(opens(answered));
		let failed = record(g, &Event { order: c.order, issued: 4, what: What::Failed });
		assert!(settled(failed));
		assert!(!opens(record(failed, c)));
	}
	let same = record(record(record(begin(BATCH), &check), &first), &review(4, 1, 7));
	assert!(settled(same));
	assert!(!opens(record(same, &second)));
}

#[test]
fn a_single_review_has_to_match_the_slot_and_subject() {
	let g = begin(Batch { test: None, second: None, ..BATCH });
	for wrong in [
		review(4, 1, 5),
		review(3, 2, 5),
		Event { order: OrderNo(3), issued: 4, what: What::Checked { of: OrderNo(1), passed: true } },
	] {
		assert_eq!(record(g, &wrong), g);
	}
	let ok = record(g, &review(3, 1, 5));
	assert!(opens(ok));
	assert!(settled(ok));
	let no = record(
		g,
		&Event { order: OrderNo(3), issued: 4, what: What::Reviewed { of: OrderNo(1), approved: false, by: Who(5) } },
	);
	assert!(settled(no));
	assert!(!opens(record(no, &review(3, 1, 5))));
}

#[test]
fn a_round_is_granted_only_below_the_limit() {
	assert_eq!(try_round(rounds(0)), None);
	assert_eq!(try_round(rounds(1)), Some(Rounds { used: 1, limit: 1 }));
	assert_eq!(try_round(Rounds { used: 2, limit: 1 }), None);
	let last = try_round(Rounds { used: u32::MAX - 1, limit: u32::MAX }).unwrap();
	assert_eq!(last.used, u32::MAX);
	assert_eq!(try_round(last), None);
}
