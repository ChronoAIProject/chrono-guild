use guild_contract_kit::{kit::*, wire::*};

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

fn bytes(words: &[u64]) -> Vec<u8> {
	words.iter().flat_map(|x| x.to_le_bytes()).collect()
}

#[test]
fn generated_events_and_turns_round_trip() {
	for i in 0..256_u32 {
		let x = i.wrapping_mul(0x01010101);
		let state = (0..i % 13).map(|k| (x as u64).rotate_left(k * 5)).collect();
		let values = (0..i % 17)
			.map(|k| match k % 4 {
				0 => Val::Number((x as i64).rotate_left(i)),
				1 => Val::Flag(i % 2 == 0),
				2 => Val::Choice(x),
				_ => Val::Hidden,
			})
			.collect();
		let of = OrderNo(!x);
		let by = Who(x);
		for what in [
			What::Worked { values },
			What::Reviewed { of, by, approved: i % 2 == 0 },
			What::Checked { of, passed: i % 2 == 0 },
			What::Decided { choice: !x, by },
			What::Failed,
		] {
			let event = Event { order: OrderNo(x), issued: !x, what };
			assert_eq!(decode_event(&encode_event(&event).unwrap()), Some(event));
		}
		let step = Step(x);
		let role = Role(!x);
		let orders = (0..i % 11)
			.map(|k| match k % 5 {
				0 => Order::Work { step, role, after: (0..i % 7).rev().map(OrderNo).collect() },
				1 => Order::Check { step, of },
				2 => Order::Review { step, role, of },
				3 => Order::Decide { step, role },
				_ if i % 2 == 0 => Order::End { outcome: Outcome::Done, of: Some(of) },
				_ => Order::End { outcome: Outcome::Stopped, of: None },
			})
			.collect();
		let turn = Turn { state, orders };
		assert_eq!(decode_turn(&encode_turn(&turn).unwrap()), Some(turn));
	}
}

#[test]
fn each_frame_uses_all_its_little_endian_words() {
	let event = Event {
		order: OrderNo(1),
		issued: 2,
		what: What::Worked {
			values: vec![
				Val::Number(i64::MIN),
				Val::Number(i64::MAX),
				Val::Number(-1),
				Val::Flag(true),
				Val::Choice(u32::MAX),
				Val::Hidden,
			],
		},
	};
	let mut e = bytes(&[1, 2, 0, 6, 0, 1 << 63, 0, i64::MAX as u64, 0, u64::MAX, 1, 1, 2, u32::MAX as u64, 3]);
	assert_eq!(encode_event(&event).unwrap(), e);
	assert_eq!(decode_event(&e), Some(event));
	let turn = Turn {
		state: vec![0x0102030405060708, u64::MAX],
		orders: vec![
			Order::Work { step: Step(1), role: Role(2), after: vec![OrderNo(3), OrderNo(1)] },
			Order::End { outcome: Outcome::Done, of: Some(OrderNo(5)) },
		],
	};
	let mut t = bytes(&[2, 0x0102030405060708, u64::MAX, 2, 0, 1, 2, 2, 3, 1, 4, 0, 1, 5]);
	assert_eq!(encode_turn(&turn).unwrap(), t);
	assert_eq!(decode_turn(&t), Some(turn));
	for i in 0..e.len() {
		assert!(decode_event(&e[..i]).is_none());
	}
	for i in 0..t.len() {
		assert!(decode_turn(&t[..i]).is_none());
	}
	e.extend([0; 8]);
	t.extend([0; 8]);
	assert!(decode_event(&e).is_none());
	assert!(decode_turn(&t).is_none());
}

#[test]
fn unknown_tags_invalid_fields_and_impossible_counts_are_errors() {
	let large = u32::MAX as u64 + 1;
	for frame in [
		&[0, 0, 5][..],
		&[0, 0, 0, 1, 4],
		&[0, 0, 0, 1, 1, 2],
		&[0, 0, 1, 1, 2],
		&[large, 0, 4],
		&[0, 0, 3, large, 0],
		&[0, 0, 0, u64::MAX],
		&[0, 0, 0, 2, 3],
		&[0, 0, 0, 0, 3],
	] {
		assert!(decode_event(&bytes(frame)).is_none(), "{frame:?}");
	}
	for frame in [
		&[0, 1, 5][..],
		&[0, 1, 4, 2, 0],
		&[0, 1, 4, 1, 2],
		&[0, 1, 2, 0, 0, large],
		&[u64::MAX, 0],
		&[0, u64::MAX],
		&[0, 1, 0, 1, 1, u64::MAX],
		&[0, 1, 0, 1, 1, 2, 1],
	] {
		assert!(decode_turn(&bytes(frame)).is_none(), "{frame:?}");
	}
}

#[test]
fn the_limit_counts_headers_and_payload_together() {
	let words = MAX_BYTES / 8;
	let worked = |n| Event {
		order: OrderNo(1),
		issued: 1,
		what: What::Worked { values: (0..n).map(|_| Val::Hidden).collect() },
	};
	let e = worked(words - 4);
	let mut full = encode_event(&e).unwrap();
	assert_eq!(full.len(), MAX_BYTES);
	assert_eq!(decode_event(&full), Some(e));
	assert!(encode_event(&worked(words - 3)).is_none());
	full[24..32].copy_from_slice(&((words - 3) as u64).to_le_bytes());
	full.extend(3_u64.to_le_bytes());
	assert!(decode_event(&full).is_none());

	let mut t = Turn { state: vec![0; words - 2], orders: vec![] };
	let mut full = encode_turn(&t).unwrap();
	assert_eq!(full.len(), MAX_BYTES);
	assert_eq!(decode_turn(&full).as_ref(), Some(&t));
	t.state.push(0);
	assert!(encode_turn(&t).is_none());
	full[..8].copy_from_slice(&((words - 1) as u64).to_le_bytes());
	full.extend([0; 8]);
	assert!(decode_turn(&full).is_none());
}
