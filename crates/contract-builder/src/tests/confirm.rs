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
	Again,
	Yes,
	No,
	Failed,
}

impl Run<'_> {
	fn snapshot(&self) -> Self {
		use guild_contract_kit::wire::*;
		Self {
			engine: self.engine,
			module: self.module,
			outline: self.outline,
			needs: decode_start(&encode_start(&self.needs).unwrap()).unwrap(),
			state: self.state.clone(),
			orders: decode_orders(&encode_orders(&self.orders).unwrap()).unwrap(),
			events: self.events.iter().map(|e| decode_event(&encode_event(e).unwrap()).unwrap()).collect(),
		}
	}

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
		let work = |id| self.orders.iter().filter(|o| matches!(o, Order::Work { step, .. } if step.0 == id)).count();
		let used = match &self.outline.reviewed {
			Some(profile) if rounds.limit == profile.replans => work(1) - 1,
			Some(_) => work(9),
			None => work(6),
		};
		assert_eq!(rounds.used as usize, used);
		self.state = state;
	}

	fn answer(&mut self, number: u32, reply: Reply, expected: &[u32]) {
		let by = Who(number);
		let yes = matches!(reply, Reply::Yes);
		let what = match (&self.orders[number as usize - 1], reply) {
			(_, Reply::Failed) => What::Failed,
			(Order::Work { step, .. }, _) => What::Worked {
				values: self.outline.steps[step.0 as usize - 1].gives.iter().map(|_| Val::Hidden).collect(),
			},
			(Order::Review { of, .. }, _) => What::Reviewed { of: *of, approved: yes, by },
			(Order::Check { of, .. }, _) => What::Checked { of: *of, passed: yes },
			(Order::Decide { .. }, Reply::Again) => What::Decided { by, choice: 3 },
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

const REVIEWED_JSON: &str = include_str!("../../../../contracts/builder/tests/reviewed-basic/outline.json");

#[test]
fn reviewed_bindings_follow_positions_and_keep_old_names_available() {
	let json = REVIEWED_JSON.replace("[4,5,6]", "[5,6,4]").replace("Yes", "Proceed").replace("ask_before_merge", "ask");
	let o = outline::parse(&json).unwrap();
	let mut claims = profile_promises("// promise all_required", true).unwrap();
	let fields = outline::ids_at(&json, &o, &mut claims).unwrap();
	assert!(fields.contains("checks: [Step(5), Step(6), Step(4)]"));
	assert!(claims[1].text.contains("“Proceed”"));
	assert!(promises("// promise all_required A custom promise.").is_ok());
	assert!(profile_promises("// promise all_required A custom promise.", true).is_err());
	assert!(profile_promises("// promise start_order", true).is_err());
	let custom = format!("{RUST}\n#[cfg_attr(verus_only, verus_spec(ensures true))]\nfn drain() {{}}");
	assert!(syntax::parse(&custom).is_ok());
	assert!(syntax::parse_profile(&custom, true).is_err());
	let typed =
		format!("{RUST}\n#[cfg(verus_only)]\nverus! {{ spec fn budget(d: ReviewedIds) -> u32 {{ d.replans }} }}");
	assert!(syntax::parse(&typed).is_err());
	assert!(syntax::parse_profile(&typed, true).is_ok());
	let old = JSON.replace("Building", "Reviewing");
	let (generated, _) = outline::generate(&outline::parse(&old).unwrap());
	assert!(!generated.contains("Reviewing"));
}

#[test]
fn reviewed_checks_cannot_assign_a_role() {
	reviewed_error(r#""run":"test""#, r#""run":"test","role":"builder""#, "check step 4 cannot have a role");
}

#[test]
fn reviewed_steps_cannot_review_their_own_role() {
	for (from, to) in [("challenger", "planner"), ("reader", "builder"), ("breaker", "reader"), ("tester", "merger")] {
		reviewed_error(&format!(r#""role":"{from}""#), &format!(r#""role":"{to}""#), "a role of its own");
	}
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn null_reviewed_builds_like_an_absent_profile() {
	let json = JSON.replacen('{', r#"{"reviewed":null,"#, 1);
	let (version, wasm) = built(build(source_dir(&json, RUST).path()).unwrap());
	let (original, module) = built(example().unwrap());
	assert_eq!(version.outline, original.outline);
	assert_eq!(wasm, module);
}

fn reviewed_error(before: &str, after: &str, expected: &str) {
	let json = REVIEWED_JSON.replacen(before, after, 1);
	let err = outline::parse(&json).and_then(|o| outline::ids_at(&json, &o, &mut [])).unwrap_err();
	assert_eq!(err.file, "outline.json");
	assert!(err.text.contains(expected), "{err:?}");
	assert_eq!(err.line as usize, REVIEWED_JSON.lines().position(|s| s.contains(before)).unwrap() + 1, "{err:?}");
}

#[test]
fn reviewed_errors_name_the_missing_part_and_its_line() {
	for (before, after, expected) in [
		("[4,5,6]", "[4,5]", "Checking needs 3"),
		("[7,8]", "[7,7]", "distinct Review"),
		(
			r#""role":"builder","gives":[{"name":"commit","type":"commit","required":true}]"#,
			r#""role":"builder""#,
			"Build must give",
		),
		(r#""run":"rules""#, r#""run":"prove""#, "distinct command"),
		(r#","run":"rules""#, "", "listed command"),
		(r#""run":"full""#, r#""run":"missing""#, "listed command"),
		(r#""vote_input":"ask_before_merge""#, r#""vote_input":"none""#, "required yes_no"),
		(r#""never":["planner"]"#, r#""never":[]"#, "list planner"),
		(r#""never":["builder"]"#, r#""never":[]"#, "list builder"),
		(r#""never":["builder","reader"]"#, r#""never":["builder"]"#, "list reader"),
		(r#""never":["builder","merger"]"#, r#""never":["builder"]"#, "list merger"),
		(r#""steps":56"#, r#""steps":55"#, "56 steps"),
		(r#""at_once":3"#, r#""at_once":2"#, "3 orders"),
		(r#""replans":2"#, r#""replan":2"#, "unknown field"),
	] {
		reviewed_error(before, after, expected);
	}
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn reviewed_groups_drain_and_share_the_repair_budget() {
	use Reply::*;
	let (v, wasm) = built(build(&Path::new(CONTRACTS).join("builder/tests/reviewed-basic")).unwrap());
	assert!(v.proven && v.promises.len() == 8 && v.promises.iter().all(|p| p.proven && p.text.chars().count() <= 300));
	assert!(v.promises.iter().all(|p| !p.text.contains('{')));
	assert_eq!(digest(&wasm), "2a36209f286307f05bc22b515f693890110fdf791c2a8ab5f266db1099aaad41");
	let plan = v.promises.iter().find(|p| p.id == "plan_accepted").unwrap();
	assert!(plan.text.contains("at most two new plans"), "{}", plan.text);
	assert!(v.promises.iter().any(|p| p.id == "progress" && p.text.ends_with("55 answers and 56 orders.")));
	let engine = Engine::new().unwrap();
	let module = engine.load(&wasm).unwrap();
	let start = |ask| {
		let mut r = Run {
			engine: &engine,
			module: &module,
			outline: &v.outline,
			needs: Needs { values: vec![Val::Hidden, Val::Flag(ask)] },
			state: vec![],
			orders: vec![],
			events: vec![],
		};
		r.turn(encode_start(&r.needs).unwrap(), &[1]);
		r.answer(1, Yes, &[2]);
		r
	};
	let pass = |r: &mut Run<'_>, vote| {
		let q = r.last();
		r.answer(q, Yes, &[4, 5, 6]);
		r.answer(q + 3, Yes, &[]);
		r.answer(q + 1, Yes, &[]);
		r.answer(q + 2, Yes, &[7, 8]);
		r.answer(q + 5, Yes, &[]);
		r.answer(q + 4, Yes, &[if vote { 11 } else { 10 }]);
	};
	let mut r = start(false);
	for n in [2, 4] {
		r.answer(n, No, &[1]);
		r.after(n - 1..=n);
		r.answer(n + 1, Yes, &[2]);
	}
	r.answer(6, Yes, &[3]);
	r.after(5..=6);
	for attempt in 0..4 {
		let q = r.last();
		pass(&mut r, false);
		r.answer(r.last(), if attempt % 2 == 0 { No } else { Failed }, &[11]);
		r.answer(r.last(), Yes, &[12]);
		r.after(q..=q);
		let merge = r.last();
		r.answer(merge, Yes, &[13, 14]);
		r.answer(merge + 2, Yes, &[]);
		r.answer(merge + 1, Yes, &[15]);
		r.answer(merge + 3, No, &[if attempt == 3 { 16 } else { 9 }]);
		if attempt < 3 {
			assert!(
				matches!(r.orders.last(),Some(Order::Work {after,..}) if after == &[OrderNo(merge),OrderNo(merge+3)])
			);
		}
	}
	r.stop(Yes);
	assert_eq!((r.events.len(), r.last()), (55, 56));

	let mut r = start(false);
	r.answer(2, Yes, &[3]);
	pass(&mut r, false);
	r.answer(9, Yes, &[12]);
	r.answer(10, Yes, &[13, 14]);
	r.answer(11, Yes, &[]);
	r.answer(12, Yes, &[15]);
	r.answer(13, Yes, &[0]);
	assert_eq!(r.orders.last(), Some(&Order::End { outcome: Outcome::Done, of: Some(OrderNo(10)) }));

	let mut r = start(true);
	for n in [2, 4] {
		r.answer(n, No, &[1]);
		r.answer(n + 1, Yes, &[2]);
	}
	r.answer(6, No, &[16]);
	r.stop(Yes);

	for [first, second, third] in [[No, Failed, Yes], [Failed, Yes, No], [No, Yes, Failed]] {
		let mut r = start(true);
		r.answer(2, Yes, &[3]);
		r.answer(3, Yes, &[4, 5, 6]);
		r.answer(6, first, &[]);
		r.answer(4, second, &[]);
		r.answer(5, third, &[16]);
		r.stop(Failed);
	}
	for second in [No, Failed] {
		let mut r = start(true);
		r.answer(2, Yes, &[3]);
		r.answer(3, Yes, &[4, 5, 6]);
		for n in [5, 6] {
			r.answer(n, Yes, &[]);
		}
		r.answer(4, Yes, &[7, 8]);
		r.answer(8, second, &[]);
		if matches!(second, Failed) {
			r.answer(7, No, &[16]);
			r.stop(No);
		} else {
			r.answer(7, Yes, &[9]);
			let Order::Work { after, .. } = r.orders.last().unwrap() else { panic!() };
			assert_eq!(after, &[OrderNo(3), OrderNo(7), OrderNo(8)]);
			pass(&mut r, true);
			r.answer(r.last(), Yes, &[12]);
			let merge = r.last();
			r.answer(merge, Yes, &[13, 14]);
			r.answer(merge + 1, Failed, &[]);
			r.answer(merge + 2, No, &[16]);
			r.stop(Yes);
		}
	}
	let mut r = start(true);
	r.answer(2, Yes, &[3]);
	r.answer(3, Yes, &[4, 5, 6]);
	r.answer(4, No, &[]);
	r.answer(6, Yes, &[]);
	r.answer(5, Yes, &[9]);
	r.after(3..=6);
	pass(&mut r, true);
	r.answer(r.last(), Yes, &[12]);
	let merge = r.last();
	r.answer(merge, Yes, &[13, 14]);
	r.answer(merge + 2, No, &[]);
	r.answer(merge + 1, Yes, &[9]);
	r.after(merge..=merge + 2);
	pass(&mut r, true);
	r.stop(No);
}

const DECISIONS: &str = include_str!("../../../../contracts/built-in/chrono-harness-engineering-v2/outline.json");

#[test]
fn delegated_decisions_require_both_risk_reports() {
	for id in [10, 19] {
		let mut outline = outline::parse(DECISIONS).unwrap();
		let step = &mut outline.steps[id - 1];
		assert!(step.report);
		step.report = false;
		let problem = outline::ids(&outline, &mut []).unwrap_err();
		assert_eq!(problem.text, format!("RiskChecks step {id} needs a report"));
	}
}

#[test]
fn reviewed_decisions_bind_distinct_flags_and_a_return_choice() {
	let o = outline::parse(DECISIONS).unwrap();
	let fields = outline::ids_at(DECISIONS, &o, &mut []).unwrap();
	assert!(fields.contains("plan_input: 2, delegate_input: 4"));
	assert!(fields.contains("again: 3"));
	assert!(fields.contains("judge: (Step(18), Role(9))"));
	assert!(fields.contains("data: Step(19)"));
	for (from, to, message) in [
		("show_plan", "ask_before_merge", "distinct"),
		("agents_decide", "show_plan", "distinct"),
		("agents_decide", "goal", "required yes_no"),
		("Plan again", "Build it", "different"),
		("Plan again", "Missing", "option"),
		(r#", "delegate_input": "agents_decide""#, "", "together"),
		(r#""steps": 63"#, r#""steps":62"#, "63 steps"),
		(r#""reader", "breaker", "merger""#, r#""reader","breaker""#, "list merger"),
		(r#""run": "keeps_data""#, r#""run":"safe""#, "distinct command"),
		(r#""role": "judge""#, r#""role":"approver""#, "agent"),
	] {
		let json = DECISIONS.replacen(from, to, 1);
		let problem = outline::parse(&json).and_then(|o| outline::ids_at(&json, &o, &mut [])).unwrap_err();
		assert!(problem.text.contains(message), "{from} gave {problem:?}");
	}
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn reviewed_plan_and_risk_decisions() {
	use Reply::*;
	let rust = include_str!("../../../../contracts/built-in/chrono-harness-engineering-v2/contract.rs");
	let dir = source_dir(DECISIONS, rust);
	let (v, wasm) = built(build(dir.path()).unwrap());
	assert!(
		wasm == include_bytes!("../../../../contracts/built-in/chrono-harness-engineering-v2/contract.wasm").as_slice()
	);
	assert!(v.proven && v.promises.len() == 8 && v.promises.iter().all(|p| p.proven));
	assert_eq!(v.examples.len(), 2);
	for example in &v.examples {
		let nodes = &example.graph.nodes;
		let verdicts = nodes
			.iter()
			.filter(|n| n.kind == NodeKind::Review)
			.map(|n| (n.step.unwrap(), n.outcome.unwrap()))
			.collect::<Vec<_>>();
		use NodeOutcome::{Approved, Changes};
		match example.example {
			ExampleKind::AllGood => assert_eq!(verdicts, [(2, Approved), (7, Approved), (8, Approved), (15, Approved)]),
			ExampleKind::ChangesOnce => assert_eq!(
				verdicts,
				[(2, Approved), (7, Approved), (8, Changes), (7, Approved), (8, Approved), (15, Approved)]
			),
			_ => panic!(),
		}
		assert_eq!(nodes.last().unwrap().outcome, Some(NodeOutcome::Done));
	}
	assert!(v.promises.iter().any(|p| p.id == "progress" && p.text.ends_with("62 answers and 63 orders.")));
	let engine = Engine::new().unwrap();
	let module = engine.load(&wasm).unwrap();
	let start = |show, vote, delegated| {
		let mut r = Run {
			engine: &engine,
			module: &module,
			outline: &v.outline,
			needs: Needs { values: vec![Val::Hidden, Val::Flag(show), Val::Flag(vote), Val::Flag(delegated)] },
			state: vec![],
			orders: vec![],
			events: vec![],
		};
		r.turn(encode_start(&r.needs).unwrap(), &[1]);
		r.answer(1, Yes, &[2]);
		r
	};
	let pass = |r: &mut Run<'_>, vote| {
		let q = r.last();
		r.answer(q, Yes, &[4, 5, 6]);
		r.answer(q + 2, Yes, &[]);
		r.answer(q + 3, Yes, &[]);
		r.answer(q + 1, Yes, &[7, 8]);
		r.answer(q + 5, Yes, &[]);
		r.answer(q + 4, Yes, if vote { &[11] } else { &[10, 19] });
	};
	for delegated in [false, true] {
		for show in [false, true] {
			for vote in [false, true] {
				let mut r = start(show, vote, delegated);
				r.answer(2, Yes, &[if show { 17 } else { 3 }]);
				if show {
					r.answer(3, Yes, &[3]);
				}
				r.after(1..=r.last() - 1);
				let q = r.last();
				pass(&mut r, vote);
				if vote {
					r.snapshot().stop(No);
					r.snapshot().stop(Failed);
					r.answer(r.last(), Yes, &[12]);
					r.after(q..=q);
					continue;
				}
				for safe in [Yes, No, Failed] {
					for data in [Yes, No, Failed] {
						for reverse in [false, true] {
							let mut attempt = r.snapshot();
							let mut answers = [(q + 6, safe), (q + 7, data)];
							if reverse {
								answers.reverse();
							}
							let release = match (data, safe, delegated) {
								(Yes, Yes, _) => 12,
								(Yes, _, true) => 18,
								_ => 11,
							};
							attempt.answer(answers[0].0, answers[0].1, &[]);
							attempt.answer(answers[1].0, answers[1].1, &[release]);
							if release != 12 {
								assert!(
									matches!(attempt.orders.last(), Some(Order::Review {of, role: Role(9), ..} | Order::Decide {of, role: Role(6), ..}) if of.0 == q)
								);
								attempt.snapshot().stop(No);
								attempt.snapshot().stop(Failed);
								attempt.answer(attempt.last(), Yes, &[12]);
							}
							attempt.after(q..=q);
						}
					}
				}
			}
		}
		let mut r = start(true, false, delegated);
		r.answer(2, Yes, &[17]);
		r.snapshot().stop(No);
		r.snapshot().stop(Failed);
		r.answer(3, Again, &[1]);
		r.after(1..=3);
		r.answer(4, Yes, &[2]);
		r.answer(5, No, &[1]);
		r.answer(6, Yes, &[2]);
		r.answer(7, Yes, &[17]);
		r.answer(8, Again, &[if delegated { 0 } else { 16 }]);
		if !delegated {
			r.stop(Yes);
		}

		let mut r = start(false, false, delegated);
		r.answer(2, Yes, &[3]);
		r.answer(3, Yes, &[4, 5, 6]);
		r.answer(5, Failed, &[]);
		r.answer(4, No, &[]);
		r.answer(6, Yes, &[if delegated { 0 } else { 16 }]);
		if !delegated {
			r.stop(No);
		}

		let mut r = start(true, false, delegated);
		for n in [2, 5] {
			r.answer(n, Yes, &[17]);
			r.answer(n + 1, Again, &[1]);
			r.after(n - 1..=n + 1);
			r.answer(n + 2, Yes, &[2]);
		}
		r.answer(8, Yes, &[17]);
		r.answer(9, Yes, &[3]);
		r.after(7..=9);
		for attempt in 0..4 {
			let q = r.last();
			pass(&mut r, false);
			r.answer(q + 7, Yes, &[]);
			r.answer(q + 6, Failed, &[if delegated { 18 } else { 11 }]);
			r.answer(q + 8, Yes, &[12]);
			r.after(q..=q);
			r.answer(q + 9, Yes, &[13, 14]);
			r.answer(q + 11, Yes, &[]);
			r.answer(q + 10, Yes, &[15]);
			if attempt == 3 {
				let mut success = r.snapshot();
				success.answer(q + 12, Yes, &[0]);
				assert_eq!(
					success.orders.last(),
					Some(&Order::End { outcome: Outcome::Done, of: Some(OrderNo(q + 9)) })
				);
			}
			r.answer(
				q + 12,
				No,
				&[if attempt < 3 {
					9
				} else if delegated {
					0
				} else {
					16
				}],
			);
		}
		if !delegated {
			r.stop(Yes);
		}
		assert_eq!(r.orders.last(), Some(&Order::End { outcome: Outcome::Stopped, of: None }));
		assert_eq!((r.last(), r.events.len()), if delegated { (62, 61) } else { (63, 62) });
	}
}
