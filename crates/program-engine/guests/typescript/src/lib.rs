//! One instance per source. The host writes UTF-8 to buffer() and calls strip.
use std::sync::Mutex;
use swc_next_allocator::Allocator;
use swc_next_ecma_ast::NodeKind;
use swc_next_ecma_parser::{CommentMode, NoTokenParserConfig, Options, Parser};
use swc_next_type_strip::{Lang, SourceType, strip_types};

static SOURCE: Mutex<[u8; 32768]> = Mutex::new([0; 32768]);

#[unsafe(no_mangle)]
pub extern "C" fn buffer() -> u32 {
	SOURCE.lock().unwrap().as_mut_ptr() as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn strip(len: usize) -> i32 {
	let mut bytes = SOURCE.lock().unwrap();
	// Parse in an async body so both top-level await and return are valid.
	// The wrapper is never executed and does not count toward user offsets.
	const PREFIX: &str = "async function body(){\n";
	const SUFFIX: &str = "\n}";
	let diagnostic = |bytes: &mut [u8], start: u32, message: &str| {
		let count = message.len().min(500);
		let offset = (start as usize).saturating_sub(PREFIX.len()).min(len) as u32;
		bytes[..4].copy_from_slice(&offset.to_le_bytes());
		bytes[4..4 + count].copy_from_slice(&message.as_bytes()[..count]);
		-(count as i32) - 2
	};
	let body = std::str::from_utf8(&bytes[..len]).unwrap();
	let source = format!("{PREFIX}{body}{SUFFIX}");
	let allocator = Allocator::default();
	let options = Options {
		source_type: SourceType::Unambiguous,
		lang: Lang::Ts,
		preserve_parens: true,
		comments: CommentMode::None,
		..Options::default()
	};
	let parsed = Parser::init(&allocator, &source, options, NoTokenParserConfig).parse();
	if let Some(error) = parsed.diagnostics.first() {
		return diagnostic(&mut *bytes, error.span.start, &error.message);
	}
	// SAFETY: the IDs and spans come from the same immutable parse.
	let ast = unsafe { parsed.ast.ast() };
	if let Some((id, _)) = ast
		.node_kinds()
		.iter_enumerated()
		.find(|(_, k)| matches!(k, NodeKind::ImportDeclaration | NodeKind::ImportExpression | NodeKind::TsImportType))
	{
		return diagnostic(&mut *bytes, ast.span(id).start, "Imports are disabled");
	}
	let result = strip_types(&parsed.ast);
	if let Some(error) = result.unsupported_syntax {
		return diagnostic(&mut *bytes, error.span.start, error.kind.message());
	}
	let Some(code) = result.code.strip_prefix(PREFIX).and_then(|c| c.strip_suffix(SUFFIX)) else {
		return diagnostic(&mut *bytes, 0, "Invalid function body");
	};
	let len = code.len();
	bytes[..len].copy_from_slice(code.as_bytes());
	len as i32
}
