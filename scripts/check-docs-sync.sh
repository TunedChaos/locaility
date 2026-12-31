#!/usr/bin/env bash
# scripts/check-docs-sync.sh
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Fail-closed documentation and contract-parity validator (zero Python).
# Checks:
#   1. Relative markdown links resolve to existing files or directories.
#   2. Zero em-dashes or en-dashes across docs, rules, scripts, and source/tests.
#   3. Removed-era references absent from all markdown docs.
#   4. Exact contract parity against docs/interface-contract.json for /admin/*
#      endpoints, MCP tools, CLI binaries/subcommands, and SQLite tables.

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

CONTRACT="docs/interface-contract.json"
if ! command -v jq >/dev/null 2>&1; then
  echo "check-docs-sync: jq is required" >&2
  exit 2
fi
if [ ! -f "$CONTRACT" ]; then
  echo "check-docs-sync: missing $CONTRACT" >&2
  exit 1
fi
jq empty "$CONTRACT"

FAIL=0
fail() {
  echo "check-docs-sync: ERROR: $*" >&2
  FAIL=1
}

# 1. Verify relative markdown links resolve to existing files or directories.
check_markdown_links() {
  local doc="$1"
  local doc_dir
  doc_dir="$(dirname "$doc")"
  local raw target clean resolved

  # Strip fenced code blocks, then extract inline markdown links ](target).
  while IFS= read -r raw; do
    [ -z "$raw" ] && continue
    # Drop optional markdown title after whitespace (e.g. "path.md \"title\"").
    target="${raw%% *}"
    target="${target#<}"
    target="${target%>}"
    case "$target" in
      ""|\#*|http://*|https://*|mailto:*|file://*) continue ;;
      *"<"*|*">"*) continue ;;
    esac
    clean="${target%%\#*}"
    clean="${clean%%\?*}"
    [ -z "$clean" ] && continue
    if [[ "$clean" == /* ]]; then
      resolved="${ROOT}${clean}"
    else
      resolved="${doc_dir}/${clean}"
    fi
    if [ ! -e "$resolved" ]; then
      fail "broken relative link in $doc: $target (resolved: $resolved)"
    fi
  done < <(
    awk '
      /^[[:space:]]*```/ { fence = !fence; next }
      !fence {
        line = $0
        while (match(line, /\]\([^)]+\)/)) {
          seg = substr(line, RSTART + 2, RLENGTH - 3)
          print seg
          line = substr(line, RSTART + RLENGTH)
        }
      }
    ' "$doc"
  )
}

LINK_DOCS=(
  README.md INSTALL.md CONTRIBUTING.md COMMERCIAL-LICENSE.md TRADEMARK.md
  ATTRIBUTIONS.md DISCLAIMER.md THIRD_PARTY_NOTICES.md gateway/README.md
)
[ -f STABILITY.md ] && LINK_DOCS+=(STABILITY.md)
for f in profiles/*.md docs/*.md; do
  [ -f "$f" ] && LINK_DOCS+=("$f")
done
if [ -d docs/benchmarks ]; then
  for f in docs/benchmarks/*.md; do
    [ -f "$f" ] && LINK_DOCS+=("$f")
  done
fi

for doc in "${LINK_DOCS[@]}"; do
  [ -f "$doc" ] && check_markdown_links "$doc"
done

# 2. Verify zero em-dashes (U+2014) and zero en-dashes (U+2013) across repo text.
EM_DASH="$(printf '\342\200\224')"
EN_DASH="$(printf '\342\200\223')"
DASH_HITS="$(git grep --untracked -nI -E "${EM_DASH}|${EN_DASH}" -- \
  README.md INSTALL.md CONTRIBUTING.md COMMERCIAL-LICENSE.md TRADEMARK.md \
  ATTRIBUTIONS.md DISCLAIMER.md THIRD_PARTY_NOTICES.md NOTICE gateway/README.md \
  docs/ profiles/ rules/ scripts/ dashboard/src/ dashboard/tests/ gateway/src/ gateway/tests/ tests/ \
  ':!scripts/scrub-check.sh' ':!scripts/check-docs-sync.sh' ':!scripts/gen-third-party-notices.mjs' 2>/dev/null || true)"
if [ -n "$DASH_HITS" ]; then
  fail "em-dash or en-dash found:"
  printf '%s\n' "$DASH_HITS" >&2
fi

# 3. Removed-era blocklist across all markdown docs.
MD_FILES=(
  README.md INSTALL.md CONTRIBUTING.md COMMERCIAL-LICENSE.md TRADEMARK.md
  ATTRIBUTIONS.md DISCLAIMER.md THIRD_PARTY_NOTICES.md gateway/README.md
)
[ -f STABILITY.md ] && MD_FILES+=(STABILITY.md)
while IFS= read -r f; do
  MD_FILES+=("$f")
done < <(find docs profiles -type f -name '*.md' | sort)

for pat in 'src/locaility/' 'python3 -m unittest' 'never ships compiled'; do
  HITS="$(grep -nF "$pat" "${MD_FILES[@]}" 2>/dev/null || true)"
  if [ -n "$HITS" ]; then
    fail "removed-era string '$pat' found in markdown docs:"
    printf '%s\n' "$HITS" >&2
  fi
done

# 4. Exact contract parity against docs/interface-contract.json.
require_literal() {
  local file="$1"
  local needle="$2"
  local label="$3"
  if ! grep -qF "$needle" "$file"; then
    fail "$label missing '$needle' in $file"
  fi
}

# 4a. Every /admin/* endpoint in docs/gateway-spec.md and docs/wiki/CLI-and-MCP-Reference.md.
while IFS= read -r ep; do
  require_literal "docs/gateway-spec.md" "$ep" "admin endpoint"
  require_literal "docs/wiki/CLI-and-MCP-Reference.md" "$ep" "admin endpoint"
done < <(jq -r '.admin_api.endpoints[].path' "$CONTRACT")

# 4b. Every MCP tool in INSTALL.md, gateway/README.md, docs/rules-guide.md, CLI-and-MCP-Reference.md.
while IFS= read -r tool; do
  require_literal "INSTALL.md" "$tool" "MCP tool"
  require_literal "gateway/README.md" "$tool" "MCP tool"
  require_literal "docs/rules-guide.md" "$tool" "MCP tool"
  require_literal "docs/wiki/CLI-and-MCP-Reference.md" "$tool" "MCP tool"
done < <(jq -r '.mcp.tools[]' "$CONTRACT")

# 4c. Every CLI binary in README.md, INSTALL.md, and docs/wiki/CLI-and-MCP-Reference.md.
while IFS= read -r bin; do
  require_literal "README.md" "$bin" "CLI binary"
  require_literal "INSTALL.md" "$bin" "CLI binary"
  require_literal "docs/wiki/CLI-and-MCP-Reference.md" "$bin" "CLI binary"
done < <(jq -r '.cli.binaries[]' "$CONTRACT")

# 4d. Every CLI subcommand in docs/wiki/CLI-and-MCP-Reference.md.
while IFS= read -r cmd; do
  require_literal "docs/wiki/CLI-and-MCP-Reference.md" "locaility $cmd" "locaility subcommand"
done < <(jq -r '.cli.locaility_commands[]' "$CONTRACT")

while IFS= read -r cmd; do
  require_literal "docs/wiki/CLI-and-MCP-Reference.md" "llm-use $cmd" "llm-use subcommand"
done < <(jq -r '.cli.llm_use_commands[]' "$CONTRACT")

while IFS= read -r cmd; do
  require_literal "docs/wiki/CLI-and-MCP-Reference.md" "llm-ask $cmd" "llm-ask subcommand"
done < <(jq -r '.cli.llm_ask_commands[]' "$CONTRACT")

while IFS= read -r cmd; do
  require_literal "docs/wiki/CLI-and-MCP-Reference.md" "llm-find $cmd" "llm-find subcommand"
done < <(jq -r '.cli.llm_find_commands[]' "$CONTRACT")

# 4e. Every frozen SQLite table in docs/gateway-spec.md, and zero phantom tables.
while IFS= read -r tbl; do
  require_literal "docs/gateway-spec.md" "$tbl" "locaility.db table"
done < <(jq -r '.databases["locaility.db"].tables | keys[]' "$CONTRACT")

while IFS= read -r tbl; do
  require_literal "docs/gateway-spec.md" "$tbl" "queue.db table"
done < <(jq -r '.databases["queue.db"].tables | keys[]' "$CONTRACT")

for phantom in queued_prompts queue_schema_version queue_schema_migrations model_capabilities energy_config; do
  for doc in docs/gateway-spec.md docs/wiki/Troubleshooting-and-FAQ.md; do
    if grep -qFw "$phantom" "$doc"; then
      fail "phantom SQLite table '$phantom' found in $doc"
    fi
  done
done

if [ "$FAIL" -ne 0 ]; then
  echo "check-docs-sync: FAILED" >&2
  exit 1
fi

echo "docs-sync: ok (${#LINK_DOCS[@]} link-checked docs, ${#MD_FILES[@]} markdown docs, contract parity clean)"
