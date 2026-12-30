<!-- docs/benchmark-ab.md -->
<!-- SPDX-License-Identifier: Apache-2.0 -->

# Real-Task A/B Benchmark and Transparent ROI Accounting

LocAIlity measures hybrid local-first work transparently rather than claiming that every local token equals a saved cloud dollar. In `iterate` mode, a local model may spend multiple rounds fixing compiler errors or test failures before producing a verified result, or it may exhaust `--max-rounds` and escalate a short failure summary to a cloud model. Counting local fix-loop retry tokens as cloud savings would overstate savings.

## How LocAIlity Separates ROI Overhead

Every request recorded in `usage.db` carries a `pass_kind` (`first_pass`, `retry`, `escalation`, or `unknown`), an optional `task_id`, and a `round` counter (inferred automatically from `X-LOCAILITY-Pass-Kind` / `X-LOCAILITY-Round` headers or repeated requests for the same `X-LOCAILITY-Task`).

- **First-pass local work (`first_pass`):** Initial local generation tokens. Priced at reference cloud input/output rates, this yields the **gross cloud-equivalent upper bound** (the ceiling of what an equivalent single-shot cloud run would cost if zero cloud retries were needed).
- **Fix-loop retry churn (`retry`):** Tokens spent in local fix rounds (`round >= 2`). Reported separately as `retry_tokens`, `retry_ratio` (share of total local tokens spent retrying), and `est_retry_churn_usd` so retry overhead never inflates estimated savings.
- **Cloud escalations (`escalation` / `llm-ask skip`):** Work explicitly routed or escalated to a cloud model. Reported as `cloud_tokens` and `est_cloud_spend_usd` alongside `local_share_pct` and `warm_hit_rate`.

All `/admin/usage`, `llm-ask usage`, and `/dashboard` views label dollar figures as **gross upper-bound estimates** next to retry churn and net cloud spend. See [docs/dashboard.md](dashboard.md) for the API and UI fields.

## Benchmark Suite and Methodology

The reproducible 12-task routine benchmark lives in [`docs/benchmarks/ab-tasks.json`](benchmarks/ab-tasks.json) (driven by [`scripts/bench-ab.sh`](../scripts/bench-ab.sh)), and the 8-task **Tier 2 Hard** deterministic suite lives in [`docs/benchmarks/ab-tasks-hard.json`](benchmarks/ab-tasks-hard.json) (driven by the zero-Python multi-provider SSE runner [`scripts/bench-cloud.mjs`](../scripts/bench-cloud.mjs) and chart renderer [`scripts/bench-charts.mjs`](../scripts/bench-charts.mjs)). For unified raw and served throughput benchmarking (`locaility bench speed`), see [`docs/bench-speed.md`](bench-speed.md).

### Task Mix (12 Deterministic Tasks)

- **Coding (3):** `code-semver` (SemVer parser and comparator), `code-ratelimit` (token bucket rate limiter), `code-json-escape` (RFC 8259 JSON string escaper).
- **Debugging (3):** `debug-offbyone` (binary search edge cases), `debug-utf8-slice` (safe UTF-8 boundary truncation), `debug-cache-ttl` (TTL expiration and eviction).
- **Refactoring (3):** `refactor-guard-clauses` (nested conditionals to flat early returns), `refactor-dedup-linear` (`O(n^2)` to `O(n)` order-preserving deduplication with timing assertion), `refactor-config-parse` (key-value config parser with duplicate and error handling).
- **Review and Docs (3):** `review-sql-injection` (structured JSON security/reliability review identifying SQL injection, unwrap panic, and missing HTTP timeout), `docs-changelog` (structured Markdown release notes with strict punctuation constraints), `docs-cli-help` (bounded-width plain-text CLI help covering flags and exit codes).

### Verification Rules

Every task uses a deterministic verifier with zero LLM-as-a-judge subjectivity:

- **Rust coding/debugging/refactoring (`rust_test`):** Compiled with `rustc --edition=2021 --test` against an embedded unit-test harness and executed.
- **Code review (`json_review`):** Validated with `jq` for schema validity and all required bug categories with non-empty fix descriptions.
- **Documentation (`markdown_changelog`, `cli_help`):** Checked for required headings/tokens, absence of forbidden punctuation, and line-length bounds (`<= 88` chars for CLI help).

In `local` mode (`iterate`), each failing round feeds only the deterministic verifier error output back to the local model up to `--max-rounds` (default `5`), and optionally escalates a concise failure summary to `--cloud-url` / `--cloud-model` if all local rounds fail. In `cloud` mode, each task runs once directly against the configured OpenAI-compatible cloud endpoint.

### Reproducing the Benchmark

```sh
# Local arm (LocAIlity gateway in iterate mode):
./scripts/bench-ab.sh \
  --mode local \
  --gateway-url http://127.0.0.1:18765 \
  --model <your-local-model> \
  --max-tokens 2400 \
  --out local-results.json

# Cloud-only arm (any OpenAI-compatible cloud endpoint):
export OPENAI_API_KEY=...
./scripts/bench-ab.sh \
  --mode cloud \
  --cloud-url https://api.openai.com \
  --cloud-model <cloud-model-id> \
  --max-tokens 2400 \
  --out cloud-results.json

# Hybrid local + live cloud escalation arm:
./scripts/bench-ab.sh \
  --mode local \
  --model <your-local-model> \
  --cloud-url https://api.openai.com \
  --cloud-model <cloud-model-id> \
  --max-tokens 2400 \
  --out hybrid-results.json
```

## Reference Hardware and Configuration

Measured on a single consumer desktop workstation running Linux (`x86_64`):

- **GPU:** 24 GiB consumer desktop GPU (single warm GPU slot, 20.4 GiB effective slot budget under `shared` reserves)
- **CPU / RAM:** 16-core desktop CPU, 64 GiB system RAM
- **Runtime:** `llama.cpp` managed by `locaility-gateway`
- **Local model:** 35B-A3B MoE coding/reasoning model (4-bit quantization, warm in `slot1`)
- **Benchmark settings:** `--mode local --max-rounds 5 --max-tokens 2400`, temperature `0.0`, reference cloud pricing `3.0 USD / 1M` input tokens (`0.3 USD / 1M` cached input) and `15.0 USD / 1M` output tokens, reference wall electricity rate `$0.16 / kWh` USD (`DEFAULT_BENCH_COST_PER_KWH = 0.16`)

## Measured Local Results (12 Tasks)

| Task ID | Category | Pass | Rounds | First-Pass In / Out (Cached) | Retry In / Out | Cloud In / Out | Wall Time |
|---|---|---|---:|---:|---:|---:|---:|
| `code-semver` | coding | yes | 1 | 116 / 995 (13) | 0 / 0 | 0 / 0 | 5.11 s |
| `code-ratelimit` | coding | yes | 1 | 132 / 870 (13) | 0 / 0 | 0 / 0 | 4.94 s |
| `code-json-escape` | coding | yes | 1 | 114 / 886 (13) | 0 / 0 | 0 / 0 | 4.75 s |
| `debug-offbyone` | debugging | yes | 1 | 156 / 1,019 (13) | 0 / 0 | 0 / 0 | 5.64 s |
| `debug-utf8-slice` | debugging | yes | 1 | 164 / 884 (13) | 0 / 0 | 0 / 0 | 4.98 s |
| `debug-cache-ttl` | debugging | yes | 1 | 281 / 2,318 (13) | 0 / 0 | 0 / 0 | 12.66 s |
| `refactor-guard-clauses` | refactoring | yes | 1 | 245 / 478 (241) | 0 / 0 | 0 / 0 | 2.48 s |
| `refactor-dedup-linear` | refactoring | yes | 1 | 125 / 601 (13) | 0 / 0 | 0 / 0 | 3.56 s |
| `refactor-config-parse` | refactoring | yes | 1 | 103 / 614 (13) | 0 / 0 | 0 / 0 | 3.30 s |
| `review-sql-injection` | review | yes | 1 | 199 / 370 (195) | 0 / 0 | 0 / 0 | 2.16 s |
| `docs-changelog` | docs | yes | 1 | 149 / 364 (145) | 0 / 0 | 0 / 0 | 2.05 s |
| `docs-cli-help` | docs | yes | 1 | 113 / 1,108 (13) | 0 / 0 | 0 / 0 | 6.20 s |
| **Total** | **12 tasks** | **12 / 12 (100%)** | **12 (0 retries)** | **1,897 / 10,507 (698)** | **0 / 0** | **0 / 0** | **57.89 s** |

### Aggregate Comparison (Measured Local vs Modeled Cloud-Only Reference)

> [!NOTE]
> The cloud-only column below is a **modeled reference baseline** pricing the exact same prompt and completion token volume at standard `3.0 USD / 1M` input and `15.0 USD / 1M` output rates, assuming 100% single-pass cloud accuracy and zero cloud retries. No external cloud API was invoked during this offline reference run; run `scripts/bench-ab.sh --mode cloud` with your own API key to record live cloud latency and exact provider token counts.

| Metric | LocAIlity Local (`iterate`, measured) | Cloud-Only Reference (modeled at 3 / 15 USD per 1M) |
|---|---:|---:|
| Deterministic pass rate | 12 / 12 (100.0%) | 12 / 12 (modeled 100%) |
| First-pass pass rate | 12 / 12 (100.0%) | 12 / 12 (modeled) |
| Cloud escalations | 0 | 12 (all tasks) |
| Local first-pass tokens (in / out) | 1,897 / 10,507 | 0 / 0 |
| Local fix-loop retry tokens (in / out) | 0 / 0 (0.0% retry ratio) | 0 / 0 |
| Net cloud tokens spent (in / out) | 0 / 0 | 1,897 / 10,507 |
| Total wall-clock time (12 tasks) | 57.89 s (4.82 s / task avg) | Provider-dependent |
| Net cloud spend | `$0.0000` | `$0.1614` (gross reference) |
| Gross cloud-equivalent upper bound | `$0.1614` | N/A |
| Retry churn cost excluded from savings | `$0.0000` | N/A |

### Notes on Retry Churn Under Tighter Token Budgets or Smaller Models

For the `v0.11` (measured on `v0.11.3` and `v0.11.5`, current on `v0.11.6+`) **39-run profile-tuned multi-variant Local vs. Cloud vs. LocAIlity Hybrid comparison and model buyer's guide** (`--use-profile --posture balanced` across 6 local and LAN worker GPU runs on 5 open-weight models, 30 cloud variants on Google Gemini 3 & 4, OpenAI GPT-5, Anthropic Claude 4 & 5, and OpenRouter DeepSeek, and 3 live Hybrid escalation arms starting at `20/20` for `$0.0019`), see [`docs/benchmarks/cloud-comparison-v0.11.md`](benchmarks/cloud-comparison-v0.11.md), [`docs/benchmarks/cloud-comparison-v0.11.json`](benchmarks/cloud-comparison-v0.11.json), and the compiled SLSA-attested community leaderboard at [`TunedChaos/locaility-benchmarks`](https://github.com/TunedChaos/locaility-benchmarks). When UPS wall-power telemetry is active on the serving node, `scripts/bench-cloud.mjs`, `locaility bench`, and `locaility bench speed` automatically record a `1 Hz` pre-run idle tare and per-task wall-power window (`idle_wall_w`, `median_wall_w`, `active_wall_w`, `peak_wall_w`, `wall_wh`, `active_wall_wh`, `joules_per_token`), price `electricity_cost_usd` using `--cost-per-kwh <usd>`, else `energy.cost_per_kwh` from gateway config, else the **`$0.16/kWh` USD reference default** (`cost_per_kwh_source: "default_reference_usd"`), and `scripts/bench-charts.mjs` renders `bench-energy-efficiency.png`. Local runs can be scrubbed to numbers-only v1 schema JSON (retaining physical `W`, `Wh`, and `J/tok` while stripping personal `cost_per_kwh`, `currency`, and UPS serials) and submitted as an opt-in draft PR with `locaility bench submit <REPORT_JSON>` (`--dry-run` previews without writing or sending anything); `TunedChaos/locaility-benchmarks` then derives `est_electricity_cost_usd` in `leaderboard-v1.json` at the same `$0.16/kWh` USD reference baseline (`reference_cost_per_kwh_usd: 0.16`).

For the earlier `v0.10.10` / `v0.11.0` **20-task `4K` unprofiled baseline comparison**, see [`docs/benchmarks/cloud-comparison-v0.10.md`](benchmarks/cloud-comparison-v0.10.md) and the sanitized dataset [`docs/benchmarks/cloud-comparison-v0.10.json`](benchmarks/cloud-comparison-v0.10.json).

For the `v0.10.8` 5-model local sweep combining `locaility bench speed` (`raw` and `served` throughput) with full 12-task `scripts/bench-ab.sh` runs across `qwen4`, `swift-qwen4`, `qwen3-coder`, `qwen`, and `qwen3-0.6b`, see [`docs/benchmarks/results-v0.10.md`](benchmarks/results-v0.10.md) (and the scrubbed throughput export [`docs/benchmarks/speed-v0.10.8.json`](benchmarks/speed-v0.10.8.json)).

For the earlier `v0.9.x` multi-tier measurement comparing a large-tier 35B-A3B MoE model on a local 24 GiB GPU (`12 / 12` passed in `56.71 s`, `1` retry round, `12.3%` retry ratio, `$0.0131` excluded retry churn) against a small-tier 0.6B dense model routed over LAN to an 8 GiB worker GPU (`3 / 12` passed, `38` retry rounds, `84.2%` retry ratio, `$0.9846` excluded retry churn), plus two-host adaptive load balancing, KV-prefix affinity, and virtual pool overflow validation, see [`docs/benchmarks/results-v0.9.md`](benchmarks/results-v0.9.md).

In an earlier calibration run where `debug-cache-ttl` hit the 2,400-token reasoning ceiling on round 1 before emitting the closing code block, the deterministic `rustc` verifier caught the truncated output and triggered a second local round (`550` retry input tokens, `1,016` retry output tokens), which passed cleanly on round 2 (`19.95 s` total, zero cloud escalation). Under LocAIlity's separated ROI accounting, retry tokens are always isolated as `retry` overhead (`est_retry_churn_usd`) rather than added to the gross cloud-equivalent savings figure, keeping reported savings honest even when smaller local models need 2 to 5 fix rounds.
