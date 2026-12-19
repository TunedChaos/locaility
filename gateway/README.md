# locaility-gateway (Rust multi-call core)

The production Rust core for LocAIlity: a single stripped binary (`locaility-gateway`) that dispatches by executable name (`argv[0]`: `locaility`, `locaility-node`, `llm-use`, `llm-ask`, `llm-find`, `locaility-mcp`) or subcommand (`kit`, `gateway`, `node`, `use`, `ask`, `find`, `mcp`) to power:

- `locaility-gateway`: the gateway implementing `docs/gateway-spec.md` with an in-process native Rust backend manager (llama.cpp router, vLLM, SGLang, MLX, and remote `locaility-node` calls; no Python subprocess per swap). OpenAI-compatible endpoints plus Anthropic `/v1/messages` and OpenAI Responses `/v1/responses`, a self-contained `/dashboard` page with usage ROI, a secret guard on request bodies, and idle auto-unload (`gateway.idle_timeout_s`).
- `locaility-node`: remote worker agent for multi-node GPU pooling (`docs/distributed.md`).
- `llm-use`: slot/model load, unload, status, `top` (live slot and queue view), `pick <task>`, `run [--json] [--errors-only] [--notify-url URL] [--on-done CMD] -- <cmd>` intensive-task wrapper (builds, tests, media/data/compute jobs; unloads models, captures logs, pushes completion notifications), and daemon lifecycle CLI.
- `llm-ask`: local chat/chain client, `skip` logger, and `usage` SQLite report CLI.
- `llm-find`: workload-based model finder (capability resolution, HF candidate ranking, guarded downloads).
- `locaility-gateway mcp` (`locaility-mcp`): lightweight stdio JSON-RPC 2.0 MCP server exposing `locaility_status`, `locaility_list`, `locaility_pick`, `locaility_run`, `locaility_ask`, `locaility_unload`, `locaility_skip`, `locaility_usage`, `locaility_log_errors`, `locaility_need`, and `locaility_find_get`.
- `locaility` (`kit`): installer, detect, plan, rules, harness, service, setup, doctor, bench, update, version (the Python `bin/locaility` launcher forwards these to this binary).

The Python modules in `src/locaility/` remain as the installer/bootstrap (`locaility`) and the explicit backup gateway (`--gateway python`). Set `LOCAILITY_RUNTIME_HOOK` to override the native Rust controller with a custom hook command.

Source only: the project never ships compiled binaries. The installer builds this crate on your machine (see `INSTALL.md`).

## Build

    cd gateway
    nice -n 19 cargo build --release --locked -j 8

The binary is `target/release/locaility-gateway`. Minimum Rust version: see `rust-version` in `Cargo.toml`.

## Run

    locaility-gateway --config ~/.local/state/locaility/config.json --state-dir ~/.local/state/locaility
    # Or symlinked / subcommand tools:
    llm-use status | llm-ask usage --days 7 | locaility-gateway mcp | locaility-node --host 0.0.0.0 --port 18770

The config may be JSON or TOML (by file extension), with the same keys.

## Test

    cargo test --locked
    cargo clippy --locked --all-targets -- -D warnings
    cd .. && LOCAILITY_GATEWAY_CMD="gateway/target/release/locaility-gateway --config {config} --state-dir {state}" python3 -m unittest tests.test_gateway_http -v
