#!/usr/bin/env bash
# scripts/run-dashboard-playwright.sh
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Launches isolated open and admin-token-protected locaility-gateway instances,
# seeds SQLite monitor/energy rows for forensics coverage, runs
# tests/dashboard_playwright.mjs, and cleans up subprocesses and temp state.

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

BIN=""
while [ $# -gt 0 ]; do
  case "$1" in
    --bin)
      BIN="${2:-}"
      shift 2
      ;;
    --help|-h)
      echo "usage: scripts/run-dashboard-playwright.sh [--bin PATH]"
      exit 0
      ;;
    *)
      echo "run-dashboard-playwright: unknown option: $1" >&2
      exit 2
      ;;
  esac
done

if [ -z "$BIN" ]; then
  REL_BIN="$ROOT/gateway/target/release/locaility-gateway"
  DBG_BIN="$ROOT/gateway/target/debug/locaility-gateway"
  if [ -x "$REL_BIN" ] && [ -x "$DBG_BIN" ]; then
    if [ "$DBG_BIN" -nt "$REL_BIN" ]; then
      BIN="$DBG_BIN"
    else
      BIN="$REL_BIN"
    fi
  elif [ -x "$REL_BIN" ]; then
    BIN="$REL_BIN"
  elif [ -x "$DBG_BIN" ]; then
    BIN="$DBG_BIN"
  else
    echo "run-dashboard-playwright: ERROR: locaility-gateway binary not found; build gateway first or pass --bin" >&2
    exit 1
  fi
fi

for cmd in node sqlite3 curl; do
  if ! command -v "$cmd" >/dev/null 2>&1; then
    echo "run-dashboard-playwright: ERROR: missing required command '$cmd'" >&2
    exit 2
  fi
done

free_port() {
  node -e '
    const net = require("node:net");
    const s = net.createServer();
    s.listen(0, "127.0.0.1", () => {
      console.log(s.address().port);
      s.close();
    });
  '
}

OPEN_PORT="$(free_port)"
AUTH_PORT="$(free_port)"
while [ "$AUTH_PORT" = "$OPEN_PORT" ]; do
  AUTH_PORT="$(free_port)"
done

WORK="$(mktemp -d)"
OPEN_PID=""
AUTH_PID=""
cleanup() {
  [ -n "$OPEN_PID" ] && kill "$OPEN_PID" 2>/dev/null || true
  [ -n "$AUTH_PID" ] && kill "$AUTH_PID" 2>/dev/null || true
  wait 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT

mkdir -p "$WORK/open/state" "$WORK/auth/state"
TOKEN="ci-dashboard-test-token-0123456789"

cat > "$WORK/open/state/config.json" <<EOF
{
  "schema_version": 1,
  "runtime": "static",
  "gateway": {
    "host": "127.0.0.1",
    "port": ${OPEN_PORT},
    "idle_timeout_s": 900
  },
  "monitor": { "enabled": true },
  "energy": { "enabled": true },
  "slots": [
    { "name": "slot1", "role": "general", "memory_gib": 16, "max_concurrency": 1, "tensor_parallel_size": 1 },
    { "name": "slot2", "role": "small", "memory_gib": 8, "max_concurrency": 1, "tensor_parallel_size": 1 }
  ],
  "models": {}
}
EOF

cat > "$WORK/auth/state/config.json" <<EOF
{
  "schema_version": 1,
  "runtime": "static",
  "gateway": {
    "host": "127.0.0.1",
    "port": ${AUTH_PORT},
    "admin_token_env": "LOCAILITY_ADMIN_TOKEN",
    "idle_timeout_s": 900
  },
  "slots": [
    { "name": "slot1", "role": "general", "memory_gib": 16, "max_concurrency": 1, "tensor_parallel_size": 1 }
  ],
  "models": {}
}
EOF

env -u LOCAILITY_ADMIN_TOKEN LOCAILITY_STATE="$WORK/open/state" \
  "$BIN" --config "$WORK/open/state/config.json" --state-dir "$WORK/open/state" \
  >"$WORK/open/gateway.log" 2>&1 &
OPEN_PID=$!

LOCAILITY_ADMIN_TOKEN="$TOKEN" LOCAILITY_STATE="$WORK/auth/state" \
  "$BIN" --config "$WORK/auth/state/config.json" --state-dir "$WORK/auth/state" \
  >"$WORK/auth/gateway.log" 2>&1 &
AUTH_PID=$!

wait_health() {
  local port="$1"
  local label="$2"
  local i
  for i in $(seq 1 100); do
    if curl -fsS "http://127.0.0.1:${port}/health" >/dev/null 2>&1; then
      return 0
    fi
    sleep 0.1
  done
  echo "run-dashboard-playwright: ERROR: ${label} gateway on port ${port} did not become healthy" >&2
  cat "$WORK/${label}/gateway.log" >&2 || true
  return 1
}

wait_health "$OPEN_PORT" "open"
wait_health "$AUTH_PORT" "auth"

NOW_S="$(date +%s)"
T1=$((NOW_S - 60))
T2=$((NOW_S - 30))
T3=$((NOW_S - 10))
sqlite3 "$WORK/open/state/locaility.db" <<SQL
INSERT OR IGNORE INTO monitor_samples
  (ts, resolution_s, cpu_pct, ram_total_gib, ram_used_gib, ram_avail_gib, swap_total_gib, swap_used_gib, vram_total_gib, vram_used_gib, gpu_util_pct, gpu_power_w, top_procs_json)
VALUES
  (${T1}, 5, 22.5, 64.0, 24.0, 40.0, 8.0, 0.2, 24.0, 12.0, 45.0, 140.0, '[{"pid":101,"name":"demo","rss_mib":512}]'),
  (${T2}, 5, 35.0, 64.0, 28.0, 36.0, 8.0, 0.2, 24.0, 14.0, 60.0, 165.0, '[{"pid":101,"name":"demo","rss_mib":640}]');
INSERT OR IGNORE INTO monitor_events
  (ts, kind, process, pid, source, summary)
VALUES
  (${T2}, 'oom_kill', 'demo-worker', 4242, 'dmesg', 'Out of memory: Killed process 4242 (demo-worker)');
INSERT OR IGNORE INTO energy_samples
  (ts, gpu_w, cpu_w, total_w, generation_w, net_w, interval_s, gpu_wh, cpu_wh, generation_wh, cpu_estimated, wall_w, wall_wh)
VALUES
  (${T1}, 140.0, 35.0, 175.0, 0.0, 175.0, 10.0, 0.38, 0.09, 0.0, 1, NULL, 0.0),
  (${T3}, 160.0, 40.0, 200.0, 0.0, 200.0, 10.0, 0.44, 0.11, 0.0, 1, NULL, 0.0);
SQL

node "$ROOT/tests/dashboard_playwright.mjs" \
  --url "http://127.0.0.1:${OPEN_PORT}/dashboard" \
  --auth-url "http://127.0.0.1:${AUTH_PORT}/dashboard" \
  --token "$TOKEN"
