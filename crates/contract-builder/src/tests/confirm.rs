use super::*;
use guild_contract_kit::{
	kit::*,
	state::decode_state,
	validate::{Limits as TurnLimits, check_answer, check_turn},
	wire::{decode_turn, encode_next, encode_start},
};
use program_engine::{Export, Module};

const CONFIRM: &str = include_str!("../../../../contracts/builder/tests/confirm/outline.json");

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn readable_state_names_keep_the_proofs_and_examples() {
	let mut o = outline::parse(CONFIRM).unwrap();
	let original = outline::generate(&o);
	for s in &mut o.states {
		s.phase = Some(s.name.clone());
		s.name = if s.name == "Building" { "Writing".into() } else { format!("Stage {}", s.number) };
	}
	let json = serde_json::to_string_pretty(&o).unwrap();
	let rust = include_str!("../../../../contracts/builder/tests/confirm/contract.rs");
	let dir = source_dir(&json, rust);
	let (v, _) = built(build(dir.path()).unwrap());
	assert_eq!(outline::generate(&v.outline), original);
	assert_eq!(v.outline.states[1].name, "Writing");
	assert!(v.proven && v.promises.len() == 12 && v.promises.iter().all(|p| p.proven));
	assert_eq!(v.examples.len(), 2);
	for example in &v.examples {
		assert_eq!(example.graph.nodes[2].ordered_in, Some(2));
		assert_eq!(example.graph.nodes.last().unwrap().name, "Stage 10");
	}
	o.states[1].steps.clear();
	let p = outline::ids(&o, &mut promises(rust).unwrap()).unwrap_err();
	assert!(p.text.contains("Writing") && !p.text.contains("Building"), "{p:?}");
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn missing_safety_vote_transition_fails_the_outline_proof() {
	// The examples always pass the safety check. A negative answer needs this edge.
	let mut o = outline::parse(CONFIRM).unwrap();
	let weighing = &mut o.states[3];
	assert_eq!(weighing.name, "Weighing");
	assert_eq!(weighing.next.remove(0).to, 6);
	let rust = include_str!("../../../../contracts/builder/tests/confirm/contract.rs");
	let dir = source_dir(&serde_json::to_string(&o).unwrap(), rust);
	let artifact = build(dir.path()).unwrap();
	let v = artifact.version;
	assert_eq!(v.state, VersionState::Refused);
	assert!(artifact.module.is_none() && !v.promises[0].proven);
	assert_eq!(v.promises[0].id, "outline");
	// Verus can point to the assertion or the enclosing proof. The kit's
	// safety_orders witness checks the two truth values directly.
	let problem = &v.problems[0];
	assert_eq!(problem.file, PROGRAM);
	let line = rust.lines().nth(problem.line as usize - 1).unwrap();
	assert!(line.contains("fn outline(") || line.contains("claim_outline("), "{problem:?}");
}

#[test]
fn confirmation_claims_are_library_statements() {
	for id in ["person_where_needed", "confirmed"] {
		assert!(sentence(id).is_some(), "{id}");
	}
}

#[test]
fn confirmation_has_two_gate_states_and_a_distinct_safety_check() {
	let o = outline::parse(CONFIRM).unwrap();
	let (_, adapter) = outline::generate(&o);
	assert!(adapter.contains("Phase::Weighing(q)"));
	assert!(adapter.contains("Phase::Confirming(g)"));
	let mut p = promises("// promise person_where_needed\n// promise confirmed").unwrap();
	let bindings = outline::ids(&o, &mut p).unwrap();
	for part in [
		"safe: Step(4)",
		"test: Step(3)",
		"deployed: Step(9)",
		"tester: (Step(10), Role(6))",
		"conditional: true",
		"ask_before_merge: 1",
		"repairs: 3",
	] {
		assert!(bindings.contains(part), "{part}");
	}
	assert!(p[1].text.contains("“Yes”"));
}

#[test]
fn tester_excludes_each_contributor_role() {
	let mut o = outline::parse(CONFIRM).unwrap();
	let mut fixer = o.roles[1].clone();
	fixer.name = "fixer".into();
	o.roles.push(fixer);
	o.steps[5].role = Some("fixer".into());
	for missing in ["merger", "builder", "fixer"] {
		o.roles[5].never =
			["builder", "fixer", "merger"].into_iter().filter(|r| *r != missing).map(String::from).collect();
		let mut p = promises("// promise person_where_needed\n// promise confirmed").unwrap();
		let error = outline::ids(&o, &mut p).unwrap_err();
		assert!(error.text.contains("tester") && error.text.contains(missing));
	}
}

#[test]
fn a_decision_without_release_needs_a_person_in_any_phase() {
	let json = JSON.replace(r#""kind":"review""#, r#""kind":"decide","options":["Stop"]"#);
	let error = outline::parse(&json).unwrap_err();
	assert!(error.text.contains("person"));
	outline::parse(&json.replace(r#""name":"reader""#, r#""name":"reader","person":true"#)).unwrap();
}

#[test]
fn release_option_fits_the_stored_promise() {
	let json = |n| CONFIRM.replace(r#""Yes""#, &format!("\"{}\"", "好".repeat(n)));
	let bind = |json: &str, id: &str| {
		let mut p = promises(&format!("// promise {id}")).unwrap();
		outline::ids_at(json, &outline::parse(json).unwrap(), &mut p)?;
		Ok::<_, guild_contract::contracts::Problem>(p.remove(1).text)
	};
	assert_eq!(bind(&json(166), "person_where_needed").unwrap().chars().count(), 300);
	assert!(bind(&json(200), "person_said_yes").unwrap().chars().count() <= 300);
	let too_long = json(167).replace("\"No\",", "\"No\",\n    ");
	let error = bind(&too_long, "person_where_needed").unwrap_err();
	assert!(error.text.contains("166"));
	assert_eq!(error.file, source::OUTLINE);
	assert_eq!(error.line as usize, too_long.lines().position(|s| s.starts_with("    \"好")).unwrap() + 1);
	assert_eq!(error.column, 5);
}

#[test]
fn confirmation_requires_one_vote_policy_and_pinned_checks() {
	let mut o = outline::parse(CONFIRM).unwrap();
	let conditional = "// promise person_where_needed\n// promise confirmed";
	let always = "// promise person_said_yes\n// promise confirmed";
	let bind = |o: &guild_contract::contracts::Outline, text: &str| outline::ids(o, &mut promises(text).unwrap());
	assert!(bind(&o, "// promise confirmed").is_err());
	assert!(bind(&o, &format!("{conditional}\n// promise person_said_yes")).is_err());
	assert!(bind(&outline::parse(JSON).unwrap(), conditional).is_err());
	o.limits.at_once = 2;
	assert!(bind(&o, conditional).is_err());
	o.limits.at_once = 3;
	o.steps[8].run = Some("safe".into());
	assert!(bind(&o, conditional).is_err());
	o.steps[8].run = Some("deployed".into());
	o.needs.clear();
	assert!(bind(&o, conditional).is_err());
	o.states[3].name = "Unused".into();
	assert!(bind(&o, always).unwrap().contains("conditional: false"));
	o.steps[10].release = Some("Stop".into());
	assert!(bind(&o, always).is_err());
}

// Deliver answers by order number. The engine supplies every order, the
// validator checks both sides, and the script checks the subjects and joins.
struct Run<'a> {
	engine: &'a Engine,
	module: &'a Module,
	outline: &'a guild_contract::contracts::Outline,
	needs: Needs,
	state: Vec<u64>,
	orders: Vec<Order>,
	events: Vec<Event>,
}

#[derive(Clone, Copy)]
enum Reply {
	Yes,
	No,
	Failed,
}

impl Run<'_> {
	fn turn(&mut self, bytes: Vec<u8>, expected: &[u32]) {
		let export = if self.state.is_empty() { Export::Start } else { Export::Next };
		let output = self.engine.call(self.module, export, &bytes, examples::CALL_LIMITS).unwrap();
		let Turn { state, orders } = decode_turn(&output.value).unwrap();
		let (id, rounds, _) = decode_state(&state).unwrap();
		if let Some((old, _, _)) = decode_state(&self.state)
			&& id != old
		{
			assert!(self.outline.states[old as usize - 1].next.iter().any(|edge| edge.to == id));
		}
		let phase = &self.outline.states[id as usize - 1];
		let limits = TurnLimits { steps: self.outline.limits.steps, at_once: self.outline.limits.at_once };
		assert!(check_turn(&examples::rules(self.outline), &phase.steps, limits, &self.orders, &self.events, &orders));
		let steps: Vec<_> = orders
			.iter()
			.map(|o| match o {
				Order::Work { step, .. }
				| Order::Review { step, .. }
				| Order::Check { step, .. }
				| Order::Decide { step, .. } => step.0,
				Order::End { .. } => 0,
			})
			.collect();
		assert_eq!(steps, expected);
		self.orders.extend(orders);
		assert_eq!(
			rounds.used as usize,
			self.orders.iter().filter(|o| matches!(o, Order::Work { step: Step(6), .. })).count()
		);
		self.state = state;
	}

	fn answer(&mut self, number: u32, reply: Reply, expected: &[u32]) {
		let by = Who(number);
		let yes = matches!(reply, Reply::Yes);
		let what = match (&self.orders[number as usize - 1], reply) {
			(_, Reply::Failed) => What::Failed,
			(Order::Work { .. }, _) => What::Worked { values: vec![] },
			(Order::Review { of, .. }, _) => What::Reviewed { of: *of, approved: yes, by },
			(Order::Check { of, .. }, _) => What::Checked { of: *of, passed: yes },
			(Order::Decide { .. }, _) => What::Decided { by, choice: if yes { 2 } else { 1 } },
			_ => unreachable!(),
		};
		let e = Event { order: OrderNo(number), issued: self.last(), what };
		let f = examples::evidence(self.outline, &self.orders, &e);
		assert!(check_answer(&self.orders, &self.events, &e, &f));
		let bytes = encode_next(&self.needs, &self.state, &e).unwrap();
		self.events.push(e);
		self.turn(bytes, expected);
	}

	fn last(&self) -> u32 {
		self.orders.len() as u32
	}

	fn gate(&mut self, replies: [(u32, Reply); 3], expected: u32) {
		let build = self.last();
		self.answer(build, Reply::Yes, &[3, 5, 5]);
		for o in &self.orders[build as usize..] {
			assert!(matches!(o, Order::Review{of,..}|Order::Check{of,..} if of.0==build));
		}
		for (i, (offset, reply)) in replies.into_iter().enumerate() {
			self.answer(build + offset, reply, if i == 2 { std::slice::from_ref(&expected) } else { &[] });
		}
		if expected == 6 {
			self.after(build..=build + 3);
		}
	}

	fn after(&self, numbers: std::ops::RangeInclusive<u32>) {
		let Order::Work { after, .. } = self.orders.last().unwrap() else { panic!() };
		assert_eq!(after, &numbers.map(OrderNo).collect::<Vec<_>>());
	}

	fn stop(&mut self, reply: Reply) {
		self.answer(self.last(), reply, &[0]);
		assert_eq!(self.orders.last(), Some(&Order::End { outcome: Outcome::Stopped, of: None }));
	}

	fn finish(&mut self) {
		let h = self.last();
		self.answer(h, Reply::Yes, &[9]);
		self.answer(h + 1, Reply::Yes, &[10]);
		self.answer(h + 2, Reply::Yes, &[0]);
		assert_eq!(self.orders.last(), Some(&Order::End { outcome: Outcome::Done, of: Some(OrderNo(h)) }));
	}
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn parallel_gate_and_confirmation_in_the_engine() {
	use Reply::*;
	let (v, wasm) = built(build(&Path::new(CONTRACTS).join("builder/tests/confirm")).unwrap());
	assert!(v.proven && v.promises.len() == 12 && v.promises.iter().all(|p| p.proven));
	assert_eq!(v.examples.len(), 2);
	for e in &v.examples {
		let nodes = &e.graph.nodes;
		let mut steps = vec![1, 2, 3, 5, 5];
		if e.example == ExampleKind::ChangesOnce {
			steps.extend([6, 3, 5, 5]);
		}
		steps.extend([7, 8, 9, 10]);
		assert_eq!(nodes.len(), steps.len() + 2);
		assert_eq!(nodes[0].step, None);
		assert_eq!(nodes.last().unwrap().step, None);
		assert!(nodes.iter().all(|n| n.version.is_none()));
		for (node, step) in nodes[1..].iter().zip(steps) {
			assert_eq!(node.step, Some(step), "order {}", node.number);
		}
	}
	inspect(&wasm);
	let engine = Engine::new().unwrap();
	let module = engine.load(&wasm).unwrap();
	let plan = |ask| {
		let mut r = Run {
			engine: &engine,
			module: &module,
			outline: &v.outline,
			needs: Needs { values: vec![Val::Flag(ask)] },
			state: vec![],
			orders: vec![],
			events: vec![],
		};
		r.turn(encode_start(&r.needs).unwrap(), &[1]);
		r
	};
	let start = |ask| {
		let mut r = plan(ask);
		r.answer(1, Yes, &[2]);
		r
	};
	let green = [(3, Yes), (1, Yes), (2, Yes)];
	for order in [[1, 2, 3], [1, 3, 2], [2, 1, 3], [2, 3, 1], [3, 1, 2], [3, 2, 1]] {
		let mut r = start(false);
		r.gate(order.map(|n| (n, Yes)), 4);
		r.answer(6, Yes, &[8]);
		r.after(2..=2);
		r.finish();
	}
	for safe in [No, Failed] {
		let mut r = start(false);
		r.gate(green, 4);
		r.answer(6, safe, &[7]);
		r.answer(7, Yes, &[8]);
		r.finish();
	}
	for refusal in [No, Failed] {
		let mut r = start(true);
		r.gate(green, 7);
		r.stop(refusal);
	}
	for failed in [1, 2, 8, 9, 10] {
		let mut r = plan(true);
		for (step, next) in [(1, 2), (2, 3), (8, 9), (9, 10), (10, 0)] {
			if step == failed {
				r.answer(r.last(), Failed, &[11]);
				r.stop(Yes);
				break;
			}
			if step == 2 {
				r.gate(green, 7);
				r.answer(r.last(), Yes, &[8]);
			} else {
				r.answer(r.last(), Yes, &[next]);
			}
		}
	}
	let mut r = start(true);
	r.gate([(2, Failed), (3, No), (1, No)], 6);
	for tester in [false, true] {
		r.gate(green, 7);
		r.answer(r.last(), Yes, &[8]);
		let h = r.last();
		r.answer(h, Yes, &[9]);
		if tester {
			r.answer(h + 1, Yes, &[10]);
		}
		let last = r.last();
		r.answer(last, No, &[6]);
		r.after(h..=last);
	}
	r.gate(green, 7);
	r.answer(r.last(), Yes, &[8]);
	r.finish();

	let mut r = start(false);
	for attempt in 0..4 {
		r.gate(green, 4);
		r.answer(r.last(), Failed, &[7]);
		r.answer(r.last(), Yes, &[8]);
		r.answer(r.last(), Yes, &[9]);
		r.answer(r.last(), Yes, &[10]);
		r.answer(r.last(), No, &[if attempt == 3 { 11 } else { 6 }]);
	}
	r.stop(No);
	assert_eq!((r.events.len(), r.last()), (38, 39));
}
