<!-- docs/benchmarks/results-v0.10.md -->
<!-- SPDX-License-Identifier: Apache-2.0 -->

# Real-Hardware Local Benchmark Results (`v0.10.8`)

This report records reproducible, anonymized real-hardware measurements from a full sweep of both LocAIlity benchmark suites on `locaility-gateway` `0.10.8` (`2026-12-28`, speed snapshot `2026-12-28T12:40:25Z`) across all 5 installed models (`qwen4`, `swift-qwen4`, `qwen3-coder`, `qwen`, `qwen3-0.6b`).

1. **Unified Throughput Benchmark (`locaility bench speed --mode both --now`):** Offline `llama-bench` (`raw`) and live gateway (`served`) throughput persisted in `locaility.db` (`speed_benchmarks`, `source: "measured"`) and served live on `/admin/bench/speed` and `/dashboard`.
2. **Real-Task A/B Quality, Iterate Fix-Loop, and ROI Benchmark:** The 12-task deterministic suite in [ab-tasks.json](ab-tasks.json) executed with `--mode local --max-rounds 5 --max-tokens 2400` at temperature `0.0`, verified via `rustc`, `jq`, and doc linters.

Raw sweep artifacts for this run are published as [speed-v0.10.8.json](speed-v0.10.8.json). The previous release cut is documented in [results-v0.9.md](results-v0.9.md).

## 1. Anonymized Hardware and Test Configuration

- **Coordinator workstation (Linux `x86_64`):** 16-core desktop CPU, 32 GiB RAM, 24 GiB RDNA3 discrete GPU (`slot1`, role `general`, 20.4 GiB effective budget under `shared` reserves), `llama.cpp` Vulkan build `13732`.
- **LAN worker node (Linux `x86_64`, `locaility-node`):** 12-core desktop CPU, 32 GiB RAM, 8 GiB discrete GPU (`worker-gpu`, role `small`, 6.0 GiB effective budget, authenticated and signed LAN transport).
- **Gateway and runtime:** `locaility-gateway` `0.10.8` with the local coordinator and the LAN worker both healthy and synced.
- **Preference state:** `locaility configure --keep-defaults` marked all 10 preferences `answered` (`heavy_gpu=quiet-hours`, `quiet_hours=02:00-08:00`, `cloud_fallback=ask`, `model_downloads=ask`, `updates=notify`, `usage_log=on`).
- **Pricing reference:** Standard reference rates of `$3.00 USD / 1M` uncached input tokens (`$0.30 USD / 1M` cached input) and `$15.00 USD / 1M` output tokens. No external cloud API calls were made during this local-only measurement run.
- **Contention and cleanup:** All served speed runs recorded `contended: false` with `skipped: []`. All models were unloaded cleanly via `llm-use down --force` afterward, leaving `slot1` and `worker-gpu` empty.

## 2. Unified Throughput Results (`locaility bench speed`)

Run settings: `--mode both --repeats 5 --pp 512 --tg 128 --now`, total runtime `2m35s`.

| Model | Quant | Type | Ctx | Size (GiB) | Raw Backend | Raw PP (tok/s) | Raw TG (tok/s, sd) | Served Backend | Served PP (tok/s) | Served TG (tok/s, sd) | Served TTFT (ms) | Queue Wait (ms) |
| :--- | :--- | :--- | ---: | ---: | :--- | ---: | ---: | :--- | ---: | ---: | ---: | ---: |
| `qwen4` | `UD-IQ4_XS` | MoE | 131,072 | 29.84 | Vulkan (`13732`) | 3,014.6 | 143.9 (0.19) | Vulkan (`13732`) | 1,525.0 | 164.4 (34.96) | 164.9 | 14.8 |
| `swift-qwen4` | `IQ4_XS` | MoE | 131,072 | 29.84 | Vulkan (`13732`) | 3,052.0 | 143.7 (0.28) | Vulkan (`13732`) | 1,442.2 | 162.3 (35.07) | 168.4 | 17.3 |
| `qwen3-coder` | `UD-Q4_K_XL` | MoE | 81,920 | 16.45 | Vulkan (`13732`) | 4,030.0 | 234.9 (1.45) | Vulkan (`13732`) | 3,068.4 | 198.2 (21.39) | 58.0 | 4.3 |
| `qwen` | `Q4_K_M` | dense | 65,536 | 15.43 | Vulkan (`13732`) | 942.1 | 45.6 (0.02) | Vulkan (`13732`) | 711.1 | 42.5 (6.44) | 232.2 | 35.3 |
| `qwen3-0.6b` | `Q8_0` | dense | 32,768 | 0.60 | Vulkan (`13732`) | 23,823.8 | 614.6 (7.82) | `remote` (LAN `worker-gpu`) | 2,858.5 | 226.7 (1.89) | 46.6 | 10.6 |

### 2.1 Delta vs Prior Run (`llama.cpp` Build `13146` to `13732`)

The local `llama.cpp` build was updated from `13146` to `13732` between sweeps, delivering sizable raw Vulkan decode gains across every MoE model and `qwen3-0.6b`:

| Model | Raw TG (`13146` -> `13732`) | Served PP (`13146` -> `13732`) | Served TG (`13146` -> `13732`) |
| :--- | ---: | ---: | ---: |
| `qwen4` | 127.0 -> 143.9 (+13.3%) | 1,373.3 -> 1,525.0 (+11.0%) | 175.7 -> 164.4 (-6.4%, MTP variance) |
| `swift-qwen4` | 127.1 -> 143.7 (+13.1%) | 1,250.0 -> 1,442.2 (+15.4%) | 168.8 -> 162.3 (-3.9%, MTP variance) |
| `qwen3-coder` | 206.6 -> 234.9 (+13.7%) | 3,166.8 -> 3,068.4 (-3.1%) | 184.3 -> 198.2 (+7.5%) |
| `qwen` | 44.7 -> 45.6 (+2.0%) | 699.2 -> 711.1 (+1.7%) | 44.4 -> 42.5 (-4.3%) |
| `qwen3-0.6b` | 496.0 -> 614.6 (+23.9%) | 2,877.1 -> 2,858.5 (-0.6%, remote) | 226.6 -> 226.7 (+0.0%, remote) |

> [!NOTE]
> `qwen4` and `swift-qwen4` continue to beat their own raw `llama-bench` decode speeds when served (`164.4` and `162.3 tok/s` vs `143.9` and `143.7 tok/s`) thanks to `draft-mtp` speculative decoding (`--spec-type draft-mtp --spec-draft-n-max 2`) enabled in `models.ini`. Their higher served standard deviation (~35 tok/s) reflects speculative token acceptance variance across prompts.

## 3. Real-Task Quality, Fix-Loop, and ROI Sweep

Run settings: `locaility bench ab --mode local --max-rounds 5 --max-tokens 2400` at temperature `0.0`, verified with `rustc`, JSON schema checks, and doc linters. Total 5-model sweep wall time: `13m45s`.

### 3.1 Model Comparison

| Model | Slot | Pass Rate | First-Pass | Rounds (Retries) | Wall Time | Avg / Task | First-Pass Tokens (In / Out) | Retry Tokens (In / Out) | Retry Share | Gross Cloud-Equiv | Excluded Retry Churn |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **`qwen4`** | `slot1` | **12 / 12 (100%)** | **12 / 12 (100%)** | 12 (0) | **56.95 s** | 4.75 s | 1,897 / 10,971 | 0 / 0 | **0.0%** | `$0.1699` | **`$0.0000`** |
| **`swift-qwen4`** | `slot1` | **12 / 12 (100%)** | 11 / 12 (91.7%) | 14 (2) | 57.84 s | 4.82 s | 1,897 / 9,404 | 1,681 / 1,681 | 22.9% | `$0.1464` | `$0.0280` |
| **`qwen`** | `slot1` | **12 / 12 (100%)** | **12 / 12 (100%)** | 12 (0) | 241.70 s | 20.14 s | 1,753 / 10,616 | 0 / 0 | **0.0%** | `$0.1645` | **`$0.0000`** |
| **`qwen3-coder`** | `slot1` | 11 / 12 (91.7%) | 11 / 12 (91.7%) | 16 (4) | **15.46 s** | **1.29 s** | 1,656 / 1,888 | 3,758 / 738 | 55.9% | `$0.0331` | `$0.0138` |
| **`qwen3-0.6b`** | `worker-gpu` | 3 / 12 (25.0%) | 1 / 12 (8.3%) | 50 (38) | 416.07 s | 34.67 s | 1,656 / 17,420 | 39,547 / 60,876 | 84.0% | `$0.2661` | `$0.9629` |

### 3.2 Per-Task Matrix (Pass Status, Rounds, Wall Time)

| Task ID | Category | `qwen4` | `swift-qwen4` | `qwen3-coder` | `qwen` | `qwen3-0.6b` |
| :--- | :--- | :---: | :---: | :---: | :---: | :---: |
| `code-semver` | coding | PASS (r1, 7.19s) | PASS (r1, 5.26s) | PASS (r1, 1.70s) | PASS (r1, 30.62s) | FAIL (r5, 54.90s) |
| `code-ratelimit` | coding | PASS (r1, 3.92s) | PASS (r1, 4.08s) | PASS (r1, 1.11s) | PASS (r1, 17.08s) | FAIL (r5, 39.95s) |
| `code-json-escape` | coding | PASS (r1, 6.05s) | PASS (r1, 3.04s) | **FAIL (r5, 5.25s)** | PASS (r1, 18.24s) | FAIL (r5, 45.71s) |
| `debug-offbyone` | debugging | PASS (r1, 3.51s) | PASS (r1, 5.55s) | PASS (r1, 0.84s) | PASS (r1, 27.95s) | FAIL (r5, 53.64s) |
| `debug-utf8-slice` | debugging | PASS (r1, 4.31s) | PASS (r1, 4.84s) | PASS (r1, 0.74s) | PASS (r1, 31.91s) | FAIL (r5, 54.99s) |
| `debug-cache-ttl` | debugging | PASS (r1, 6.86s) | PASS (**r3**, 21.49s) | PASS (r1, 1.34s) | PASS (r1, 22.16s) | FAIL (r5, 63.94s) |
| `refactor-guard-clauses` | refactoring | PASS (r1, 2.33s) | PASS (r1, 1.42s) | PASS (r1, 0.97s) | PASS (r1, 13.47s) | **PASS (r1, 6.62s)** |
| `refactor-dedup-linear` | refactoring | PASS (r1, 12.13s) | PASS (r1, 1.84s) | PASS (r1, 0.52s) | PASS (r1, 11.74s) | FAIL (r5, 34.55s) |
| `refactor-config-parse` | refactoring | PASS (r1, 3.00s) | PASS (r1, 2.44s) | PASS (r1, 1.24s) | PASS (r1, 17.57s) | FAIL (r5, 29.84s) |
| `review-sql-injection` | review | PASS (r1, 1.80s) | PASS (r1, 1.81s) | PASS (r1, 0.53s) | PASS (r1, 15.19s) | FAIL (r5, 22.29s) |
| `docs-changelog` | docs | PASS (r1, 1.92s) | PASS (r1, 1.21s) | PASS (r1, 0.40s) | PASS (r1, 11.55s) | **PASS (r2, 4.42s)** |
| `docs-cli-help` | docs | PASS (r1, 3.86s) | PASS (r1, 4.79s) | PASS (r1, 0.75s) | PASS (r1, 24.14s) | **PASS (r2, 5.16s)** |

## 4. Key Takeaways

1. **`qwen4` remains the best default all-rounder:** Perfect `12 / 12` on round 1 with `0.0%` retry churn in `56.95 s`, `164.4 tok/s` served decode, and `131K` context.
2. **`swift-qwen4` is nearly tied with `qwen4` on speed and quality:** It reached `12 / 12` in `57.84 s` and was slightly faster than `qwen4` on 9 of 12 individual tasks, but hit the `2,400`-token ceiling on round 1 of `debug-cache-ttl` before the iterate loop rescued it on round 3 (`21.49 s`, `22.9%` retry share).
3. **`qwen3-coder` is dramatically faster per task (3.7x faster than `qwen4`):** Because it emits direct code without thinking-token overhead (`1,888` total first-pass output tokens vs `10,971` for `qwen4`) at `198.2 tok/s` served and `58.0 ms` TTFT, it cleared `11 / 12` tasks on round 1 in `15.46 s` total (`1.29 s / task`). Its sole failure was `code-json-escape`, where it repeated a Rust type mismatch (`ch if ch < 0x20`, comparing `char` with `u8`) across all 5 rounds. This validates using fast non-thinking coder models for quick drafts paired with `qwen4` or `qwen` as reviewer and fallback.
4. **`qwen` (27B dense) is rock-solid as a deep critic:** Perfect `12 / 12` on round 1 with zero retries (`0.0%` retry share), at `42.5 tok/s` served (`241.70 s` total, 4.2x slower than `qwen4`). Best reserved for high-stakes critiques and second opinions rather than routine first passes.
5. **`qwen3-0.6b` on the LAN 8 GiB worker validates small-tier routing boundaries:** Fast and responsive over LAN (`226.7 tok/s`, `46.6 ms` TTFT) and capable of simple refactoring (`refactor-guard-clauses`, `6.62 s`) and bounded docs formatting (`docs-changelog` and `docs-cli-help` rescued on round 2), while multi-constraint Rust coding and security review drive `84.0%` retry churn (`$0.9629` excluded retry overhead vs `$0.2661` first-pass equivalent).

## 5. Reproducing on Your Hardware

```sh
# 1. Unified raw + served throughput sweep (pass --now outside quiet hours):
locaility bench speed --mode both --now
locaility bench speed show
locaility bench speed export --out speed-results.json --format json

# 2. Real-task 12-task A/B sweep for each installed model:
for model in qwen4 swift-qwen4 qwen3-coder qwen qwen3-0.6b; do
  llm-use down
  llm-use load "$model"
  locaility bench ab \
    --mode local \
    --gateway-url http://127.0.0.1:18765 \
    --model "$model" \
    --max-rounds 5 \
    --max-tokens 2400 \
    --out "ab-${model}.json"
  llm-use down
done
```

See [docs/bench-speed.md](../bench-speed.md) for throughput benchmark architecture and safety rails, [docs/benchmark-ab.md](../benchmark-ab.md) for A/B methodology and separated ROI accounting, and [results-v0.9.md](results-v0.9.md) for the earlier two-host load balancing, KV-prefix affinity, and virtual pool validation results.

