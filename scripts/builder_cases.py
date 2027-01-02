"""Full builds from changed versions of Write a text."""

CHANGES = [
    ("pub fn start", "#[cfg(not(verus_only))]\npub fn start"),
    ("let z = s.rounds;", "#[cfg(not(verus_only))] let z = s.rounds;"),
    ("Phase::Deciding(q) =>", "#[cfg(not(verus_only))] Phase::Deciding(q) =>"),
    ("let z =", "let flag = cfg!(verus_only); let z ="),
    ("pub fn start", '#[cfg(target_arch = "wasm32")]\npub fn start'),
    ("pub fn start", "#[cfg(debug_assertions)]\npub fn start"),
    ("pub fn start", "#[cfg(verus_keep_ghost)]\npub fn start"),
    ("pub fn start", "#[r#cfg(verus_only)]\npub fn start"),
    ("use crate::kit", "macro_rules! empty { () => {} }\nuse crate::kit"),
    ("let z =", 'include!("extra.rs"); let z ='),
    ("let z =", 'let text = include_str!("extra"); let z ='),
    ("use crate::kit", '#[path="extra.rs"] mod extra;\nuse crate::kit'),
    ("pub fn start", "pub unsafe fn start"),
    ("use crate::kit", "static N: u32 = 1;\nuse crate::kit"),
    ("use crate::kit", "impl Drop for State { fn drop(&mut self) {} }\nuse crate::kit"),
    ("proof fn serial", "axiom fn serial"),
    ("pub open spec fn writing", "pub uninterp spec fn writing"),
    ("let z =", "unimplemented!(); let z ="),
    ("proof fn serial", "#[verifier::spinoff_prover]\nproof fn serial"),
    ("proof fn serial", "#[verifier::external_body]\nproof fn serial"),
    ("proof fn serial", "#[verifier::external]\nproof fn serial"),
    ("proof fn serial", "#[verifier::rlimit(0)]\nproof fn serial"),
    ("proof fn serial", "#[verifier::verify(false)]\nproof fn serial"),
    ("proof fn serial", "#[verifier::broadcast_forall]\nproof fn serial"),
    ("if i > 0 {", "assume(false); if i > 0 {"),
    ("if i > 0 {", "admit(); if i > 0 {"),
    ("if i > 0 {", "assert(false) by(bit_vector); if i > 0 {"),
    ("if i > 0 {", "assert(false) by(nonlinear_arith); if i > 0 {"),
    ("if i > 0 {", "todo!(); if i > 0 {"),
    ("let z =", "let x = 1.5; let z ="),
    ("let z =", "let x: f64 = 1; let z ="),
    ("pub fn start", "#[cfg_attr(verus_only, verifier::external)]\npub fn start"),
    ("pub fn start", "#[allow(unsafe_code)]\npub fn start"),
    ("if i > 0 {", "assert(false); if i > 0 {"),
    ("rounds(2)", "rounds(1)"),
    ("step: Step(1)", "step: Step(2)"),
    ("role: Role(1)", "role: Role(2)"),
    ("issue(Phase::Building", "issue(Phase::Stopped"),
    ("outcome: Outcome::Done", "outcome: Outcome::Stopped"),
    ("if opens(x) {", "if !opens(x) {"),
]


def costly(source, memory, on_path):
    width = 40 if memory else 1
    depth = 16 if memory else 24
    types = ", ".join(["u64"] * width)
    values = ", ".join(["0u64"] * width)
    helper = f"""
#[cfg_attr(verus_only, verus_spec(ensures true, decreases n,))]
fn expand(n: u32, mut v: Vec<({types})>) -> Vec<({types})> {{
    if n == 0 {{
        v.push(({values}));
        v
    }} else {{
        let first = expand(n - 1, v);
        expand(n - 1, first)
    }}
}}
"""
    branch = f"if e.issued == {1 if on_path else 500} {{ let _v = expand({depth}, Vec::new()); }}"
    return source.replace("let z = s.rounds;", branch + "\n    let z = s.rounds;") + helper
