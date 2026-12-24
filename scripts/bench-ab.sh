#!/usr/bin/env bash
# scripts/bench-ab.sh
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Reproducible real-task A/B benchmark harness (issue #56).
# Runs the 12-task coding, debugging, refactoring, and review/docs suite in
# docs/benchmarks/ab-tasks.json against either a local LocAIlity gateway
# (iterate fix-loop mode up to --max-rounds) or a cloud OpenAI-compatible
# endpoint, verifying every task deterministically with rustc/jq/lint checks
# and reporting tokens, retry churn, wall-clock latency, pass rate, and costs.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TASKS_FILE="${ROOT}/docs/benchmarks/ab-tasks.json"
MODE="local"
GATEWAY_URL="${LOCAILITY_GATEWAY_URL:-http://127.0.0.1:18765}"
MODEL=""
CLOUD_URL=""
CLOUD_MODEL=""
CLOUD_KEY_ENV="OPENAI_API_KEY"
MAX_ROUNDS=5
MAX_TOKENS=1200
IN_RATE="3.0"
OUT_RATE="15.0"
OUT_JSON=""
TASK_FILTER=""

usage() {
  cat <<'EOF'
Usage: scripts/bench-ab.sh [options]

Options:
  --mode local|cloud       Arm to run (default: local)
  --tasks <path>           Task JSON file (default: docs/benchmarks/ab-tasks.json)
  --gateway-url <url>      Local gateway URL (default: http://127.0.0.1:18765)
  --model <name>           Local model name (required for --mode local unless auto-picked)
  --cloud-url <url>        OpenAI-compatible cloud base URL (for --mode cloud or escalations)
  --cloud-model <name>     Cloud model id (for --mode cloud or escalations)
  --cloud-key-env <var>    Env var holding cloud bearer key (default: OPENAI_API_KEY)
  --max-rounds <n>         Max local iterate fix rounds per task (default: 5)
  --max-tokens <n>         Max completion tokens per call (default: 1200)
  --input-rate <usd>       Reference cloud input USD per 1M tokens (default: 3.0)
  --output-rate <usd>      Reference cloud output USD per 1M tokens (default: 15.0)
  --task <id>              Run only one task id (optional)
  --out <path>             Write full JSON report to path
  -h, --help               Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --mode) MODE="$2"; shift 2 ;;
    --tasks) TASKS_FILE="$2"; shift 2 ;;
    --gateway-url) GATEWAY_URL="$2"; shift 2 ;;
    --model) MODEL="$2"; shift 2 ;;
    --cloud-url) CLOUD_URL="$2"; shift 2 ;;
    --cloud-model) CLOUD_MODEL="$2"; shift 2 ;;
    --cloud-key-env) CLOUD_KEY_ENV="$2"; shift 2 ;;
    --max-rounds) MAX_ROUNDS="$2"; shift 2 ;;
    --max-tokens) MAX_TOKENS="$2"; shift 2 ;;
    --input-rate) IN_RATE="$2"; shift 2 ;;
    --output-rate) OUT_RATE="$2"; shift 2 ;;
    --task) TASK_FILTER="$2"; shift 2 ;;
    --out) OUT_JSON="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "bench-ab: unknown flag: $1" >&2; exit 2 ;;
  esac
done

for tool in jq curl rustc awk; do
  command -v "$tool" >/dev/null 2>&1 || { echo "bench-ab: missing required tool: $tool" >&2; exit 2; }
done
[[ -f "$TASKS_FILE" ]] || { echo "bench-ab: tasks file not found: $TASKS_FILE" >&2; exit 2; }

if [[ "$MODE" == "local" && -z "$MODEL" ]]; then
  MODEL="$(curl -fsS "${GATEWAY_URL}/v1/models" | jq -r '.data[0].id // empty' || true)"
  [[ -n "$MODEL" ]] || { echo "bench-ab: pass --model <name> or start local gateway" >&2; exit 2; }
fi
if [[ "$MODE" == "cloud" && ( -z "$CLOUD_URL" || -z "$CLOUD_MODEL" ) ]]; then
  echo "bench-ab: --mode cloud requires --cloud-url and --cloud-model" >&2
  exit 2
fi

WORKDIR="$(mktemp -d -t locaility-bench-ab-XXXXXX)"
CURRENT_TASK=""
release_task() {
  local tid="${1:-}"
  [[ "$MODE" == "local" && -n "$tid" ]] || return 0
  local hdrs=(-H "Content-Type: application/json")
  if [[ -n "${LOCAILITY_ADMIN_TOKEN:-}" ]]; then
    hdrs+=(-H "Authorization: Bearer ${LOCAILITY_ADMIN_TOKEN}")
  fi
  curl -fsS -X POST "${GATEWAY_URL%/}/admin/tasks/bench-${tid}/release" "${hdrs[@]}" -d '{}' >/dev/null 2>&1 || true
}
cleanup() {
  release_task "$CURRENT_TASK"
  rm -rf "$WORKDIR"
}
trap cleanup EXIT

now_ms() {
  date +%s%3N
}

# Extract first fenced code block if present, else strip leading/trailing markdown fences.
extract_code() {
  local raw_file="$1"
  local out_file="$2"
  if grep -q '^```' "$raw_file"; then
    awk '
      /^```/ {
        if (!in_block) { in_block = 1; next }
        else { exit }
      }
      in_block { print }
    ' "$raw_file" > "$out_file"
  else
    cp "$raw_file" "$out_file"
  fi
}

# Deterministic verifier per task kind; prints concise error summary to stdout on failure.
verify_task() {
  local task_json="$1"
  local reply_file="$2"
  local verifier
  verifier="$(jq -r '.verifier' <<<"$task_json")"

  case "$verifier" in
    rust_test)
      local code_file="$WORKDIR/solution.rs"
      local bin_file="$WORKDIR/solution_test"
      local harness
      harness="$(jq -r '.harness' <<<"$task_json")"
      extract_code "$reply_file" "$code_file"
      if [[ ! -s "$code_file" ]]; then
        echo "empty Rust output"
        return 1
      fi
      printf '\n%s\n' "$harness" >> "$code_file"
      local err_out
      if ! err_out="$(rustc --edition=2021 --test "$code_file" -o "$bin_file" 2>&1)"; then
        printf 'rustc compile failed:\n%s\n' "$(printf '%s' "$err_out" | head -n 30)"
        return 1
      fi
      if ! err_out="$("$bin_file" --nocapture 2>&1)"; then
        printf 'unit tests failed:\n%s\n' "$(printf '%s' "$err_out" | tail -n 30)"
        return 1
      fi
      return 0
      ;;
    json_review)
      local clean_file="$WORKDIR/review.json"
      extract_code "$reply_file" "$clean_file"
      if ! jq -e '.findings | type == "array"' "$clean_file" >/dev/null 2>&1; then
        echo "output is not valid JSON with a findings array"
        return 1
      fi
      local missing=""
      while IFS= read -r cat_name; do
        if ! jq -e --arg c "$cat_name" '.findings | any(.category == $c and (.fix | type == "string" and length > 3))' "$clean_file" >/dev/null 2>&1; then
          missing+="${cat_name} "
        fi
      done < <(jq -r '.required_categories[]' <<<"$task_json")
      if [[ -n "$missing" ]]; then
        echo "missing required findings categories: $missing"
        return 1
      fi
      return 0
      ;;
    markdown_changelog|cli_help)
      if grep -qP '[\x{2013}\x{2014}]' "$reply_file" 2>/dev/null; then
        echo "output contains forbidden em-dash or en-dash"
        return 1
      fi
      local missing=""
      while IFS= read -r tok; do
        if ! grep -Fq -- "$tok" "$reply_file"; then
          missing+="[${tok}] "
        fi
      done < <(jq -r '.required_tokens[]' <<<"$task_json")
      if [[ -n "$missing" ]]; then
        echo "missing required tokens: $missing"
        return 1
      fi
      if [[ "$verifier" == "cli_help" ]]; then
        local longest
        longest="$(awk '{ if (length($0) > m) m = length($0) } END { print m + 0 }' "$reply_file")"
        if (( longest > 88 )); then
          echo "line length ${longest} exceeds 88-char limit"
          return 1
        fi
      fi
      return 0
      ;;
    *)
      echo "unknown verifier: $verifier"
      return 1
      ;;
  esac
}

call_endpoint() {
  local base_url="$1"
  local model="$2"
  local messages_json="$3"
  local task_id="$4"
  local auth_header="$5"
  local body_file="$WORKDIR/req.json"
  local resp_file="$WORKDIR/resp.json"

  jq -n \
    --arg model "$model" \
    --argjson messages "$messages_json" \
    --argjson max_tokens "$MAX_TOKENS" \
    '{model: $model, temperature: 0.0, max_tokens: $max_tokens, messages: $messages}' \
    > "$body_file"

  local curl_args=(-fsS -X POST "${base_url%/}/v1/chat/completions" \
    -H "Content-Type: application/json" \
    -H "X-LOCAILITY-Agent: bench-ab" \
    -H "X-LOCAILITY-Task: bench-${task_id}" \
    -d "@${body_file}")
  if [[ -n "$auth_header" ]]; then
    curl_args+=(-H "Authorization: Bearer ${auth_header}")
  fi
  curl "${curl_args[@]}" > "$resp_file"
  cat "$resp_file"
}

RESULTS_FILE="$WORKDIR/results.jsonl"
: > "$RESULTS_FILE"

TASK_COUNT="$(jq '.tasks | length' "$TASKS_FILE")"
RUN_START_MS="$(now_ms)"

for idx in $(seq 0 $((TASK_COUNT - 1))); do
  task_json="$(jq -c ".tasks[$idx]" "$TASKS_FILE")"
  tid="$(jq -r '.id' <<<"$task_json")"
  category="$(jq -r '.category' <<<"$task_json")"
  prompt="$(jq -r '.prompt' <<<"$task_json")"
  if [[ -n "$TASK_FILTER" && "$tid" != "$TASK_FILTER" ]]; then
    continue
  fi
  CURRENT_TASK="$tid"

  t_start="$(now_ms)"
  fp_in=0; fp_out=0; fp_cached=0
  retry_in=0; retry_out=0; retry_cached=0
  cloud_in=0; cloud_out=0
  rounds=0
  passed=false
  passed_first_pass=false
  escalated=false
  last_err=""

  messages="$(jq -n --arg p "$prompt" '[{"role":"user","content":$p}]')"
  limit_rounds="$MAX_ROUNDS"
  if [[ "$MODE" == "cloud" ]]; then
    limit_rounds=1
  fi

  for round in $(seq 1 "$limit_rounds"); do
    rounds="$round"
    if [[ "$MODE" == "local" ]]; then
      resp="$(call_endpoint "$GATEWAY_URL" "$MODEL" "$messages" "$tid" "")"
    else
      key_val="${!CLOUD_KEY_ENV:-}"
      resp="$(call_endpoint "$CLOUD_URL" "$CLOUD_MODEL" "$messages" "$tid" "$key_val")"
    fi

    reply_text="$(jq -r '.choices[0].message.content // ""' <<<"$resp")"
    p_tok="$(jq -r '.usage.prompt_tokens // 0' <<<"$resp")"
    c_tok="$(jq -r '.usage.completion_tokens // 0' <<<"$resp")"
    ch_tok="$(jq -r '.usage.prompt_tokens_details.cached_tokens // .timings.cache_n // 0' <<<"$resp")"
    (( ch_tok < 0 )) && ch_tok=0

    if [[ "$MODE" == "local" ]]; then
      if (( round == 1 )); then
        fp_in=$((fp_in + p_tok)); fp_out=$((fp_out + c_tok)); fp_cached=$((fp_cached + ch_tok))
      else
        retry_in=$((retry_in + p_tok)); retry_out=$((retry_out + c_tok)); retry_cached=$((retry_cached + ch_tok))
      fi
    else
      cloud_in=$((cloud_in + p_tok)); cloud_out=$((cloud_out + c_tok))
    fi

    printf '%s\n' "$reply_text" > "$WORKDIR/reply.txt"
    if err_msg="$(verify_task "$task_json" "$WORKDIR/reply.txt")"; then
      passed=true
      if (( round == 1 )); then
        passed_first_pass=true
      fi
      last_err=""
      break
    else
      last_err="$err_msg"
      messages="$(jq -c --arg a "$reply_text" --arg e "Verification failed:\n${err_msg}\nFix the issue and return ONLY the corrected output." \
        '. + [{"role":"assistant","content":$a},{"role":"user","content":$e}]' <<<"$messages")"
    fi
  done

  release_task "$tid"
  CURRENT_TASK=""

  # Optional cloud escalation when local iterate loop exhausts --max-rounds.
  if [[ "$MODE" == "local" && "$passed" == "false" && -n "$CLOUD_URL" && -n "$CLOUD_MODEL" ]]; then
    escalated=true
    key_val="${!CLOUD_KEY_ENV:-}"
    esc_messages="$(jq -n --arg p "$prompt" --arg e "$last_err" \
      '[{"role":"user","content":($p + "\n\nLocal attempt failed deterministic verification with:\n" + $e + "\nProvide the fixed final answer only.")}]')"
    resp="$(call_endpoint "$CLOUD_URL" "$CLOUD_MODEL" "$esc_messages" "${tid}-esc" "$key_val")"
    reply_text="$(jq -r '.choices[0].message.content // ""' <<<"$resp")"
    cloud_in="$(jq -r '.usage.prompt_tokens // 0' <<<"$resp")"
    cloud_out="$(jq -r '.usage.completion_tokens // 0' <<<"$resp")"
    printf '%s\n' "$reply_text" > "$WORKDIR/reply.txt"
    if err_msg="$(verify_task "$task_json" "$WORKDIR/reply.txt")"; then
      passed=true
      last_err=""
    else
      last_err="$err_msg"
    fi
  fi

  t_end="$(now_ms)"
  wall_ms=$((t_end - t_start))
  printf 'bench-ab: %-24s [%-11s] pass=%-5s rounds=%d fp=%d/%d retry=%d/%d cloud=%d/%d wall=%dms\n' \
    "$tid" "$category" "$passed" "$rounds" "$fp_in" "$fp_out" "$retry_in" "$retry_out" "$cloud_in" "$cloud_out" "$wall_ms" >&2

  jq -nc \
    --arg id "$tid" \
    --arg category "$category" \
    --argjson passed "$passed" \
    --argjson passed_first_pass "$passed_first_pass" \
    --argjson escalated "$escalated" \
    --argjson rounds "$rounds" \
    --argjson fp_in "$fp_in" \
    --argjson fp_out "$fp_out" \
    --argjson fp_cached "$fp_cached" \
    --argjson retry_in "$retry_in" \
    --argjson retry_out "$retry_out" \
    --argjson retry_cached "$retry_cached" \
    --argjson cloud_in "$cloud_in" \
    --argjson cloud_out "$cloud_out" \
    --argjson wall_ms "$wall_ms" \
    --arg error "$last_err" \
    '{id:$id,category:$category,passed:$passed,passed_first_pass:$passed_first_pass,escalated:$escalated,rounds:$rounds,first_pass_tokens_in:$fp_in,first_pass_tokens_out:$fp_out,first_pass_cached_tokens:$fp_cached,retry_tokens_in:$retry_in,retry_tokens_out:$retry_out,retry_cached_tokens:$retry_cached,cloud_tokens_in:$cloud_in,cloud_tokens_out:$cloud_out,wall_ms:$wall_ms,error:$error}' \
    >> "$RESULTS_FILE"
done

RUN_END_MS="$(now_ms)"
TOTAL_WALL_MS=$((RUN_END_MS - RUN_START_MS))

SUMMARY="$(jq -s \
  --arg mode "$MODE" \
  --arg model "${MODEL:-$CLOUD_MODEL}" \
  --argjson in_rate "$IN_RATE" \
  --argjson out_rate "$OUT_RATE" \
  --argjson total_wall_ms "$TOTAL_WALL_MS" \
  '
  def price($in; $cached; $out):
    ((($in - $cached) | if . < 0 then 0 else . end) / 1000000.0 * $in_rate)
    + ($cached / 1000000.0 * $in_rate * 0.1)
    + ($out / 1000000.0 * $out_rate);
  {
    mode: $mode,
    model: $model,
    rates_usd_per_1m: {input: $in_rate, output: $out_rate},
    total_tasks: length,
    passed_tasks: ([.[] | select(.passed)] | length),
    first_pass_passed: ([.[] | select(.passed_first_pass)] | length),
    escalated_tasks: ([.[] | select(.escalated)] | length),
    total_rounds: ([.[].rounds] | add // 0),
    retry_rounds: ([.[].rounds | if . > 1 then . - 1 else 0 end] | add // 0),
    first_pass_tokens_in: ([.[].first_pass_tokens_in] | add // 0),
    first_pass_tokens_out: ([.[].first_pass_tokens_out] | add // 0),
    first_pass_cached_tokens: ([.[].first_pass_cached_tokens] | add // 0),
    retry_tokens_in: ([.[].retry_tokens_in] | add // 0),
    retry_tokens_out: ([.[].retry_tokens_out] | add // 0),
    retry_cached_tokens: ([.[].retry_cached_tokens] | add // 0),
    cloud_tokens_in: ([.[].cloud_tokens_in] | add // 0),
    cloud_tokens_out: ([.[].cloud_tokens_out] | add // 0),
    total_wall_ms: $total_wall_ms,
    tasks: .
  }
  | . + {
      est_first_pass_cloud_equiv_usd: ((price(.first_pass_tokens_in; .first_pass_cached_tokens; .first_pass_tokens_out) * 10000 | round) / 10000),
      est_retry_churn_usd: ((price(.retry_tokens_in; .retry_cached_tokens; .retry_tokens_out) * 10000 | round) / 10000),
      est_cloud_spend_usd: ((price(.cloud_tokens_in; 0; .cloud_tokens_out) * 10000 | round) / 10000)
    }
  ' "$RESULTS_FILE")"

if [[ -n "$OUT_JSON" ]]; then
  printf '%s\n' "$SUMMARY" > "$OUT_JSON"
fi
printf '%s\n' "$SUMMARY"
