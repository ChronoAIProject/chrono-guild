use super::*;

#[test]
fn a_state_needs_a_display_name_even_with_a_phase() {
	for name in ["", " \u{2003}", "\u{200b}"] {
		let json = JSON.replace(r#""Building""#, &format!(r#""{name}","phase":"Building""#));
		let p = outline::parse(&json).unwrap_err();
		assert_eq!((p.line, p.column), (11, 17));
		assert!(p.text.contains("name"), "{p:?}");
	}
}

#[test]
fn a_step_needs_a_visible_name() {
	let mut outline: serde_json::Value = serde_json::from_str(JSON).unwrap();
	outline["steps"][0]["name"] = "\u{200b}".into();
	let p = outline::parse(&serde_json::to_string_pretty(&outline).unwrap()).unwrap_err();
	assert!(p.text.contains("step name"), "{p:?}");
}

#[test]
fn invalid_phases_point_to_the_state_field() {
	for (value, message) in [(r#""""#, "empty"), (r#""Typo""#, "library"), (r#""Building""#, "already")] {
		let json = JSON.replace(r#""Checking""#, &format!("\"Révision\",\n      \"phase\":{value}"));
		let p = outline::parse(&json).unwrap_err();
		assert_eq!((p.file.as_str(), p.line, p.column), (source::OUTLINE, 13, 7), "{p:?}");
		assert!(p.text.contains(message) && p.text.contains("Révision"), "{p:?}");
	}
	let json = JSON.replace(r#""Building""#, r#""Writing","phase":"Checking""#);
	let p = outline::parse(&json).unwrap_err();
	assert_eq!((p.line, p.column), (12, 17), "{p:?}");
	assert!(p.text.contains("Writing") && p.text.contains("Checking"), "{p:?}");
}

#[test]
fn second_commit_points_to_the_output() {
	let prefix = r#""role":"writer","gives":[
        {"name":"head","type":"commit","required":true},
        {"name":"link","type":"url"},
        "#;
	let json = JSON.replace(r#""role":"writer""#, &format!(r#"{prefix}{{"name":"base","type":"commit"}}]"#));
	let problem = outline::parse(&json).unwrap_err();
	let line = json.lines().position(|s| s.contains("\"base\"")).unwrap() + 1;
	assert_eq!((problem.file.as_str(), problem.line as usize, problem.column), (source::OUTLINE, line, 9));
	assert!(problem.text.contains("commit"));
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn work_gives_required_and_optional_urls_and_commits() {
	let mut o: serde_json::Value = serde_json::from_str(JSON).unwrap();
	for required in [true, false] {
		o["steps"][0]["gives"] = serde_json::json!([
			{"name":"head","type":"commit","required":required},
			{"name":"review","type":"url","required":true},
			{"name":"preview","type":"url","required":false}
		]);
		let dir = source_dir(&o.to_string(), RUST);
		let (v, _) = built(build(dir.path()).unwrap());
		assert_eq!(v.examples[0].graph.nodes[1].outcome, Some(NodeOutcome::Done));
	}
}

#[test]
fn decision_labels_stay_in_the_sentence() {
	let (json, _) = phases(false);
	let mut outline: serde_json::Value = serde_json::from_str(&json).unwrap();
	let vote = &mut outline["steps"][3];
	vote["release"] = "Don't".into();
	vote["options"] = serde_json::json!(["Don't", "D’accord", "继续", "Café"]);
	let good = outline.to_string();
	outline::parse(&good).unwrap();
	for label in [
		"Yes” after the check. A person chose “Yes",
		"\"",
		"«oui»",
		"‘yes’",
		"'yes'",
		"「はい」",
		"＂",
		"❝",
		"❠",
		"⹂",
		"״",
		"˝",
		"ˮ",
		"‶",
		"yes\nnow",
		"a\r",
		"a\tb",
		"\u{1b}",
		"a\u{2028}b",
		"a\u{2029}b",
		"\u{202e}",
		"a\u{2066}",
		"\u{feff}",
		"\u{00ad}",
		"a\u{200b}",
		"x\u{034f}",
		"\u{3164}",
		"a\u{fe0f}",
		"\u{2800}",
		" yes",
		"yes ",
		"yes\u{a0}",
	] {
		let encoded = serde_json::to_string(label).unwrap();
		let json = good.replace("\"Café\"", &format!("\n  {encoded}"));
		let p = outline::parse(&json).err().unwrap_or_else(|| panic!("accepted {label:?}"));
		assert_eq!((p.file.as_str(), p.line, p.column), (source::OUTLINE, 2, 3), "{p:?}");
		assert!(p.text.contains("option"));
	}
}

#[test]
fn rust_has_its_own_size_limit() {
	let mut rust = format!("{RUST}\n{}", " ".repeat(65535 - RUST.len()));
	let dir = source_dir(JSON, &rust);
	source::pair(dir.path()).unwrap();
	let column = rust.lines().last().unwrap().len() as u32 + 1;
	rust.push('x');
	fs::write(dir.path().join(PROGRAM), &rust).unwrap();
	rejected(&dir, (PROGRAM, rust.lines().count() as u32, column));
}

#[test]
fn both_files_stop_at_the_65th_open_delimiter() {
	let limit = format!("{}0{}", "[".repeat(64), "]".repeat(64));
	limits::json(&limit).unwrap();
	let json = format!("{{\"name\":\n{}0{}}}", "[".repeat(64), "]".repeat(64));
	let p = outline::parse(&json).unwrap_err();
	assert_eq!((p.file.as_str(), p.line, p.column), (source::OUTLINE, 2, 64), "{p:?}");
	let json = JSON.replace("Read a draft", &format!("{}\\\"{}", "[".repeat(100), "{".repeat(90)));
	outline::parse(&json).unwrap();
	let rust = RUST.replacen("rounds(0)", &format!("rounds({}0{})", "(".repeat(61), ")".repeat(61)), 1);
	let p = syntax_problem(&rust);
	assert_eq!((p.file.as_str(), p.line), (PROGRAM, 30), "{p:?}");
	assert!(p.text.contains("64"), "{p:?}");
}

fn with_statement(stmt: &str) -> String {
	RUST.replacen("let mut orders", &format!("{stmt}\n    let mut orders"), 1)
}

#[test]
fn full_size_chains_have_a_source_position() {
	for (prefix, repeated, end) in [
		("let x = ", "become ", "true;"),
		// Leave the generics open. The parser descends before it can see a closing '>'.
		("let x = <", "Vec<u8, ", "u8;"),
		("let x: (", "Vec<u8, ", "u8,) = y;"),
		("", "&&& a matches A ", ";"),
	] {
		let count = (source::MAX_RUST - with_statement("").len() - prefix.len() - end.len()) / repeated.len();
		let mut rust = with_statement(&format!("{prefix}{}{end}", repeated.repeat(count)));
		rust.push_str(&" ".repeat(source::MAX_RUST - rust.len()));
		let p = limits::rust(rust.parse().unwrap(), 0).expect_err(repeated);
		assert_eq!((p.file.as_str(), p.line), (PROGRAM, 28), "{p:?}");
		assert!(p.column > 5 && p.text.contains("split"), "{p:?}");
		let dir = source_dir(JSON, &rust);
		let v = build(dir.path()).unwrap().version;
		assert_eq!(v.state, VersionState::Refused);
		assert_eq!(v.problems, [p]);
	}
}

#[test]
fn phase_problem_keeps_its_position_after_parsing() {
	let rust = RUST.replacen("Phase::Building", "Phase::Missing", 1);
	let p = syntax::parse(&rust).unwrap().check_phases(&outline::parse(JSON).unwrap()).unwrap_err();
	let (prefix, _) = rust.split_once("Missing").unwrap();
	assert_eq!((p.file.as_str(), p.line, p.column), (PROGRAM, 30, prefix.lines().last().unwrap().len() as u32 + 1));
}

#[test]
fn chains_are_bounded_before_parsing() {
	for expr in [
		format!("{}true", "!".repeat(180)),
		format!("{}0", "1 + ".repeat(180)),
		format!("x{}", ".view()".repeat(180)),
		format!("{}{{ 0 }}", "if true { 1 } else ".repeat(180)),
		format!("{}{{ 0 }}", "if by { 1 } else ".repeat(180)),
		format!("{}true", "&&& ".repeat(180)),
		format!("{}true", "|x, y| ".repeat(180)),
		format!("Vec::<{}u32{}>::new()", "Vec<u32, ".repeat(180), ">".repeat(180)),
		format!("{}true", "return ".repeat(180)),
	] {
		let p = syntax_problem(&with_statement(&format!("let x = {expr};")));
		assert_eq!((p.file.as_str(), p.line), (PROGRAM, 28), "{p:?}");
		assert!(p.text.contains("split"), "{p:?}");
	}
}

#[test]
fn only_the_builder_can_schedule_proofs_separately() {
	let source = RUST
		.replace("pub proof fn one_order", "// é proof fn ignored\nproof fn lemma() {} pub proof fn one_order")
		.replace('\n', "\r\n");
	let names = syntax::parse(&source).unwrap();
	let scheduled = names.schedule(&source);
	let attribute = "#[verifier::spinoff_prover] ";
	assert!(
		scheduled
			.contains(&format!("// é proof fn ignored\r\n{attribute}proof fn lemma() {{}} pub proof fn one_order"))
	);
	assert_eq!(scheduled.matches(attribute).count(), 1);
	assert_eq!(scheduled.replace(attribute, ""), source);
	assert!(syntax::parse(&scheduled).is_err());
	assert_eq!(names.source_column(19, 10 + attribute.len() as u32), 10);
	assert_eq!(names.source_column(20, 10), 10);
}

#[test]
fn coverage_layout_is_checked_before_tools() {
	for (before, after, line) in [
		("]\nverus! {", "] verus! {", 8),
		("verus! {", "verus!{", 9),
		("use vstd", " use vstd", 2),
		("verus_only, verus_spec(", "verus_only,verus_spec(", 24),
		("pub fn start", "#[cfg_attr(verus_only, verus_verify(dual_spec( inner )))]\npub fn start", 27),
		("let mut orders", "#[cfg(verus_only)] proof!{ assert(true); }\n    let mut orders", 28),
		("fn one_order", "fn r#one_order", 18),
	] {
		let rust = RUST.replacen(before, after, 1);
		let p = syntax_problem(&rust);
		assert_eq!((p.file.as_str(), p.line), (PROGRAM, line), "{after} {p:?}");
	}
}

#[test]
fn proof_checker_names_are_reserved_in_both_languages() {
	for name in [
		"path",
		"r#path",
		"assumed",
		"admit",
		"axiom",
		"external_data",
		"verifier",
		"verus_verify",
		"unimplemented",
		"todo",
		"cfg",
		"cfg_attr",
		"included",
		"macro_rules",
		"exec",
		"uninterp",
	] {
		for body in [format!("let {name} = 1;"), format!("#[cfg(verus_only)] proof! {{ let {name} = 1; }}")] {
			let p = syntax_problem(&with_statement(&body));
			assert_eq!((p.file.as_str(), p.line), (PROGRAM, 28), "{p:?}");
		}
	}
}

#[test]
fn generated_tables_are_bounded() {
	let mut o = outline::parse(JSON).unwrap();
	o.states[0].steps = vec![1; 256];
	let p = outline::parse(&serde_json::to_string_pretty(&o).unwrap()).expect_err("accepted 257 rows");
	assert!(p.text.contains("256") && p.line > 1);
}

#[test]
fn proof_lists_stop_at_the_257th_clause() {
	let wide = |body: &str| {
		let spec = format!("spec fn wide(n: int) -> bool {{\n{body}}}");
		RUST.replacen("verus! {", &format!("verus! {{\n{spec}"), 1)
	};
	for op in ["&&&", "|||"] {
		let clause = format!("{op} n >0\n");
		let full = clause.repeat(256);
		syntax::parse(&wide(&format!("{{ {full} }} && {{ {full} }}"))).unwrap();
		for count in [257, 6500] {
			let rust = wide(&clause.repeat(count));
			assert!(rust.len() <= source::MAX_RUST);
			let p = syntax_problem(&rust);
			assert_eq!((p.file.as_str(), p.line, p.column), (PROGRAM, 267, 1), "{p:?}");
			assert!(p.text.contains("256") && p.text.contains("clauses"), "{p:?}");
			let artifact = changed(&rust);
			assert!(artifact.module.is_none());
			assert_eq!(artifact.version.problems, [p]);
		}
	}
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn largest_expressions_reach_both_compilers() {
	let mut o = outline::parse(JSON).unwrap();
	o.states[0].steps = vec![1; 255];
	let mut json = serde_json::to_string(&o).unwrap();
	json.push_str(&" ".repeat(32768 - json.len()));
	let expression = format!("{}true{}", "(".repeat(63), ")".repeat(63));
	let comments = format!("// {}\n/* {} /* path */ \" */", "(".repeat(100), "{".repeat(100));
	let mut rust = with_statement(&format!("{comments}\n    let a = {expression};"));
	for (prefix, tail) in [("!", "true"), ("true && ", "true"), ("if true { true } else ", "{ true }")] {
		let mut last = String::new();
		for n in 1..=200 {
			let candidate = format!("let v = {}{tail};", prefix.repeat(n));
			if syntax::parse(&with_statement(&candidate)).is_err() {
				break;
			}
			last = candidate;
		}
		assert!(!last.is_empty());
		rust = rust.replacen("let mut orders", &format!("{last}\n    let mut orders"), 1);
	}
	// Exercise a long chain of method calls in the proof language too.
	let methods = |n| format!("let items = t.orders@{};", ".take(0)".repeat(n));
	let before = "t.orders@.len() == 1";
	let insert = |s: &str, n| s.replacen(before, &format!("{}\n    {before}", methods(n)), 1);
	let n = (1..=100).find(|&n| syntax::parse(&insert(RUST, n)).is_err()).unwrap();
	assert!(n > 30);
	rust = insert(&rust, n - 1);
	rust.push_str(&" ".repeat(65536 - rust.len()));
	let dir = source_dir(&json, &rust);
	let (_, module) = built(build(dir.path()).unwrap());
	inspect(&module);
}

#[test]
fn block_limit_fits_a_normal_test_thread() {
	std::thread::Builder::new()
		.stack_size(2 * 1024 * 1024)
		.spawn(|| {
			for (braces, returns) in [(63, 0), (63, 79), (27, 0), (15, 60), (0, 139), (30, 3), (0, 153)] {
				let body =
					format!("let v = {}{}true{};", "{".repeat(braces), "return ".repeat(returns), "}".repeat(braces));
				let result = syntax::parse(&with_statement(&body));
				if braces == 63 {
					assert!(matches!(result, Err(BuildError::Refused(p)) if p.text.contains("split")));
				} else {
					result.unwrap();
				}
			}
		})
		.unwrap()
		.join()
		.unwrap();
}

#[test]
fn long_proof_block_leaves_room_for_more_nesting() {
	let mut text = format!("{RUST}\n#[cfg(verus_only)]\nverus! {{\n");
	for i in 0..41 {
		text.push_str(&format!(
			"proof fn prefix_{i}(r: Trace, i: int)
    requires history(model(), r), 0 < i < r.t.len(),
    ensures
        r.e.take(i).drop_last() == r.e.take(i - 1),
        r.e.take(i).last() == r.e[i - 1],
        reacts(r.n, r.t[i - 1].state, r.e[i - 1], r.t[i]),
        r.e[i - 1].issued == sent(r.t, i).len(),
        pending(sent(r.t, i), r.e.take(i - 1), r.e[i - 1].order.0 as int),
        fits(model(), r.h, sent(r.t, i)[r.e[i - 1].order.0 - 1], r.e[i - 1]),
{{
    every_edge(model(), r, i - 1);
    assert(r.e.take(i).drop_last() =~= r.e.take(i - 1));
    if i > 1 {{
        sent_prefix(r.t, i - 1, i);
        assert forall|k: int| 0 <= k < i implies r.e.take(i)[k] == r.e[k] by {{}}
    }}
}}
\n"
		));
	}
	text.push_str("}\n");
	assert!(text.lines().count() >= 838);
	let peak = limits::rust(text.parse().unwrap(), 0).unwrap();
	assert!(peak * 2 < limits::CHAIN, "peak {peak}");
	syntax::parse(&text).unwrap();
}

#[test]
fn separated_clauses_and_items_have_independent_limits() {
	let measure = |s: &str| limits::rust(s.parse().unwrap(), 0).unwrap();
	let clause = "0 < i < r.t.len(),";
	let lemma = format!("proof fn f() requires {} {{}}", clause.repeat(30));
	assert_eq!(measure(&lemma), measure(&lemma.replace(&clause.repeat(30), clause)));
	let block = format!("#[cfg(verus_only)] verus! {{ {lemma} }}");
	for earlier in ["fn f() { true }", "fn f() requires 0 < i < n, {}", "fn f() requires x | y, {}"] {
		assert_eq!(measure(&format!("{earlier}\n{block}")), measure(&block));
		assert_eq!(measure(&format!("{earlier}\n{lemma}")), measure(&lemma));
	}
	let earlier = "fn first() { !!!!!!!!!true }";
	assert_eq!(measure(&format!("{earlier}\n{block}")), measure(earlier).max(measure(&block)));
	for clause in ["x | y,", "x || y,", "x < y,", "Phase::Done < y,", "forall|i: int| i < n,", "field: i < n,"] {
		assert_eq!(measure(&clause.repeat(200)), measure(clause));
	}
	for clause in ["&&& 0 < i < n ", "||| i < n "] {
		assert_eq!(measure(&clause.repeat(200)), measure(clause));
	}
	let tail = "&&& t.orders@[0].step == Step(1) && r.e[0].order == q\n";
	for (suffix, extra) in [("", 1), (" && true", 0), (" ==> true", 0)] {
		let clauses = format!("&&& s.phase matches Phase::Checking(g){suffix}\n{}", tail.repeat(9));
		assert_eq!(measure(&clauses), measure(tail) + extra);
		let spec = format!("spec fn flat(s: State, t: Turn<State>, r: Trace, q: OrderNo) -> bool {{\n{clauses}}}");
		syntax::parse(&format!("{RUST}\n#[cfg(verus_only)]\nverus! {{\n{spec}\n}}")).unwrap();
	}
	assert_eq!(measure("&&& #[trigger] a[i]"), measure("&&& a[i]") + 2);
	for body in ["if i < n { f(); } ", "0 => { f(); } "] {
		assert_eq!(measure(&format!("{{ {} }}", body.repeat(200))), measure(&format!("{{ {body} }}")));
	}
}

#[test]
fn work_step_diagnostics_escape_log_commands() {
	let (text, _) = phases(true);
	let mut o = outline::parse(&text).unwrap();
	let mut extra = o.steps[0].clone();
	extra.number = 9;
	extra.name = format!("Merge\n##[warning]{}", "x".repeat(90));
	o.steps.push(extra);
	let p = outline::ids(&o, &mut promises("// promise on_red").unwrap()).unwrap_err();
	assert!(p.text.contains(r"step 9 (Merge\n\u{23}#[warning]"), "{p:?}");
	assert!(!p.text.contains(&"x".repeat(80)));
}

#[test]
fn lone_carriage_returns_point_at_the_original_character() {
	for tail in [" /*", " end", "\r\n", ""] {
		let rust = format!("// header\r\n// café\r{tail}");
		let dir = source_dir(JSON, &rust);
		let Err(BuildError::Refused(p)) = source::pair(dir.path()) else { panic!("accepted a lone carriage return") };
		assert_eq!((p.file.as_str(), p.line, p.column), (PROGRAM, 2, 8));
		assert!(p.text.contains("carriage return"), "{p:?}");
	}
	rejected(&source_dir("{\r\n  \r}", RUST), (source::OUTLINE, 2, 3));
	let dir = source_dir(&JSON.replace('\n', "\r\n"), &RUST.replace('\n', "\r\n"));
	let pair = source::pair(dir.path()).unwrap();
	syntax::parse(&pair.rust).unwrap();
	outline::parse(&pair.outline).unwrap();
}
