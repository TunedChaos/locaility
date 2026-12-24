LocAIlity lets you block on a condition instead of asking "done yet?" over and over. You state what you are waiting for (a free slot, a completed task, a drained queue) and the gateway wakes you when it happens, either immediately from its ring buffer or reactively when a new event arrives.

Canonical spec: [docs/events.md](https://github.com/flyingmongoose/locaility/blob/main/docs/events.md)

## Why waiting beats polling

| Polling loop | Event wait |
|---|---|
| Repeated status calls, one per interval | One call that blocks server-side |
| Latency is bounded by the interval | Woken as soon as the event fires |
| Burns requests while idle | Keepalive frames keep idle connections detectable |
| Each poll can cost an MCP tool call | One tool call for the whole wait |

## Event object

Every event is one JSON object with these fields:

| Field | Meaning |
|---|---|
| `seq` | Monotonic sequence number, used for replay |
| `ts` | Unix timestamp in seconds (float) |
| `type` | e.g. `slot.open`, `task.completed` |
| `slot` / `node` / `model` | Scope of the event |
| `task_id` | Task hold id (`X-LOCAILITY-Task`) |
| `request_id` | Gateway request id |
| `free_slots` / `queued` | Counts after the change |
| `detail` | Human-readable context |

Concrete types: `slot.open`, `slot.idle`, `slot.ready`, `slot.loading`, `slot.error`, `queue.enqueued`, `queue.drained`, `task.started`, `task.completed`, `task.failed`, `task.cancelled`, `task.hold.released`, `node.ready`, `node.up`, `node.down`, `node.draining`, `node.discovered`, `download.scheduled`, `download.started`, `download.completed`, `download.failed`, `energy.ups_on_battery`, `energy.ups_on_line`, `gateway.ready`, `gateway.reloaded`, `gateway.stopping`.

Short aliases expand server-side (`done` = completed + failed + cancelled; `cancelled` = `task.cancelled`), and filters accept trailing-`*` wildcards: `slot.*`, `task.*`, `node.*`, `energy.*`, or a bare `*`.

## Blocking wait from the CLI

```sh
# Block until this task finishes, either outcome:
llm-use wait --for done --task ask-123-456

# Block until a slot frees up, up to 120 seconds:
llm-use wait --for open --slot s1 --timeout 120

# Follow every slot event live (Ctrl-C to stop):
llm-use wait --for slot.* --stream

# Run a command on each matched event:
llm-use wait --for drained --on-event 'notify-send locaility "queue drained"'
```

Exit codes: `0` on match or stream close, `124` on wait timeout, `2` on usage or connection error. `--json` prints the raw payload; `--on-event CMD` runs through `sh -c` with `LOCAILITY_EVENT_JSON` and `LOCAILITY_EVENT_TYPE` exported.

## Blocking wait from MCP

Agents call the `locaility_wait` tool instead of looping over `locaility_status`:

```json
{"name": "locaility_wait",
 "arguments": {"for": ["task.completed"], "task_id": "ask-123-456", "timeout_s": 60}}
```

Arguments: `for` (array) or `types` (comma string), plus `model`, `slot`, `node`, `task_id`, `since`, `timeout_s`, and `immediate`. It returns the same payload as the HTTP barrier below, so a timeout comes back as a structured result with `"timeout": true` rather than a thrown error or an empty poll.

## Transports

### One-shot barrier: GET /events/wait

```
GET /events/wait?types=task.completed&task_id=ask-123-456&timeout_s=60&immediate=true
```

Query params: `types` (comma-separated, aliases and wildcards allowed), `model`, `slot`, `node`, `task_id`, `since`, `timeout_s` (default 60, clamped server-side to 300), and `immediate` (default true: check the ring buffer first, then wait for a new event). With no `types`, the gateway waits on its default set: `slot.open`, `slot.idle`, `queue.drained`.

Response shape:

```json
{"matched": true, "immediate": false, "timeout": false,
 "event": {"seq": 42, "type": "task.completed", "task_id": "ask-123-456"},
 "seq": 42}
```

### Stream: GET /events (SSE)

Send `Accept: text/event-stream`; each event is one `data: {...}` frame. Reconnect with `Last-Event-ID: <seq>` or the `since` query param to replay from the ring buffer (last 256 events). A keepalive comment frame is emitted every 30 seconds.

### Stream: GET /events/ws (WebSocket)

Same events for clients that cannot do SSE. Send a filter frame after connecting and the server pushes only matching events, so filters can change while the socket is open.

### Same-host: `<state-dir>/events.sock` (NDJSON)

The gateway listens on a Unix domain socket at mode 0600 and streams matching events as newline-delimited JSON. Clients may send a filter line before reading. Use this for local processes that want events without TCP or tokens.

## Signed outgoing webhooks

Static hooks live in config:

```toml
[[webhooks]]
id = "ci-hook"
url = "https://198.51.100.10:8443/hooks/locaility"   # example address
events = ["task.completed", "task.failed"]
token_env = "LOCAILITY_HOOK_TOKEN"          # bearer token by env var name
signing_key_env = "LOCAILITY_HOOK_KEY"      # HMAC-SHA256 request signature
allow_plaintext = false                     # http:// allowed for loopback only
ca_cert = ""                                # optional custom CA bundle
timeout_s = 5.0
```

Manage at runtime with admin-authenticated `GET /admin/webhooks`, `POST /admin/webhooks`, and `DELETE /admin/webhooks/{id}`. Secrets are always referenced by environment variable name and never stored in config.

Runtime-registered hooks face extra lockdown: the target host must be loopback or listed in `gateway.webhook_allowed_hosts` (exact case-insensitive match, or a leading wildcard for subdomains), secret env var names must start with `LOCAILITY_WEBHOOK_`, and `ca_cert` cannot be set. Violations are rejected with 400 before registration. Static config-file hooks are unaffected. See [[Security, Licensing, and Contributing|Security-Licensing-and-Contributing]].

## Per-request completion callbacks

No webhook registration needed: send `X-LOCAILITY-Callback-Url: <url>` on a single inference request. The callback host must be loopback or in `gateway.webhook_allowed_hosts`; a rejected callback is skipped and the host is logged, never the URL.

```sh
# Gateway posts task.completed / task.failed / task.cancelled per chain step (plaintext allowed on loopback; use https otherwise):
llm-ask qwen4 --notify-url http://127.0.0.1:8080/hooks/run "summarize this"

# Local shell hook after the last step:
llm-ask qwen4 --on-done 'echo "done: $LOCAILITY_TASK_STATUS"' "summarize this"

# Heavy job wrapper: unload models, capture log, print only sliced error lines on failure:
llm-use run --errors-only --notify-url http://127.0.0.1:8080/hooks/build -- cargo test
```

`--on-done` runs with `LOCAILITY_TASK_STATUS` (`ok` or `error`), `LOCAILITY_MODEL`, and `LOCAILITY_TASK_ID` set. It is best-effort and never changes the exit code. MCP agents can pair `locaility_run` with `locaility_log_errors` to read only the sliced error lines from `<state-dir>/logs/last-run.log`; see [[CLI and MCP Reference|CLI-and-MCP-Reference]].

## Worker to coordinator forwarding

Workers forward `slot.*`, `task.*`, `node.ready`, and `node.draining` events so one place sees the whole pool.

- Node agent flag: `--coordinator-event-url`
- Config keys: `gateway.coordinator_event_url`, `gateway.coordinator_signing_key_env`
- The coordinator URL must be https, or plaintext http on a loopback host; pushing plaintext http to a non-loopback coordinator requires `--allow-plaintext`, otherwise the worker refuses to start with exit code 2.

The coordinator receives them at `POST /admin/nodes/events` and re-emits them locally, so `llm-use wait` run on the coordinator sees worker events too. See [[Multi-Node and Distributed|Multi-Node-and-Distributed]].

## OS signals

- `SIGHUP` to the gateway: re-read config, emit `gateway.reloaded`.
- `SIGTERM` / `SIGINT`: gateway emits `gateway.stopping`; a worker emits `node.draining` first so coordinators can shed load gracefully.

## Related pages

- [[CLI and MCP Reference|CLI-and-MCP-Reference]]
- [[Agent Platforms and Rules|Agent-Platforms-and-Rules]]
- [[Multi-Node and Distributed|Multi-Node-and-Distributed]]
- [[Troubleshooting and FAQ|Troubleshooting-and-FAQ]]
- [[Architecture and Hybrid Workflow|Architecture-and-Hybrid-Workflow]]
