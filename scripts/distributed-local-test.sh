#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Local distributed routing test on one machine, loopback only.
#
# Starts, on spare ports (never the installed gateway on 18765):
#   - a coordinator gateway            127.0.0.1:18981
#   - locaility-node "gpu-node"        127.0.0.1:18982 (backend 18983), slot on the GPU
#   - locaility-node "cpu-node"        127.0.0.1:18984 (backend 18985), CPU only (n-gpu-layers = 0)
# Each node serves the same small chat GGUF given by LOCAILITY_DIST_TEST_MODEL
# (or the first argument). Nothing is downloaded. If no model is given or the
# file is missing, the script prints what is needed and exits 77 (skipped).
#
# It loads the model into both slots through the coordinator, sends requests,
# and checks that both slots served some of them (X-LOCAILITY-Slot header).
# It then verifies the enriched /admin/nodes snapshot (routing metadata) and
# the static-mode /admin/nodes/discover no-op. With
# LOCAILITY_DIST_TEST_DISCOVERY=1 it additionally restarts the coordinator in
# file-discovery mode (no static nodes), runs a discovery pass, and checks the
# discovered source labels, tags, weights, and seed probes.
# Not run in CI.
#
# Usage: LOCAILITY_DIST_TEST_MODEL=/path/model.gguf scripts/distributed-local-test.sh
set -u

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN=${LOCAILITY_BIN:-$ROOT/gateway/target/release/locaility-gateway}
MODEL=${1:-${LOCAILITY_DIST_TEST_MODEL:-}}
GW_PORT=18981
GPU_NODE_PORT=18982
GPU_BACKEND_PORT=18983
CPU_NODE_PORT=18984
CPU_BACKEND_PORT=18985

if [ -z "$MODEL" ] || [ ! -f "$MODEL" ]; then
  echo "SKIP: no small chat GGUF given. Set LOCAILITY_DIST_TEST_MODEL to a local .gguf (about 0.5 to 2 GiB)."
  echo "      Suggested: Qwen/Qwen3-0.6B-GGUF file Qwen3-0.6B-Q8_0.gguf (639446688 bytes, 0.60 GiB)."
  exit 77
fi
if [ ! -x "$BIN" ]; then
  echo "SKIP: Rust gateway not built at $BIN (cargo build --release --manifest-path gateway/Cargo.toml)"
  exit 77
fi
for p in $GW_PORT $GPU_NODE_PORT $GPU_BACKEND_PORT $CPU_NODE_PORT $CPU_BACKEND_PORT; do
  if (exec 3<>"/dev/tcp/127.0.0.1/$p") 2>/dev/null; then
    echo "FAIL: port $p is already in use"
    exit 1
  fi
done

WORK=$(mktemp -d "${TMPDIR:-/tmp}/locaility-dist-test-XXXXXX")
PIDS=""
cleanup() {
  for pid in $PIDS; do kill "$pid" 2>/dev/null; done
  sleep 1
  for pid in $PIDS; do kill -9 "$pid" 2>/dev/null; done
  # llama-server children are started by the node agents; stop any left on the test ports.
  for bp in $GPU_BACKEND_PORT $CPU_BACKEND_PORT; do
    for pid in $(pgrep -f "llama-server .*--port $bp" 2>/dev/null); do kill "$pid" 2>/dev/null; done
  done
  if [ "${LOCAILITY_DIST_TEST_KEEP:-}" = "1" ]; then echo "kept $WORK"; else rm -rf "$WORK"; fi
}
trap cleanup EXIT

mkdir -p "$WORK/gw" "$WORK/gpu" "$WORK/cpu"
SIZE_GIB=$(python3 -c "import os,sys; print(round(os.path.getsize(sys.argv[1]) / 2**30, 2))" "$MODEL")

node_cfg() {  # dir backend_port cpu(0/1)
  local cpu_preset=""
  [ "$3" = "1" ] && cpu_preset=', "preset": {"n-gpu-layers": "0"}'
  cat > "$1/config.json" <<EOF
{
  "runtime": "llamacpp",
  "backend_port": $2,
  "slots": [{"name": "slot1", "role": "general", "memory_gib": 4, "max_concurrency": 1}],
  "models": {"small": {"source": "$MODEL", "memory_gib": $SIZE_GIB, "context": 2048$cpu_preset}}
}
EOF
}
node_cfg "$WORK/gpu" $GPU_BACKEND_PORT 0
node_cfg "$WORK/cpu" $CPU_BACKEND_PORT 1

cat > "$WORK/gw/config.json" <<EOF
{
  "runtime": "llamacpp",
  "backend_port": 18986,
  "gateway": {"host": "127.0.0.1", "port": $GW_PORT},
  "nodes": {
    "gpu-node": {"url": "http://127.0.0.1:$GPU_NODE_PORT", "token_env": "LOCAILITY_DIST_TEST_TOKEN", "timeout_s": 300},
    "cpu-node": {"url": "http://127.0.0.1:$CPU_NODE_PORT", "token_env": "LOCAILITY_DIST_TEST_TOKEN", "timeout_s": 300}
  },
  "slots": [
    {"name": "gpu", "node": "gpu-node", "role": "general", "memory_gib": 4, "max_concurrency": 1},
    {"name": "cpu", "node": "cpu-node", "role": "general", "memory_gib": 4, "max_concurrency": 1}
  ],
  "models": {"small": {"source": "$MODEL", "memory_gib": $SIZE_GIB, "context": 2048, "max_replicas": 2}}
}
EOF

export LOCAILITY_DIST_TEST_TOKEN=${LOCAILITY_DIST_TEST_TOKEN:-local-dist-test}
export LOCAILITY_SKIP_RESERVE_CHECK=1

LOCAILITY_STATE="$WORK/gpu" nice -n 19 "$BIN" node --host 127.0.0.1 --port $GPU_NODE_PORT \
  --config "$WORK/gpu/config.json" --state-dir "$WORK/gpu" --token-env LOCAILITY_DIST_TEST_TOKEN >"$WORK/gpu/node.log" 2>&1 &
PIDS="$PIDS $!"
LOCAILITY_STATE="$WORK/cpu" nice -n 19 "$BIN" node --host 127.0.0.1 --port $CPU_NODE_PORT \
  --config "$WORK/cpu/config.json" --state-dir "$WORK/cpu" --token-env LOCAILITY_DIST_TEST_TOKEN >"$WORK/cpu/node.log" 2>&1 &
PIDS="$PIDS $!"
LOCAILITY_STATE="$WORK/gw" nice -n 19 "$BIN" --config "$WORK/gw/config.json" --state-dir "$WORK/gw" >"$WORK/gw/gw.log" 2>&1 &
GW_PID=$!
PIDS="$PIDS $!"

wait_http() {
  local url=$1 auth=${2:-} i=0
  while [ $i -lt 60 ]; do
    if [ -n "$auth" ]; then
      curl -fsS -o /dev/null -H "$auth" "$url" 2>/dev/null && return 0
    else
      curl -fsS -o /dev/null "$url" 2>/dev/null && return 0
    fi
    sleep 0.5; i=$((i + 1))
  done
  return 1
}
AUTH="Authorization: Bearer $LOCAILITY_DIST_TEST_TOKEN"
wait_http "http://127.0.0.1:$GW_PORT/health" || { echo "FAIL: coordinator did not start"; cat "$WORK/gw/gw.log"; exit 1; }
for p in $GPU_NODE_PORT $CPU_NODE_PORT; do
  wait_http "http://127.0.0.1:$p/health" "$AUTH" || { echo "FAIL: node on $p did not start"; cat "$WORK"/gpu/node.log "$WORK"/cpu/node.log; exit 1; }
done

echo "== Loading small into the gpu slot"
code=$(curl -s -o "$WORK/load-gpu.json" -w '%{http_code}' -X POST "http://127.0.0.1:$GW_PORT/admin/load" \
  -H 'content-type: application/json' -d '{"model": "small", "slot": "gpu"}')
echo "load gpu: HTTP $code $(cat "$WORK/load-gpu.json")"
if [ "$code" != "200" ]; then
  echo "FAIL: load gpu"
  tail -n 30 "$WORK"/gw/gw.log "$WORK"/gpu/node.log "$WORK"/cpu/node.log
  exit 1
fi

# A second admin load returns the slot that already holds the model, so the cpu
# replica is brought up by replica scale-out: concurrent requests saturate the
# gpu slot (max_concurrency 1) and the scheduler loads a replica into the empty
# cpu slot (max_replicas 2).
req() {
  curl -s -D "$WORK/hdr-$1.txt" -o "$WORK/resp-$1.json" -X POST "http://127.0.0.1:$GW_PORT/v1/chat/completions" \
    -H 'content-type: application/json' \
    -d '{"model": "small", "messages": [{"role": "user", "content": "Count slowly from 1 to 60, separated by spaces."}], "max_tokens": 160, "chat_template_kwargs": {"enable_thinking": false}}'
}
slot_of() {
  tr -d '\r' < "$WORK/hdr-$1.txt" | awk -F': ' 'tolower($1) == "x-locaility-slot" {print $2}'
}

echo "== Sequential request"
req 0; echo "request 0 -> slot $(slot_of 0)"

echo "== Concurrent requests (scale-out)"
SEEN="$(slot_of 0)"
for round in 1 2 3; do
  pids=""
  for i in 1 2 3 4; do req "$round$i" & pids="$pids $!"; done
  for pid in $pids; do wait "$pid"; done
  line=""
  for i in 1 2 3 4; do s=$(slot_of "$round$i"); line="$line ${s:-?}"; SEEN="$SEEN $s"; done
  echo "round $round ->$line"
  sleep 1
done

echo "== Slots"
curl -s "http://127.0.0.1:$GW_PORT/admin/slots"; echo
python3 - "$WORK/resp-11.json" <<'PY'
import json, sys
try:
    d = json.load(open(sys.argv[1]))
    print("sample reply:", repr(((d.get("choices") or [{}])[0].get("message") or {}).get("content", ""))[:160])
except Exception as e:
    print("sample reply unreadable:", e)
PY

fail=0

echo "== Nodes snapshot (routing metadata)"
curl -s "http://127.0.0.1:$GW_PORT/admin/nodes" > "$WORK/nodes.json"
python3 - "$WORK/nodes.json" <<'PY'
import json, sys
try:
    nodes = {n["name"]: n for n in json.load(open(sys.argv[1]))["nodes"]}
except Exception as e:
    print("FAIL: /admin/nodes unreadable:", e)
    sys.exit(1)
fail = 0
for name in ("gpu-node", "cpu-node"):
    n = nodes.get(name)
    if n is None:
        print("FAIL: node %s missing from /admin/nodes" % name)
        fail = 1
        continue
    for key, want in (("source", "static"), ("enabled", True),
                      ("priority", 0), ("weight", 1.0), ("tags", [])):
        got = n.get(key)
        if got != want:
            print("FAIL: %s.%s is %r, want %r" % (name, key, got, want))
            fail = 1
if not fail:
    print("ok: /admin/nodes shows routing metadata for both nodes")
sys.exit(1 if fail else 0)
PY
[ $? = 0 ] || fail=1

echo "== Discover endpoint (static mode is a no-op)"
code=$(curl -s -o "$WORK/discover-static.json" -w '%{http_code}' \
  -X POST "http://127.0.0.1:$GW_PORT/admin/nodes/discover")
python3 - "$WORK/discover-static.json" "$code" <<'PY'
import json, sys
code, path = sys.argv[2], sys.argv[1]
if code != "200":
    print("FAIL: /admin/nodes/discover returned HTTP %s" % code)
    sys.exit(1)
d = json.load(open(path))["discovery"]
want = {"mode": "static", "added": [], "overridden": [], "total_nodes": 2}
if d != want:
    print("FAIL: static discover outcome is %r, want %r" % (d, want))
    sys.exit(1)
print("ok: static-mode discover changed nothing and reports both nodes")
PY
[ $? = 0 ] || fail=1

# Opt-in discovery phase: restart the coordinator without static nodes and a
# file discovery source, then check the merge, seed probes, and source labels.
# The nodes keep running, so the restarted coordinator only re-tests routing.
if [ "${LOCAILITY_DIST_TEST_DISCOVERY:-}" = "1" ]; then
  echo "== Discovery mode (opt-in restart)"
  cat > "$WORK/discovery.json" <<EOF
{
  "nodes": {
    "gpu-node": {"url": "http://127.0.0.1:$GPU_NODE_PORT", "token_env": "LOCAILITY_DIST_TEST_TOKEN", "tags": ["gpu"], "weight": 2},
    "cpu-node": {"url": "http://127.0.0.1:$CPU_NODE_PORT", "token_env": "LOCAILITY_DIST_TEST_TOKEN", "tags": ["cpu"]}
  }
}
EOF
  cat > "$WORK/gw/config-discovery.json" <<EOF
{
  "runtime": "llamacpp",
  "backend_port": 18986,
  "gateway": {"host": "127.0.0.1", "port": $GW_PORT},
  "discovery": {"mode": "file", "file": "$WORK/discovery.json", "seeds": ["gpu-node", "cpu-node"]},
  "slots": [
    {"name": "gpu", "node": "gpu-node", "role": "general", "memory_gib": 4, "max_concurrency": 1},
    {"name": "cpu", "node": "cpu-node", "role": "general", "memory_gib": 4, "max_concurrency": 1}
  ],
  "models": {"small": {"source": "$MODEL", "memory_gib": $SIZE_GIB, "context": 2048, "max_replicas": 2}}
}
EOF
  kill $GW_PID 2>/dev/null
  wait $GW_PID 2>/dev/null
  i=0
  while (exec 3<>"/dev/tcp/127.0.0.1/$GW_PORT") 2>/dev/null; do
    sleep 0.5
    i=$((i + 1))
    if [ $i -gt 20 ]; then
      echo "FAIL: port $GW_PORT was not released after stopping the coordinator"
      fail=1
      break
    fi
  done
  if [ $fail = 0 ]; then
    LOCAILITY_STATE="$WORK/gw" nice -n 19 "$BIN" --config "$WORK/gw/config-discovery.json" \
      --state-dir "$WORK/gw" >"$WORK/gw/gw-discovery.log" 2>&1 &
    GW_PID=$!
    PIDS="$PIDS $GW_PID"
    wait_http "http://127.0.0.1:$GW_PORT/health" || {
      echo "FAIL: discovery-mode coordinator did not start"
      cat "$WORK/gw/gw-discovery.log"
      fail=1
    }
  fi
  if [ $fail = 0 ]; then
    code=$(curl -s -o "$WORK/discover.json" -w '%{http_code}' -X POST \
      "http://127.0.0.1:$GW_PORT/admin/nodes/discover")
    python3 - "$WORK/discover.json" "$code" <<'PY'
import json, sys
code, path = sys.argv[2], sys.argv[1]
if code != "200":
    print("FAIL: /admin/nodes/discover returned HTTP %s" % code)
    sys.exit(1)
payload = json.load(open(path))
d = payload.get("discovery", {})
# Startup discovery already merged both names; this pass re-merges the same
# source, so everything is overridden and nothing is added.
if (d.get("mode") != "file" or d.get("added")
        or sorted(d.get("overridden", [])) != ["cpu-node", "gpu-node"]
        or d.get("total_nodes") != 2):
    print("FAIL: discovery outcome is %r" % d)
    sys.exit(1)
seeds = {s["seed"]: s for s in payload.get("seeds", [])}
if sorted(seeds) != ["cpu-node", "gpu-node"] or not all(s["ok"] for s in seeds.values()):
    print("FAIL: seed probes are %r" % seeds)
    sys.exit(1)
print("ok: file discovery merged both nodes and both seeds probed healthy")
PY
    [ $? = 0 ] || fail=1
  fi
  if [ $fail = 0 ]; then
    curl -s "http://127.0.0.1:$GW_PORT/admin/nodes" > "$WORK/nodes-discovery.json"
    python3 - "$WORK/nodes-discovery.json" <<'PY'
import json, sys
try:
    nodes = {n["name"]: n for n in json.load(open(sys.argv[1]))["nodes"]}
except Exception as e:
    print("FAIL: /admin/nodes unreadable:", e)
    sys.exit(1)
fail = 0
if set(nodes) != {"gpu-node", "cpu-node"}:
    print("FAIL: unexpected node set %r" % sorted(nodes))
    fail = 1
for name, tag, weight in (("gpu-node", "gpu", 2.0), ("cpu-node", "cpu", 1.0)):
    n = nodes.get(name, {})
    if n.get("source") != "discovered":
        print("FAIL: %s source is %r, want 'discovered'" % (name, n.get("source")))
        fail = 1
    if n.get("tags") != [tag]:
        print("FAIL: %s tags are %r, want [%r]" % (name, n.get("tags"), tag))
        fail = 1
    if n.get("weight") != weight:
        print("FAIL: %s weight is %r, want %r" % (name, n.get("weight"), weight))
        fail = 1
if not fail:
    print("ok: /admin/nodes labels both nodes discovered with tags and weights")
sys.exit(1 if fail else 0)
PY
    [ $? = 0 ] || fail=1
  fi
fi

case " $SEEN " in *" gpu "*) echo "ok: gpu slot served requests";; *) echo "FAIL: gpu slot served nothing"; fail=1;; esac
case " $SEEN " in *" cpu "*) echo "ok: cpu slot served requests";; *) echo "FAIL: cpu slot served nothing"; fail=1;; esac
[ $fail = 0 ] && echo "PASS: both nodes served requests through the coordinator" || echo "FAIL"
exit $fail
