<!-- docs/benchmarks/cloud-comparison-v0.10.md -->
<!-- SPDX-License-Identifier: Apache-2.0 -->

# Local vs. Direct Cloud vs. LocAIlity Hybrid Benchmark (`v0.10.10` / `v0.11.0`, Archived `4K` Baseline)

> [!NOTE]
> **Superseded by [`cloud-comparison-v0.11.md`](cloud-comparison-v0.11.md):** This page archives the initial `4K` flat-cap baseline (`v0.10.10` / `v0.11.0`, 24 runs) before per-model parameter profiles were rolled out across all labs. For the latest **39-run profile-tuned multi-variant benchmark, distributed LAN worker metrics, retina PNG charts, and model buyer's guide**, see [`cloud-comparison-v0.11.md`](cloud-comparison-v0.11.md) and the compiled community leaderboard at [`TunedChaos/locaility-benchmarks`](https://github.com/TunedChaos/locaility-benchmarks).

This report publishes reproducible, sanitized real-hardware and direct-API measurements comparing **5 local models** served via `locaility-gateway` (`$0` API fees), **18 complete charted cloud runs** across Google Gemini, OpenAI, Anthropic, and OpenRouter (DeepSeek V4.1 Flash at both `4K` baseline and profile-tuned ceilings), and **1 live LocAIlity Hybrid escalation arm** (`qwen4` local iterate with live escalation to `claude-sonnet-5-6` on unresolved failures only), plus **3 additional `4K low` OpenRouter ablation runs** stored in the dataset.

Every task is verified deterministically by `rustc --edition=2021 --test` (with a 10-second execution watchdog), `jq` schema/category validation, or strict documentation linters. Zero LLM-as-a-judge scoring is used.

- **Latest 39-run profile-tuned report & live charts:** [`cloud-comparison-v0.11.md`](cloud-comparison-v0.11.md)
- **Sanitized archived dataset:** [`cloud-comparison-v0.10.json`](cloud-comparison-v0.10.json)
- **Task suites:** [`ab-tasks.json`](ab-tasks.json) (12 Routine tasks) + [`ab-tasks-hard.json`](ab-tasks-hard.json) (8 Tier 2 Hard tasks)
- **Zero-Python runner & chart generator:** [`scripts/bench-cloud.mjs`](../../scripts/bench-cloud.mjs), [`scripts/bench-charts.mjs`](../../scripts/bench-charts.mjs)
- **Prior local-only throughput & 12-task sweep:** [`results-v0.10.md`](results-v0.10.md)

## 1. Visual Trade-Off Charts

The repository's live PNG charts in `docs/images/bench-*.png` now visualize the latest 39-run `v0.11` profile-tuned study in [`cloud-comparison-v0.11.md`](cloud-comparison-v0.11.md#2-visual-trade-off-overview). To re-render the historical 24-run `v0.10` charts locally from the archived JSON dataset:

```sh
node scripts/bench-charts.mjs --in docs/benchmarks/cloud-comparison-v0.10.json --out-dir /tmp/v010-charts
```

## 2. Complete 20-Task Results (24 Charted Runs)

All baseline runs shared `temperature: 0.0`, identical deterministic prompts, and a shared `4,096`-token per-call output ceiling (`2,048` for the `0.6B` LAN worker model). The three `v0.11.0` profile-tuned OpenRouter runs (`prof`) enabled `--use-profile --posture quality` (`rules/model_profiles.json`: `12,288`-token hard-task ceiling and `16,384`-token general quality ceiling; raised to `16,384` for `by_task.hard` after these runs confirmed `cron-next` and `diff-myers` still clipped at `12,288`). Local models ran in LocAIlity `iterate` mode (`pass@1` and `pass@5` measured in the same run); cloud models ran single-shot `pass@1` over native provider SSE streams. Overall tok/s equals billed output tokens (visible plus thinking) divided by total wall-clock seconds so unstreamed server-side thinking never artificially inflates decode rates.

| Model | Provider / Effort | Combined (20) | Routine (12) | Hard (8) | API Spend | Median TTFT (1st / Vis) | Overall Speed | Wall Time | Out Tokens (Think %) |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **`gemini-3.8-flash` (low)** | Gemini (`low`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | **`$0.0542`** | 1.3s / 1.3s | 110.2 tok/s | **103.4 s** | 12.2K (7%) |
| **Hybrid (`qwen4` + `claude-sonnet-5-6`)** | Hybrid (`local+med`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 (4 esc) | **`$0.0740`** | 244 ms / 4.5s | 194.3 tok/s | 609.3 s | 113.9K (83%*) |
| **`claude-sonnet-5-6`** | Anthropic (`medium`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | `$0.1873` | 2.1s / 2.1s | 138.1 tok/s | 117.4 s | 17.4K (split n/a+) |
| **`gemini-4-hydrogen` (low)** | Gemini (`low`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | `$0.2125` | 1.7s / 3.1s | 222.3 tok/s | 115.9 s | 27.2K (63%) |
| **`gpt-5.6-sol`** | OpenAI (`medium`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | `$0.6075` | 1.5s / 1.5s | 118.5 tok/s | 147.7 s | 17.7K (48%) |
| **`gpt-5.6-terra`** | OpenAI (`medium`) | 19 / 20 (95%) | 12 / 12 | 7 / 8 | `$0.2332` | 2.2s / 2.2s | 70.6 tok/s | 310.2 s | 18.7K (51%) |
| **`claude-opus-5-6`** | Anthropic (`medium`) | 19 / 20 (95%) | 11 / 12 | 8 / 8 | `$0.4174` | 825 ms / 825 ms | 130.0 tok/s | 145.3 s | 19.5K (split n/a+) |
| **`deepseek-v4.1-flash-1017` (prof)** | OpenRouter (`profile`) | **18 / 20 (90%)** | 12 / 12 | **6 / 8** | **`$0.0225`** | 483 ms / 4.2s | 238.4 tok/s | 294.1 s | 74.5K (92%) |
| **`swift-qwen4`** | Local (`iterate`) | **17 / 20 (85%)** (fp 14) | 12 / 12 | 5 / 8 (fp 2) | **`$0.0000`** | 244 ms / 4.1s | 188.2 tok/s | 509.5 s | 96.0K (86%*) |
| **`gpt-5.6-luna`** | OpenAI (`medium`) | 17 / 20 (85%) | 12 / 12 | 5 / 8 | `$0.0275` | 2.9s / 2.9s | 90.8 tok/s | 238.2 s | 22.2K (59%) |
| **`qwen4`** | Local (`iterate`) | **16 / 20 (80%)** (fp 15) | 12 / 12 | 4 / 8 (fp 3) | **`$0.0000`** | 244 ms / 4.5s | 194.3 tok/s | 567.0 s | 107.0K (88%*) |
| **`deepseek-v4.1-flash-1214` (prof)** | OpenRouter (`profile`) | 16 / 20 (80%) | 12 / 12 | 4 / 8 | **`$0.0068`** | 416 ms / 3.2s | **269.2 tok/s** | 242.1 s | 66.6K (92%) |
| **`deepseek-v4.1-flash` (prof)** | OpenRouter (`profile`) | 16 / 20 (80%)^ | 12 / 12 | 4 / 8^ | `$0.0142` | 458 ms / 3.5s | 202.3 tok/s | 241.8 s | 58.4K (94%) |
| **`claude-haiku-5-5`** | Anthropic (`default`) | 16 / 20 (80%) | 12 / 12 | 4 / 8 | `$0.0171` | 2.9s / 2.9s | 228.1 tok/s | 141.5 s | 32.8K (split n/a+) |
| **`qwen3-coder`** | Local (`iterate`) | 15 / 20 (75%) (fp 13) | 12 / 12 | 3 / 8 (fp 2) | **`$0.0000`** | **107 ms / 107 ms** | 183.2 tok/s | 239.5 s | 33.7K (0%) |
| **`qwen` (27B dense)** | Local (`iterate`) | 15 / 20 (75%) (fp 14) | 12 / 12 | 3 / 8 (fp 2) | **`$0.0000`** | 381 ms / 22.9s | 44.3 tok/s | 2,886.0 s | 127.7K (93%*) |
| **`deepseek-v4.1-flash-1017` (4K)** | OpenRouter (`med`, 4K) | 15 / 20 (75%) | 12 / 12 | 3 / 8 | `$0.0113` | 425 ms / 4.1s | 215.0 tok/s | 164.9 s | 36.9K (90%) |
| **`deepseek-v4.1-flash-1214` (4K)** | OpenRouter (`med`, 4K) | 14 / 20 (70%) | 12 / 12 | 2 / 8 | `$0.0033` | 510 ms / 2.7s | 232.3 tok/s | 124.6 s | 32.4K (92%) |
| **`gemini-4-hydrogen` (med)** | Gemini (`medium`) | 14 / 20 (70%) | 12 / 12 | 2 / 8 | `$0.3064` | 1.9s / 5.5s | 217.4 tok/s | 183.6 s | 39.8K (91%) |
| **`gemini-4-neon` (med)** | Gemini (`medium`) | 14 / 20 (70%) | 12 / 12 | 2 / 8 | `$0.6742` | 3.3s / 11.0s | 134.9 tok/s | 325.9 s | 43.9K (93%) |
| **`gemini-3.8-flash` (med)** | Gemini (`medium`) | 13 / 20 (65%) | 11 / 12 | 2 / 8 | `$0.2008` | 2.4s / 14.2s | 134.4 tok/s | 365.9 s | 47.7K (92%) |
| **`deepseek-v4.1-flash` (4K)** | OpenRouter (`med`, 4K) | 12 / 20 (60%) | 11 / 12 | 1 / 8 | `$0.0100` | 344 ms / 5.1s | 223.6 tok/s | 186.1 s | 40.7K (93%) |
| **`gemini-3.1-pro` (med)** | Gemini (`medium`) | 12 / 20 (60%) | 11 / 12 | 1 / 8 | `$0.5307` | 3.5s / 11.4s | 145.0 tok/s | 310.0 s | 43.4K (92%) |
| **`qwen3-0.6b` (LAN worker)** | Local (`iterate`) | 3 / 20 (15%) (fp 2) | 2 / 12 | 1 / 8 (fp 1) | **`$0.0000`** | 170 ms / 10.1s | 200.3 tok/s | 691.2 s | 133.1K (95%*) |

`*` Local thinking token split estimated from streamed `reasoning_content` vs. answer character ratio because `llama.cpp` reports combined `completion_tokens`.
`+` Anthropic adaptive thinking tokens are billed inside `output_tokens` without a separate wire-level thinking count; thinking latency appears inside TTFT.
`^` On `deepseek-v4.1-flash (prof)`, two hard tasks (`hard-debug-cron-next` and `hard-code-diff-myers`) returned transient OpenRouter HTTP 402 `in_flight_budget_exhausted` while concurrent credit reservations settled (not truncation).

## 3. Tier 2 Hard Suite Per-Task Outcome Matrix (8 Tasks)

Legend: `PASS` = passed round 1; `P(rN)` = local iterate loop rescued on round `N`; `ESC` = escalated to `claude-sonnet-5-6` after 5 local rounds and passed; `TRUNC` = exhausted the active per-call output ceiling (`4,096` baseline or `12,288` profile hard cap) inside reasoning before closing code; `FAIL` = compile or unit test logic failure; `ERR` = transient provider HTTP 402 `in_flight_budget_exhausted`; `REFUSE` = false-positive safety refusal on a defensive security audit prompt.

| Model | `glob` | `expr-eval` | `lru-ttl` | `deadlock` | `cron-next` | `interval` | `sec-review` | `diff-myers` | Hard Score |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | ---: |
| `gemini-3.8-flash` (`low`) | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| **Hybrid (`qwen4` + `sonnet-5-6`)** | PASS | `P(r4)` | **ESC** | PASS | **ESC** | **ESC** | PASS | **ESC** | **8 / 8** |
| `claude-sonnet-5-6` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `claude-opus-5-6` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `gemini-4-hydrogen` (`low`) | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `gpt-5.6-sol` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `gpt-5.6-terra` | PASS | PASS | FAIL | PASS | PASS | PASS | PASS | PASS | 7 / 8 |
| `deepseek-v4.1-flash-1017` (`prof`) | PASS | PASS | PASS | PASS | TRUNC | PASS | PASS | TRUNC | **6 / 8** |
| `swift-qwen4` (local) | `P(r4)` | `P(r2)` | `P(r2)` | PASS | TRUNC | TRUNC | PASS | FAIL | **5 / 8** |
| `gpt-5.6-luna` | FAIL | PASS | PASS | PASS | FAIL | PASS | PASS | FAIL | 5 / 8 |
| `qwen4` (local) | PASS | `P(r4)` | TRUNC | PASS | TRUNC | TRUNC | PASS | TRUNC | 4 / 8 |
| `deepseek-v4.1-flash-1214` (`prof`) | PASS | PASS | TRUNC | PASS | TRUNC | TRUNC | PASS | TRUNC | 4 / 8 |
| `deepseek-v4.1-flash` (`prof`) | TRUNC | TRUNC | PASS | PASS | ERR | PASS | PASS | ERR | 4 / 8 |
| `claude-haiku-5-5` | PASS | PASS | TRUNC | PASS | TRUNC | TRUNC | PASS | TRUNC | 4 / 8 |
| `qwen3-coder` (local) | FAIL | `P(r5)` | FAIL | PASS | FAIL | FAIL | PASS | FAIL | 3 / 8 |
| `qwen` (27B local) | TRUNC | `P(r4)` | TRUNC | PASS | TRUNC | TRUNC | PASS | TRUNC | 3 / 8 |
| `deepseek-v4.1-flash-1017` (`4K`) | PASS | TRUNC | TRUNC | PASS | TRUNC | TRUNC | PASS | TRUNC | 3 / 8 |
| `deepseek-v4.1-flash-1214` (`4K`) | TRUNC | TRUNC | TRUNC | PASS | TRUNC | TRUNC | PASS | TRUNC | 2 / 8 |
| `gemini-4-hydrogen` (`med`) | TRUNC | TRUNC | TRUNC | PASS | TRUNC | TRUNC | PASS | TRUNC | 2 / 8 |
| `gemini-4-neon` (`med`) | TRUNC | TRUNC | TRUNC | PASS | TRUNC | TRUNC | PASS | TRUNC | 2 / 8 |
| `gemini-3.8-flash` (`med`) | TRUNC | TRUNC | TRUNC | PASS | TRUNC | TRUNC | PASS | TRUNC | 2 / 8 |
| `deepseek-v4.1-flash` (`4K`) | TRUNC | TRUNC | TRUNC | FAIL | TRUNC | TRUNC | PASS | TRUNC | 1 / 8 |
| `gemini-3.1-pro` (`med`) | TRUNC | TRUNC | TRUNC | PASS | TRUNC | TRUNC | **REFUSE** | TRUNC | 1 / 8 |
| `qwen3-0.6b` (LAN local) | TRUNC | TRUNC | FAIL | TRUNC | TRUNC | FAIL | **PASS** | FAIL | 1 / 8 |

## 4. Key Trade-Offs and Real-World Findings

1. **Routine work is already solved locally at `$0` API spend:** Four of the five local models (`swift-qwen4`, `qwen4`, `qwen3-coder`, `qwen`) hit **12 / 12 (100%)** on the routine suite with `107 ms` to `381 ms` first-token TTFT and zero data leaving the machine. Even `claude-opus-5-6` (`$0.4174`) dropped one routine task (`docs-cli-help`, generating a 224-character line against an 88-character limit).
2. **Local iterate (`pass@5`) lifts free local models into budget-cloud territory on hard tasks:** On Tier 2 Hard, `swift-qwen4` jumped from `2 / 8` first-pass to **`5 / 8`** (`17 / 20` overall) by rescuing `hard-code-glob` (round 4), `hard-code-expr-eval` (round 2), and `hard-code-lru-ttl` (round 2) using only compiler and unit-test stderr feedback. That ties `gpt-5.6-luna` (`17 / 20`) and beats `claude-haiku-5-5` (`16 / 20`) at `$0` API spend.
3. **LocAIlity Hybrid reaches frontier 20 / 20 quality at 2.5x to 8.2x lower cloud cost:** Running `qwen4` locally first resolved `16 / 20` tasks (`80%`) with zero egress; escalating only the 4 unresolved hard tasks to `claude-sonnet-5-6` achieved **20 / 20 (100%)** for **`$0.0740`** total API spend: **2.5x cheaper** than cloud-only `claude-sonnet-5-6` (`$0.1873`), **5.6x cheaper** than `claude-opus-5-6` (`$0.4174`), and **8.2x cheaper** than `gpt-5.6-sol` (`$0.6075`). In real developer workloads where 75% to 90% of tasks are routine (rather than this benchmark's 40% Tier 2 Hard mix), hybrid savings grow further.
4. **Honest trade-off: low-effort budget cloud wins on raw wall-clock speed and pure API price when privacy is not required:** Properly tuned `gemini-3.8-flash` at `thinkingLevel: LOW` hit **20 / 20** for **`$0.0542`** in `103.4 s` (faster than local multi-round iteration at `509-609 s`, and slightly cheaper per 20-task mixed batch than Hybrid `$0.0740` before electricity). Choose local or Hybrid when you want zero-egress privacy, `$0` routine drafts, deterministic offline operation, or flagship-tier Anthropic/OpenAI escalation without flagship cloud bills; choose `gemini-3.8-flash (low)` when speed and lowest raw cloud cost matter more than local data residency.
5. **Major discovery on thinking budgets under fixed `max_tokens` caps:** Under an identical `4,096`-token per-call cap, OpenAI `medium` (`48-59%` thinking) and Anthropic `medium` stayed concise (`19-20 / 20`). In contrast, every Gemini `medium` model spent `91-93%` of its output tokens inside `thoughtsTokenCount`, truncating code output on 6 to 7 of 8 hard tasks (`12-14 / 20`). Switching Gemini to `thinkingLevel: LOW` under the exact same `4,096` cap eliminated truncation: `gemini-3.8-flash` leaped from **13 / 20 (`$0.2008`, `365.9 s`) to 20 / 20 (`$0.0542`, `103.4 s`)**, and `gemini-4-hydrogen` leaped from **14 / 20 (`$0.3064`, `183.6 s`) to 20 / 20 (`$0.2125`, `115.9 s`)**. Local `qwen4` hit the exact same `4,096`-token thinking ceiling on all 4 of its unresolved hard tasks; raising `--max-tokens` or pairing thinking models with a fast non-thinking coder (`qwen3-coder`, `107 ms` TTFT, `0%` thinking overhead) directly avoids this trap.
6. **DeepSeek V4.1 Flash proves why parameter profiles must be per-model, not global:** Across all three DeepSeek V4.1 Flash variants on OpenRouter (`deepseek-v4.1-flash`, `-1017`, and `-1214`), lowering `reasoning_effort` from `medium` to `low` under a `4,096`-token cap did NOT rescue quality (the 3 `4K low` runs stored under `openrouter_4k_low_runs` still spent `87-92%` of tokens in hidden reasoning and stayed at `12-14 / 20`, `1-3 / 8` Hard). Enabling LocAIlity's per-model parameter profiles (`--use-profile --posture quality`) gave DeepSeek the higher token headroom it actually needed:
   - `deepseek-v4.1-flash-1017` jumped from `15 / 20` (`3 / 8` Hard, `$0.0113`) to **`18 / 20 (90%)` (`6 / 8` Hard, `$0.0225`, `238.4 tok/s`)**, carving out a **new non-dominated Pareto frontier point** between local `$0` (`swift-qwen4` at `17 / 20`) and `gemini-3.8-flash (low)` (`20 / 20` at `$0.0542`).
   - `deepseek-v4.1-flash-1214` jumped from `14 / 20` (`$0.0033`) to **`16 / 20 (80%)` for `$0.0068` at `269.2 tok/s`** (the fastest end-to-end cloud throughput measured across all 24 runs, matching `claude-haiku-5-5` at 2.5x lower cost and 18% higher speed).
   - `deepseek-v4.1-flash` jumped from `12 / 20` (`$0.0100`) to **`16 / 20 (80%)` for `$0.0142`** (with 2 hard tasks hitting transient OpenRouter HTTP 402 credit-reservation errors). Because `12,288` still truncated `cron-next` and `diff-myers` on `-1017`, `rules/model_profiles.json` in `v0.11.0` sets `by_task.hard.max_tokens = 16384` for all three DeepSeek V4.1 Flash models.
7. **Zero-refusal local security auditing:** `gemini-3.1-pro-preview` returned a false-positive safety refusal (`"Sorry, I c..."`) on both defensive JSON security-audit tasks (`review-sql-injection` and `hard-review-concurrency`). Every local model, including `0.6B` `qwen3-0.6b` on the 8 GiB LAN worker (`7.55 s` round 1 on `hard-review-concurrency`), audited the handler cleanly without refusal.

## 5. Methodology Transparency and Budget-Halted Partial Runs

### 5.1 Hardware and Spend Guardrails

- **Coordinator workstation (anonymized Linux `x86_64`):** 16-core desktop CPU, 32 GiB RAM, 24 GiB RDNA3 discrete GPU (`slot1`, `20.4 GiB` effective budget under `shared` reserves), `llama.cpp` Vulkan build `13732`.
- **LAN worker node (anonymized Linux `x86_64`):** 12-core desktop CPU, 32 GiB RAM, 8 GiB discrete GPU (`worker-gpu`, `6.0 GiB` effective budget, signed LAN transport).
- **Electricity and hardware costs:** Local `$0.00` figures measure direct API fees only. At `300 W` average active GPU load and `$0.15 / kWh`, a 567-second `qwen4` 20-task run consumes `~0.047 kWh` (`~$0.0071` in electricity). Hardware CapEx amortizes over total monthly volume and is independent of per-token billing.
- **Hard cloud budget ceiling (`$5.00`) + OpenRouter extension (`$0.09`):** Total cloud API spend across the initial Gemini/OpenAI/Anthropic session (including provider smoke checks and partial runs) stayed strictly under the `$5.00` ceiling at **`$4.95`**. The `v0.11.0` OpenRouter DeepSeek V4.1 Flash extension (all 9 complete runs: `4K med`, `4K low`, and `--use-profile`) added **`$0.0928`** total (`$0.0681` charted + `$0.0247` `4K low` ablations). High-cost outlier models (`gpt-5.6-pro` / `gpt-5.5-pro` at `$168-$180/M` output and `claude-fable` at `$40/M` output) were excluded by design.

### 5.2 Partial Runs Halted by the `$5.00` Circuit Breaker

To respect the `$5.00` hard cap, the budget guard in `scripts/bench-cloud.mjs` halted the Gemini lanes cleanly before exceeding the ceiling. Partial runs are stored separately under `partial_budget_halted` in [`cloud-comparison-v0.10.json`](cloud-comparison-v0.10.json) and excluded from the 20-task charts so incomplete runs never skew comparisons:

| Model | Effort | Completed | Passed | Routine | Hard | Spend | Notes |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | :--- |
| `gemini-4-neon` | `low` | 17 / 20 | 16 / 17 | 12 / 12 | 4 / 5 | `$0.4154` | Strong lift vs. `medium` (`2/8` hard); sole miss was `hard-debug-cron-next` (`TRUNC`). |
| `gemini-4-carbon` | `medium` | 17 / 20 | 12 / 17 | 11 / 12 | 1 / 5 | `$0.6677` | All 5 misses hit the `4,096` thinking-token ceiling (`empty Rust output`). |
| `gemini-4-argon` | `medium` / `low` | 0 / 20 | 0 / 0 | 0 / 0 | 0 / 0 | `$0.0000` | Not started after cumulative spend guard triggered. |

## 6. Reproducing This Benchmark

Requires Node.js `20+`, `rustc`, `jq`, and `rsvg-convert` (zero Python). Set only the provider keys you want to test (`GEMINI_API_KEY`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `OPENROUTER_API_KEY`) and always set `--budget-usd`:

```sh
# 1. Local model (20 tasks, iterate pass@5, $0 API spend)
llm-use load qwen4
node scripts/bench-cloud.mjs \
  --arm local --model qwen4 --suite both --max-rounds 5 --max-tokens 4096 \
  --out local-qwen4.json
llm-use down

# 2. Direct cloud model (20 tasks, pass@1, hard spend circuit breaker)
node scripts/bench-cloud.mjs \
  --arm cloud --provider gemini --model gemini-3.8-flash --effort low \
  --suite both --max-tokens 4096 --budget-usd 1.00 \
  --out cloud-gemini-3.8-flash-low.json

# 3. Profile-tuned OpenRouter model via rules/model_profiles.json (--use-profile)
node scripts/bench-cloud.mjs \
  --arm cloud --provider openrouter --model deepseek/deepseek-v4.1-flash-1017 \
  --use-profile --posture quality --suite both --budget-usd 0.25 \
  --out openrouter-deepseek-v4.1-flash-1017-prof.json

# 4. Live LocAIlity Hybrid arm (local iterate -> escalate unresolved failures only)
llm-use load qwen4
node scripts/bench-cloud.mjs \
  --arm hybrid --model qwen4 --escalate-provider anthropic --escalate-model claude-sonnet-5-6 \
  --suite both --max-rounds 5 --max-tokens 4096 --budget-usd 1.00 \
  --out hybrid-qwen4-sonnet.json
llm-use down

# 5. Regenerate all 4 retina PNG charts from the aggregated JSON
node scripts/bench-charts.mjs \
  --in docs/benchmarks/cloud-comparison-v0.10.json \
  --out-dir docs/images
```
