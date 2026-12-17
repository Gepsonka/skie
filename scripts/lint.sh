#!/usr/bin/env bash
# Runs every linter CI runs (ci.yml and lint.yml). Tools that are not installed are skipped with a
# note, so the script works on a fresh machine; CI installs all of them.
#
#   ./scripts/lint.sh          check everything
#   ./scripts/lint.sh --fix    also apply formatters (cargo fmt, taplo, ruff format)
set -uo pipefail
cd "$(dirname "$0")/.."

fix=0
[[ "${1:-}" == "--fix" ]] && fix=1
failed=()

step() {
    local name="$1"
    shift
    echo "==> ${name}"
    if ! "$@"; then
        failed+=("${name}")
    fi
}

optional() {
    local tool="$1" name="$2"
    shift 2
    if command -v "${tool}" >/dev/null 2>&1; then
        step "${name}" "$@"
    else
        echo "==> ${name}: skipped (${tool} is not installed)"
    fi
}

if ((fix)); then
    cargo fmt --all
    command -v taplo >/dev/null 2>&1 && taplo fmt
    command -v ruff >/dev/null 2>&1 && ruff format
fi

step "rustfmt" cargo fmt --all --check
step "clippy" cargo clippy --workspace --all-targets --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" step "rustdoc" cargo doc --workspace --no-deps --document-private-items --locked
optional cargo-deny "cargo-deny" cargo deny check --hide-inclusion-graph
optional cargo-machete "cargo-machete" cargo machete --with-metadata
optional typos "typos" typos
optional taplo "taplo fmt" taplo fmt --check
optional taplo "taplo lint" taplo lint
optional actionlint "actionlint" actionlint
optional shellcheck "shellcheck" shellcheck -x packaging/lib.sh packaging/linux/*.sh packaging/macos/*.sh
optional ruff "ruff check" ruff check
optional ruff "ruff format" ruff format --check

if ((${#failed[@]})); then
    echo
    echo "FAILED: ${failed[*]}"
    exit 1
fi
echo
echo "all lints passed"
