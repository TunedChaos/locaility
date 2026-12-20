# src/locaility/mcp_server.py
"""Stdio MCP server backup (`python3 -m locaility.mcp_server`).

Mirrors the Rust `locaility-gateway mcp` newline-delimited JSON-RPC 2.0 server
so non-shell or MCP-native clients can invoke `locaility_*` tools and wait on
tool completion even when the Python backup gateway is used.
"""

import datetime
import json
import os
import sys
import unittest
import urllib.error

from . import error_slice, gwclient, llm_ask, llm_use, paths, selector, usage_db, version, wait_client
from .runtime import get_runtime, is_downloaded
from .slots import slot_list

TOOLS = [
    {
        "name": "locaility_status",
        "description": "Inspect runtime, gateway URL, loaded model slots, and active request queue.",
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False},
    },
    {
        "name": "locaility_list",
        "description": "List configured local models, tier, download state, and where each is loaded.",
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False},
    },
    {
        "name": "locaility_pick",
        "description": "Pick the best configured local model for a step/task considering tier (small/medium/large) and swap cost.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "task": {"type": "string"},
                "tier": {"type": "string", "enum": ["small", "medium", "large"]},
                "allow_swap": {"type": "boolean"},
            },
        },
    },
    {
        "name": "locaility_run",
        "description": "Unload local models (unless keep_loaded=true), run a resource-intensive command (build, test, container, media, data, or compute job) niced, capture logs, fire optional callbacks, and return completion JSON.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "command": {"type": "array", "items": {"type": "string"}, "minItems": 1},
                "log_path": {"type": "string"},
                "keep_loaded": {"type": "boolean"},
                "nice": {"type": "integer"},
                "tail": {"type": "integer"},
                "notify_url": {"type": "string"},
                "notify_token_env": {"type": "string"},
                "on_done": {"type": "string"},
            },
            "required": ["command"],
        },
    },
    {
        "name": "locaility_ask",
        "description": "Send a prompt to a configured local model and return the cleaned answer.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "model": {"type": "string"},
                "prompt": {"type": "string"},
                "system": {"type": "string"},
                "files": {"type": "array", "items": {"type": "string"}},
                "max_tokens": {"type": "integer"},
                "temp": {"type": "number"},
                "json_mode": {"type": "boolean"},
                "tag": {"type": "string"},
                "task": {"type": "string"},
                "tier": {"type": "string", "enum": ["small", "medium", "large"]},
                "agent": {"type": "string", "description": "Calling-agent name for usage tagging; defaults to locaility-mcp."},
                "allow_swap": {"type": "boolean"},
                "down": {"type": "boolean"},
            },
            "required": ["model", "prompt"],
        },
    },
    {
        "name": "locaility_unload",
        "description": "Unload one local model or all models (and optionally stop backends).",
        "inputSchema": {
            "type": "object",
            "properties": {"model": {"type": "string"}, "all": {"type": "boolean"}, "down": {"type": "boolean"}},
        },
    },
    {
        "name": "locaility_skip",
        "description": "Record a non-local model skip in locaility.db.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "agent": {"type": "string"},
                "reason": {"type": "string", "enum": list(llm_ask.SKIP_REASONS)},
                "tag": {"type": "string"},
            },
            "required": ["agent", "reason"],
        },
    },
    {
        "name": "locaility_usage",
        "description": "Return local vs skipped usage report from locaility.db.",
        "inputSchema": {"type": "object", "properties": {"days": {"type": "integer"}}},
    },
    {
        "name": "locaility_log_errors",
        "description": "Return the error slice (error_slice) of a saved run log instead of the raw log. Defaults to the log written by llm-use run (<state-dir>/logs/last-run.log); reads at most the last 2 MiB. When the log holds no error lines, says so and includes the last 20 lines.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Log file path (default <state-dir>/logs/last-run.log)."},
            },
        },
    },
    {
        "name": "locaility_need",
        "description": "Resolve a workload description to capabilities and rank Hugging Face model/tool candidates that fit this machine.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "workload": {"type": "string"},
                "max_gb": {"type": "number"},
                "limit": {"type": "integer"},
                "all": {"type": "boolean"},
                "gated": {"type": "boolean"},
            },
            "required": ["workload"],
            "additionalProperties": False,
        },
    },
    {
        "name": "locaility_find_get",
        "description": "Run the llm-find get pipeline for one Hugging Face repo. Dry run by default; always ask the user before setting download=true, regardless of model size.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "repo": {"type": "string"},
                "capability": {"type": "string"},
                "name": {"type": "string"},
                "quant": {"type": "string"},
                "slot": {"type": "string"},
                "max_gb": {"type": "number"},
                "download": {"type": "boolean"},
                "now": {"type": "boolean"},
                "schedule": {"type": "boolean"},
                "agent": {"type": "string"},
            },
            "required": ["repo", "capability"],
            "additionalProperties": False,
        },
    },
    {
        "name": "locaility_wait",
        "description": "Block until a gateway event matches the filter (event types, model, slot, node, task id) or the server-side wait timeout expires. Returns the matched event JSON, or a timeout notice. Use instead of polling for task completion (issue #34).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "for": {"type": "array", "items": {"type": "string"}, "description": "Event types to wait for (e.g. task.completed, task.failed). Empty waits for the gateway default (slot open/idle, queue drained)."},
                "types": {"type": "string", "description": "Comma-separated event types; alternative to `for`."},
                "model": {"type": "string", "description": "Only match events for this model."},
                "slot": {"type": "string", "description": "Only match events for this slot."},
                "node": {"type": "string", "description": "Only match events from this node."},
                "task_id": {"type": "string", "description": "Only match events for this task id."},
                "since": {"type": "integer", "description": "Only match events after this sequence number."},
                "timeout_s": {"type": "number", "description": "Server-side wait timeout in seconds (default 60, clamped server-side)."},
                "immediate": {"type": "boolean", "description": "Check current state before waiting (default true)."},
            },
        },
    },
]


def _ok(text):
    return {"content": [{"type": "text", "text": text}], "isError": False}


def _err(text):
    return {"content": [{"type": "text", "text": text}], "isError": True}


def _tool_wait(args):
    """locaility_wait (issue #34): block on GET /events/wait until a matching
    event arrives or the server-side wait times out; returns the wait payload.
    Replaces client-side polling for task completion. Mirrors call_wait in
    gateway/src/mcp/tools.rs."""
    cfg = paths.load_config()
    if not gwclient.is_up(cfg):
        return _err("gateway is not up; start it with llm-use")
    # `for` (array) and `types` (string or array) both feed the type filter.
    types = []
    for key in ("for", "types"):
        val = args.get(key)
        if isinstance(val, list):
            types.extend(t for t in val if isinstance(t, str) and t.strip())
        elif isinstance(val, str):
            types.extend(p.strip() for p in val.split(",") if p.strip())
    timeout = args.get("timeout_s")
    opts = {
        "types": types,
        "model": args.get("model"),
        "slot": args.get("slot"),
        "node": args.get("node"),
        "task": args.get("task_id"),
        "since": args.get("since"),
        "timeout": float(timeout) if timeout is not None else 60.0,
        "immediate": bool(args.get("immediate", True)),
    }
    query = wait_client.wait_query(opts, wait=True)
    # Wait past the server-side timeout so its JSON reply always arrives.
    try:
        payload = gwclient.request(cfg, "/events/wait?" + query, timeout=opts["timeout"] + 10.0)
    except urllib.error.HTTPError as e:
        e.close()
        return _err("gateway wait returned HTTP %d" % e.code)
    except Exception as e:
        return _err("wait failed: %s" % e)
    return _ok(json.dumps(payload))


def _call_tool(name, args):
    if name == "locaility_status":
        cfg = paths.load_config()
        rt = get_runtime(cfg)
        up = rt.running() and rt.healthy()
        gw = gwclient.is_up(cfg)
        if gw:
            slots = gwclient.request(cfg, "/admin/slots").get("slots", [])
            queue = gwclient.request(cfg, "/admin/queue")
            return _ok(json.dumps({
                "runtime": rt.name, "runtime_up": up,
                "gateway_url": gwclient.url(cfg) + "/v1",
                "slots": slots, "queue": queue,
            }))
        held = rt.assignments() if up else {}
        slots = [{"name": s["name"], "role": s.get("role"), "memory_gib": s.get("memory_gib"),
                  "max_concurrency": s.get("max_concurrency"), "model": held.get(s["name"])}
                 for s in slot_list(cfg)]
        return _ok(json.dumps({
            "runtime": rt.name, "runtime_up": up, "gateway_url": None,
            "endpoint": rt.base_url() + "/v1", "slots": slots,
        }))

    if name == "locaility_list":
        cfg = paths.load_config()
        rt = get_runtime(cfg)
        gw = gwclient.is_up(cfg)
        loaded = llm_use.where_loaded(cfg, rt, gw)
        models = [{
            "name": m["name"], "tier": selector.infer_tier(m["name"], m),
            "loaded_slot": loaded.get(m["name"]),
            "downloaded": is_downloaded(m), "memory_gib": m.get("memory_gib"),
            "context": m.get("context"), "roles": m.get("roles", []), "tags": m.get("tags", []),
        } for m in cfg.get("models", [])]
        return _ok(json.dumps({"models": models}))

    if name == "locaility_pick":
        cfg = paths.load_config()
        rt = get_runtime(cfg)
        gw = gwclient.is_up(cfg)
        snaps = llm_use.collect_slot_snapshots(cfg, rt, gw)
        try:
            pick = selector.select_model(
                cfg, snaps, is_downloaded,
                task=args.get("task"), tier=args.get("tier"),
                allow_swap=bool(args.get("allow_swap")), require_downloaded=True,
            )
        except ValueError as e:
            return _err(str(e))
        return _ok(json.dumps(pick))

    if name == "locaility_run":
        cmd = args.get("command") or []
        if not isinstance(cmd, list) or not cmd or not all(isinstance(c, str) for c in cmd):
            return _err("command must be a non-empty string array")
        argv = ["--json"]
        if args.get("keep_loaded"):
            argv.append("--keep-loaded")
        for flag, key in (("--log", "log_path"), ("--nice", "nice"), ("--tail", "tail"),
                          ("--notify-url", "notify_url"), ("--notify-token-env", "notify_token_env"),
                          ("--on-done", "on_done")):
            if args.get(key) is not None:
                argv.extend([flag, str(args[key])])
        argv.append("--")
        argv.extend(cmd)
        opts = llm_use.parse_run_args(argv)
        res = llm_use.execute_run(opts)
        return {"content": [{"type": "text", "text": json.dumps(res)}], "isError": res["exit_code"] != 0}

    if name == "locaility_ask":
        model, prompt = args.get("model", ""), args.get("prompt", "")
        if not model or not str(prompt).strip():
            return _err("model and prompt are required")
        import contextlib
        import io
        argv = [model, prompt]
        if args.get("system"):
            argv.extend(["-s", str(args["system"])])
        for f in args.get("files") or []:
            argv.extend(["-f", str(f)])
        if args.get("max_tokens"):
            argv.extend(["-t", str(args["max_tokens"])])
        if args.get("temp") is not None:
            argv.extend(["--temp", str(args["temp"])])
        if args.get("json_mode"):
            argv.append("--json")
        if args.get("tag"):
            argv.extend(["--tag", str(args["tag"])])
        if args.get("task"):
            argv.extend(["--task", str(args["task"])])
        if args.get("tier"):
            argv.extend(["--tier", str(args["tier"])])
        # Issue #19: tag the ask as the calling agent (caller argument, then
        # LOCAILITY_AGENT, then locaility-mcp), mirroring the Rust MCP.
        agent_arg = args.get("agent")
        argv.extend(["--agent",
                     llm_ask.resolve_agent(agent_arg if isinstance(agent_arg, str) else None,
                                           "locaility-mcp")])
        if args.get("allow_swap"):
            argv.append("--allow-swap")
        if args.get("down"):
            argv.append("--down")
        out_buf, err_buf = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out_buf), contextlib.redirect_stderr(err_buf):
            code = llm_ask.main(argv)
        if code != 0:
            return _err(err_buf.getvalue().strip() or ("llm-ask failed with %d" % code))
        return _ok(out_buf.getvalue().strip())

    if name == "locaility_unload":
        model = args.get("model")
        down = bool(args.get("down"))
        llm_use.main(["down"] if down else (["unload", str(model)] if model else ["unload"]))
        return _ok(json.dumps({"unloaded": model or "all", "backends_stopped": down}))

    if name == "locaility_skip":
        agent = args.get("agent") or "unknown"
        reason = args.get("reason") or "other"
        if reason not in llm_ask.SKIP_REASONS:
            reason = "other"
        tag = args.get("tag")
        usage_db.record({"kind": "skip", "agent": agent, "reason": reason, "tag": tag})
        return _ok(json.dumps({"recorded": True, "agent": agent, "reason": reason}))

    if name == "locaility_usage":
        days = int(args.get("days") or 7)
        since_dt = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=days)
        report = usage_db.report(since=since_dt, group_by="model")
        return _ok(json.dumps(report))

    if name == "locaility_log_errors":
        # Issue #20: the error slice of a saved run log, never the raw log.
        # Reads at most the last 2 MiB; drops a truncated first line.
        path = args.get("path")
        if isinstance(path, str) and path:
            path = os.path.expanduser(path)
        else:
            path = paths.state_path("logs", "last-run.log")
        cap = 2 * 1024 * 1024
        try:
            with open(path, "rb") as f:
                f.seek(0, os.SEEK_END)
                size = f.tell()
                start = max(0, size - cap)
                f.seek(start)
                data = f.read()
        except OSError as e:
            return _err("cannot read log %s: %s" % (path, e))
        if start > 0:
            nl = data.find(b"\n")
            if nl != -1:
                data = data[nl + 1:]
        text = data.decode("utf-8", "replace")
        errors = error_slice.extract_errors(text)
        if not errors:
            return _ok(json.dumps({
                "path": path, "error_lines": 0, "note": "no error lines found",
                "tail": text.splitlines()[-20:],
            }))
        return _ok(json.dumps({
            "path": path, "error_lines": len(errors), "errors": "\n".join(errors),
        }))

    if name == "locaility_wait":
        return _tool_wait(args)

    return _err("unknown tool: %s" % name)


def handle_request(req):
    """Process one parsed JSON-RPC 2.0 request dict; returns response dict or None."""
    rid = req.get("id")
    method = req.get("method", "")
    if method.startswith("notifications/") or rid is None:
        return None
    params = req.get("params") or {}
    if method == "initialize":
        proto = params.get("protocolVersion") or "2024-11-05"
        return {
            "jsonrpc": "2.0", "id": rid,
            "result": {
                "protocolVersion": proto,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "locaility", "version": version.kit_version()},
            },
        }
    if method == "ping":
        return {"jsonrpc": "2.0", "id": rid, "result": {}}
    if method == "tools/list":
        return {"jsonrpc": "2.0", "id": rid, "result": {"tools": TOOLS}}
    if method == "tools/call":
        tool = params.get("name", "")
        args = params.get("arguments") or {}
        try:
            result = _call_tool(tool, args)
        except Exception as e:
            result = _err(str(e))
        return {"jsonrpc": "2.0", "id": rid, "result": result}
    return {"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": "Method not found: %s" % method}}


def main():
    for raw in sys.stdin:
        raw = raw.strip()
        if not raw:
            continue
        try:
            req = json.loads(raw)
        except ValueError:
            continue
        resp = handle_request(req)
        if resp is not None:
            sys.stdout.write(json.dumps(resp) + "\n")
            sys.stdout.flush()
    return 0


if __name__ == "__main__":
    sys.exit(main())
