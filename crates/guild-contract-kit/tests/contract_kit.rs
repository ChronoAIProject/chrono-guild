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
		let x = i.wrapping_mul(0x01010101).clamp(1, u32::MAX - 1);
		let state = (0..i % 13).map(|k| (x as u64).rotate_left(k * 5)).collect();
		let values = (0..i % 17)
			.map(|k| match k % 4 {
				0 => Val::Number((x as i64).rotate_left(i) % MAX_NUMBER),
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
			let event = Event { order: OrderNo(x), issued: u32::MAX, what };
			assert_eq!(decode_event(&encode_event(&event).unwrap()), Some(event));
		}
		let step = Step(x);
		let role = Role(!x);
		let orders = (0..i % 11)
			.map(|k| match k % 5 {
				0 => Order::Work { step, role, after: (1..=i % 7).rev().map(OrderNo).collect() },
				1 => Order::Check { step, of },
				2 => Order::Review { step, role, of },
				3 => Order::Decide { step, role, of },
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
				Val::Number(-MAX_NUMBER),
				Val::Number(MAX_NUMBER),
				Val::Number(-1),
				Val::Flag(true),
				Val::Choice(u32::MAX),
				Val::Hidden,
				Val::Absent,
			],
		},
	};
	let mut e = bytes(&[
		1,
		1,
		2,
		0,
		7,
		0,
		(-MAX_NUMBER) as u64,
		0,
		MAX_NUMBER as u64,
		0,
		u64::MAX,
		1,
		1,
		2,
		u32::MAX as u64,
		3,
		4,
	]);
	assert_eq!(encode_event(&event).unwrap(), e);
	assert_eq!(decode_event(&e), Some(event));
	let turn = Turn {
		state: vec![0x0102030405060708, u64::MAX],
		orders: vec![
			Order::Work { step: Step(1), role: Role(2), after: vec![OrderNo(3), OrderNo(1)] },
			Order::End { outcome: Outcome::Done, of: Some(OrderNo(5)) },
		],
	};
	let mut t = bytes(&[1, 2, 0x0102030405060708, u64::MAX, 2, 0, 1, 2, 2, 3, 1, 4, 0, 1, 5]);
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
		&[1, 1, 1, 5][..],
		&[1, 1, 1, 0, 1, 5],
		&[1, 1, 1, 0, 1, 1, 2],
		&[1, 1, 1, 1, 1, 2],
		&[1, large, 1, 4],
		&[1, 1, 1, 3, large, 0],
		&[1, 1, 1, 0, u64::MAX],
		&[1, 1, 1, 0, 2, 3],
		&[1, 1, 1, 0, 0, 3],
		&[1, 0, 1, 4],
		&[1, 5, 2, 4],
		&[1, 1, 1, 3, 0, 1],
		&[1, 1, 1, 1, 0, 1],
		&[1, 1, 1, 2, 0, 1, 1],
	] {
		assert!(decode_event(&bytes(frame)).is_none(), "{frame:?}");
	}
	for frame in [
		&[1, 0, 1, 5][..],
		&[1, 0, 1, 4, 2, 0],
		&[1, 0, 1, 4, 1, 2],
		&[1, 0, 1, 2, 1, 1, large],
		&[1, u64::MAX, 0],
		&[1, 0, u64::MAX],
		&[1, 0, 1, 0, 1, 1, u64::MAX],
		&[1, 0, 1, 0, 1, 1, 2, 1],
		&[1, 0, 1, 0, 0, 1, 0],
		&[1, 0, 1, 0, 1, 0, 0],
		&[1, 0, 1, 0, 1, 1, 1, 0],
		&[1, 0, 1, 3, 1, 1, 0],
		&[1, 0, 1, 4, 0, 1, 0],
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
	let e = worked(words - 5);
	let mut full = encode_event(&e).unwrap();
	assert_eq!(full.len(), MAX_BYTES);
	assert_eq!(decode_event(&full), Some(e));
	assert!(encode_event(&worked(words - 4)).is_none());
	full[32..40].copy_from_slice(&((words - 4) as u64).to_le_bytes());
	full.extend(3_u64.to_le_bytes());
	assert!(decode_event(&full).is_none());

	let mut t = Turn { state: vec![0; words - 3], orders: vec![] };
	let mut full = encode_turn(&t).unwrap();
	assert_eq!(full.len(), MAX_BYTES);
	assert_eq!(decode_turn(&full).as_ref(), Some(&t));
	t.state.push(0);
	assert!(encode_turn(&t).is_none());
	full[8..16].copy_from_slice(&((words - 2) as u64).to_le_bytes());
	full.extend([0; 8]);
	assert!(decode_turn(&full).is_none());
}

#[test]
fn a_failed_or_foreign_check_is_not_a_pass() {
	let original = begin(BATCH);
	for (of, passed, mark) in [(2, true, Mark::Pending), (1, false, Mark::No)] {
		let e = Event { order: OrderNo(2), issued: 4, what: What::Checked { of: OrderNo(of), passed } };
		let g = record(original, &e);
		assert_eq!(g.t, mark);
		assert!(!opens(record(record(g, &review(3, 1, 7)), &review(4, 1, 8))));
	}
}

#[test]
fn fixed_frames_cover_each_answer_order_and_outcome() {
	let of = OrderNo(1);
	let by = Who(9);
	let step = Step(3);
	let role = Role(4);
	for (what, frame) in [
		(What::Checked { of, passed: true }, vec![1, 2, 3, 1, 1, 1]),
		(What::Reviewed { of, approved: false, by }, vec![1, 2, 3, 2, 1, 0, 9]),
		(What::Decided { choice: 2, by }, vec![1, 2, 3, 3, 2, 9]),
		(What::Failed, vec![1, 2, 3, 4]),
	] {
		let e = Event { order: OrderNo(2), issued: 3, what };
		assert_eq!(encode_event(&e), Some(bytes(&frame)));
		assert_eq!(decode_event(&bytes(&frame)), Some(e));
	}
	for (order, frame) in [
		(Order::Check { step, of }, vec![1, 0, 1, 1, 3, 1]),
		(Order::Review { step, role, of }, vec![1, 0, 1, 2, 3, 4, 1]),
		(Order::Decide { step, role, of }, vec![1, 0, 1, 3, 3, 4, 1]),
		(Order::End { outcome: Outcome::Stopped, of: None }, vec![1, 0, 1, 4, 1, 0]),
	] {
		let t = Turn { state: vec![], orders: vec![order] };
		assert_eq!(encode_turn(&t), Some(bytes(&frame)));
		assert_eq!(decode_turn(&bytes(&frame)), Some(t));
	}
}

#[test]
fn whole_inputs_have_one_version_and_one_size_limit() {
	let n = Needs { values: vec![Val::Hidden, Val::Absent, Val::Flag(true), Val::Choice(1)] };
	let e = Event { order: OrderNo(1), issued: 1, what: What::Failed };
	let start = bytes(&[1, 4, 3, 4, 1, 1, 2, 1]);
	let next = bytes(&[1, 4, 3, 4, 1, 1, 2, 1, 2, 8, 9, 1, 1, 4]);
	assert_eq!(FORMAT_VERSION, 1);
	assert_eq!(encode_start(&n), Some(start.clone()));
	assert_eq!(decode_start(&start).as_ref(), Some(&n));
	assert_eq!(encode_next(&n, &[8, 9], &e), Some(next.clone()));
	for mut b in [start, next.clone(), encode_event(&e).unwrap(), bytes(&[1, 0, 0])] {
		b[0] = 2;
		assert!(
			decode_start(&b).is_none()
				&& decode_next(&b).is_none()
				&& decode_event(&b).is_none()
				&& decode_turn(&b).is_none()
		);
	}
	for i in 0..next.len() {
		assert!(decode_next(&next[..i]).is_none());
	}
	let mut state = vec![0; MAX_BYTES / 8 - 12];
	let mut full = encode_next(&n, &state, &e).unwrap();
	assert_eq!(full.len(), MAX_BYTES);
	assert_eq!(decode_next(&full), Some((n, state.clone(), e)));
	state.push(0);
	let (n, _, e) = decode_next(&full).unwrap();
	assert!(encode_next(&n, &state, &e).is_none());
	full.extend([0; 8]);
	assert!(decode_next(&full).is_none());
	let mut n = Needs { values: (0..MAX_BYTES / 8 - 2).map(|_| Val::Absent).collect() };
	let full = encode_start(&n).unwrap();
	assert_eq!(full.len(), MAX_BYTES);
	assert_eq!(decode_start(&full).as_ref(), Some(&n));
	n.values.push(Val::Hidden);
	assert!(encode_start(&n).is_none());
	for number in [MAX_NUMBER + 1, -MAX_NUMBER - 1, i64::MIN, i64::MAX] {
		assert!(encode_start(&Needs { values: vec![Val::Number(number)] }).is_none());
		assert!(decode_start(&bytes(&[1, 1, 0, number as u64])).is_none());
	}
	assert!(decode_start(&bytes(&[1, 1, 2, 0])).is_none());
}

#[test]
fn the_host_checks_unproved_turns_before_acting() {
	use guild_contract_kit::{trace::is_pending, validate::*};
	let step = Step(1);
	let role = Role(1);
	let work = |n, r, after| Order::Work { step: Step(n), role: Role(r), after };
	let orders = [work(1, 1, vec![])];
	let events = [Event { order: OrderNo(1), issued: 1, what: What::Worked { values: vec![] } }];
	let rules = [StepRule::Work(role), StepRule::Decide(role)];
	let q = OrderNo(1);
	assert!(is_pending(&orders, &[], q));
	assert!(!is_pending(&orders, &events, q));
	assert!(!is_pending(&orders, &events, OrderNo(0)));
	let check =
		|new: &[Order], steps, at_once| check_turn(&rules, &[1, 2], Limits { steps, at_once }, &orders, &events, new);
	let done = || Order::End { outcome: Outcome::Done, of: Some(q) };
	let stop = || Order::End { outcome: Outcome::Stopped, of: None };
	assert!(check(&[done()], 2, 1));
	assert!(check(&[stop()], 2, 1));
	assert!(check(&[work(1, 1, vec![q])], 2, 1));
	assert!(!check(&[work(1, 1, vec![OrderNo(2)])], 2, 1));
	assert!(!check(&[work(3, 1, vec![])], 2, 1));
	assert!(!check(&[work(1, 2, vec![])], 2, 1));
	assert!(!check(&[Order::Check { step, of: q }], 2, 1));
	assert!(!check(&[done()], 1, 1));
	assert!(!check(&[work(1, 1, vec![]), work(1, 1, vec![])], 3, 1));
	assert!(!check(&[Order::End { outcome: Outcome::Done, of: None }], 2, 1));
	assert!(!check(&[Order::End { outcome: Outcome::Stopped, of: Some(q) }], 2, 1));
	assert!(!check(&[done(), stop()], 3, 2));
	assert!(!check(&[work(1, 1, vec![]), done()], 3, 2));
	assert!(!check(&[], 2, 1));
	let decide = |of| Order::Decide { step: Step(2), role, of };
	assert!(check(&[decide(q)], 2, 1));
	let limits = || Limits { steps: 3, at_once: 2 };
	assert!(!check_turn(&rules, &[1], limits(), &orders, &events, &[decide(q)]));
	assert!(!check_turn(&rules, &[], limits(), &orders, &[], &[stop()]));
	assert!(!check_turn(&rules, &[1], limits(), &[stop()], &[], &[work(1, 1, vec![])]));
	let foreign = [Event { order: q, issued: 2, what: What::Failed }];
	assert!(!check_turn(&rules, &[1], limits(), &orders, &foreign, &[work(1, 1, vec![])]));
	let orders = [work(1, 1, vec![]), work(1, 1, vec![q])];
	let events = [
		Event { order: q, issued: 1, what: What::Worked { values: vec![] } },
		Event { order: OrderNo(2), issued: 2, what: What::Worked { values: vec![] } },
	];
	assert!(!check_turn(&rules, &[2], limits(), &orders, &events, &[decide(q)]));
	assert!(check_turn(&rules, &[2], limits(), &orders, &events, &[decide(OrderNo(2))]));
}

#[test]
fn only_the_kit_interprets_state_payload_words() {
	use guild_contract_kit::state::*;
	let r = Rounds { used: 1, limit: 3 };
	let gate = Gate { b: BATCH, t: Mark::Pass, a: Mark::Yes(Who(u32::MAX)), z: Mark::No };
	for (payload, words) in [
		(Payload::Plain, vec![1, 3, 2]),
		(Payload::Subject(OrderNo(8)), vec![1, 3, 2, 8]),
		(Payload::Checking(gate), vec![1, 3, 2, 1, 2, 3, 4, 2, u32::MAX as u64 + 3, 1]),
	] {
		assert_eq!(encode_state(2, r, payload).as_ref(), Some(&words));
		assert_eq!(decode_state(&words), Some((2, r, payload)));
	}
	assert!(encode_state(2, r, Payload::Subject(OrderNo(0))).is_none());
	assert!(decode_state(&[1, 3, 0]).is_none());
	assert!(decode_state(&[1, 3, 2, 0]).is_none());
	assert!(decode_state(&[1, 3, 2, 1, 2, 3, 4, 2, u64::MAX, 1]).is_none());
}

#[test]
fn decisions_freeze_work_in_both_issue_orders() {
	use guild_contract_kit::validate::*;
	let work = || Order::Work { step: Step(1), role: Role(1), after: vec![] };
	let vote = || Order::Decide { step: Step(2), role: Role(2), of: OrderNo(1) };
	let result = |issued| Event { order: OrderNo(1), issued, what: What::Worked { values: vec![] } };
	let steps = [StepRule::Work(Role(1)), StepRule::Decide(Role(2)), StepRule::Check, StepRule::Review(Role(3))];
	let check = |past: &[Order], events: &[Event], new: &[Order]| {
		check_turn(&steps, &[1, 2, 3, 4], Limits { steps: 12, at_once: 4 }, past, events, new)
	};
	assert!(check(&[], &[], &[work(), work()]));
	assert!(!check(&[work(), work()], &[result(2)], &[vote()]));
	assert!(!check(&[work()], &[result(1)], &[vote(), work()]));
	assert!(!check(&[work()], &[result(1)], &[work(), vote()]));
	let review = || Order::Review { step: Step(4), role: Role(3), of: OrderNo(1) };
	let test = || Order::Check { step: Step(3), of: OrderNo(1) };
	assert!(!check(&[work()], &[result(1)], &[vote(), review(), test()]));
	assert!(!check(&[work()], &[result(1)], &[review(), vote()]));
	assert!(!check(&[work()], &[result(1)], &[vote(), vote()]));
	assert!(!check(&[work(), test()], &[result(2)], &[vote()]));
	assert!(!check(&[work(), vote()], &[result(2)], &[test()]));
	assert!(check(&[work()], &[result(1)], &[test(), review()]));
	let past = [work(), vote(), review(), test()];
	let events = [result(1), Event { order: OrderNo(3), issued: 4, what: What::Failed }];
	assert!(!check(&past, &events, &[work()]));
	assert!(!check(&past, &events, &[review()]));
}

#[test]
fn done_names_the_last_success_in_answer_order() {
	use guild_contract_kit::validate::*;
	let work = || Order::Work { step: Step(1), role: Role(1), after: vec![] };
	let past = [work(), work(), work()];
	let worked = |n| Event { order: OrderNo(n), issued: 3, what: What::Worked { values: vec![] } };
	let events = [worked(2), worked(1), Event { order: OrderNo(3), issued: 3, what: What::Failed }];
	let done = |n| {
		check_turn(
			&[StepRule::Work(Role(1))],
			&[],
			Limits { steps: 4, at_once: 3 },
			&past,
			&events,
			&[Order::End { outcome: Outcome::Done, of: Some(OrderNo(n)) }],
		)
	};
	assert!(done(1));
	assert!(!done(2));
	assert!(!done(3));
}

#[test]
fn stored_lists_reproduce_the_complete_turn() {
	let state = vec![1, 2, 3];
	let orders = vec![
		Order::Work { step: Step(1), role: Role(2), after: vec![OrderNo(3)] },
		Order::Check { step: Step(4), of: OrderNo(3) },
	];
	let s = encode_state_frame(&state).unwrap();
	let o = encode_orders(&orders).unwrap();
	assert_eq!(s, bytes(&[1, 3, 1, 2, 3]));
	assert_eq!(o, bytes(&[1, 2, 0, 1, 2, 1, 3, 1, 4, 3]));
	assert_eq!(decode_state_frame(&s).unwrap(), state);
	assert_eq!(decode_orders(&o).unwrap(), orders);
	let frame = [s.as_slice(), &o[8..]].concat();
	assert_eq!(frame, encode_turn(&Turn { state, orders }).unwrap());
	assert_eq!(encode_orders(&[]).unwrap(), bytes(&[1, 0]));
	assert_eq!(encode_state_frame(&[]).unwrap(), bytes(&[1, 0]));
	for n in 0..s.len() {
		assert!(decode_state_frame(&s[..n]).is_none());
	}
	for n in 0..o.len() {
		assert!(decode_orders(&o[..n]).is_none());
	}
	for extra in [vec![0], bytes(&[0])] {
		assert!(decode_state_frame(&[s.as_slice(), &extra].concat()).is_none());
		assert!(decode_orders(&[o.as_slice(), &extra].concat()).is_none());
	}
	for bad in [bytes(&[2, 0]), bytes(&[1, u64::MAX]), vec![0; MAX_BYTES + 1]] {
		assert!(decode_state_frame(&bad).is_none() && decode_orders(&bad).is_none());
	}
	let words = vec![0; MAX_BYTES / 8 - 2];
	assert_eq!(encode_state_frame(&words).unwrap().len(), MAX_BYTES);
	assert!(encode_turn(&Turn { state: words, orders: vec![] }).is_none());
}

#[test]
fn delivery_checks_the_evidence_before_next() {
	use guild_contract_kit::validate::*;
	let of = OrderNo(1);
	let step = Step(1);
	let role = Role(1);
	let past = [
		Order::Work { step, role, after: vec![] },
		Order::Check { step, of },
		Order::Review { step, role, of },
		Order::Decide { step, role, of },
	];
	let identity = || Identity { by: Who(7), member: true, human: true, person: true };
	let done = Event { order: of, issued: 1, what: What::Worked { values: vec![] } };
	for member in [true, false] {
		for output_valid in [true, false] {
			let f = AnswerFacts::Work { member, output_valid };
			assert_eq!(check_answer(&past[..1], &[], &done, &f), member && output_valid);
		}
	}
	let events = [done];
	let accept = |e: Event, f| check_answer(&past, &events, &e, &f);
	let pass = || Event { order: OrderNo(2), issued: 4, what: What::Checked { of, passed: true } };
	for (ran, runner, exit, same_result, ok) in [
		(1, 2, 0, true, true),
		(2, 2, 0, true, false),
		(1, 1, 0, true, false),
		(1, 2, 1, true, false),
		(1, 2, 0, false, false),
	] {
		let f = AnswerFacts::Check { command: 1, ran, bound: 2, runner, exit, same_result };
		assert_eq!(accept(pass(), f), ok);
	}
	let read = |excluded| AnswerFacts::Review { identity: identity(), same_result: true, excluded };
	assert!(accept(review(3, 1, 7), read(vec![Who(1)])));
	assert!(!accept(review(3, 1, 7), read(vec![Who(7)])));
	assert!(!accept(review(3, 2, 7), read(vec![])));
	assert!(!accept(review(3, 1, 8), read(vec![])));
	assert!(!accept(
		review(3, 1, 7),
		AnswerFacts::Review { identity: Identity { member: false, ..identity() }, same_result: true, excluded: vec![] }
	));
	assert!(accept(
		Event { what: What::Reviewed { of, by: Who(7), approved: false }, ..review(3, 1, 7) },
		read(vec![Who(7)])
	));
	let vote = |choice| Event { order: OrderNo(4), issued: 4, what: What::Decided { choice, by: Who(7) } };
	let decision = || AnswerFacts::Decide { identity: identity(), same_result: true, options: 2 };
	assert!(accept(vote(2), decision()));
	assert!(!accept(vote(0), decision()));
	assert!(!accept(vote(3), decision()));
	assert!(!accept(
		vote(1),
		AnswerFacts::Decide { identity: Identity { person: false, ..identity() }, same_result: true, options: 2 }
	));
	assert!(!accept(Event { issued: 3, ..vote(2) }, decision()));
	assert!(!accept(Event { order: of, ..vote(2) }, decision()));
	assert!(!accept(Event { order: OrderNo(5), ..vote(2) }, decision()));
	assert!(!accept(Event { order: OrderNo(3), ..vote(2) }, decision()));
	let stale = [
		Event { order: of, issued: 2, what: What::Worked { values: vec![] } },
		Event { order: OrderNo(2), issued: 4, what: What::Worked { values: vec![] } },
	];
	assert!(!check_answer(&past, &stale, &vote(2), &decision()));
	assert!(!check_answer(&past, &stale, &Event { what: What::Failed, ..vote(2) }, &decision()));
}

#[test]
fn escalation_needs_a_person_even_when_delivery_fails() {
	use guild_contract_kit::validate::*;
	let of = OrderNo(1);
	let orders = [
		Order::Work { step: Step(1), role: Role(1), after: vec![] },
		Order::Decide { step: Step(2), role: Role(2), of },
	];
	for subject in [What::Failed, What::Worked { values: vec![] }] {
		let past = [Event { order: of, issued: 1, what: subject }];
		for what in [What::Decided { by: Who(2), choice: 1 }, What::Failed] {
			let event = Event { order: OrderNo(2), issued: 2, what };
			for (human, person) in [(false, false), (false, true), (true, false), (true, true)] {
				let identity = Identity { by: Who(2), member: true, human, person };
				let facts = AnswerFacts::Escalate { identity, same_result: true, options: 2 };
				assert_eq!(check_answer(&orders, &past, &event, &facts), human && person);
			}
		}
	}
}

#[test]
fn only_a_stop_only_question_can_cite_a_failure() {
	use guild_contract_kit::validate::*;
	let of = OrderNo(1);
	let work = || Order::Work { step: Step(1), role: Role(1), after: vec![] };
	let ask = || Order::Decide { step: Step(2), role: Role(2), of };
	let failed = || Event { order: of, issued: 1, what: What::Failed };
	let valid = |rule| {
		check_turn(
			&[StepRule::Work(Role(1)), rule],
			&[2],
			Limits { steps: 3, at_once: 1 },
			&[work()],
			&[failed()],
			&[ask()],
		)
	};
	assert!(valid(StepRule::Escalate(Role(2))));
	assert!(!valid(StepRule::Decide(Role(2))));
	let identity = || Identity { by: Who(2), member: true, human: true, person: true };
	let event = Event { order: OrderNo(2), issued: 2, what: What::Decided { by: Who(2), choice: 1 } };
	let accepts = |facts| check_answer(&[work(), ask()], &[failed()], &event, &facts);
	assert!(accepts(AnswerFacts::Escalate { identity: identity(), same_result: true, options: 2 }));
	assert!(!accepts(AnswerFacts::Decide { identity: identity(), same_result: true, options: 2 }));
	assert!(!accepts(AnswerFacts::Escalate { identity: identity(), same_result: false, options: 2 }));
	let worked = Event { order: OrderNo(2), issued: 2, what: What::Worked { values: vec![] } };
	assert!(!check_turn(
		&[StepRule::Work(Role(1)), StepRule::Escalate(Role(2))],
		&[2],
		Limits { steps: 3, at_once: 1 },
		&[work(), work()],
		&[failed(), worked],
		&[ask()]
	));
}

#[test]
fn checks_ignore_reviews_and_drain_cannot_turn_a_failure_into_a_pass() {
	use guild_contract_kit::reviewed::*;
	for extra in [None, Some(Step(1))] {
		let (g, orders) = check_batch(OrderNo(1), 4, extra, Step(2), Step(3));
		let n = 4 + orders.len() as u32;
		assert_eq!(dependencies(g.b), std::iter::once(OrderNo(1)).chain((5..=n).map(OrderNo)).collect::<Vec<_>>());
		let mut x = g;
		let mut failed = g;
		for q in (5..=n).rev() {
			assert_eq!(record_checks(x, &review(q, 1, 1)), x);
			let e = Event { order: OrderNo(q), issued: n, what: What::Checked { of: OrderNo(1), passed: true } };
			assert!(!all_passed(x));
			x = record_checks(x, &e);
			failed = drain(failed, &e);
			assert!(!opens(failed) && !all_passed(failed));
			assert_eq!(record_checks(failed, &e), failed);
		}
		assert!(all_passed(x) && settled(failed));
	}
}
