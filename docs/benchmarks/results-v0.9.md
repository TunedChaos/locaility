<!-- docs/benchmarks/results-v0.9.md -->
<!-- SPDX-License-Identifier: Apache-2.0 -->

# Real-Hardware Local Benchmark Results (`v0.9.x`)

This report records reproducible real-hardware measurements of the 12-task deterministic suite in [`docs/benchmarks/ab-tasks.json`](ab-tasks.json) executed through `locaility-gateway` in `iterate` mode (`--mode local --max-rounds 5 --max-tokens 2400`, temperature `0.0`).

Two local model tiers were measured back-to-back on the same two-node LAN setup to show both large-tier local capability and how LocAIlity's separated ROI accounting isolates retry churn when a small triage model hits coding limits.

## 1. Anonymized Hardware and Test Configuration

- **Coordinator workstation (Linux `x86_64`):** 16-core desktop CPU, 64 GiB RAM, 24 GiB discrete GPU (`slot1`, role `general`, 20.4 GiB effective budget under `shared` reserves).
- **LAN worker node (Linux `x86_64`, `locaility-node`):** 12-core desktop CPU, 8 GiB discrete GPU (`worker-gpu`, role `small`, 6.0 GiB effective budget, authenticated and signed LAN transport).
- **Gateway and runtime:** `locaility-gateway` `v0.9.1` managing `llama.cpp` slots; each model was warmed in its target slot before timing began and unloaded via `llm-use down` between arms.
- **Pricing reference:** Standard reference rates of `3.0 USD / 1M` uncached input tokens (`0.3 USD / 1M` cached input) and `15.0 USD / 1M` output tokens. No external cloud API calls were made during this local-only measurement run.

## 2. Tier Comparison Summary

| Metric | Large Tier (35B-A3B MoE, 4-bit, local 24 GiB GPU) | Small Tier (0.6B dense, 2.65 GiB, LAN 8 GiB worker GPU) |
| --- | ---: | ---: |
| Deterministic pass rate | **12 / 12 (100.0%)** | **3 / 12 (25.0%)** |
| First-pass pass rate | 11 / 12 (91.7%) | 1 / 12 (8.3%) |
| Tasks rescued by `iterate` fix loop | 1 (`debug-cache-ttl` on round 2) | 2 (`docs-changelog`, `docs-cli-help` on round 2) |
| Total rounds (retry rounds) | 13 (1 retry) | 50 (38 retries) |
| First-pass tokens (in / out / cached) | 1,897 / 9,504 / 143 | 1,656 / 17,420 / 53 |
| Retry tokens (in / out / cached) | 849 / 755 / 277 | 39,234 / 62,288 / 24,967 |
| Retry token share (`retry_ratio`) | **12.3%** (1,604 / 13,005 tok) | **84.2%** (101,522 / 120,598 tok) |
| Total wall time (12 tasks) | **56.71 s** (4.73 s / task avg) | **428.20 s** (35.68 s / task avg; 5.33 s avg on passing tasks) |
| Gross cloud-equivalent upper bound (`first_pass`) | `$0.1479` | `$0.2661` |
| Retry churn excluded from savings (`retry`) | `$0.0131` | `$0.9846` |
| Cloud escalations / net cloud spend | 0 / `$0.0000` | 0 (local-only cap) / `$0.0000` |

### Key Takeaways

1. **Large-tier local coding is fast and self-correcting:** The 35B-A3B MoE model passed all 12 tasks in 56.71 seconds total (4.73 s average per task). One debugging task (`debug-cache-ttl`) failed `rustc` verification on round 1 and passed cleanly on round 2 after receiving only the deterministic compiler/test error output.
2. **Small-tier triage models excel at bounded formatting, not multi-constraint Rust:** Routed transparently over LAN to the secondary 8 GiB worker GPU, the 0.6B model passed `refactor-guard-clauses` on round 1 (6.54 s) and both documentation tasks (`docs-changelog` in 4.32 s and `docs-cli-help` in 5.11 s) on round 2 once the verifier flagged missing tokens or line-width limits, while exhausting all 5 rounds on 9 heavier Rust coding/debugging/review tasks.
3. **Separated ROI accounting prevents inflated savings:** On the 0.6B arm, retry churn (`$0.9846`, 84.2% of tokens) was 3.7x larger than first-pass volume (`$0.2661`). Because LocAIlity tracks `first_pass` and `retry` tokens separately in `locaility.db` and excludes retry churn from savings estimates, dashboards and reports stay honest even when a model struggles.
4. **Tier routing matters:** Using `llm-use pick` / `auto` routing to send triage and formatting to the `small` tier and coding, debugging, and code review to the `large` tier keeps retry churn low while keeping the primary GPU free for heavy passes.

## 3. Per-Task Breakdown: Large Tier (35B-A3B MoE, Local 24 GiB GPU)

| Task ID | Category | Pass | Rounds | First-Pass In / Out (Cached) | Retry In / Out (Cached) | Wall Time |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| `code-semver` | coding | yes | 1 | 116 / 1,115 (0) | 0 / 0 (0) | 6.27 s |
| `code-ratelimit` | coding | yes | 1 | 132 / 942 (13) | 0 / 0 (0) | 5.32 s |
| `code-json-escape` | coding | yes | 1 | 114 / 1,319 (13) | 0 / 0 (0) | 6.88 s |
| `debug-offbyone` | debugging | yes | 1 | 156 / 895 (13) | 0 / 0 (0) | 4.83 s |
| `debug-utf8-slice` | debugging | yes | 1 | 164 / 920 (13) | 0 / 0 (0) | 5.05 s |
| `debug-cache-ttl` | debugging | yes | 2 | 281 / 1,134 (13) | 849 / 755 (277) | 10.48 s |
| `refactor-guard-clauses` | refactoring | yes | 1 | 245 / 516 (13) | 0 / 0 (0) | 2.74 s |
| `refactor-dedup-linear` | refactoring | yes | 1 | 125 / 570 (13) | 0 / 0 (0) | 3.22 s |
| `refactor-config-parse` | refactoring | yes | 1 | 103 / 614 (13) | 0 / 0 (0) | 3.27 s |
| `review-sql-injection` | review | yes | 1 | 199 / 269 (13) | 0 / 0 (0) | 1.78 s |
| `docs-changelog` | docs | yes | 1 | 149 / 406 (13) | 0 / 0 (0) | 2.37 s |
| `docs-cli-help` | docs | yes | 1 | 113 / 804 (13) | 0 / 0 (0) | 4.43 s |
| **Total** | **12 tasks** | **12 / 12** | **13** | **1,897 / 9,504 (143)** | **849 / 755 (277)** | **56.71 s** |

## 4. Per-Task Breakdown: Small Tier (0.6B Dense, LAN 8 GiB Worker GPU)

| Task ID | Category | Pass | Rounds | First-Pass In / Out (Cached) | Retry In / Out (Cached) | Wall Time |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| `code-semver` | coding | no | 5 | 102 / 2,400 (0) | 5,168 / 9,600 (3,264) | 69.08 s |
| `code-ratelimit` | coding | no | 5 | 118 / 1,599 (8) | 5,814 / 6,369 (3,637) | 43.88 s |
| `code-json-escape` | coding | no | 5 | 100 / 1,190 (11) | 3,730 / 7,613 (2,304) | 46.80 s |
| `debug-offbyone` | debugging | no | 5 | 132 / 1,076 (3) | 4,400 / 9,600 (2,727) | 57.31 s |
| `debug-utf8-slice` | debugging | no | 5 | 145 / 2,400 (5) | 5,130 / 9,600 (3,310) | 65.06 s |
| `debug-cache-ttl` | debugging | no | 5 | 250 / 2,400 (5) | 4,339 / 7,549 (2,809) | 53.01 s |
| `refactor-guard-clauses` | refactoring | yes | 1 | 210 / 1,324 (3) | 0 / 0 (0) | 6.54 s |
| `refactor-dedup-linear` | refactoring | no | 5 | 102 / 652 (6) | 2,998 / 3,873 (1,986) | 23.08 s |
| `refactor-config-parse` | refactoring | no | 5 | 89 / 2,400 (3) | 5,586 / 3,599 (3,424) | 31.78 s |
| `review-sql-injection` | review | no | 5 | 178 / 929 (3) | 1,674 / 3,587 (1,276) | 22.16 s |
| `docs-changelog` | docs | yes | 2 | 131 / 319 (3) | 227 / 566 (131) | 4.32 s |
| `docs-cli-help` | docs | yes | 2 | 99 / 731 (3) | 168 / 332 (99) | 5.11 s |
| **Total** | **12 tasks** | **3 / 12** | **50** | **1,656 / 17,420 (53)** | **39,234 / 62,288 (24,967)** | **428.20 s** |

## 5. Reproducing on Your Hardware

```sh
# Warm your configured model, run the 12-task deterministic suite, then unload:
llm-use load <large-model>
./scripts/bench-ab.sh \
  --mode local \
  --gateway-url http://127.0.0.1:18765 \
  --model <large-model> \
  --max-rounds 5 \
  --max-tokens 2400 \
  --out large-results.json

llm-use down
llm-use load <small-model>
./scripts/bench-ab.sh \
  --mode local \
  --gateway-url http://127.0.0.1:18765 \
  --model <small-model> \
  --max-rounds 5 \
  --max-tokens 2400 \
  --out small-results.json
llm-use down
```

See [`docs/benchmark-ab.md`](../benchmark-ab.md) for the task definitions, deterministic verification rules, and optional `--mode cloud` comparison arm.

## 6. Two-Host Load Balancing, KV-Prefix Affinity, and Virtual Pool Validation (`v0.9.4`)

Measured on `locaility-gateway` `v0.9.4` across the same two-node LAN setup (local 24 GiB GPU `slot1` + LAN 8 GiB worker GPU `worker-gpu`, authenticated LAN transport) with default `gateway.load_balancing.mode: "adaptive"` (`min_samples: 3`).

### 6.1 Adaptive Throughput Convergence (Replicated 0.6B Model)

Both GPUs held a live replica of the 0.6B model (`max_concurrency: 1` per slot). After 4 concurrent warmup pairs (`samples = 4` per replica), EWMA telemetry converged on the real hardware speed ratio:

| Slot | Hardware | Measured EWMA Decode | Samples | Sequential Independent Prompts Routed (6 total) | Route Header | Mean / p95 Wall Latency |
| --- | --- | ---: | ---: | ---: | --- | ---: |
| `slot1` | Local 24 GiB GPU | **416.1 tok/s** | 4 | **6 / 6 (100%)** | `adaptive` | 92.8 ms / 100.2 ms |
| `worker-gpu` | LAN 8 GiB worker GPU | **176.8 tok/s** | 4 | 0 / 6 (used on parallel bursts) | `adaptive` | (overflow / parallel capacity) |

### 6.2 Multi-Turn KV-Prefix Affinity vs Prefix-Agnostic Weighted Dispatch

Two concurrent 5-turn conversations with distinct ~2,800-token system prompts were interleaved with alternating submission order across both warm 0.6B replicas (`10` measured follow-up turns per arm, `28,035` total prompt tokens per arm):

| Metric | Arm A: `weighted` (`prefix_affinity: false`) | Arm B: `adaptive` (`prefix_affinity: true`) | Improvement |
| --- | ---: | ---: | ---: |
| Route header distribution | `weighted`: 10 / 10 | `affinity`: **10 / 10 (100% follow-up hits, 0 spills)** | Exact prefix pinning |
| Prompt tokens served from KV cache | 25,123 / 28,035 (**89.6%**) | 27,900 / 28,035 (**99.5%**) | +9.9 pp (+2,777 cached tok) |
| Mean prompt prefill time (`prompt_ms`) | 37.6 ms | **22.9 ms** | **-39.1%** |
| p95 prompt prefill time (`prompt_ms`) | 155.2 ms | **37.6 ms** | **-75.8% (4.1x faster)** |
| Mean wall latency | 245.1 ms | **156.7 ms** | **-36.1%** |
| p95 wall latency | 336.8 ms | **219.6 ms** | **-34.8%** |

### 6.3 Heterogeneous Virtual Model Pool (`quality_first` Overflow)

A virtual pool (`"pool:code"`, `strategy: "quality_first"`, `overflow_wait_ms: 400`, `advertise_in_models: true`) spanned the 35B-A3B MoE model on the local 24 GiB GPU (`slot1`) as primary and the 0.6B model on the LAN 8 GiB worker GPU (`worker-gpu`) as secondary:

| Scenario | Requested Model | `X-LOCAILITY-Pool` | `X-LOCAILITY-Resolved-Model` | Target Slot | `X-LOCAILITY-Route` | Wall Latency |
| --- | --- | --- | --- | --- | --- | ---: |
| Model discovery (`GET /v1/models`) | `pool:code` advertised (`owned_by: "local-pool"`) | n/a | n/a | n/a | n/a | n/a |
| Idle request | `pool:code` | `pool:code` | Large tier (35B-A3B) | `slot1` | `single-slot` | 643.8 ms |
| Concurrent burst (primary, 320 tok) | `pool:code` | `pool:code` | Large tier (35B-A3B) | `slot1` | `single-slot` | 2,108.0 ms |
| Concurrent burst (overflow, +250 ms) | `pool:code` | `pool:code` | Small tier (0.6B) | `worker-gpu` | `pool-overflow` | **413.3 ms** |

During the concurrent burst, the secondary request bypassed an estimated ~1.86 s queue wait behind the primary generation and completed on the LAN worker GPU in 413.3 ms, incrementing `/admin/queue` `load_balancing.pool_overflows` cleanly.
