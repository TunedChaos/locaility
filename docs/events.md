# Events: wait for state changes instead of polling

LocAIlity emits a stream of lifecycle events (slot state, queue, tasks, nodes,
gateway) so agents and coordinators can block on a condition instead of
polling. This is the event surface behind issue #34: every consumer listed
below receives the same event objects over different transports.

The design goal is zero polling. A caller states the condition it cares about
("wait until a slot opens", "wait until this task completes") and the gateway
wakes it when the condition happens, either immediately from the ring buffer or
reactively when a new event arrives.

## Event schema

Every event is a JSON object:

| Field | Meaning |
|---|---|
| `seq` | Monotonic sequence number; use for replay (`since` / `Last-Event-ID`). |
| `ts` | Unix timestamp (seconds, float) when the event was emitted. |
| `type` | Event type, e.g. `slot.open` or `task.completed`. |
| `slot` | Slot name when the event is slot-scoped. |
| `node` | Node name when the event is node-scoped (workers stamp their id). |
| `model` | Model the slot is loading or serving, when applicable. |
| `task_id` | Task hold id (`X-LOCAILITY-Task`), when the event is task-scoped. |
| `request_id` | Gateway request id, when tied to one HTTP request. |
| `free_slots` | Free slot count after the change (slot events). |
| `queued` | Queue depth after the change (queue events). |
| `detail` | Free-form human-readable context (errors, reasons). |

## Event types, aliases, and wildcards

Concrete types: `slot.open`, `slot.idle`, `slot.ready`, `slot.loading`,
`slot.error`, `queue.enqueued`, `queue.drained`, `task.started`,
`task.completed`, `task.failed`, `task.cancelled`, `task.hold.released`,
`node.ready`, `node.up`, `node.down`, `node.draining`, `node.discovered`,
`node.key_changed`, `node.revoked`, `pair.requested`, `pair.approved`,
`pair.rejected`, `pair.expired`, `coordinator.key_changed`,
`model.staged`, `placement.applied`, `placement.released`,
`energy.ups_on_battery`, `energy.ups_on_line`, `gateway.ready`,
`gateway.reloaded`, `gateway.stopping`.

Short aliases expand server-side, so `--for done` and `--for
task.completed,task.failed,task.cancelled` are equivalent:

| Alias | Expands to |
|---|---|
| `open` / `idle` / `ready` / `loading` / `error` | `slot.open` / `slot.idle` / `slot.ready` / `slot.loading` / `slot.error` |
| `drained` | `queue.drained` |
| `completed` / `failed` / `cancelled` | `task.completed` / `task.failed` / `task.cancelled` |
| `done` | `task.completed`, `task.failed`, and `task.cancelled` |
| `draining` | `node.draining` |

Filters also accept trailing-`*` prefix wildcards: `slot.*`, `task.*`,
`node.*`, `energy.*`, and a bare `*` for everything.

## Transports

### GET /events (SSE stream)

Server-Sent Events stream. Send `Accept: text/event-stream`; each event is one
`data: {...}` frame. Reconnect with `Last-Event-ID: <seq>` (or the `since`
query param) to replay from the ring buffer (last 256 events). A keepalive
comment frame is emitted every 30 seconds so idle connections are detectable.

### GET /events/ws (WebSocket)

Same events over WebSocket, including live filter updates: send a filter frame
after connecting and the server pushes only matching events. Useful for
clients that cannot do SSE (browsers, some agent runtimes).

### GET /events/wait (one-shot barrier)

The polling replacement. One HTTP request blocks server-side until an event
matches or the wait times out:

```
GET /events/wait?types=task.completed&task_id=ask-123-456&timeout_s=60&immediate=true
```

Query params: `types` (comma-separated, aliases and wildcards allowed),
`model`, `slot`, `node`, `task_id`, `since`, `timeout_s` (default 60, clamped
server-side to 300), and `immediate` (default true: check the ring buffer
first, then wait for a new event). With no `types`, the gateway waits for its
default set (`slot.open`, `slot.idle`, `queue.drained`).

Response:

```json
{"matched": true, "immediate": false, "timeout": false,
 "event": {"seq": 42, "type": "task.completed", "task_id": "ask-123-456"},
 "seq": 42}
```

### Unix socket (NDJSON)

The gateway also listens on `<state-dir>/events.sock` (mode 0600) and streams
matching events as newline-delimited JSON. Clients may send a filter line
before reading. Same-host processes that want events without TCP or tokens use
this socket.

### Outbound webhooks

Configured webhooks receive POSTed event JSON when matching events occur:

```toml
[[webhooks]]
id = "ci-hook"
url = "https://198.51.100.10:8443/hooks/locaility"   # example; use your host
events = ["task.completed", "task.failed"]
token_env = "LOCAILITY_HOOK_TOKEN"          # bearer token, referenced by name
signing_key_env = "LOCAILITY_HOOK_KEY"      # HMAC-SHA256 request signature
allow_plaintext = false                     # http:// allowed for loopback only
ca_cert = ""                                # optional custom CA bundle
timeout_s = 5.0
```

Manage them at runtime with `GET /admin/webhooks`, `POST /admin/webhooks`,
and `DELETE /admin/webhooks` (admin-authenticated, same as other admin
endpoints). Secrets are always referenced by environment variable name, never
stored in config.

Runtime-registered hooks face an extra lockdown (issue #53): the target host
must be loopback or listed in `gateway.webhook_allowed_hosts` (exact
case-insensitive match, or `*.example.com` wildcards that match subdomains
only), secret env var names must start with `LOCAILITY_WEBHOOK_`, and
`ca_cert` cannot be set (custom CA bundles belong in config.json). Violations
are rejected with 400 before the hook is registered. Static config-file
webhooks are not affected by these restrictions.

### Per-request completion callbacks

A single inference request can ask the gateway to POST its outcome event when
the round finishes, without registering a webhook: send the
`X-LOCAILITY-Callback-Url: <url>` header on the request (plaintext allowed for
loopback hosts only). The callback host must be loopback or listed in
`gateway.webhook_allowed_hosts`; a rejected callback is skipped (the host is
logged, never the URL). `llm-ask --notify-url` sets this header for you; the
gateway posts `task.completed`, `task.failed`, or `task.cancelled` (with
`status: "cancelled"` and `do_not_resubmit: true`) per chain step.

### Worker to coordinator

Workers forward events to the coordinator so one place sees the whole pool:
`slot.*` and `task.*` events plus `node.ready` and `node.draining`. Enable
with the node agent flag `--coordinator-event-url` or the config keys
`gateway.coordinator_event_url` and `gateway.coordinator_signing_key_env`.
The coordinator URL must use https, or plaintext http on a loopback host; to
push plaintext http to a non-loopback coordinator pass `--allow-plaintext`
(the worker refuses to start without it, exit code 2).
The coordinator receives them at `POST /admin/nodes/events` and re-emits them
locally, so `llm-use wait` on the coordinator sees worker events too.

### OS signals

- `SIGHUP` to the gateway: re-read config and emit `gateway.reloaded`.
- `SIGTERM` / `SIGINT`: the gateway emits `gateway.stopping`; a worker emits
  `node.draining` before it stops, so coordinators can shed load gracefully.

## Agent examples

### llm-use wait (CLI)

```sh
# Block until this task finishes (either outcome):
llm-use wait --for done --task ask-123-456

# Block until a specific slot frees up, up to 120 seconds:
llm-use wait --for open --slot s1 --timeout 120

# Follow every slot event as it happens (Ctrl-C to stop):
llm-use wait --for slot.* --stream

# Run a shell command on each matched event:
llm-use wait --for drained --on-event 'notify-send locaility "queue drained"'
```

Exit codes: 0 on a match (or stream close), 124 on wait timeout, 2 on a usage
or connection error. `--json` prints the raw payload; `--on-event CMD` runs via
`sh -c` with `LOCAILITY_EVENT_JSON` and `LOCAILITY_EVENT_TYPE` exported.

### llm-ask (CLI)

```sh
# Gateway posts task.completed/task.failed to this URL per step:
llm-ask qwen4 --notify-url http://192.0.2.10:8080/hooks/run "summarize this"

# Local completion hook, success or failure:
llm-ask qwen4 --on-done 'echo "done: $LOCAILITY_TASK_STATUS"' "summarize this"
```

`--on-done` runs after the last step with `LOCAILITY_TASK_STATUS` (`ok`,
`cancelled`, or `error`), `LOCAILITY_MODEL`, and `LOCAILITY_TASK_ID` set. It is
best-effort and never changes the exit code (`llm-ask` exits `6` without
retrying when a queued prompt is cancelled by the user).

### MCP: locaility_wait

MCP clients call the `locaility_wait` tool instead of looping over `locaility_status`:

```json
{"name": "locaility_wait",
 "arguments": {"for": ["task.completed"], "task_id": "ask-123-456", "timeout_s": 60}}
```

It accepts `for` (array) or `types` (comma string), plus `model`, `slot`,
`node`, `task_id`, `since`, `timeout_s`, and `immediate`, and returns the same
wait payload as `GET /events/wait`. Use it to wait on task completion without
spending a tool call per poll.