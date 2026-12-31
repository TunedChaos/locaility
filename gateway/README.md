# locaility-gateway (Rust multi-call core)

The production Rust core for LocAIlity: a single stripped binary (`locaility-gateway`) that dispatches by executable name (`argv[0]`: `locaility`, `locaility-node`, `llm-use`, `llm-ask`, `llm-find`, `locaility-mcp`) or subcommand (`kit`, `gateway`, `node`, `use`, `ask`, `find`, `mcp`) to power:

- `locaility-gateway`: the gateway implementing `docs/gateway-spec.md` with an in-process native Rust backend manager (llama.cpp router, vLLM, SGLang, MLX, and remote `locaility-node` calls; no Python subprocess per swap). OpenAI-compatible endpoints plus Anthropic `/v1/messages` and OpenAI Responses `/v1/responses`, a self-contained `/dashboard` page with usage ROI, a secret guard on request bodies, and idle auto-unload (`gateway.idle_timeout_s`).
- `locaility-node`: remote worker agent for multi-node GPU pooling (`docs/distributed.md`).
- `llm-use`: slot/model load, unload, status, `top`/`tui` (interactive terminal UI), `pick <task>`, `run [--json] [--errors-only] [--notify-url URL] [--on-done CMD] -- <cmd>` intensive-task wrapper (builds, tests, media/data/compute jobs; unloads models, captures logs, pushes completion notifications), and daemon lifecycle CLI.
- `llm-ask`: local chat/chain client, `skip` logger, and `usage` SQLite report CLI.
- `llm-find`: workload-based model finder (capability resolution, HF candidate ranking, guarded downloads).
- `locaility-gateway mcp` (`locaility-mcp`): lightweight stdio JSON-RPC 2.0 MCP server (with optional `--read-only` mode) exposing all 23 tools (`locaility_status`, `locaility_list`, `locaility_pick`, `locaility_plan`, `locaility_profile`, `locaility_run`, `locaility_ask`, `locaility_unload`, `locaility_skip`, `locaility_usage`, `locaility_log_errors`, `locaility_wait`, `locaility_need`, `locaility_find_get`, `locaility_challengers`, `locaility_find_manage`, `locaility_doctor`, `locaility_config`, `locaility_service`, `locaility_harness`, `locaility_node`, `locaility_rules`, and `locaility_telemetry`).
- `locaility` (`kit`): installer (`--role primary|worker|both`), `detect`, `plan`, `profile`, `node` (four-quadrant local/SSH worker lifecycle), `rules` (`check`/`audit`/`install`/`remove`), `hook`/`hooks`, `harness`, `secret`, `tui`/`top`, `service` (`--gateway`/`--node`/`--all`, `--user`/`--system`, `loginctl` linger checks), `setup`, `doctor`, `bench`, `monitor`, `energy`, `review-packet`, `release-notes`, `completions`, `update` (`--self`), `update-check`, and `version` (the thin POSIX `bin/locaility` checkout wrapper forwards to this binary).

Standalone Rust only (zero Python dependency; legacy `--gateway python` was retired in `0.7.2`, last shipped in `v0.7.0`). Set `LOCAILITY_RUNTIME_HOOK` to override the native Rust controller with a custom hook command.

Signed prebuilt release binaries (Linux `x86_64`/`aarch64`, macOS `arm64`, Windows `x86_64`) are published on GitHub Releases with `SHA256SUMS`, SLSA build provenance attestations, and a rendered Homebrew `locaility.rb` formula. Building from source remains a first-class option via `--from-source` (see `INSTALL.md`).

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
    cd .. && ./scripts/check-interface-freeze.sh && ./scripts/check-docs-sync.sh && ./scripts/check-no-python.sh && ./scripts/check-file-size.sh
