#!/usr/bin/env bash
# scripts/release-preflight.sh
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Runs every automatable LocAIlity release gate in one deterministic pass
# (zero Python). Use before opening or updating a PR or tagging a release.

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

BASE_REF=""
WITH_PLAYWRIGHT=0
SKIP_PLAYWRIGHT=0
SKIP_CARGO_TEST=0
SKIP_RELEASE_BUILD=0

usage() {
  cat <<'EOF'
Usage: scripts/release-preflight.sh [options]

Options:
  --base <ref>           Compare version bump, interface freeze, and dashboard
                         diff against git ref (e.g. origin/main)
  --with-playwright      Force running scripts/run-dashboard-playwright.sh
  --skip-playwright      Disable automatic Playwright run even if dashboard/ changed
  --skip-cargo-test      Skip cargo test (dev-only; does not stamp preflight receipt)
  --skip-release-build   Skip cargo build --release --locked (dev-only; does not
                         stamp preflight receipt)
  -h, --help             Show this help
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
    --skip-playwright)
      SKIP_PLAYWRIGHT=1
      shift
      ;;
    --skip-cargo-test)
      SKIP_CARGO_TEST=1
      shift
      ;;
    --skip-release-build)
      SKIP_RELEASE_BUILD=1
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

TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/gateway/target}"

# Drain active local inference and unload idle local-host models when run directly
# outside 'llm-use run', freeing RAM/VRAM/CPU before Cargo and Vite compile.
if [ "${LOCAILITY_IN_RUN:-0}" != "1" ]; then
  export LOCAILITY_IN_RUN=1
  if command -v locaility >/dev/null 2>&1; then
    locaility hook drain-local >/dev/null 2>&1 || true
  elif [ -x "$TARGET_DIR/release/locaility-gateway" ]; then
    "$TARGET_DIR/release/locaility-gateway" hook drain-local >/dev/null 2>&1 || true
  fi
fi

# Auto-enable Playwright when dashboard/ changed against --base or in working tree.
if [ "$WITH_PLAYWRIGHT" -eq 0 ] && [ "$SKIP_PLAYWRIGHT" -eq 0 ]; then
  DASH_DIRTY=0
  if [ -n "$BASE_REF" ] && git rev-parse --verify "$BASE_REF" >/dev/null 2>&1; then
    if ! git diff --quiet "$BASE_REF"...HEAD -- dashboard/ 2>/dev/null; then
      DASH_DIRTY=1
    fi
  fi
  if [ -n "$(git status --porcelain -- dashboard/ 2>/dev/null || true)" ]; then
    DASH_DIRTY=1
  fi
  if [ "$DASH_DIRTY" -eq 1 ]; then
    WITH_PLAYWRIGHT=1
  fi
fi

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
node ./scripts/gen-third-party-notices.mjs --check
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

if [ "$SKIP_RELEASE_BUILD" -eq 0 ]; then
  step "Rust release compile check (CI parity)"
  LOCAILITY_SKIP_DASHBOARD_BUILD=1 cargo build --manifest-path gateway/Cargo.toml --release --locked
fi

if [ "$SKIP_CARGO_TEST" -eq 0 ]; then
  step "Full Rust unit, integration, and chaos test suite"
  LOCAILITY_SKIP_DASHBOARD_BUILD=1 cargo test --manifest-path gateway/Cargo.toml --locked
fi

if [ "$WITH_PLAYWRIGHT" -eq 1 ]; then
  step "Dashboard Playwright verification"
  PW_BIN="$TARGET_DIR/release/locaility-gateway"
  if [ "$SKIP_RELEASE_BUILD" -ne 0 ] || [ ! -x "$PW_BIN" ]; then
    LOCAILITY_SKIP_DASHBOARD_BUILD=1 cargo build --manifest-path gateway/Cargo.toml --locked
    PW_BIN="$TARGET_DIR/debug/locaility-gateway"
  fi
  ./scripts/run-dashboard-playwright.sh --bin "$PW_BIN"
fi

if [ "$SKIP_CARGO_TEST" -eq 0 ] && [ "$SKIP_RELEASE_BUILD" -eq 0 ]; then
  REC_BIN="$TARGET_DIR/release/locaility-gateway"
  if [ -x "$REC_BIN" ]; then
    "$REC_BIN" hook record-verify --tier full-preflight --project "$ROOT" >/dev/null 2>&1 || true
  fi
fi

printf '\nrelease-preflight: ALL GATES PASSED (version %s)\n' "$(tr -d '[:space:]' < VERSION)"
