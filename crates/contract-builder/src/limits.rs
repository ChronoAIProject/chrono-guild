//! Keep both the author parsers and the downstream tools within their nesting limits.
use std::sync::LazyLock;

use guild_contract::contracts::{Outline, Problem};
use proc_macro2::{Delimiter, Spacing, TokenStream, TokenTree};
use regex::Regex;

use crate::{Result, problem, source::OUTLINE, syntax::at};

const DEPTH: usize = 64;
pub(super) const CHAIN: usize = 160;
pub(super) const CLAUSES: usize = 256;
pub(super) const SPLIT: &str = "split this expression into shorter statements or match arms";

// Only the decision options are substituted into a library sentence.
pub fn label(text: &str) -> bool {
	static SPECIAL: LazyLock<Regex> = LazyLock::new(|| {
		Regex::new(concat!(
			r"[\p{Quotation_Mark}\p{Pi}\p{Pf}\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}",
			r"\x60ʹʺʼ˝ˮ՚״ߴߵ′-‷⁗❛-❠❮❯⹂\u{2800}\u{1f676}-\u{1f678}]",
		))
		.unwrap()
	});
	!text.is_empty()
		&& text.trim() == text
		&& SPECIAL.find_iter(text).all(|m| {
			matches!(m.as_str(), "'" | "’" | "ʼ" | "՚" | "ߴ" | "ߵ" | "＇")
				&& text[..m.start()].ends_with(char::is_alphanumeric)
				&& text[m.end()..].starts_with(char::is_alphanumeric)
		})
}

// The generator emits a match arm or a logical clause for each row.
// Nested lists contribute to the same expression across all their parents.
pub fn tables(o: &Outline, invalid: impl Fn(&str, &str) -> Problem) -> Result<()> {
	for (key, rows) in [
		("needs", o.needs.len()),
		("roles", o.roles.len()),
		("roles", o.roles.iter().map(|r| r.never.len()).sum()),
		("steps", o.steps.len()),
		("states", o.states.len()),
		("states", o.states.iter().map(|s| s.steps.len()).sum()),
		("states", o.states.iter().map(|s| s.next.len()).sum()),
	] {
		if rows > CLAUSES {
			return Err(invalid(key, "use at most 256 rows per generated table, counting nested lists together"));
		}
	}
	Ok(())
}

// Count only structural delimiters. The JSON parser diagnoses other syntax errors.
pub fn json(text: &str) -> Result<()> {
	let mut depth = 0usize;
	let mut string = false;
	let mut bytes = text.bytes().enumerate();
	while let Some((offset, byte)) = bytes.next() {
		match byte {
			b'\\' if string => {
				bytes.next();
			}
			b'"' => string = !string,
			b'[' | b'{' if !string => {
				if depth == DEPTH {
					let mut lines = text[..offset].split('\n');
					let column = lines.next_back().unwrap().chars().count() + 1;
					return Err(problem(OUTLINE, lines.count() + 1, column, "use at most 64 levels of brackets"));
				}
				depth += 1;
			}
			b']' | b'}' if !string => depth = depth.saturating_sub(1),
			_ => (),
		}
	}
	Ok(())
}

#[derive(Default)]
struct Chain {
	width: usize,
	child: usize,
	angles: usize,
	in_type: bool,
	bars: bool,
	after_operand: bool,
	// A pattern followed directly by &&& opens a new list inside the match.
	matches: bool,
	nested_lists: usize,
}

impl Chain {
	// Protect commas inside type arguments and closure parameters.
	// Return the number of extra punctuation tokens in this operator.
	fn punctuation(&mut self, c: char, rest: &[TokenTree], after_operand: bool, declaration: bool) -> usize {
		let next = |c: char| matches!(rest.first(), Some(TokenTree::Punct(q)) if q.as_char() == c);
		self.width += 1;
		match c {
			':' if next(':') => {
				self.in_type = matches!(rest.get(1), Some(TokenTree::Punct(q)) if q.as_char() == '<');
				return 1;
			}
			':' => self.in_type = declaration || self.bars,
			'-' if declaration && next('>') => {
				self.in_type = true;
				return 1;
			}
			// A qualified path can start with an angle bracket in operand position.
			'<' if self.in_type || self.angles > 0 || (!after_operand && !next('=')) => self.angles += 1,
			'>' => {
				self.angles = self.angles.saturating_sub(1);
				self.in_type = false;
			}
			'|' => {
				self.in_type = false;
				if after_operand && !self.bars && next('|') {
					return 1;
				}
				self.bars = !self.bars && !after_operand;
			}
			'&' if after_operand && next('&') => self.matches = false,
			'=' => {
				self.matches = false;
				self.in_type = false;
			}
			'.' => self.in_type = false,
			_ => (),
		}
		0
	}
}

// Only a list introduced by &&& or ||| has sibling clauses. Repeated
// references or empty closure arguments must still count towards the limit.
fn clause(tokens: &[TokenTree]) -> Option<char> {
	let [TokenTree::Punct(a), TokenTree::Punct(b), TokenTree::Punct(c), ..] = tokens else { return None };
	let op = a.as_char();
	(matches!(op, '&' | '|')
		&& op == b.as_char()
		&& op == c.as_char()
		&& a.spacing() == Spacing::Joint
		&& b.spacing() == Spacing::Joint
		&& c.spacing() == Spacing::Alone)
		.then_some(op)
}

// proc_macro2 groups delimiters iteratively and handles comments and literals.
// Charge operators, calls and blocks along a path. Names and literal operands
// add no recursion. Sibling expressions share only their enclosing path.
pub fn rust(tokens: TokenStream, depth: usize) -> Result<usize> {
	measure(tokens, depth, false)
}

fn measure(tokens: TokenStream, depth: usize, types: bool) -> Result<usize> {
	let mut longest = 0;
	let mut chain = Chain { in_type: types, ..Chain::default() };
	let tokens: Vec<_> = tokens.into_iter().collect();
	let mut start = 0;
	let mut i = 0;
	while let Some(token) = tokens.get(i) {
		let next = tokens.get(i + 1);
		let first = &tokens[start];
		let signature = matches!(first, TokenTree::Ident(id) if id == "fn");
		let after_operand = std::mem::take(&mut chain.after_operand);
		match token {
			TokenTree::Group(group) => {
				if depth == DEPTH {
					return Err(at(group.span_open(), "use at most 64 levels of brackets"));
				}
				let block = group.delimiter() == Delimiter::Brace;
				// Parsing a block also descends through the statement parser.
				let extra = if block { 4 } else { 0 };
				let type_list = group.delimiter() == Delimiter::Parenthesis
					&& ((signature && i == start + 2) || chain.in_type || chain.angles > 0);
				let child = extra + measure(group.stream(), depth + 1, type_list)?;
				if block && depth == 0 {
					// A function signature and its body are separate paths.
					chain = Chain::default();
				}
				chain.child = chain.child.max(child);
				chain.after_operand = true;
				chain.width += 1;

				// A block can end an item, statement or match arm without
				// a separator. An else branch still belongs to the same if.
				let arm = matches!(&tokens[..i], [.., TokenTree::Punct(a), TokenTree::Punct(b)]
					if a.as_char() == '=' && b.as_char() == '>' && a.spacing() == Spacing::Joint)
					&& !matches!(&tokens[..i], [.., TokenTree::Punct(p), _, _] if p.as_char() == '=');
				let statement = matches!(next, Some(TokenTree::Ident(id))
					if id == "if" || id == "let" || id == "match" || id == "assert");
				if block && (depth == 0 || arm || statement) {
					longest = longest.max(chain.width + chain.child);
					chain = Chain::default();
					start = i + 1;
				}
			}
			TokenTree::Punct(p) => {
				let c = p.as_char();
				if c == ';' || (c == ',' && chain.angles == 0 && !chain.bars) {
					chain = Chain { in_type: types, ..Chain::default() };
					start = i + 1;
				} else if (i == start || after_operand)
					&& clause(&tokens[i..]) == Some(c)
					&& clause(&tokens[start..]) == Some(c)
				{
					let nested_lists = chain.nested_lists + usize::from(chain.matches && c == '&');
					chain = Chain { width: 1 + nested_lists, nested_lists, ..Chain::default() };
					i += 2;
				} else {
					let declaration = types || signature || matches!(first, TokenTree::Ident(id) if id == "let");
					i += chain.punctuation(c, &tokens[i + 1..], after_operand, declaration);
				}
			}
			TokenTree::Ident(id) if id == "fn" && matches!(next, Some(TokenTree::Ident(_))) => {
				chain = Chain::default();
				start = i;
			}
			TokenTree::Ident(id)
				if id == "by"
					&& matches!(first, TokenTree::Ident(name) if name == "assert")
					&& matches!(next, Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace) =>
			{
				// The proof of an assertion is a sibling of its proposition.
				chain = Chain::default();
			}
			TokenTree::Ident(id) => match id.to_string().as_str() {
				"requires" | "ensures" | "decreases" | "recommends" if signature => {
					chain = Chain::default();
					start = i;
				}
				"as" => {
					chain.in_type = true;
					chain.width += 1;
				}
				"matches" => {
					chain.matches = true;
					chain.width += 1;
				}
				"if" | "else" | "match" | "let" | "return" | "break" | "yield" | "is" | "implies" | "assert"
				| "while" | "for" | "forall" | "exists" | "choose" | "move" => chain.width += 1,
				_ => {
					// Adjacent words can be nested prefix expressions, e.g. become.
					chain.width += usize::from(after_operand && matches!(&tokens[..i], [.., TokenTree::Ident(_)]));
					chain.after_operand = true;
				}
			},
			TokenTree::Literal(_) => chain.after_operand = true,
		}
		longest = longest.max(chain.width + chain.child);
		if longest > CHAIN {
			return Err(at(token.span(), SPLIT));
		}
		i += 1;
	}
	Ok(longest)
}
