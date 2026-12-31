use super::*;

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
	let p = syntax::parse(&rust).err().expect("accepted deep Rust");
	assert_eq!((p.file.as_str(), p.line), (PROGRAM, 30), "{p:?}");
	assert!(p.text.contains("64"), "{p:?}");
}

fn with_statement(stmt: &str) -> String {
	RUST.replacen("let mut orders", &format!("{stmt}\n    let mut orders"), 1)
}

#[test]
fn chains_are_bounded_before_parsing() {
	for expr in [
		format!("{}true", "!".repeat(180)),
		format!("{}0", "1 + ".repeat(180)),
		format!("x{}", ".view()".repeat(180)),
		format!("{}{{ 0 }}", "if true { 1 } else ".repeat(180)),
		format!("{}true", "return ".repeat(180)),
	] {
		let p = syntax::parse(&with_statement(&format!("let x = {expr};"))).err().expect("accepted chain");
		assert_eq!((p.file.as_str(), p.line), (PROGRAM, 28), "{p:?}");
		assert!(p.text.contains("split"), "{p:?}");
	}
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
		let p = syntax::parse(&rust).err().unwrap_or_else(|| panic!("accepted {after}"));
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
			let p = syntax::parse(&with_statement(&body)).err().unwrap_or_else(|| panic!("accepted {body}"));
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
			for (braces, returns) in [(63, 0), (63, 79), (27, 0), (15, 60), (0, 139)] {
				let body =
					format!("let v = {}{}true{};", "{".repeat(braces), "return ".repeat(returns), "}".repeat(braces));
				let result = syntax::parse(&with_statement(&body));
				if braces == 63 {
					assert!(result.err().unwrap().text.contains("split"));
				} else {
					result.unwrap();
				}
			}
		})
		.unwrap()
		.join()
		.unwrap();
}
