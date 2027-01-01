#!/usr/bin/env bash
# scripts/distributed-network-test.sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Repeatable multi-host networked distributed routing and failover test (issue #3).
#
# Connects an isolated temporary coordinator gateway to at least two worker
# locaility-node instances on separate machines (or test endpoints) supplied
# purely via CLI arguments or environment variables (no committed config or
# hardcoded network addresses). Skipped cleanly (exit 77) in CI or whenever
# fewer than two nodes are configured.
#
# Verifies:
#   1. Coordinator reaches >= 2 remote worker nodes and reports them healthy
#      via GET /admin/nodes.
#   2. Concurrent requests through POST /v1/chat/completions are served by
#      more than one distinct node (inspected via X-LOCAILITY-Slot + /admin/slots).
#   3. Mid-run node dropout failover:
#      - When --drop-cmd CMD is supplied, runs CMD to take --drop-node offline
#        mid-run, asserts /admin/nodes marks it down, and verifies requests
#        continue succeeding on surviving healthy node(s) (plus recovery if
#        --restore-cmd is supplied).
#      - Otherwise adds an unreachable failover peer alongside the healthy nodes,
#        verifies /admin/nodes marks the dead peer down, and confirms requests
#        keep succeeding without hanging on the healthy nodes.
#
# Usage:
#   LOCAILITY_NODE_TOKEN=secret \
#     scripts/distributed-network-test.sh \
#       --node worker-a=https://host-a.example.test:18770 \
#       --node worker-b=https://host-b.example.test:18770 \
#       --model small
#
# Or via environment variables:
#   LOCAILITY_TEST_NODES="worker-a=https://host-a:18770,worker-b=https://host-b:18770" \
#   LOCAILITY_TEST_MODEL=small \
#   LOCAILITY_NODE_TOKEN=secret \
#     scripts/distributed-network-test.sh
set -u

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN=${LOCAILITY_BIN:-$ROOT/target/release/locaility-gateway}
GW_PORT=${LOCAILITY_TEST_GW_PORT:-18991}
MODEL=${LOCAILITY_TEST_MODEL:-small}
MODEL_SOURCE=${LOCAILITY_TEST_MODEL_SOURCE:-}
MEMORY_GIB=${LOCAILITY_TEST_MEMORY_GIB:-4}
TOKEN_ENV=${LOCAILITY_TEST_TOKEN_ENV:-LOCAILITY_NODE_TOKEN}
SIGNING_KEY_ENV=${LOCAILITY_TEST_SIGNING_KEY_ENV:-}
CA_CERT=${LOCAILITY_TEST_CA_CERT:-}
ALLOW_PLAINTEXT=${LOCAILITY_TEST_ALLOW_PLAINTEXT:-0}
DROP_NODE=${LOCAILITY_TEST_DROP_NODE:-}
DROP_CMD=${LOCAILITY_TEST_DROP_CMD:-}
RESTORE_CMD=${LOCAILITY_TEST_RESTORE_CMD:-}
ROUNDS=${LOCAILITY_TEST_ROUNDS:-3}
CONCURRENCY=${LOCAILITY_TEST_CONCURRENCY:-4}
MAX_TOKENS=${LOCAILITY_TEST_MAX_TOKENS:-64}

declare -a NODE_NAMES=()
declare -a NODE_URLS=()

usage() {
  cat <<'EOF'
Usage: scripts/distributed-network-test.sh [options]

Options:
  --node NAME=URL           Register a worker node (repeatable; >= 2 required)
  --model NAME              Model name configured on the worker nodes (default: small)
  --model-source PATH       Model source string for coordinator config (default: NAME)
  --memory-gib N            Slot memory budget in GiB per worker (default: 4)
  --token-env VAR           Env var holding worker bearer token (default: LOCAILITY_NODE_TOKEN)
  --signing-key-env VAR     Optional env var holding worker HMAC signing key
  --ca-cert PATH            Optional custom CA bundle for https worker URLs
  --allow-plaintext         Set allow_plaintext=true for non-loopback http:// workers
  --port PORT               Temporary coordinator port (default: 18991)
  --rounds N                Concurrent request rounds (default: 3)
  --concurrency N           Parallel requests per round (default: 4)
  --drop-node NAME          Node name to drop during failover phase (default: first node)
  --drop-cmd CMD            Shell command to stop/disconnect --drop-node mid-run
  --restore-cmd CMD         Optional shell command to restore --drop-node after failover
  -h, --help                Show this help and exit

Environment equivalents:
  LOCAILITY_TEST_NODES            Comma/space-separated NAME=URL pairs
  LOCAILITY_TEST_MODEL            Same as --model
  LOCAILITY_TEST_MODEL_SOURCE     Same as --model-source
  LOCAILITY_TEST_MEMORY_GIB       Same as --memory-gib
  LOCAILITY_TEST_TOKEN_ENV        Same as --token-env
  LOCAILITY_TEST_SIGNING_KEY_ENV  Same as --signing-key-env
  LOCAILITY_TEST_CA_CERT          Same as --ca-cert
  LOCAILITY_TEST_ALLOW_PLAINTEXT  1 to enable --allow-plaintext
  LOCAILITY_TEST_GW_PORT          Same as --port
  LOCAILITY_TEST_DROP_NODE        Same as --drop-node
  LOCAILITY_TEST_DROP_CMD         Same as --drop-cmd
  LOCAILITY_TEST_RESTORE_CMD      Same as --restore-cmd
  LOCAILITY_BIN                   Path to locaility-gateway binary
  LOCAILITY_DIST_TEST_KEEP        1 to keep temp work dir on exit

Exits 77 (skipped) when fewer than 2 nodes are configured or the binary is absent.
EOF
}

add_node() {
  local spec=$1 name url i
  case "$spec" in
    *=*)
      name=${spec%%=*}
      url=${spec#*=}
      ;;
    http://*|https://*)
      name="node-$((${#NODE_NAMES[@]} + 1))"
      url=$spec
      ;;
    *)
      echo "FAIL: invalid --node spec '$spec' (expected NAME=URL)" >&2
      exit 2
      ;;
  esac
  url=${url%/}
  if [ -z "$name" ] || [ -z "$url" ]; then
    echo "FAIL: invalid --node spec '$spec'" >&2
    exit 2
  fi
  for ((i = 0; i < ${#NODE_NAMES[@]}; i++)); do
    if [ "${NODE_NAMES[$i]}" = "$name" ] || [ "${NODE_URLS[$i]}" = "$url" ]; then
      return 0
    fi
  done
  NODE_NAMES+=("$name")
  NODE_URLS+=("$url")
}

if [ -n "${LOCAILITY_TEST_NODES:-}" ]; then
  raw_nodes=$(printf '%s' "$LOCAILITY_TEST_NODES" | tr ',' ' ')
  for spec in $raw_nodes; do
    [ -n "$spec" ] && add_node "$spec"
  done
fi

while [ $# -gt 0 ]; do
  case "$1" in
    -h|--help)
      usage
      exit 0
      ;;
    --node)
      shift; [ $# -gt 0 ] || { echo "FAIL: --node needs NAME=URL" >&2; exit 2; }
      add_node "$1"
      ;;
    --node=*)
      add_node "${1#*=}"
      ;;
    --model)
      shift; [ $# -gt 0 ] || { echo "FAIL: --model needs a value" >&2; exit 2; }
      MODEL=$1
      ;;
    --model=*) MODEL=${1#*=} ;;
    --model-source)
      shift; [ $# -gt 0 ] || { echo "FAIL: --model-source needs a value" >&2; exit 2; }
      MODEL_SOURCE=$1
      ;;
    --model-source=*) MODEL_SOURCE=${1#*=} ;;
    --memory-gib)
      shift; [ $# -gt 0 ] || { echo "FAIL: --memory-gib needs a value" >&2; exit 2; }
      MEMORY_GIB=$1
      ;;
    --memory-gib=*) MEMORY_GIB=${1#*=} ;;
    --token-env)
      shift; [ $# -gt 0 ] || { echo "FAIL: --token-env needs a value" >&2; exit 2; }
      TOKEN_ENV=$1
      ;;
    --token-env=*) TOKEN_ENV=${1#*=} ;;
    --signing-key-env)
      shift; [ $# -gt 0 ] || { echo "FAIL: --signing-key-env needs a value" >&2; exit 2; }
      SIGNING_KEY_ENV=$1
      ;;
    --signing-key-env=*) SIGNING_KEY_ENV=${1#*=} ;;
    --ca-cert)
      shift; [ $# -gt 0 ] || { echo "FAIL: --ca-cert needs a value" >&2; exit 2; }
      CA_CERT=$1
      ;;
    --ca-cert=*) CA_CERT=${1#*=} ;;
    --allow-plaintext) ALLOW_PLAINTEXT=1 ;;
    --port)
      shift; [ $# -gt 0 ] || { echo "FAIL: --port needs a value" >&2; exit 2; }
      GW_PORT=$1
      ;;
    --port=*) GW_PORT=${1#*=} ;;
    --rounds)
      shift; [ $# -gt 0 ] || { echo "FAIL: --rounds needs a value" >&2; exit 2; }
      ROUNDS=$1
      ;;
    --rounds=*) ROUNDS=${1#*=} ;;
    --concurrency)
      shift; [ $# -gt 0 ] || { echo "FAIL: --concurrency needs a value" >&2; exit 2; }
      CONCURRENCY=$1
      ;;
    --concurrency=*) CONCURRENCY=${1#*=} ;;
    --drop-node)
      shift; [ $# -gt 0 ] || { echo "FAIL: --drop-node needs a value" >&2; exit 2; }
      DROP_NODE=$1
      ;;
    --drop-node=*) DROP_NODE=${1#*=} ;;
    --drop-cmd)
      shift; [ $# -gt 0 ] || { echo "FAIL: --drop-cmd needs a value" >&2; exit 2; }
      DROP_CMD=$1
      ;;
    --drop-cmd=*) DROP_CMD=${1#*=} ;;
    --restore-cmd)
      shift; [ $# -gt 0 ] || { echo "FAIL: --restore-cmd needs a value" >&2; exit 2; }
      RESTORE_CMD=$1
      ;;
    --restore-cmd=*) RESTORE_CMD=${1#*=} ;;
    *)
      echo "FAIL: unknown option '$1' (see --help)" >&2
      exit 2
      ;;
  esac
  shift
done

if [ ${#NODE_NAMES[@]} -lt 2 ]; then
  echo "SKIP: networked distributed test requires at least 2 worker nodes (got ${#NODE_NAMES[@]})."
  echo "      Pass --node NAME=URL (twice or more) or set LOCAILITY_TEST_NODES=\"a=https://host-a:18770,b=https://host-b:18770\"."
  exit 77
fi

if ! command -v curl >/dev/null 2>&1; then
  echo "SKIP: curl is required to run scripts/distributed-network-test.sh"
  exit 77
fi

if [ ! -x "$BIN" ]; then
  for cand in \
    "$ROOT/target/debug/locaility-gateway" \
    "$ROOT/gateway/target/release/locaility-gateway" \
    "$ROOT/gateway/target/debug/locaility-gateway"; do
    if [ -x "$cand" ]; then
      BIN="$cand"
      break
    fi
  done
  if [ ! -x "$BIN" ]; then
    echo "SKIP: Rust gateway not built at $BIN (cargo build --release --locked)"
    exit 77
  fi
fi

if (exec 3<>"/dev/tcp/127.0.0.1/$GW_PORT") 2>/dev/null; then
  echo "FAIL: coordinator test port $GW_PORT is already in use (override with --port)" >&2
  exit 1
fi

[ -n "$MODEL_SOURCE" ] || MODEL_SOURCE=$MODEL
[ -n "$DROP_NODE" ] || DROP_NODE=${NODE_NAMES[0]}

WORK=$(mktemp -d "${TMPDIR:-/tmp}/locaility-net-test-XXXXXX")
GW_PID=""
cleanup() {
  if [ -n "$GW_PID" ]; then
    kill "$GW_PID" 2>/dev/null || true
    sleep 0.5
    kill -9 "$GW_PID" 2>/dev/null || true
  fi
  if [ "${LOCAILITY_DIST_TEST_KEEP:-}" = "1" ]; then
    echo "kept $WORK"
  else
    rm -rf "$WORK"
  fi
}
trap cleanup EXIT INT TERM

json_escape() {
  printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g'
}

write_coordinator_config() {
  local cfg_path=$1 include_dead=${2:-0} dead_port=${3:-18999}
  local nodes_json="" slots_json="" i name url extras sep=""
  local n_count=${#NODE_NAMES[@]}
  local max_replicas=$n_count
  [ "$include_dead" = "1" ] && max_replicas=$((n_count + 1))

  for ((i = 0; i < n_count; i++)); do
    name=${NODE_NAMES[$i]}
    url=${NODE_URLS[$i]}
    extras=""
    [ -n "$TOKEN_ENV" ] && extras="$extras, \"token_env\": \"$(json_escape "$TOKEN_ENV")\""
    [ -n "$SIGNING_KEY_ENV" ] && extras="$extras, \"signing_key_env\": \"$(json_escape "$SIGNING_KEY_ENV")\""
    [ -n "$CA_CERT" ] && extras="$extras, \"ca_cert\": \"$(json_escape "$CA_CERT")\""
    [ "$ALLOW_PLAINTEXT" = "1" ] && extras="$extras, \"allow_plaintext\": true"

    nodes_json="${nodes_json}${sep}    \"$(json_escape "$name")\": {\"url\": \"$(json_escape "$url")\", \"timeout_s\": 120${extras}}"
    slots_json="${slots_json}${sep}    {\"name\": \"slot-$(json_escape "$name")\", \"node\": \"$(json_escape "$name")\", \"role\": \"general\", \"memory_gib\": ${MEMORY_GIB}, \"max_concurrency\": 1}"
    sep=",$NL"
  done

  if [ "$include_dead" = "1" ]; then
    nodes_json="${nodes_json}${sep}    \"dead-canary\": {\"url\": \"http://127.0.0.1:${dead_port}\", \"timeout_s\": 2}"
    slots_json="${slots_json}${sep}    {\"name\": \"slot-dead-canary\", \"node\": \"dead-canary\", \"role\": \"general\", \"memory_gib\": ${MEMORY_GIB}, \"max_concurrency\": 1}"
  fi

  cat > "$cfg_path" <<EOF
{
  "runtime": "llamacpp",
  "backend_port": $((GW_PORT + 1)),
  "gateway": {
    "host": "127.0.0.1",
    "port": $GW_PORT,
    "node_health_interval_s": 1.0,
    "node_health_timeout_s": 1.0,
    "node_failure_threshold": 1
  },
  "nodes": {
$nodes_json
  },
  "slots": [
$slots_json
  ],
  "models": {
    "$(json_escape "$MODEL")": {
      "source": "$(json_escape "$MODEL_SOURCE")",
      "memory_gib": 1.0,
      "context": 2048,
      "max_replicas": $max_replicas,
      "replica_policy": "spread"
    }
  }
}
EOF
}

NL=$'\n'
mkdir -p "$WORK/gw"
write_coordinator_config "$WORK/gw/config.json" 0

export LOCAILITY_SKIP_RESERVE_CHECK=1
LOCAILITY_STATE="$WORK/gw" nice -n 19 "$BIN" \
  --config "$WORK/gw/config.json" --state-dir "$WORK/gw" >"$WORK/gw/gw.log" 2>&1 &
GW_PID=$!

wait_http() {
  local url=$1 i=0
  while [ $i -lt 40 ]; do
    curl -fsS -o /dev/null "$url" 2>/dev/null && return 0
    sleep 0.25
    i=$((i + 1))
  done
  return 1
}

wait_http "http://127.0.0.1:$GW_PORT/health" || {
  echo "FAIL: temporary coordinator did not become healthy on port $GW_PORT" >&2
  cat "$WORK/gw/gw.log" >&2
  exit 1
}

compact_json() {
  tr -d '\r\n' < "$1" | sed -e 's/[[:space:]]*:[[:space:]]*/:/g' -e 's/[[:space:]]*,[[:space:]]*/,/g' -e 's/[[:space:]]*{[[:space:]]*/{/g' -e 's/[[:space:]]*}[[:space:]]*/}/g' -e 's/[[:space:]]*\[[[:space:]]*/[/g' -e 's/[[:space:]]*\][[:space:]]*/]/g'
}

node_state_in() {
  local json_file=$1 name=$2 body
  if command -v jq >/dev/null 2>&1; then
    jq -r --arg n "$name" '.nodes[]? | select(.name == $n) | .state // empty' "$json_file" 2>/dev/null
    return $?
  fi
  body=$(compact_json "$json_file")
  printf '%s\n' "$body" | awk -v needle="\"name\":\"$name\"" '
    {
      pos = index($0, "\"nodes\":[")
      if (pos == 0) exit 1
      s = substr($0, pos + 9)
      depth = 0; in_str = 0; esc = 0; obj_start = 0
      for (i = 1; i <= length(s); i++) {
        c = substr(s, i, 1)
        if (esc) { esc = 0; continue }
        if (c == "\\") { esc = 1; continue }
        if (c == "\"") { in_str = !in_str; continue }
        if (in_str) continue
        if (c == "{") {
          if (depth == 0) obj_start = i
          depth++
        } else if (c == "}") {
          depth--
          if (depth == 0 && obj_start > 0) {
            obj = substr(s, obj_start, i - obj_start + 1)
            if (index(obj, needle) > 0 && match(obj, /"state":"[^"]+"/)) {
              print substr(obj, RSTART + 9, RLENGTH - 10)
              exit 0
            }
            obj_start = 0
          }
        } else if (c == "]" && depth == 0) {
          break
        }
      }
      exit 1
    }
  '
}

echo "== Checking health of ${#NODE_NAMES[@]} configured remote nodes"
healthy_wait=0
all_healthy=0
while [ $healthy_wait -lt 20 ]; do
  curl -fsS "http://127.0.0.1:$GW_PORT/admin/nodes" > "$WORK/nodes.json"
  all_healthy=1
  for name in "${NODE_NAMES[@]}"; do
    st=$(node_state_in "$WORK/nodes.json" "$name" || echo "missing")
    if [ "$st" != "healthy" ]; then
      all_healthy=0
      break
    fi
  done
  [ $all_healthy -eq 1 ] && break
  sleep 0.5
  healthy_wait=$((healthy_wait + 1))
done

if [ $all_healthy -ne 1 ]; then
  echo "FAIL: not all configured nodes reported healthy in /admin/nodes" >&2
  cat "$WORK/nodes.json" >&2
  exit 1
fi
echo "ok: all ${#NODE_NAMES[@]} nodes are healthy"

send_req() {
  local tag=$1
  curl -sS --max-time 90 -D "$WORK/hdr-$tag.txt" -o "$WORK/resp-$tag.json" \
    -w '%{http_code}' -X POST "http://127.0.0.1:$GW_PORT/v1/chat/completions" \
    -H 'content-type: application/json' \
    -d "{\"model\":\"$(json_escape "$MODEL")\",\"messages\":[{\"role\":\"user\",\"content\":\"Count from 1 to 20 separated by spaces.\"}],\"max_tokens\":${MAX_TOKENS}}" \
    > "$WORK/code-$tag.txt" 2>"$WORK/err-$tag.txt" || echo "000" > "$WORK/code-$tag.txt"
}

slot_of() {
  tr -d '\r' < "$WORK/hdr-$1.txt" 2>/dev/null | awk -F': ' 'tolower($1) == "x-locaility-slot" {print $2; exit}'
}

failover_of() {
  tr -d '\r' < "$WORK/hdr-$1.txt" 2>/dev/null | awk -F': ' 'tolower($1) == "x-locaility-failover" {print $2; exit}'
}

node_of_slot() {
  local slot=$1
  printf '%s' "${slot#slot-}"
}

echo "== Pre-loading model '$MODEL' on slot-${NODE_NAMES[0]}"
code=$(curl -sS -o "$WORK/load0.json" -w '%{http_code}' -X POST "http://127.0.0.1:$GW_PORT/admin/load" \
  -H 'content-type: application/json' \
  -d "{\"model\":\"$(json_escape "$MODEL")\",\"slot\":\"slot-$(json_escape "${NODE_NAMES[0]}")\"}")
if [ "$code" != "200" ]; then
  echo "FAIL: initial load returned HTTP $code: $(cat "$WORK/load0.json")" >&2
  tail -n 30 "$WORK/gw/gw.log" >&2
  exit 1
fi

echo "== Sending concurrent requests across ${#NODE_NAMES[@]} nodes ($ROUNDS rounds x $CONCURRENCY)"
SEEN_NODES=""
fail=0
for ((r = 1; r <= ROUNDS; r++)); do
  pids=""
  for ((c = 1; c <= CONCURRENCY; c++)); do
    send_req "r${r}c${c}" &
    pids="$pids $!"
  done
  for pid in $pids; do wait "$pid"; done
  line=""
  for ((c = 1; c <= CONCURRENCY; c++)); do
    tag="r${r}c${c}"
    rc=$(cat "$WORK/code-$tag.txt")
    sl=$(slot_of "$tag")
    nd=$(node_of_slot "$sl")
    line="$line ${nd:-?}(HTTP $rc)"
    if [ "$rc" != "200" ]; then
      echo "FAIL: request $tag returned HTTP $rc: $(cat "$WORK/resp-$tag.json" "$WORK/err-$tag.txt")" >&2
      fail=1
    elif [ -n "$nd" ]; then
      case " $SEEN_NODES " in
        *" $nd "*) ;;
        *) SEEN_NODES="$SEEN_NODES $nd" ;;
      esac
    fi
  done
  echo "round $r ->$line"
done

distinct_nodes=0
for _ in $SEEN_NODES; do distinct_nodes=$((distinct_nodes + 1)); done
echo "distinct nodes that served requests ($distinct_nodes):$SEEN_NODES"
if [ $distinct_nodes -lt 2 ]; then
  echo "FAIL: expected requests to be served by >1 node, saw only:$SEEN_NODES" >&2
  curl -sS "http://127.0.0.1:$GW_PORT/admin/slots" >&2; echo >&2
  fail=1
else
  echo "ok: requests were served across $distinct_nodes distinct nodes"
fi

echo "== Mid-run node dropout / failover verification"
if [ -n "$DROP_CMD" ]; then
  echo "running --drop-cmd to take '$DROP_NODE' offline"
  bash -c "$DROP_CMD"
  # Send a request immediately so either mid-request failover or health loop detects the dropout.
  send_req "drop1"
  rc1=$(cat "$WORK/code-drop1.txt")
  sl1=$(slot_of "drop1")
  fo1=$(failover_of "drop1")
  echo "post-drop request 1 -> HTTP $rc1 slot=${sl1:-?} failover=${fo1:-none}"
  if [ "$rc1" != "200" ]; then
    echo "FAIL: post-drop request 1 returned HTTP $rc1: $(cat "$WORK/resp-drop1.json")" >&2
    fail=1
  fi
  if [ "$(node_of_slot "$sl1")" = "$DROP_NODE" ]; then
    echo "FAIL: post-drop request 1 was still attributed to dropped node '$DROP_NODE'" >&2
    fail=1
  fi

  # Verify /admin/nodes reflects dropped node as down and a follow-up request succeeds.
  down_seen=0
  for ((w = 0; w < 16; w++)); do
    curl -fsS "http://127.0.0.1:$GW_PORT/admin/nodes" > "$WORK/nodes-drop.json"
    st=$(node_state_in "$WORK/nodes-drop.json" "$DROP_NODE" || echo "missing")
    if [ "$st" = "down" ]; then
      down_seen=1
      break
    fi
    sleep 0.25
  done
  if [ $down_seen -ne 1 ]; then
    echo "FAIL: dropped node '$DROP_NODE' was not marked down in /admin/nodes" >&2
    cat "$WORK/nodes-drop.json" >&2
    fail=1
  else
    echo "ok: /admin/nodes marked '$DROP_NODE' down"
  fi

  send_req "drop2"
  rc2=$(cat "$WORK/code-drop2.txt")
  sl2=$(slot_of "drop2")
  echo "post-drop request 2 -> HTTP $rc2 slot=${sl2:-?}"
  if [ "$rc2" != "200" ]; then
    echo "FAIL: post-drop request 2 failed with HTTP $rc2" >&2
    fail=1
  else
    echo "ok: surviving healthy node served follow-up traffic cleanly"
  fi

  if [ -n "$RESTORE_CMD" ]; then
    echo "running --restore-cmd to bring '$DROP_NODE' back"
    bash -c "$RESTORE_CMD"
    rec_seen=0
    for ((w = 0; w < 24; w++)); do
      curl -fsS "http://127.0.0.1:$GW_PORT/admin/nodes" > "$WORK/nodes-rec.json"
      st=$(node_state_in "$WORK/nodes-rec.json" "$DROP_NODE" || echo "missing")
      if [ "$st" = "healthy" ]; then
        rec_seen=1
        break
      fi
      sleep 0.5
    done
    if [ $rec_seen -eq 1 ]; then
      echo "ok: '$DROP_NODE' recovered to healthy in /admin/nodes"
    else
      echo "FAIL: '$DROP_NODE' did not recover to healthy after --restore-cmd" >&2
      fail=1
    fi
  fi
else
  # No --drop-cmd provided: verify down-node detection and routing isolation by
  # adding an unreachable dead-canary peer via /admin/reload while healthy nodes serve.
  DEAD_PORT=$((GW_PORT + 8))
  while (exec 3<>"/dev/tcp/127.0.0.1/$DEAD_PORT") 2>/dev/null; do
    DEAD_PORT=$((DEAD_PORT + 1))
  done
  write_coordinator_config "$WORK/gw/config.json" 1 "$DEAD_PORT"
  code=$(curl -sS -o "$WORK/reload.json" -w '%{http_code}' -X POST "http://127.0.0.1:$GW_PORT/admin/reload")
  if [ "$code" != "200" ]; then
    echo "FAIL: /admin/reload for dead-canary failover check returned HTTP $code" >&2
    fail=1
  else
    down_seen=0
    for ((w = 0; w < 20; w++)); do
      curl -fsS "http://127.0.0.1:$GW_PORT/admin/nodes" > "$WORK/nodes-canary.json"
      st=$(node_state_in "$WORK/nodes-canary.json" "dead-canary" || echo "missing")
      if [ "$st" = "down" ]; then
        down_seen=1
        break
      fi
      sleep 0.25
    done
    if [ $down_seen -ne 1 ]; then
      echo "FAIL: unreachable dead-canary peer was not marked down" >&2
      fail=1
    else
      echo "ok: unreachable dead-canary peer marked down in /admin/nodes"
    fi
    send_req "canary1"
    rc=$(cat "$WORK/code-canary1.txt")
    sl=$(slot_of "canary1")
    if [ "$rc" != "200" ] || [ "$(node_of_slot "$sl")" = "dead-canary" ]; then
      echo "FAIL: failover request with dead peer failed (HTTP $rc slot=${sl:-?})" >&2
      fail=1
    else
      echo "ok: requests continued succeeding on healthy node ($(node_of_slot "$sl")) despite dead peer"
    fi
    echo "note: pass --drop-node NAME --drop-cmd CMD to also test killing a live worker mid-run"
  fi
fi

if [ $fail -eq 0 ]; then
  echo "PASS: networked distributed routing and failover test succeeded"
else
  echo "FAIL: networked distributed test encountered errors (coordinator log: $WORK/gw/gw.log)" >&2
fi
exit $fail
