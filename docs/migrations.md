# Interface Versioning and Migrations

This document defines LocAIlity's frozen public interface contracts, the rules
for evolving them safely, and step-by-step upgrade procedures from earlier `0.x`
versions. See [`STABILITY.md`](../STABILITY.md) for the `1.x` stability promise
and deprecation policy, and [`docs/release-checklist.md`](release-checklist.md)
for release verification.

Licensed under the Apache License, Version 2.0. See `LICENSE-DOCS`.

## 1. Frozen Interface Contracts

LocAIlity versions six public interfaces independently. Their normative
machine-readable inventory lives in
[`docs/interface-contract.json`](interface-contract.json) and is enforced in
CI by `cargo xtask check-interface-freeze` and `crates/locaility-cli/tests/interface_freeze.rs`.

| Contract | Key | Current Version | Scope |
| --- | --- | --- | --- |
| Config schema | `config_schema_version` | `1` | `config.json` and `config.toml` |
| Usage database | `usage_db_schema_version` | `4` | `<state_dir>/locaility.db` |
| Queue database | `queue_db_schema_version` | `1` | `<state_dir>/queue.db` |
| Admin HTTP API | `admin_api_version` | `1` | `/admin/*` endpoints and `X-LOCAILITY-API-Version` |
| CLI contract | `cli_contract_version` | `1` | Multi-call binaries, subcommands, and flags |
| MCP contract | `mcp_contract_version` | `1` | 14 stdio JSON-RPC 2.0 tool names and schemas |

### Compatibility Policy

1. **Additive changes within a contract version do not bump the major contract version.**
   Optional config keys, nullable database columns or new tables, optional JSON
   response fields, new `/admin/*` endpoints, new optional CLI flags or
   subcommands, and new MCP tools may ship in patch or minor releases after
   updating `docs/interface-contract.json`.
2. **Breaking changes require three coordinated updates in the same PR:**
   - Bump the corresponding contract version constant in `crates/locaility-core/src/config/schema.rs`.
   - Update `docs/interface-contract.json` to reflect the new contract.
   - Add an explicit upgrade section and rollback notes in `docs/migrations.md`.
3. **Fail-closed forward protection.** Every binary rejects configs and SQLite
   databases whose `schema_version` is newer than what that binary supports,
   preventing silent data corruption on accidental downgrades.

### Inspecting Live Contract Versions

Query the local CLI or the running gateway:

```bash
# CLI (no running gateway required)
locaility version --json

# Live gateway (/admin/version; include Authorization: Bearer $LOCAILITY_ADMIN_TOKEN if enabled)
curl -fsS -i http://127.0.0.1:18765/admin/version
```

Both return the six frozen version integers (`config_schema_version`,
`usage_db_schema_version`, `queue_db_schema_version`, `api_version`,
`cli_contract_version`, and `mcp_contract_version`). `GET /health` also reports
`"api_version": 1`.

## 2. Config Schema Migrations (`config.json` and `config.toml`)

### Upgrading from Unversioned `0.1.x` through `0.8.4`

Pre-freeze `0.x` configs omitted `schema_version`. LocAIlity `0.8.5+` treats a
missing or `null` `schema_version` as legacy version `0` and loads it
transparently in memory as `schema_version: 1`:

- Both `models` shapes remain supported: a JSON map `{ "name": { ... } }` and
  the older array of objects `[ { "name": "...", ... } ]`.
- All existing subsystem blocks (`gateway`, `dashboard`, `slots`, `models`,
  `nodes`, `discovery`, `webhooks`, `resources`, `monitor`, `energy`,
  `queue_store`, `rules`, `harness`, `models_cleanup`) continue working with
  identical defaults.
- Running `locaility update` automatically backs up your existing `config.json`
  and stamps `"schema_version": 1` into the saved file.

To add the version marker manually without re-running `locaility update`:

```bash
STATE="${LOCAILITY_STATE:-$HOME/.local/state/locaility}"
cp "$STATE/config.json" "$STATE/config.json.pre-v1.bak"
jq '. = ({schema_version: 1} + .)' "$STATE/config.json.pre-v1.bak" > "$STATE/config.json"
locaility doctor
```

### Security-Sensitive Config Upgrades from Early `0.x`

- **Admin and node tokens:** Move any legacy literal `gateway.admin_token` or
  inline node token into environment variables (`LOCAILITY_ADMIN_TOKEN`,
  `LOCAILITY_NODE_TOKEN`) and reference them via `admin_token_env` / `token_env`.
- **Non-loopback binds:** Loopback (`127.0.0.1`, `::1`, `localhost`) works with
  zero token setup. Non-loopback binds require an admin token unless
  `gateway.allow_insecure_lan: true` or `--allow-insecure-lan` is explicitly set.
- **Future version rejection:** A config declaring `"schema_version": 2` (or
  higher) fails fast at startup with an explicit error pointing to this guide.
  Downgrading requires restoring your backed-up `config.json` or manually
  removing incompatible fields and lowering `schema_version`.

## 3. SQLite Database Migrations

LocAIlity stores runtime state in two SQLite WAL databases under
`${LOCAILITY_STATE:-~/.local/state/locaility}`:

- `locaility.db` (`usage_db_schema_version = 4`): usage metrics, cloud usage,
  persistent task holds and FIFO task queue, dashboard history samples,
  monitor samples and crash events, energy readings, benchmarks, downloads,
  `model_scorecards`, hierarchical `facet_scorecards`, and joint `harness_scorecards`.
- `queue.db` (`queue_db_schema_version = 1`, mode `0600`): crash-durable
  pending and interrupted prompt metadata for the Live Upcoming panel and
  non-retryable cancel flow.

### Automatic Upgrade Path (`0.x` to `v4`)

| Source State | What Happens on Startup |
| --- | --- |
| Legacy `usage.jsonl` only (`0.1.x`) | Imported once into `locaility.db` and renamed to `usage.jsonl.imported`. |
| `locaility.db` v0 (no `schema_version` table, pre-`task_id` `usage` table) | Missing columns (`agent`, `ttft_ms`, `rounds`, `task_id`, `clean_first_pass`, `cached_prompt_tokens`, `is_retry`) are added via `ALTER TABLE`, indexes and subsystem tables are created, `schema_migrations` records v1..v4, and `schema_version` advances to `4`. All existing rows are preserved. |
| `locaility.db` v1 (`0.2.x` to `0.5.x`) | Additive history, cloud usage, task holds, monitor, energy, benchmarks, downloads, and scorecards tables are created and `schema_version` advances to `4`. |
| `locaility.db` v2 (`0.6.x` to `0.8.4`) | Ensures `benchmarks`, `downloads`, `schema_migrations`, and scorecards tables exist and advances `schema_version` to `4`. |
| `locaility.db` v3 (`0.8.5` to `0.21.3`) | Adds the `harness_scorecards` table keyed by `(node_id, hardware_fingerprint, model_id, harness_id, task_tier)` while keeping `model_scorecards` completely untouched, records v4 in `schema_migrations`, and advances `schema_version` to `4`. |
| `locaility.db` > v4 or `queue.db` > v1 | Startup fails closed with an error naming the observed and supported schema versions so an older binary never corrupts newer data. |

### Backing Up, Compacting, and Resetting Databases (`locaility db`)

Use the built-in `locaility db` subcommand (which talks to `/admin/control/db` when the gateway is running, or operates directly on `<state_dir>` when offline) for transactionally consistent `0600` `VACUUM INTO` snapshots, multi-tier telemetry downsampling + `PRAGMA auto_vacuum = INCREMENTAL` compaction, or idle-gated cluster resets:

```bash
# Inspect SQLite/WAL sizes, auto_vacuum posture, and per-table row counts across local + workers
locaility db status --include-nodes

# Create 0600 online snapshots under <state_dir>/backups/db/<timestamp>/
locaility db backup --include-nodes

# Roll up older telemetry (6h raw -> 5m to 7d -> 1h to 30d) and shrink SQLite + WAL files
locaility db compact --include-nodes

# Back up and reset local + remote worker databases to zero while idle, re-seeding weak priors
llm-use down && locaility db reset --backup --include-nodes --seed-priors --yes
```

Manual `sqlite3 .backup` remains supported as well:

```bash
STATE="${LOCAILITY_STATE:-$HOME/.local/state/locaility}"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
mkdir -p "$STATE/backups/$STAMP"

# Live-safe online backups via sqlite3
sqlite3 "$STATE/locaility.db" ".backup '$STATE/backups/$STAMP/locaility.db'"
[ -f "$STATE/queue.db" ] && sqlite3 "$STATE/queue.db" ".backup '$STATE/backups/$STAMP/queue.db'"
cp "$STATE/config.json" "$STATE/backups/$STAMP/config.json"
```

To roll back: stop the gateway service (`systemctl --user stop locaility-gateway.service`
on Linux), restore `config.json`, `locaility.db`, and `queue.db` (removing any
leftover `*-wal` and `*-shm` files from the failed run), reinstall the previous
binary release, and start the service again.

## 4. `/admin` HTTP API Versioning

- Every response under `/admin/*` includes `X-LOCAILITY-API-Version: 1` (even
  on `400` or `401` responses).
- Clients may optionally send `X-LOCAILITY-API-Version: 1` on requests to pin
  their expected contract. Requests declaring an unsupported version receive
  HTTP `400` with error code `unsupported_api_version` and
  `X-LOCAILITY-API-Version: 1`.
- Call `GET /admin/version` to discover the gateway release string, supported
  API versions, and database/config schema versions before automating against
  the admin surface.
- The frozen set of 30 `/admin/*` endpoints and their HTTP methods is tracked
  in `docs/interface-contract.json` under `admin_api.endpoints`.

## 5. CLI and MCP Migrations

### From Legacy Python `bin/` Wrappers (`0.1.x` to `0.7.1`) to Standalone Rust (`0.7.2+`)

As of `0.7.2`, LocAIlity ships as a single multi-call Rust binary
(`locaility-gateway`) symlinked or copied to seven frozen command names:
`locaility-gateway`, `locaility`, `llm-use`, `llm-ask`, `llm-find`,
`locaility-node`, and `locaility-mcp`. No Python runtime is required.

- If an older install left shell or Python shims in `~/.local/bin`, run
  `scripts/install.sh` (Unix) or `scripts/install.ps1` (Windows) or
  `locaility update` to replace them cleanly with links to `locaility-gateway`.
- All 18 `locaility` subcommands, 14 `llm-use` subcommands, 4 `llm-ask`
  subcommands, 10 `llm-find` subcommands, and 14 MCP tools (`locaility_status`,
  `locaility_list`, `locaility_pick`, `locaility_plan`, `locaility_run`,
  `locaility_ask`, `locaility_unload`, `locaility_skip`, `locaility_usage`,
  `locaility_log_errors`, `locaility_wait`, `locaility_need`,
  `locaility_find_get`, `locaility_challengers`) are frozen in
  `docs/interface-contract.json`.

## 6. Multi-Node Cluster Rolling Upgrades

1. Wait until the target node has zero `in_flight` requests and zero queued
   items (`llm-use wait --for idle`).
2. Back up `config.json` and SQLite databases on the coordinator.
3. Upgrade the coordinator binary first, verify `/health` and `/admin/version`
   report the new release and expected `api_version`, and confirm
   `locaility rules install && locaility rules check` is clean.
4. Sync worker nodes (`locaility-node`) one at a time when idle, confirming
   `/admin/nodes` reports each worker healthy before moving to the next.
5. Keep coordinator and worker nodes on the same `0.8.x` / `1.x` release so
   HMAC signing, hardware capability reporting, and LAN model staging stay in
   lockstep.
