//! Admit syntax before running any tools. Parse the bodies of proof macros
//! and attributes too: otherwise they are opaque token streams to Rust.
use std::collections::BTreeMap;

use guild_contract::contracts::Problem;
use proc_macro2::{LineColumn, Span};
use quote::ToTokens;
use verus_syn::{
	self as syn, Attribute, Expr, FnMode, Item, Lit, Macro, Meta, Pat, Publish, SignatureSpecAttr, Stmt, Token, Type,
	parse::Parser,
	punctuated::Punctuated,
	spanned::Spanned,
	visit::{self, Visit},
};

use crate::{
	BuildResult, Result, limits, problem,
	source::{MAX_RUST, PROGRAM},
};

pub(crate) fn at(span: Span, message: impl AsRef<str>) -> Problem {
	let pos = span.start();
	problem(PROGRAM, pos.line, pos.column + 1, message)
}

fn parse_error(e: syn::Error) -> Problem {
	at(e.span(), crate::excerpt(&e.to_string()))
}

fn form(t: &impl ToTokens) -> String {
	t.to_token_stream().to_string()
}

// The independent coverage check reads source text, including the layout
// of the forms that disappear when compiled without Verus.
fn opening(attr: &Attribute, start: Span, expected: &str) -> Result<()> {
	let prefix = attr.span().join(start).and_then(|s| s.source_text()).unwrap_or_default().replace("\r\n", "\n");
	if prefix != format!("#[cfg(verus_only)]\n{expected}") {
		let pos = if attr.span().end().line == start.start().line { attr.span() } else { start };
		return Err(at(pos, format!("put #[cfg(verus_only)] on its own line immediately before {expected}")));
	}
	Ok(())
}

fn proof_only(attrs: &[Attribute]) -> bool {
	matches!(attrs, [a] if form(&a.meta) == "cfg (verus_only)")
}

// A call may also name a function declared in this file. These are the
// remaining constructors and operations of the logical library.
const CALLS: &[&str] = &[
	"Some",
	"Step",
	"Role",
	"Who",
	"OrderNo",
	"begin",
	"record",
	"settled",
	"opens",
	"rounds",
	"try_round",
	"blank",
	"slot",
	"put",
	"complete",
	"ready",
	"grant",
	"seen",
	"seen_iff",
	"fold_gate",
	"backs",
	"certified",
	"gate_law",
	"rounds_law",
	"spent",
	"tally",
	"phase_number",
	"weighing_phase",
	"confirming_phase",
	"vote_required",
	"passed_on",
	"merge_permission",
	"deployment",
	"trial",
	"independent_tester",
	"confirmation",
	"confirmation_repair",
	"confirm_rank",
	"gate_response",
	"in_state",
	"follows",
	"declared",
	"limits",
	"job",
	"count",
	"made",
	"latest",
	"batch",
	"live",
	"green",
	"question",
	"yes",
	"findings",
	"left",
	"code_rank",
	"text_rank",
	"prior",
	"allowed",
	"release_choice",
	"stopped_turn",
	"decision_refused",
	"red",
	"release",
	"uses",
	"approved",
	"checked",
	"rank",
	"goals",
	"model",
	"ids",
	"sent",
	"answers",
	"decision_target",
	"latest_result",
	"retain_result",
	"is_pending",
	"pending",
	"fits",
	"valid_by",
	"who",
	"history",
	"edge",
	"every_edge",
	"once",
	"sent_prefix",
	"received_prefix",
	"valid",
	"output",
	"command",
	"owners",
	"excludes",
	"human",
	"choice",
];

const TYPES: &[&str] = &[
	"bool",
	"u8",
	"u16",
	"u32",
	"u64",
	"usize",
	"i8",
	"i16",
	"i32",
	"i64",
	"isize",
	"int",
	"nat",
	"Vec",
	"Seq",
	"Set",
	"Option",
	"OrderNo",
	"Who",
	"Val",
	"What",
	"Event",
	"Batch",
	"Mark",
	"Gate",
	"Rounds",
	"Step",
	"Role",
	"Needs",
	"Outcome",
	"Order",
	"Turn",
	"Phase",
	"State",
	"Principal",
	"Facts",
	"Model",
	"Trace",
	"Ids",
];

fn reviewed_call(name: &str) -> bool {
	name == "reviewed_ids"
		|| crate::REVIEWED.lines().any(|line| {
			["pub fn ", "pub open spec fn ", "pub proof fn "].iter().any(|prefix| {
				line.strip_prefix(prefix).is_some_and(|rest| rest.split_once('(').is_some_and(|(id, _)| id == name))
			})
		})
}

fn library_call(name: &str) -> bool {
	CALLS.contains(&name) || name.strip_prefix("claim_").and_then(crate::sentence).is_some()
}

fn plain_name(id: &syn::Ident) -> bool {
	id.to_string().bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn author_name(id: &syn::Ident, reviewed: bool) -> Result<()> {
	let name = id.to_string();
	let name = name.strip_prefix("r#").unwrap_or(&name);
	if library_call(name)
		|| reviewed && (name == "ReviewedIds" || reviewed_call(name))
		|| TYPES.contains(&name)
		|| name.starts_with("check_")
		|| matches!(
			name,
			"None"
				| "Payload"
				| "decode_state"
				| "encode_state"
				| "optional"
				| "mark"
				| "state_words"
				| "AnswerFacts"
				| "Identity"
				| "projects"
				| "projects_identity"
				| "latest_work"
				| "recent"
				| "keep_subject"
				| "permitted"
				| "frozen"
				| "only_decision"
				| "received"
				| "valid_batch"
				| "encode_state_frame"
				| "decode_state_frame"
				| "encode_orders"
				| "decode_orders"
				| "orders_bytes"
				| "StepRule"
				| "Limits"
				| "valid_order"
				| "answered"
				| "listed"
				| "MAX_NUMBER"
				| "FORMAT_VERSION"
				| "MAX_BYTES"
				| "encode_start"
				| "decode_start"
				| "encode_next"
				| "decode_next"
				| "values_bytes"
				| "state_bytes"
				| "encode_event"
				| "decode_event"
				| "encode_turn"
				| "decode_turn"
				| "fields"
				| "value_bytes"
				| "event_bytes"
				| "order_bytes"
				| "turn_bytes"
		) {
		return Err(at(id.span(), "this name belongs to the contract library or the generated outline"));
	}
	Ok(())
}

const METHODS: &[&str] = &[
	"push",
	"len",
	"is_empty",
	"is_none",
	"is_some",
	"last",
	"drop_last",
	"take",
	"skip",
	"subrange",
	"contains",
	"insert",
	"index",
	"view",
	"is_prefix_of",
];

fn member(ty: &str, name: &str) -> bool {
	matches!(
		(ty, name),
		("Vec", "new")
			| ("Seq" | "Set", "empty")
			| ("Option", "None" | "Some")
			| ("What", "Worked" | "Checked" | "Reviewed" | "Decided" | "Failed")
			| ("Val", "Number" | "Flag" | "Choice" | "Hidden" | "Absent")
			| ("Mark", "Pending" | "No" | "Pass" | "Yes")
			| ("Order", "Work" | "Check" | "Review" | "Decide" | "End")
			| ("Outcome", "Done" | "Stopped")
			| ("Principal", "Actor" | "Owner")
			| ("Phase", _)
	)
}

const SPINOFF: &str = "#[verifier::spinoff_prover] ";

#[derive(Default)]
pub struct Functions {
	pub rules: BTreeMap<String, usize>,
	pub proofs: BTreeMap<String, usize>,
	proof_starts: Vec<(usize, LineColumn)>,
	pub claims: BTreeMap<String, usize>,
	pub specs: BTreeMap<String, usize>,
	phases: Vec<(String, LineColumn)>,
}

impl Functions {
	pub fn schedule(&self, source: &str) -> String {
		// Verus assigns a module to one worker unless a proof has its own solver.
		let mut scheduled = String::new();
		let mut from = 0;
		for &(start, _) in &self.proof_starts {
			scheduled.push_str(&source[from..start]);
			scheduled.push_str(SPINOFF);
			from = start;
		}
		scheduled.push_str(&source[from..]);
		scheduled
	}

	pub fn source_column(&self, line: u32, mut column: u32) -> u32 {
		for &(_, start) in &self.proof_starts {
			if start.line == line as usize && start.column < column as usize {
				column = column.saturating_sub(SPINOFF.len() as u32).max(start.column as u32 + 1);
			}
		}
		column
	}

	pub fn check_phases(&self, o: &guild_contract::contracts::Outline) -> Result<()> {
		for (name, pos) in &self.phases {
			if !o.states.iter().any(|s| crate::outline::phase(o, s) == *name) {
				return Err(problem(PROGRAM, pos.line, pos.column + 1, "expected a phase declared by the outline"));
			}
		}
		Ok(())
	}
}

// The token score is a diagnostic. Reserve enough stack even if it misses
// a recursive form. In debug builds the deepest measured parse used 12.4 KiB
// per level. Budget 16 KiB per byte at the file limit. Only touched pages
// need memory. Keep tokens, trees, their visitors and destructors here.
fn on_parser_stack(parse: impl FnOnce() -> Result<Functions> + Send) -> BuildResult<Functions> {
	std::thread::scope(|scope| {
		let worker = std::thread::Builder::new().stack_size(MAX_RUST * 16 * 1024).spawn_scoped(scope, parse)?;
		let result =
			worker.join().map_err(|_| problem(PROGRAM, 1, 1, "the parser stopped while reading the contract"))?;
		Ok(result?)
	})
}

#[cfg(test)]
pub fn parse(text: &str) -> BuildResult<Functions> {
	parse_profile(text, false)
}

pub fn parse_profile(text: &str, reviewed: bool) -> BuildResult<Functions> {
	on_parser_stack(|| {
		let tokens = text.parse::<proc_macro2::TokenStream>().map_err(|e| at(e.span(), "expected Rust tokens"))?;
		limits::rust(tokens.clone(), 0)?;
		parse_file(tokens, reviewed)
	})
}

fn parse_file(tokens: proc_macro2::TokenStream, reviewed: bool) -> Result<Functions> {
	let file = syn::parse2::<syn::File>(tokens).map_err(parse_error)?;
	let mut fns = Functions::default();
	let mut check = Check { reviewed, depth: 0, proof: false, error: None, calls: vec![], phases: vec![] };
	for attr in &file.attrs {
		check.visit_attribute(attr);
	}
	for item in &file.items {
		match item {
			Item::Use(u)
				if matches!(u.vis, syn::Visibility::Inherited)
					&& u.attrs.is_empty()
					&& ((reviewed && form(&u.tree) == "crate :: reviewed :: *")
						|| matches!(
							form(&u.tree).as_str(),
							"crate :: kit :: *" | "crate :: outline :: *" | "crate :: trace :: *"
						))
					&& u.leading_colon.is_none() => {}
			Item::Use(u)
				if matches!(u.vis, syn::Visibility::Inherited)
					&& u.leading_colon.is_none()
					&& proof_only(&u.attrs)
					&& form(&u.tree) == "vstd :: prelude :: *" =>
			{
				opening(&u.attrs[0], u.semi_token.span, "use vstd::prelude::*;")?;
			}
			Item::Use(u) => return Err(at(u.use_token.span, "expected a private contract import")),
			Item::Fn(f) if matches!(f.sig.mode, FnMode::Default) => {
				check.function(f)?;
				fns.rules.insert(f.sig.ident.to_string(), f.sig.fn_token.span.start().line);
			}
			Item::Macro(m) if proof_only(&m.attrs) && m.mac.path.is_ident("verus") && m.ident.is_none() => {
				opening(&m.attrs[0], m.mac.delimiter.span().open(), "verus! {")?;
				let block = syn::parse2::<syn::File>(m.mac.tokens.clone()).map_err(parse_error)?;
				check.proof = true;
				for a in &block.attrs {
					check.visit_attribute(a);
				}
				for i in &block.items {
					let Item::Fn(f) = i else { return Err(at(i.span(), "expected a specification or proof function")) };
					match (&f.sig.mode, &f.sig.publish) {
						(FnMode::Proof(_), Publish::Default) => {
							if matches!(f.vis, syn::Visibility::Inherited) {
								let span = f.span();
								fns.proof_starts.push((span.byte_range().start, span.start()));
							}
							&mut fns.proofs
						}
						(FnMode::Spec(_), Publish::Open(_) | Publish::Closed(_) | Publish::Default) => &mut fns.specs,
						_ => return Err(at(f.sig.span(), "expected a specification or proof function")),
					}
					.insert(f.sig.ident.to_string(), f.sig.fn_token.span.start().line);
					check.function(f)?;
					if matches!(f.sig.mode, FnMode::Proof(_))
						&& matches!(f.vis, syn::Visibility::Public(_))
						&& f.sig.spec.ensures.as_ref().is_some_and(|e| !e.exprs.exprs.is_empty())
					{
						fns.claims.insert(f.sig.ident.to_string(), f.sig.inputs.len());
					}
				}
				check.proof = false;
			}
			_ => return Err(at(item.span(), "expected a contract import, function or proof block")),
		}
		if let Some(error) = check.error.take() {
			return Err(error);
		}
	}
	for (name, span) in check.calls {
		if !fns.rules.contains_key(&name) && !fns.proofs.contains_key(&name) && !fns.specs.contains_key(&name) {
			return Err(at(span, "call a function of the contract or kit"));
		}
	}
	for (set, names) in [(&fns.rules, ["start", "next"]), (&fns.specs, ["initial", "reacts"])] {
		for name in names {
			if !set.contains_key(name) {
				return Err(problem(PROGRAM, 1, 1, format!("expected a function named {name}")));
			}
		}
	}
	fns.phases = check.phases;
	Ok(fns)
}

struct Check {
	reviewed: bool,
	depth: usize,
	proof: bool,
	error: Option<Problem>,
	calls: Vec<(String, Span)>,
	phases: Vec<(String, LineColumn)>,
}

impl Check {
	// Check actual nesting before passing the source to either compiler,
	// including inside proof attributes, macros and type arguments.
	fn descend<'a, T: Spanned>(&mut self, node: &'a T, visit: impl FnOnce(&mut Self, &'a T)) {
		if self.error.is_some() {
			return;
		}
		if self.depth == limits::CHAIN {
			self.error = Some(at(node.span(), limits::SPLIT));
			return;
		}
		self.depth += 1;
		visit(self, node);
		self.depth -= 1;
	}

	fn reject(&mut self, t: &impl Spanned) {
		self.error.get_or_insert_with(|| at(t.span(), "expected a supported contract or proof form"));
	}

	fn function(&mut self, f: &syn::ItemFn) -> Result<()> {
		let s = &f.sig;
		author_name(&s.ident, self.reviewed)?;
		if !plain_name(&s.ident) {
			return Err(at(s.ident.span(), "use a plain ASCII function name without a raw prefix"));
		}
		if matches!(f.vis, syn::Visibility::Restricted(_)) {
			return Err(at(f.vis.span(), "expected pub or private visibility"));
		}
		if f.semi_token.is_some()
			|| s.unsafety.is_some()
			|| s.abi.is_some()
			|| s.asyncness.is_some()
			|| s.constness.is_some()
			|| s.broadcast.is_some()
			|| s.variadic.is_some()
			|| !s.generics.params.is_empty()
			|| s.generics.where_clause.is_some()
			|| s.receiver().is_some()
		{
			return Err(at(s.span(), "expected an ordinary function signature"));
		}
		let mut dual_spec = false;
		let mut specified = false;
		for a in &f.attrs {
			if self.proof || !a.path().is_ident("cfg_attr") {
				return Err(at(a.span(), "expected a proof attribute"));
			}
			let args = a.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated).map_err(parse_error)?;
			if args.len() != 2 || form(&args[0]) != "verus_only" {
				return Err(at(a.span(), "expected a verus_only attribute"));
			}
			let Meta::List(meta) = &args[1] else { return Err(at(a.span(), "expected verus_spec")) };
			if meta.path.is_ident("verus_verify") && !dual_spec {
				let dual = meta.parse_args::<Meta>().map_err(parse_error)?;
				if let Meta::List(dual) = dual
					&& dual.path.is_ident("dual_spec")
					&& let Ok(id) = dual.parse_args::<syn::Ident>()
				{
					author_name(&id, self.reviewed)?;
					let expected = format!("#[cfg_attr(verus_only, verus_verify(dual_spec({id})))]");
					if !plain_name(&id) || a.span().source_text().as_deref() != Some(expected.as_str()) {
						return Err(at(a.span(), "write #[cfg_attr(verus_only, verus_verify(dual_spec(name)))]"));
					}
					dual_spec = true;
					continue;
				}
			}
			if !meta.path.is_ident("verus_spec") || specified {
				return Err(at(a.span(), "expected one verus_spec"));
			}
			if !a.span().source_text().is_some_and(|text| text.starts_with("#[cfg_attr(verus_only, verus_spec(")) {
				return Err(at(a.span(), "start the attribute with #[cfg_attr(verus_only, verus_spec("));
			}
			let spec = meta.parse_args::<SignatureSpecAttr>().map_err(parse_error)?;
			if !spec.spec.ensures.as_ref().is_some_and(|e| !e.exprs.exprs.is_empty()) {
				return Err(at(a.span(), "a function needs an ensures clause"));
			}
			self.proof = true;
			self.visit_signature_spec_attr(&spec);
			self.proof = false;
			specified = true;
		}
		self.visit_signature(s);
		self.visit_block(&f.block);
		if let Some(error) = self.error.take() {
			return Err(error);
		}
		if !self.proof && !specified {
			return Err(at(s.span(), "a function needs a verus_spec with ensures"));
		}
		Ok(())
	}
}

impl<'ast> Visit<'ast> for Check {
	fn visit_ident(&mut self, id: &'ast syn::Ident) {
		let name = id.to_string();
		let name = name.strip_prefix("r#").unwrap_or(&name);
		if name.starts_with("assume")
			|| name.starts_with("external")
			|| name.starts_with("include")
			|| matches!(
				name,
				"admit"
					| "axiom"
					| "verifier"
					| "verus_verify"
					| "unimplemented"
					| "todo"
					| "cfg"
					| "cfg_attr"
					| "path"
					| "macro_rules"
					| "unsafe"
					| "exec"
					| "uninterp"
			) {
			self.error.get_or_insert_with(|| at(id.span(), "choose a name that the proof checker does not reserve"));
		}
	}

	fn visit_token_stream(&mut self, tokens: &'ast proc_macro2::TokenStream) {
		// Every approved token stream has its own parser above or below.
		self.reject(tokens);
	}

	fn visit_attribute(&mut self, a: &'ast Attribute) {
		if !(self.proof && matches!(form(&a.meta).as_str(), "trigger" | "auto")) {
			self.reject(a);
		}
	}

	fn visit_stmt(&mut self, stmt: &'ast Stmt) {
		match stmt {
			Stmt::Local(_) | Stmt::Expr(..) => visit::visit_stmt(self, stmt),
			Stmt::Macro(m) if !self.proof && proof_only(&m.attrs) && m.mac.path.is_ident("proof") => {
				let span = m.attrs[0].span().join(m.mac.delimiter.span().open());
				let source = span.and_then(|s| s.source_text()).unwrap_or_default();
				if !source
					.strip_prefix("#[cfg(verus_only)]")
					.and_then(|s| s.strip_suffix("proof! {"))
					.is_some_and(|gap| !gap.is_empty() && gap.trim().is_empty())
				{
					self.error.get_or_insert_with(|| at(m.mac.span(), "write #[cfg(verus_only)] followed by proof! {"));
					return;
				}
				match syn::Block::parse_within.parse2(m.mac.tokens.clone()) {
					Ok(body) => {
						self.proof = true;
						for s in &body {
							self.visit_stmt(s);
						}
						self.proof = false;
					}
					Err(e) => {
						self.error.get_or_insert_with(|| parse_error(e));
					}
				}
			}
			_ => self.reject(stmt),
		}
	}

	fn visit_macro(&mut self, m: &'ast Macro) {
		if self.proof && (m.path.is_ident("seq") || m.path.is_ident("set")) {
			match Punctuated::<Expr, Token![,]>::parse_terminated.parse2(m.tokens.clone()) {
				Ok(args) => {
					for arg in &args {
						self.visit_expr(arg);
					}
				}
				Err(e) => {
					self.error.get_or_insert_with(|| parse_error(e));
				}
			}
		} else {
			self.reject(m);
		}
	}

	fn visit_signature_spec(&mut self, s: &'ast syn::SignatureSpec) {
		let syn::SignatureSpec {
			prover: None,
			atomic_spec: None,
			default_ensures: None,
			returns: None,
			invariants: None,
			unwind: None,
			with: None,
			requires: _,
			recommends: _,
			ensures: _,
			decreases: _,
		} = s
		else {
			self.reject(s);
			return;
		};
		visit::visit_signature_spec(self, s);
	}

	fn visit_type(&mut self, ty: &'ast Type) {
		match ty {
			Type::Path(p)
				if p.qself.is_none()
					&& p.path.segments.len() == 1
					&& (TYPES.contains(&p.path.segments[0].ident.to_string().as_str())
						|| self.reviewed && p.path.segments[0].ident == "ReviewedIds") =>
			{
				self.descend(ty, visit::visit_type)
			}
			Type::Reference(_) | Type::Tuple(_) | Type::Paren(_) | Type::Infer(_) => {
				self.descend(ty, visit::visit_type)
			}
			_ => self.reject(ty),
		}
	}

	fn visit_pat(&mut self, pat: &'ast Pat) {
		match pat {
			Pat::Ident(_)
			| Pat::Lit(_)
			| Pat::Or(_)
			| Pat::Paren(_)
			| Pat::Path(_)
			| Pat::Reference(_)
			| Pat::Rest(_)
			| Pat::Struct(_)
			| Pat::Tuple(_)
			| Pat::TupleStruct(_)
			| Pat::Type(_)
			| Pat::Wild(_) => self.descend(pat, visit::visit_pat),
			_ => self.reject(pat),
		}
	}

	fn visit_path(&mut self, path: &'ast syn::Path) {
		if path.segments.len() == 2 && path.segments[0].ident == "Phase" {
			let id = &path.segments[1].ident;
			self.phases.push((id.to_string(), id.span().start()));
		}
		let simple = match path.segments.len() {
			1 => true,
			2 => member(&path.segments[0].ident.to_string(), &path.segments[1].ident.to_string()),
			_ => false,
		};
		if path.leading_colon.is_none() && simple {
			visit::visit_path(self, path);
		} else {
			self.reject(path);
		}
	}

	fn visit_lit(&mut self, lit: &'ast Lit) {
		if !matches!(lit, Lit::Int(_) | Lit::Bool(_)) {
			self.reject(lit);
		}
	}

	fn visit_expr(&mut self, e: &'ast Expr) {
		// Verus lowers each flat list to a chain of binary operators.
		let extra = match e {
			Expr::BigAnd(list) => list.exprs.get(limits::CLAUSES).map(|c| c.tok.span()),
			Expr::BigOr(list) => list.exprs.get(limits::CLAUSES).map(|c| c.tok.span()),
			_ => None,
		};
		if let Some(span) = extra {
			self.error.get_or_insert_with(|| at(span, "use at most 256 clauses in one &&& or ||| list"));
			return;
		}
		match e {
			Expr::Call(c) => match &*c.func {
				Expr::Path(p) if p.qself.is_none() => {
					if p.path.segments.len() == 1 {
						let id = &p.path.segments[0].ident;
						let name = id.to_string();
						if !(library_call(&name) || self.reviewed && reviewed_call(&name)) {
							self.calls.push((name, id.span()));
						}
					}
				}
				Expr::Paren(p) if self.proof && matches!(*p.expr, Expr::Field(_)) => (),
				_ => self.reject(&*c.func),
			},
			Expr::MethodCall(m) if METHODS.contains(&m.method.to_string().as_str()) => (),
			Expr::Assign(_)
			| Expr::Binary(_)
			| Expr::Cast(_)
			| Expr::Field(_)
			| Expr::If(_)
			| Expr::Index(_)
			| Expr::Let(_)
			| Expr::Lit(_)
			| Expr::Match(_)
			| Expr::Paren(_)
			| Expr::Path(_)
			| Expr::Reference(_)
			| Expr::Return(_)
			| Expr::Struct(_)
			| Expr::Tuple(_)
			| Expr::Unary(_) => (),
			Expr::Block(b) if b.label.is_none() => (),
			Expr::Assert(a) if self.proof && a.prover.is_none() => (),
			Expr::AssertForall(_)
			| Expr::BigAnd(_)
			| Expr::BigOr(_)
			| Expr::Closure(_)
			| Expr::GetField(_)
			| Expr::Is(_)
			| Expr::Matches(_)
			| Expr::RevealHide(_)
			| Expr::View(_)
			| Expr::Macro(_)
				if self.proof => {}
			_ => self.reject(e),
		}
		self.descend(e, visit::visit_expr);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn deep_tree_is_checked_and_dropped_on_the_parser_stack() {
		// Exercise the fallback independently of the early token check.
		let mut text = String::from("#[cfg_attr(verus_only, verus_spec(ensures true))]\nfn f() {\n    ");
		let end = "true; }";
		text.push_str(&"return ".repeat((MAX_RUST - text.len() - end.len()) / 7));
		text.push_str(end);
		text.push_str(&" ".repeat(MAX_RUST - text.len()));
		let result = on_parser_stack(|| parse_file(text.parse().unwrap(), false));
		let Err(crate::BuildError::Refused(p)) = result else { panic!("expected a nesting problem") };
		assert_eq!((p.file.as_str(), p.line), (PROGRAM, 3), "{p:?}");
		assert!(p.column > 5 && p.text.contains("split"), "{p:?}");
	}

	fn refused(text: &str, line: u32, column: u32) {
		let Err(crate::BuildError::Refused(p)) = parse(text) else { panic!("expected a syntax problem") };
		assert_eq!((p.file.as_str(), p.line, p.column), (PROGRAM, line, column), "{p:?}");
	}

	macro_rules! refusal {
		($name:ident, $source:expr) => {
			#[test]
			fn $name() {
				refused(concat!("// contract\n  ", $source), 2, 3);
			}
		};
	}

	refusal!(dependency, "extern crate other;");
	refusal!(foreign_block, "extern \"C\" { fn f(); }");
	refusal!(foreign_fn, "extern \"C\" fn f() {}");
	refusal!(unsafe_fn, "unsafe fn f() {}");
	refusal!(outside_module, "mod other;");
	refusal!(outside_import, "use std::fs::*;");
	refusal!(attribute, "#[path=\"file.rs\"] mod other;");
	refusal!(macro_definition, "macro_rules! a { () => {} }");
	refusal!(include, "include!(\"elsewhere.rs\");");
	refusal!(unknown_item, "struct Other;");
	refusal!(unmarked_fn, "fn f() {}");
	refusal!(wrong_config, "#[cfg(any())] fn f() {}");
	refusal!(unapproved_verifier_attribute, "#[cfg_attr(verus_only, verifier::external)] fn f() {}");

	macro_rules! in_body {
		($name:ident, $source:expr) => {
			#[test]
			fn $name() {
				refused(
					concat!("#[cfg_attr(verus_only, verus_spec(ensures true))]\nfn f() {\n    ", $source, "\n}"),
					3,
					5,
				);
			}
		};
	}

	in_body!(unsafe_body, "unsafe {}");
	in_body!(nested_module, "mod other;");
	in_body!(nested_attribute, "#[cfg(verus_only)] let a = 1;");
	in_body!(outside_call, "std::process::exit(0);");
	in_body!(unknown_call, "arbitrary();");
	in_body!(unknown_generic_call, "arbitrary::<u32>();");
	in_body!(unknown_associated_call, "Vec::unrecognized();");
	in_body!(unknown_method, "a.unrecognized();");
	in_body!(raw_pointer, "&raw const x;");
	in_body!(unchecked_proof, "proof! { assume(false); }");
	in_body!(invoke_macro, "print!(\"hello\");");
	in_body!(include_bytes, "include_bytes!(\"other.rs\");");
	in_body!(unknown_expression, "async {}");

	#[test]
	fn refused_patterns() {
		for pat in ["1..=4", "[x]", "const { 1 }", "m!()"] {
			refused(
				&format!("#[cfg_attr(verus_only, verus_spec(ensures true))]\nfn f() {{\n    let {pat} = x;\n}}"),
				3,
				9,
			);
		}
	}

	#[test]
	fn every_public_kit_definition_is_reserved() {
		fn check(file: syn::File, reviewed: bool) {
			for item in file.items {
				let (vis, id) = match item {
					Item::Macro(m) if m.mac.path.is_ident("verus") => {
						check(syn::parse2(m.mac.tokens).unwrap(), reviewed);
						continue;
					}
					Item::Fn(f) => (f.vis, f.sig.ident),
					Item::Const(c) => (c.vis, c.ident),
					Item::Enum(e) => (e.vis, e.ident),
					Item::Struct(s) => (s.vis, s.ident),
					Item::Use(_) => continue,
					_ => panic!("check the kit item {}", form(&item)),
				};
				if matches!(vis, syn::Visibility::Public(_)) {
					assert!(author_name(&id, reviewed).is_err(), "unreserved name {id}");
				}
			}
		}
		for text in [crate::KIT, crate::STATE, crate::TRACE, crate::WIRE, crate::VALIDATE] {
			check(syn::parse_str(text).unwrap(), false);
		}
		check(syn::parse_str(crate::REVIEWED).unwrap(), true);
	}

	#[test]
	fn checks_proof_tokens() {
		refused("#[cfg(verus_only)]\nverus! {\n proof fn f() {\n  assume(false);\n }\n}", 4, 3);
		refused("#[cfg_attr(verus_only, verus_spec(ensures\n  include!(\"other.rs\")\n))]\nfn f() {}", 2, 3);
		refused("#[cfg(verus_only)]\nverus! {\n  fn f() {}\n}", 3, 3);
	}
}
