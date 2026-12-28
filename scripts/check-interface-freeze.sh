#!/usr/bin/env bash
# scripts/check-interface-freeze.sh
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# CI guard for issue #13: verifies that frozen public interfaces in Rust source
# match docs/interface-contract.json, and when --base <REF> is supplied, checks
# that any breaking removal/rename bumps the corresponding contract version and
# updates docs/migrations.md.

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

BASE_REF=""
while [ $# -gt 0 ]; do
  case "$1" in
    --base)
      BASE_REF="${2:-}"
      shift 2
      ;;
    --help|-h)
      echo "usage: scripts/check-interface-freeze.sh [--base GIT_REF]"
      exit 0
      ;;
    *)
      echo "check-interface-freeze: unknown option: $1" >&2
      exit 2
      ;;
  esac
done

CONTRACT="docs/interface-contract.json"
if ! command -v jq >/dev/null 2>&1; then
  echo "check-interface-freeze: jq is required" >&2
  exit 2
fi
if [ ! -f "$CONTRACT" ]; then
  echo "check-interface-freeze: missing $CONTRACT" >&2
  exit 1
fi
jq empty "$CONTRACT"

FAIL=0
fail() {
  echo "check-interface-freeze: ERROR: $*" >&2
  FAIL=1
}

compare_sets() {
  local label="$1"
  local actual_file="$2"
  local expected_file="$3"
  if ! diff -u "$expected_file" "$actual_file" >/dev/null 2>&1; then
    echo "check-interface-freeze: DRIFT in $label (expected in $CONTRACT vs actual in source):" >&2
    diff -u "$expected_file" "$actual_file" >&2 || true
    FAIL=1
  fi
}

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# 1. Verify contract version constants in gateway/src/schema.rs match docs/interface-contract.json.
check_const() {
  local rust_name="$1"
  local jq_path="$2"
  local actual expected
  actual="$(sed -n "s/^pub const ${rust_name}:[^=]*= *\([0-9][0-9]*\);/\1/p" gateway/src/schema.rs | head -n 1)"
  expected="$(jq -r "$jq_path" "$CONTRACT")"
  if [ -z "$actual" ] || [ "$actual" != "$expected" ]; then
    fail "$rust_name in gateway/src/schema.rs ($actual) does not match $CONTRACT $jq_path ($expected)"
  fi
}

check_const CONFIG_SCHEMA_VERSION '.contract_versions.config_schema_version'
check_const USAGE_DB_SCHEMA_VERSION '.contract_versions.usage_db_schema_version'
check_const QUEUE_DB_SCHEMA_VERSION '.contract_versions.queue_db_schema_version'
check_const ADMIN_API_VERSION '.contract_versions.admin_api_version'
check_const CLI_CONTRACT_VERSION '.contract_versions.cli_contract_version'
check_const MCP_CONTRACT_VERSION '.contract_versions.mcp_contract_version'

# 2. Verify /admin/* routes in gateway/src/main.rs match docs/interface-contract.json.
grep -oE '"/admin[^"]*"' gateway/src/main.rs | tr -d '"' | sort -u > "$TMP/admin_actual.txt"
jq -r '.admin_api.endpoints[].path' "$CONTRACT" | sort -u > "$TMP/admin_expected.txt"
compare_sets "/admin/* routes" "$TMP/admin_actual.txt" "$TMP/admin_expected.txt"

# 3. Verify RawConfig fields in gateway/src/config.rs match docs/interface-contract.json.
awk '/^struct RawConfig \{/,/^\}/' gateway/src/config.rs \
  | sed -n 's/^[[:space:]]*\([a-z_][a-z0-9_]*\):.*/\1/p' \
  | sort -u > "$TMP/config_actual.txt"
jq -r '.config.raw_config_fields[]' "$CONTRACT" | sort -u > "$TMP/config_expected.txt"
compare_sets "RawConfig fields" "$TMP/config_actual.txt" "$TMP/config_expected.txt"

# 4. Verify locaility subcommands in gateway/src/cli_kit.rs match docs/interface-contract.json.
awk '/match argv\[0\]\.as_str\(\)/,/other =>/' gateway/src/cli_kit.rs \
  | grep -oE '"[a-z][a-z0-9-]*"' | tr -d '"' \
  | grep -vxE 'kit|installed|interfaces|message|version' \
  | cat <(echo "version") - | sort -u > "$TMP/kit_actual.txt"
jq -r '.cli.locaility_commands[]' "$CONTRACT" | sort -u > "$TMP/kit_expected.txt"
compare_sets "locaility CLI subcommands" "$TMP/kit_actual.txt" "$TMP/kit_expected.txt"

# 5. Verify llm-use COMMANDS in gateway/src/cli_use.rs match docs/interface-contract.json.
awk '/^const COMMANDS:/,/\];/' gateway/src/cli_use.rs \
  | grep -oE '"[a-z][a-z0-9-]*"' | tr -d '"' \
  | grep -vxE 'help' | sort -u > "$TMP/use_actual.txt"
jq -r '.cli.llm_use_commands[]' "$CONTRACT" | sort -u > "$TMP/use_expected.txt"
compare_sets "llm-use CLI subcommands" "$TMP/use_actual.txt" "$TMP/use_expected.txt"

# 6. Verify MCP tools in gateway/src/mcp/*.rs match docs/interface-contract.json.
grep -hoE '"name":[[:space:]]*"locaility_[a-z_]+"' gateway/src/mcp/tools.rs gateway/src/mcp/tools_plan.rs gateway/src/mcp/tools_profile.rs gateway/src/mcp/finder_tools.rs \
  | sed -E 's/.*"locaility_/locaility_/; s/"$//' \
  | sort -u > "$TMP/mcp_actual.txt"
jq -r '.mcp.tools[]' "$CONTRACT" | sort -u > "$TMP/mcp_expected.txt"
compare_sets "MCP tool catalog" "$TMP/mcp_actual.txt" "$TMP/mcp_expected.txt"

# 7. Intentionality and breaking-change versioning check against --base <REF>.
if [ -n "$BASE_REF" ] && git rev-parse --verify "${BASE_REF}:${CONTRACT}" >/dev/null 2>&1; then
  git show "${BASE_REF}:${CONTRACT}" > "$TMP/base_contract.json"
  MIG_CHANGED=0
  if ! git diff --quiet "$BASE_REF" -- docs/migrations.md 2>/dev/null; then
    MIG_CHANGED=1
  fi

  check_no_unversioned_removal() {
    local label="$1"
    local items_jq="$2"
    local version_jq="$3"
    jq -r "$items_jq" "$TMP/base_contract.json" | sort -u > "$TMP/base_items.txt"
    jq -r "$items_jq" "$CONTRACT" | sort -u > "$TMP/head_items.txt"
    comm -23 "$TMP/base_items.txt" "$TMP/head_items.txt" > "$TMP/removed.txt"
    if [ -s "$TMP/removed.txt" ]; then
      local old_v new_v
      old_v="$(jq -r "$version_jq" "$TMP/base_contract.json")"
      new_v="$(jq -r "$version_jq" "$CONTRACT")"
      if [ "$new_v" -le "$old_v" ]; then
        fail "breaking removal in $label without bumping $version_jq ($old_v -> $new_v): $(tr '\n' ' ' < "$TMP/removed.txt")"
      fi
      if [ "$MIG_CHANGED" -eq 0 ]; then
        fail "breaking removal in $label requires updating docs/migrations.md"
      fi
    fi
  }

  check_no_unversioned_removal "admin_api.endpoints" '.admin_api.endpoints[].path' '.contract_versions.admin_api_version'
  check_no_unversioned_removal "config.raw_config_fields" '.config.raw_config_fields[]' '.contract_versions.config_schema_version'
  check_no_unversioned_removal "locaility.db tables/columns" '.databases["locaility.db"].tables | to_entries[] | .key as $t | .value[] | "\($t).\(.)"' '.contract_versions.usage_db_schema_version'
  check_no_unversioned_removal "queue.db tables/columns" '.databases["queue.db"].tables | to_entries[] | .key as $t | .value[] | "\($t).\(.)"' '.contract_versions.queue_db_schema_version'
  check_no_unversioned_removal "cli.binaries" '.cli.binaries[]' '.contract_versions.cli_contract_version'
  check_no_unversioned_removal "cli.locaility_commands" '.cli.locaility_commands[]' '.contract_versions.cli_contract_version'
  check_no_unversioned_removal "cli.llm_use_commands" '.cli.llm_use_commands[]' '.contract_versions.cli_contract_version'
  check_no_unversioned_removal "mcp.tools" '.mcp.tools[]' '.contract_versions.mcp_contract_version'
fi

if [ "$FAIL" -ne 0 ]; then
  echo "check-interface-freeze: FAILED (update docs/interface-contract.json, bump version constants in gateway/src/schema.rs, and document breaking changes in docs/migrations.md)" >&2
  exit 1
fi

echo "interface-freeze: ok (config v$(jq -r .contract_versions.config_schema_version "$CONTRACT"), usage_db v$(jq -r .contract_versions.usage_db_schema_version "$CONTRACT"), queue_db v$(jq -r .contract_versions.queue_db_schema_version "$CONTRACT"), admin_api v$(jq -r .contract_versions.admin_api_version "$CONTRACT"), cli v$(jq -r .contract_versions.cli_contract_version "$CONTRACT"), mcp v$(jq -r .contract_versions.mcp_contract_version "$CONTRACT"))"
