#!/bin/sh
# Every check of the Rust code. CI runs the parts at the same time, each on a machine of its own:
#   check.sh lint            format, clippy and the generated files in spec/
#   check.sh units           tests inside the crates and in their documentation
#   check.sh suites 0 3      the first of three shares of the test suites in crates/*/tests
# Without a part, all of them run here. --write formats and regenerates spec/ first.
set -eu
cd "$(dirname "$0")/.."

lint() {
	cargo fmt --all --check
	cargo clippy -q --workspace --all-targets --all-features --locked -- -D warnings
	cargo run -q --locked -p guild-contract --features spec --bin spec -- --check
}

units() {
	cargo test -q --workspace --all-features --locked --lib --bins
	cargo test -q --workspace --all-features --locked --doc
}

# suites <share> <of>
suites() {
	names=$(scripts/share.sh "$1" "$2")
	[ -n "$names" ] || { echo "there is no share $1 of $2" >&2; exit 2; }
	scripts/dev-tls.sh
	docker compose up -d --wait
	# Some suites start the programs of the workspace.
	cargo build -q --workspace --all-features --locked --bins
	built=$(cargo test --workspace --all-features --locked --no-run $(printf -- '--test %s ' $names) 2>&1) ||
		{ echo "$built" >&2; exit 1; }
	built=$(echo "$built" | sed -n 's|^ *Executable tests/\(.*\)\.rs (\(.*\))$|\1 \2|p')
	# The longest ones first, so that none of them is left over at the end.
	built=$(for name in $names; do echo "$built" | grep "^$name "; done)
	[ "$(echo "$built" | wc -l)" -eq "$(echo "$names" | wc -l)" ] || { echo "not every suite was built" >&2; exit 1; }
	# They wait more than they compute, so two run at a time. Each prints its output when it is done.
	echo "$built" | xargs -P 2 -n 2 scripts/suite.sh
}

if [ "${1:-}" = "--write" ]; then
	cargo fmt --all
	cargo run -q -p guild-contract --features spec --bin spec
	shift
fi
case ${1:-all} in
lint) lint ;;
units) units ;;
suites) suites "${2:-0}" "${3:-1}" ;;
all)
	lint
	suites 0 1
	units
	cargo test -q --locked -p program-engine --features code
	;;
*) echo "there is no part \"$1\"" >&2; exit 2 ;;
esac
echo "all checks passed"
