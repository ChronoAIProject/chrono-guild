//! Keep both the author parsers and the downstream tools within their nesting limits.
use std::sync::LazyLock;

use guild_contract::contracts::{Outline, Problem};
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use regex::Regex;

use crate::{Result, problem, source::OUTLINE, syntax::at};

const DEPTH: usize = 64;
const CHAIN: usize = 160;

// Only the decision options are substituted into a library sentence.
pub fn label(text: &str) -> bool {
	static SPECIAL: LazyLock<Regex> = LazyLock::new(|| {
		Regex::new(concat!(
			r"[\p{Quotation_Mark}\p{Pi}\p{Pf}\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}",
			r"\x60ʹʺʼˮ՚ߴߵ′-‷⁗❛-❠❮❯⹂\u{2800}\u{1f676}-\u{1f678}]",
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
		if rows > 256 {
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

// proc_macro2 groups delimiters iteratively and handles comments and literals.
// Count tokens along a path through each expression, including both sides of
// nested groups. A wide list of match arms need not be a deep expression.
pub fn rust(tokens: TokenStream, depth: usize) -> Result<usize> {
	let mut longest = 0;
	let mut width = 0;
	let mut child = 0;
	let mut angles = 0usize;
	let mut bars = false;
	let mut tokens = tokens.into_iter().peekable();
	while let Some(token) = tokens.next() {
		match &token {
			TokenTree::Group(group) => {
				if depth == DEPTH {
					return Err(at(group.span_open(), "use at most 64 levels of brackets"));
				}
				// Parsing a block also descends through the statement parser.
				// Charge the extra frames only along the path inside that block.
				let extra = if group.delimiter() == Delimiter::Brace { 4 } else { 0 };
				child = child.max(extra + rust(group.stream(), depth + 1)?);
			}
			TokenTree::Punct(p) => match p.as_char() {
				'<' => angles += 1,
				'>' => angles = angles.saturating_sub(1),
				'|' => bars = !bars,
				';' | ',' if p.as_char() == ';' || (angles == 0 && !bars) => {
					width = 0;
					child = 0;
					angles = 0;
					bars = false;
					continue;
				}
				_ => (),
			},
			TokenTree::Ident(id) if id == "fn" && matches!(tokens.peek(), Some(TokenTree::Ident(_))) => {
				width = 0;
				child = 0;
			}
			_ => (),
		}
		width += 1;
		longest = longest.max(width + child);
		if longest > CHAIN {
			return Err(at(token.span(), "split this expression into shorter statements or match arms"));
		}
	}
	Ok(longest)
}
