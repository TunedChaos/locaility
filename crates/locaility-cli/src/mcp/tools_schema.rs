// crates/locaility-cli/src/mcp/tools_schema.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! JSON Schema definitions for the ten core runtime MCP tools.

use serde_json::{json, Value};

pub(in crate::mcp) fn definitions() -> Value {
    json!([
        {
            "name": "locaility_status",
            "description": "Inspect runtime, gateway URL, loaded model slots, and active request queue.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        },
        {
            "name": "locaility_list",
            "description": "List configured local models, tier, download state, and where each is currently loaded.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        },
        {
            "name": "locaility_pick",
            "description": "Pick the best configured local model or multi-step strategy (single, chain, parallel) for a prompt/task considering tier, context window, historical performance, and swap cost.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "Task or workload hint (e.g. triage, log, summarize, writing, code, reasoning)."},
                    "tier": {"type": "string", "enum": ["small", "medium", "large"]},
                    "allow_swap": {"type": "boolean", "description": "Allow evicting a larger warm model in an occupied slot (default false)."},
                    "prompt": {"type": "string", "description": "Optional prompt text used to estimate context size and complexity."},
                    "min_context": {"type": "integer", "description": "Optional minimum context window required (tokens)."},
                    "plan": {"type": "boolean", "description": "Return a full multi-step StrategyPlan (single_small, single_large, chain, or parallel)."},
                    "allow_chain": {"type": "boolean", "description": "Allow multi-model draft->critique->revise chain plans when swap cost is justified."},
                    "optimize": {"type": "string", "enum": ["accuracy", "speed", "cost", "balanced", "eco"], "description": "Optional optimization profile override (accuracy, speed, cost, balanced, eco)."},
                    "harness": {"type": "string", "description": "Optional coding harness ID or 'auto' / 'auto:<edit|build|review|unattended|triage>' selector."},
                    "subtasks": {"type": "array", "items": {"type": "string"}, "description": "Optional independent subtask hints for parallel fan-out planning."}
                }
            }
        },
        {
            "name": "locaility_run",
            "description": "Unload loaded local models (unless keep_loaded=true), run a resource-intensive command (build, test, container, media, data, or compute job) niced, capture combined output to a log file, fire optional webhooks/hooks, and return structured completion status without polling.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": {"type": "array", "items": {"type": "string"}, "minItems": 1, "description": "Executable and arguments to run."},
                    "log_path": {"type": "string", "description": "Optional log path (default <state-dir>/logs/last-run.log)."},
                    "keep_loaded": {"type": "boolean", "description": "Keep local models warm instead of unloading first (default false)."},
                    "nice": {"type": "integer", "description": "Unix nice level (default 10; 0 disables nice)."},
                    "tail": {"type": "integer", "description": "Tail lines included in completion result (default 40)."},
                    "errors_only": {"type": "boolean", "description": "On failure, include sliced error lines (error_slice) instead of relying on the raw tail."},
                    "notify_url": {"type": "string", "description": "Optional webhook URL POSTed on completion."},
                    "notify_token_env": {"type": "string", "description": "Env var holding bearer token for notify_url."},
                    "on_done": {"type": "string", "description": "Optional shell command run on completion."}
                },
                "required": ["command"]
            }
        },
        {
            "name": "locaility_ask",
            "description": "Send a prompt (or a concurrent multi-node `subtasks` DAG/batch) to configured local models and return cleaned output(s).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "model": {"type": "string", "description": "Configured model name, 'auto', or 'auto:<task>' (optional when `subtasks` is provided)."},
                    "prompt": {"type": "string", "description": "Prompt text (or shared task context when `subtasks` is provided)."},
                    "subtasks": {"type": "array", "description": "Optional concurrent DAG/batch subtasks across 1..N nodes (objects with id, prompt, role, tier, model, node, slot, strict_pin, depends_on, or '[id=]role:prompt' strings)."},
                    "task_id": {"type": "string", "description": "Optional batch task id when `subtasks` is provided."},
                    "fail_fast": {"type": "boolean", "description": "Abort remaining batch siblings immediately on first failure (default false: settle independent siblings, skip dependents)."},
                    "allow_lan_stage": {"type": "boolean"},
                    "allow_tier_downgrade": {"type": "boolean"},
                    "node": {"type": "string", "description": "Optional target node name (X-LOCAILITY-Node)."},
                    "slot": {"type": "string", "description": "Optional target slot name (X-LOCAILITY-Slot)."},
                    "strict_pin": {"type": "boolean", "description": "Fail fast with 503 if target node/slot is unavailable instead of failing over."},
                    "system": {"type": "string"},
                    "files": {"type": "array", "items": {"type": "string"}},
                    "max_tokens": {"type": "integer"},
                    "temp": {"type": "number"},
                    "json_mode": {"type": "boolean"},
                    "tag": {"type": "string"},
                    "task": {"type": "string"},
                    "tier": {"type": "string", "enum": ["small", "medium", "large"]},
                    "optimize": {"type": "string", "enum": ["accuracy", "speed", "cost", "balanced", "eco"], "description": "Optional optimization profile override (accuracy, speed, cost, balanced, eco)."},
                    "agent": {"type": "string", "description": "Calling-agent name for usage tagging; defaults to locaility-mcp."},
                    "allow_swap": {"type": "boolean"},
                    "down": {"type": "boolean", "description": "Unload models and stop backends after answering."}
                }
            }
        },
        {
            "name": "locaility_unload",
            "description": "Unload one local model or all models (and optionally abort an active in-flight slot/request_id or stop local backends while keeping the gateway running).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "model": {"type": "string"},
                    "all": {"type": "boolean"},
                    "down": {"type": "boolean"},
                    "abort": {"type": "string", "description": "Optional active slot name/UUID or request_id (`req_...`) to abort immediately in flight via POST /admin/live/{target}/cancel."},
                    "reason": {"type": "string", "description": "Optional cancellation reason when `abort` is specified."}
                }
            }
        },
        {
            "name": "locaility_skip",
            "description": "Record a non-local model skip in the SQLite usage database.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent": {"type": "string"},
                    "reason": {"type": "string", "enum": ["trivial", "live-call", "voice", "current-facts", "model-unavailable", "other"]},
                    "tag": {"type": "string"}
                },
                "required": ["agent", "reason"]
            }
        },
        {
            "name": "locaility_usage",
            "description": "Return local vs skipped usage report from locaility.db.",
            "inputSchema": {
                "type": "object",
                "properties": {"days": {"type": "integer", "description": "Lookback days (default 7)."}}
            }
        },
        {
            "name": "locaility_log_errors",
            "description": "Return the error slice (error_slice) of a saved run log instead of the raw log. Defaults to the log written by llm-use run (<state-dir>/logs/last-run.log); reads at most the last 2 MiB. When the log holds no error lines, says so and includes the last 20 lines.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Log file path (default <state-dir>/logs/last-run.log)."}
                }
            }
        },
        {
            "name": "locaility_wait",
            "description": "Block until a gateway event matches the filter (event types, model, slot, node, task id) or the server-side wait timeout expires. Returns the matched event JSON, or a timeout notice. Use instead of polling for task completion (issue #34).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "for": {"type": "array", "items": {"type": "string"}, "description": "Event types to wait for (e.g. task.completed, task.failed, task.cancelled). Empty waits for the gateway default (slot open/idle, queue drained)."},
                    "types": {"type": "string", "description": "Comma-separated event types; alternative to `for`."},
                    "model": {"type": "string", "description": "Only match events for this model."},
                    "slot": {"type": "string", "description": "Only match events for this slot."},
                    "node": {"type": "string", "description": "Only match events from this node."},
                    "task_id": {"type": "string", "description": "Only match events for this task id."},
                    "since": {"type": "integer", "description": "Only match events after this sequence number."},
                    "timeout_s": {"type": "number", "description": "Server-side wait timeout in seconds (default 60, clamped server-side)."},
                    "immediate": {"type": "boolean", "description": "Check current state before waiting (default true)."}
                }
            }
        }
    ])
}
