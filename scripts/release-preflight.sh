#!/usr/bin/env bash
# scripts/release-preflight.sh
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Runs every automatable LocAIlity release gate in one deterministic pass
# (zero Python). Use before opening a release PR or tagging a 1.x release.

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

BASE_REF=""
WITH_PLAYWRIGHT=0
SKIP_CARGO_TEST=0

usage() {
  cat <<'EOF'
Usage: scripts/release-preflight.sh [options]

Options:
  --base <ref>         Compare version bump and interface freeze against git ref
                       (e.g. origin/main)
  --with-playwright    Also run scripts/run-dashboard-playwright.sh after tests
  --skip-cargo-test    Skip cargo test (still runs fmt, clippy, cargo-deny, and
                       all policy checks)
  -h, --help           Show this help
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --base)
      BASE_REF="${2:-}"
      shift 2
      ;;
    --with-playwright)
      WITH_PLAYWRIGHT=1
      shift
      ;;
    --skip-cargo-test)
      SKIP_CARGO_TEST=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "release-preflight: unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

step() {
  printf '\n==> %s\n' "$1"
}

step "Version alignment check"
./scripts/bump-version --check
if [ -n "$BASE_REF" ]; then
  ./scripts/check-version "$BASE_REF"
fi

step "Code size, zero-Python, and scrub checks"
./scripts/check-file-size.sh --strict-baseline
./scripts/check-no-python.sh
./scripts/scrub-check.sh

step "Interface freeze, docs sync, Homebrew self-test, and wiki validation"
if [ -n "$BASE_REF" ]; then
  ./scripts/check-interface-freeze.sh --base "$BASE_REF"
else
  ./scripts/check-interface-freeze.sh
fi
./scripts/check-docs-sync.sh
./scripts/render-homebrew-formula.sh --check
./scripts/sync-wiki.sh --dry-run

step "Dashboard unit tests, typecheck, and static bundle build"
if [ ! -d "$ROOT/dashboard/node_modules" ]; then
  npm --prefix "$ROOT/dashboard" ci --no-audit --no-fund
fi
node --test "$ROOT"/dashboard/tests/*.test.mjs
npm --prefix "$ROOT/dashboard" run check
npm --prefix "$ROOT/dashboard" run build

step "Rust format and clippy"
cargo fmt --manifest-path gateway/Cargo.toml --check
LOCAILITY_SKIP_DASHBOARD_BUILD=1 cargo clippy --manifest-path gateway/Cargo.toml --locked --all-targets -- -D warnings

step "Supply-chain audit (cargo-deny)"
if command -v cargo-deny >/dev/null 2>&1; then
  cargo-deny --manifest-path gateway/Cargo.toml --locked check advisories licenses sources
else
  echo "release-preflight: ERROR: cargo-deny not installed (install via: cargo install --locked cargo-deny)" >&2
  exit 1
fi

if [ "$SKIP_CARGO_TEST" -eq 0 ]; then
  step "Full Rust unit, integration, and chaos test suite"
  LOCAILITY_SKIP_DASHBOARD_BUILD=1 cargo test --manifest-path gateway/Cargo.toml --locked
fi

if [ "$WITH_PLAYWRIGHT" -eq 1 ]; then
  step "Dashboard Playwright verification"
  LOCAILITY_SKIP_DASHBOARD_BUILD=1 cargo build --manifest-path gateway/Cargo.toml --locked
  ./scripts/run-dashboard-playwright.sh --bin "$ROOT/gateway/target/debug/locaility-gateway"
fi

printf '\nrelease-preflight: ALL GATES PASSED (version %s)\n' "$(tr -d '[:space:]' < VERSION)"
