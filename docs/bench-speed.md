<!-- docs/bench-speed.md -->
# `locaility bench speed`: Unified Throughput Benchmark

`locaility bench speed` measures model throughput in a single command so raw offline numbers and live gateway numbers can be compared side by side (issue #85).

The existing two-argument challenger form is unchanged:

```bash
locaility bench INCUMBENT CHALLENGER --role ROLE
```

`speed` is a reserved subcommand name. To benchmark a challenger against an incumbent that is literally named `speed`, use `--` before the model names:

```bash
locaility bench -- speed CHALLENGER --role ROLE
```

## Modes

### Raw mode (`--mode raw`)

Runs offline through `llama-bench --offline` against files already in the local HF hub cache. Cache resolution reads `refs/main` first (falling back to the newest snapshot directory), sums the sizes of all shards when a model is split, and excludes `mmproj` and `mtp` files. Configured `llama-bench`-compatible flags from `defaults` and each model's `preset` (`n-gpu-layers`, `device`, `threads`, `override-tensor`, `flash-attn`, `cache-type-k`, `cache-type-v`, `load-mode`, `lazy-mode`, `n-cpu-moe`) are forwarded so hybrid or PLE models match their served layout.

Each row records:

- backend and build
- quantization
- resolved file size on disk
- dense vs MoE architecture
- prompt processing and token generation throughput (tok/s)
- standard deviation across repetitions
- generic GPU class and memory, never the local hostname

### Served mode (`--mode served`)

Runs against the live gateway, reusing `crates/locaility-domain/src/bench/stream.rs` and the effective serving settings (`models.ini` for llama.cpp, or runtime flags for vLLM, SGLang, and MLX):

- one untimed 1-token warmup request per model before repetition 0 so cold model loading does not contaminate `pp_tok_s` or `pp_ttft_ms`
- KV prefix cache busting via `cache_prompt: false` plus a per-repetition nonce
- time to first token measured from the first non-empty content or reasoning delta
- decode-only `tg_tok_s` (`(tokens - 1) / ((elapsed - ttft) / 1000)`) or backend `timings.predicted_per_second` when present
- optional backend `timings` block stored as a cross-check in `details_json`
- slot locality attribution from `X-LOCAILITY-Slot` so models served on remote worker slots are labeled `remote` instead of inheriting local GPU metadata
- automatic `1 Hz` power windows (`GET /admin/energy/sample?node=local|<worker>` in `served` mode, direct local sensors + UPS in `raw` mode) with a short pre-run idle tare (`active_wall_w = max(0, wall_w - idle_wall_w)`), recording `idle_wall_w`, `median_wall_w`, `active_wall_w`, `peak_wall_w`, `wall_wh`, `active_wall_wh`, `joules_per_token`, `cost_per_kwh`, `cost_per_kwh_source`, and `electricity_cost_usd` (defaulting to the `$0.16/kWh` USD reference rate when `energy.cost_per_kwh` is unset) under `details.energy` when UPS wall-power telemetry is active
- embedding-only models are skipped cleanly

## CLI commands

```bash
locaility bench speed [MODEL...] [--mode raw|served|both] [--repeats N]
                      [--pp N] [--tg N] [--now] [--dry-run] [--json]
locaility bench speed show [MODEL...] [--json]
locaility bench speed export --out PATH [--format json|csv]
```

With no model arguments, every eligible model in `config.json` is evaluated. `--dry-run --json` prints the resolved execution plan as JSON. `show` prints the most recent stored results per `(model, mode)`. `export` writes a scrubbed copy for sharing.

## Configuration

Optional keys live under `bench.speed` in `config.json`.

| Key | Default | Meaning |
| --- | --- | --- |
| `window_start` | `"02:00"` | Start of the overnight window |
| `window_end` | `"08:00"` | End of the overnight window |
| `modes` | `"both"` | `raw`, `served`, or `both` |
| `repeats` | `5` | Repetitions per measurement |
| `pp` | `512` | Prompt tokens |
| `tg` | `128` | Generated tokens |
| `nice` | `19` | Lowest scheduling priority |
| `busy_timeout_s` | `1800` | Stop waiting for an idle gateway after this long |

## Safety and privacy

- No downloads. Missing local cache files or optional tools skip cleanly with a reason.
- Runs default to the configured quiet-hours window (`preferences.quiet_hours`, or explicit `bench.speed.window_start..window_end` overrides) unless `preferences.heavy_gpu` is `anytime`. Pass `--now` to run outside the window.
- Raw runs execute under `nice -n` at the configured priority.
- Busy waiting uses chunked `/events/wait` polls of at most 300 seconds each up to `busy_timeout_s`. In-flight or queued requests are never cancelled.
- Before unloading local slots or starting probes, `bench speed` acquires an exclusive local task hold via `POST /admin/tasks/{id}/hold` (released on exit via `POST /admin/tasks/{id}/release`, with owner PID crash expiry) so incoming inference requests queue safely instead of competing for GPU VRAM during `llama-bench` or swapping models mid-repetition.
- Slot snapshots, unloads, and restores apply only to local slots (`node == "local"`) by explicit slot name. `{"all": true}` is never used, so remote workers are never disturbed. When the local host started idle, benchmark-loaded local slots are cooperatively unloaded at the end of the run.
- Served benchmark requests send `X-LOCAILITY-Agent: locaility-bench` (excluded from usage, ROI, history, strategy, and `effort_events` aggregates), record `server_pp_ttft_ms`, `server_tg_ttft_ms`, `queue_wait_ms`, and `contended` in `details`, and fall back to `timings.prompt_ms` or `elapsed_ms` when no content delta precedes stream end.
- `bench speed export` normalizes `details.energy` electricity pricing to the shared `$0.16/kWh` USD reference baseline (`cost_per_kwh: 0.16`, `cost_per_kwh_source: "default_reference_usd"`) so personal utility tariffs never leak, and fails closed if any scrub rule still matches (`cargo xtask scrub` patterns, local hostname, and optional `scripts/scrub-extra.txt`).

## Profile support

| Profile | Raw | Served |
| --- | --- | --- |
| `llamacpp-single` | `llama-bench --offline` | Live gateway (`models.ini` flags) |
| `cpu` | `llama-bench --offline -ngl 0` | Live gateway (`n-gpu-layers = 0`) |
| `multi-gpu` (`vllm` / `sglang`) | Detects installed `vllm` / `sglang` tool (never installs) | Live gateway (OpenAI-compatible stream) |
| `mlx-apple` | Detects `mlx_lm.benchmark` (never installs) | Live gateway (OpenAI-compatible stream) |
| `distributed` | Skipped (out of scope for now) | Live gateway when explicitly targeted |

## Display and screenshots

- Model finder: `llm-find challengers` shows latest served/raw throughput with mode and date.
- Dashboard: `GET /admin/bench/speed` feeds the Speed benchmarks card, showing `"measured YYYY-MM-DD"` badges or a visible `"Sample data"` banner when placeholders are active.
- Screenshots: `dashboard/scripts/capture-readme-screenshots.mjs` (`npm --prefix dashboard run screenshots`) supports `--bench-results PATH`, `--state-dir PATH`, and `--sample` (visible `"Sample data"` fallback inside the generated PNGs).
- Published real-hardware results: see [docs/benchmarks/results-v0.10.md](benchmarks/results-v0.10.md) and the scrubbed JSON export [docs/benchmarks/speed-v0.10.8.json](benchmarks/speed-v0.10.8.json).

---

Apache License, Version 2.0 (see `LICENSE-DOCS`).
