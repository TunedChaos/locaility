<!-- docs/benchmarks/cloud-comparison-v0.11.md -->
<!-- SPDX-License-Identifier: Apache-2.0 -->

# Multi-Variant Profile-Tuned Benchmark & Model Buyer's Guide (`v0.11`)

This report publishes reproducible, sanitized real-hardware and live-API measurements across **39 complete 20-task runs** (`780` deterministic task evaluations) with LocAIlity `v0.11` per-model parameter profiles active (`--use-profile --posture balanced`):

- **6 local and LAN worker GPU runs across 5 installed open-weight models** served via `locaility-gateway` across a 24 GiB coordinator GPU (`slot1`) and an 8 GiB signed LAN worker GPU (`worker-gpu`) (`$0.00` API fees)
- **30 complete cloud variant runs** across OpenRouter (DeepSeek V4 & V4.1 Flash), Google Gemini 3 & 4, Anthropic Claude 4 & 5, and OpenAI GPT-5 (`nano`, `mini`, `luna`, `codex`, `terra`, `5.4`, `5.5`, `sol`)
- **3 live LocAIlity Hybrid escalation arms** (`qwen4 + claude-haiku-5-5`, `swift-qwen4 + claude-sonnet-5-6`, and `qwen4 + gemini-3.8-flash`)

Every single task is graded deterministically by `rustc --edition=2021 --test` (with a 10-second execution watchdog), `jq` schema/category verification, or strict Markdown/CLI-width linters. Zero LLM-as-a-judge scoring is used.

- **Version currency:** Measured on `2026-12-28` (`v0.11.3`, 38-run local + cloud + Hybrid sweep) and `2026-12-29` (`v0.11.5`, distributed LAN worker `worker-gpu` 20-task run, 5-repeat served speed probe, and dual-node concurrent non-eviction check) with `llama.cpp` Vulkan build `13732` and the 62-pattern profile catalog; remains current for `v0.11.6+` (identical inference routing, task suites, and profile resolution).
- **Compiled community leaderboard (SLSA-attested):** [`TunedChaos/locaility-benchmarks`](https://github.com/TunedChaos/locaility-benchmarks) ([latest release](https://github.com/TunedChaos/locaility-benchmarks/releases/latest))
- **Sanitized dataset:** [`cloud-comparison-v0.11.json`](cloud-comparison-v0.11.json)
- **Prior `4K` unprofiled baseline (`v0.10.10` / `v0.11.0`):** [`cloud-comparison-v0.10.md`](cloud-comparison-v0.10.md)
- **Task suites:** [`ab-tasks.json`](ab-tasks.json) (12 Routine tasks) + [`ab-tasks-hard.json`](ab-tasks-hard.json) (8 Tier 2 Hard tasks)
- **Zero-Python runner & chart generator:** [`scripts/bench-cloud.mjs`](../../scripts/bench-cloud.mjs), [`scripts/bench-charts.mjs`](../../scripts/bench-charts.mjs)

---

## 1. Which Model Should I Pick? (Empirical Buyer's Guide)

| Use Case / Priority | Top Recommendation | Runner-Up | Measured 20-Task Score | 20-Task API Cost | Median Speed | Why Pick It |
| :--- | :--- | :--- | ---: | ---: | ---: | :--- |
| **Best Overall ROI (100% Quality + Privacy)** | **Hybrid (`qwen4` + `claude-haiku-5-5`)** | Hybrid (`swift-qwen4` + `claude-sonnet-5-6`) | **20 / 20 (100%)** | **`$0.0019`** (`$0.0273` runner-up) | 201.0 tok/s | `qwen4` solves 19 of 20 tasks locally with zero egress; Haiku 5.5 rescues the single remaining hard task for less than `0.2` cents (**372x cheaper** than solo `gpt-5.6-sol`). |
| **Best 100% Offline / `$0` Local Accuracy (24 GiB GPU)** | **`qwen` (Qwen 3.5 27B Dense)** | `qwen4` (35B-A3B MoE) | **19 / 20 (95%)** | **`$0.0000`** | 44.5 tok/s | Profile-tuned `8K/12K` token headroom (`max_rounds: 2`) lifted local 27B `qwen` from `15/20` (`3/8` Hard) to **`19/20` (`7/8` Hard)**, tying Claude Opus 4.8 (`$0.6023`) and Gemini 3.1 Pro (`$0.4807`) offline. |
| **Best Everyday Local Interactive Coder (`$0`)** | **`qwen4` (35B-A3B MoE)** | `swift-qwen4` (`17/20`, 201 tok/s) | **18 / 20 (90%)** | **`$0.0000`** | **200.0 tok/s** | `242 ms` first-token TTFT, `16/20` first-pass, and `4.5x` faster decode than dense 27B `qwen`. Pair with `qwen3-coder` (`106 ms` TTFT, `0%` thinking) for instant non-thinking edits. |
| **Best Sub-Penny Cloud-Only Model** | **`deepseek/deepseek-v4.1-flash-1214`** | `deepseek/deepseek-v4.1-flash-1017` (`18/20`, `$0.0225`) | **19 / 20 (95%)** | **`$0.0057`** | **247.5 tok/s** | Half a cent for all 20 tasks at `247.5 tok/s` (`12/12` Routine, `7/8` Hard). Best ultra-low-cost batch or CI worker when local GPU hardware is unavailable. |
| **Best Ultra-Budget Direct API (`< $0.03`)** | **`claude-haiku-5-5`** | `gpt-5.6-luna` (`19/20`, `$0.0263`) | **19 / 20 (95%)** | **`$0.0194`** | **238.5 tok/s** | Raising Haiku 5.5's Tier 2 Hard ceiling to `8,192` tokens (`by_task.hard`) lifted it from `16/20` to **`19/20`** (`3.2x` cheaper and `+20%` higher accuracy than Haiku 4.5 at `$0.0624`). |
| **Best Cloud-Only `100%` (`20/20`) Speed & Value** | **`gemini-3.7-flash`** | `gemini-3.8-flash` (`20/20`, `$0.0574`) & `gemini-4-helium` (`20/20`, `$0.1453`, **86.9 s**) | **20 / 20 (100%)** | **`$0.0501`** | 97.5 tok/s (`98.2 s` total) | Cheapest standalone cloud model to achieve a perfect `20/20`. `gemini-4-helium` finishes the entire 20-task suite in **86.9 seconds** (`204.9 tok/s`) for `$0.1453`. |
| **Best Frontier Daily Driver (Anthropic / OpenAI)** | **`claude-sonnet-5-5` / `claude-sonnet-5-6`** | `gpt-5.6-terra` (`20/20`, `$0.2520`) & `gpt-5.3-codex` (`20/20`, `$0.3151`) | **20 / 20 (100%)** | **`$0.1817`** | **152.7 tok/s** | Both Claude Sonnet 5.5 and 5.6 hit `20/20` in `~110 s` for `$0.1817` (`4.5x` cheaper and `+15%` more accurate than legacy `claude-sonnet-4-6` at `$0.8268`). |
| **Heavy Flagships (Diminishing Returns on Self-Contained Code)** | **`claude-opus-5-6`** (`$0.3742`) | `gemini-4-neon` (`$0.5548`), `gpt-5.4` (`$0.5432`), `gpt-5.6-sol` (`$0.7066`) | **20 / 20 (100%)** | `$0.37..$1.05` | `75..128` tok/s | All hit `20/20`, matching mid-tier `sonnet-5-6` and `gemini-3.7-flash` on self-contained tasks; reserve `$20-$33/1M` flagships for multi-repository architecture reviews where mid-tier escalation stalls. |

### 1.1 Impact of `v0.11.3` Per-Model Parameter Profiles (`v0.10` Unprofiled `4K` vs. `v0.11.3` `balanced`)

| Model | `v0.10` Unprofiled (`4K` flat cap) | `v0.11.3` Profile (`--use-profile --posture balanced`) | Accuracy Delta | Cost / Speed Impact |
| :--- | ---: | ---: | ---: | :--- |
| **`qwen` (27B local)** | 15 / 20 (`3/8` Hard, `2,886 s`) | **19 / 20 (`7/8` Hard, `1,335 s`)** | **`+20%` (`+4` tasks)** | **`2.16x` faster wall time** (`max_rounds: 2` + `12K` Hard headroom eliminated retry churn) |
| **`gemini-3.1-pro-preview`** | 12 / 20 (`1/8` Hard, `$0.5307`) | **19 / 20 (`7/8` Hard, `$0.4807`)** | **`+35%` (`+7` tasks)** | **`9%` cheaper** (`low` effort + `12K` ceiling stopped `92%` reasoning truncation; sole miss is safety false-refusal) |
| **`gemini-4-neon`** | 14 / 20 (`2/8` Hard, `$0.6742`) | **20 / 20 (`8/8` Hard, `$0.5548`)** | **`+30%` (`+6` tasks)** | **`18%` cheaper** and `76 s` faster (`low` effort + `12K` ceiling) |
| **`deepseek-v4.1-flash-1214`** | 14 / 20 (`2/8` Hard, `$0.0033`) | **19 / 20 (`7/8` Hard, `$0.0057`)** | **`+25%` (`+5` tasks)** | Reaches `95%` pass rate for `$0.0057` (`12K/16K` ceiling + HTTP `402` step-down) |
| **`claude-haiku-5-5`** | 16 / 20 (`4/8` Hard, `$0.0171`) | **19 / 20 (`7/8` Hard, `$0.0194`)** | **`+15%` (`+3` tasks)** | `by_task.hard.max_tokens = 8192` rescued `cron-next`, `interval-merge`, and `diff-myers` for `+$0.0023` |
| **`qwen4` (35B-A3B local)** | 16 / 20 (`4/8` Hard, `567 s`) | **18 / 20 (`6/8` Hard, `472 s`)** | **`+10%` (`+2` tasks)** | **`95 s` faster** at `$0.00` (`8K` code / `12K` hard profile) |
| **`gpt-5.6-luna`** | 17 / 20 (`5/8` Hard, `$0.0275`) | **19 / 20 (`7/8` Hard, `$0.0263`)** | **`+10%` (`+2` tasks)** | Slightly cheaper and `33 s` faster at `8,192` ceiling |
| **`gpt-5.6-terra`** | 19 / 20 (`7/8` Hard, `$0.2332`) | **20 / 20 (`8/8` Hard, `$0.2520`)** | **`+5%` (`+1` task)** | Achieves `100%` (`20/20`) |
| **`claude-opus-5-6`** | 19 / 20 (`11/12` Routine, `$0.4174`) | **20 / 20 (`12/12` Routine, `$0.3742`)** | **`+5%` (`+1` task)** | **`10%` cheaper** and achieves `100%` (`20/20`) |

### 1.2 Legacy or Verbose SKUs to Avoid on Cost/Performance

- **`claude-sonnet-4-6` (`$3/$15`, `17/20` for `$0.8268`, `726.7 s`)** vs. **`claude-sonnet-5-5` / `claude-sonnet-5-6` (`$2/$10`, `20/20` for `$0.1817`, `108-112 s`):** Sonnet 5.5/5.6 is **`4.5x` cheaper, `6.5x` faster, and `+15%` more accurate** than Sonnet 4.6.
- **`claude-haiku-4-5-20251001` (`$1/$5`, `15/20` for `$0.0624`)** vs. **`claude-haiku-5-5` (`$0.10/$0.50`, `19/20` for `$0.0194`):** Haiku 5.5 is **`3.2x` cheaper, `1.9x` faster (`238.5 tok/s`), and `+20%` more accurate**.
- **`gpt-5.4-mini` (`$0.75/$4.50`, `15/20` for `$0.2360`, `92%` thinking tokens)** vs. **`gpt-5.6-luna` (`$0.20/$1.20`, `19/20` for `$0.0263`)** or **`gpt-5.4-nano` (`$0.20/$1.25`, `18/20` for `$0.0493`):** `gpt-5.4-mini` burned `47.3K` of `51.7K` tokens in hidden reasoning and clipped `8,192` on 4 Hard tasks (`locaility-profiles` now sets `by_task.hard.max_tokens = 12288` and `high_reasoning_token_ratio` on `gpt-5.4-mini*`), whereas `gpt-5.6-luna` scored `19/20` for **`9x` less money**.

---

## 2. Visual Trade-Off Overview

### 2.1 Quality vs. API Cost Pareto Frontier (39 Complete Runs)

![Quality vs. API Cost Pareto Frontier (20 Deterministic Tasks, v0.11 Profiles)](../images/bench-pareto-cost-quality.png)

### 2.2 Routine (12 Tasks) vs. Tier 2 Hard (8 Tasks) Pass Rate Breakdown

![Routine vs. Tier 2 Hard Pass Rate Breakdown](../images/bench-routine-vs-hard.png)

### 2.3 Responsiveness (TTFT) vs. End-to-End Output Speed

![Responsiveness and Throughput: Median TTFT vs. End-to-End Output Speed](../images/bench-latency-throughput.png)

### 2.4 Output vs. Hidden Thinking Token Overhead

![Output vs. Hidden Thinking Token Overhead (20 Tasks Combined)](../images/bench-token-thinking.png)

---

## 3. Complete 20-Task Leaderboard (39 Runs, `--use-profile --posture balanced`)

Local models execute in LocAIlity `iterate` mode (reporting both `pass@1` first-pass `fp` and final iterate score within their family profile's `max_rounds` of `2` to `4`). Cloud variants execute single-shot `pass@1` over native SSE (`gpt-5.3-codex` over OpenAI `/v1/responses` SSE). Overall `tok/s` equals total billed output tokens (visible plus thinking) divided by total wall seconds.

| Model | Provider / Profile | Combined (20) | Routine (12) | Hard (8) | API Spend | Median TTFT (1st / Vis) | Overall Speed | Wall Time | Out Tokens (Think %) |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Hybrid (`qwen4` + `claude-haiku-5-5`)** | Hybrid (`1` esc) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | **`$0.0019`** | 222ms / 4.2s | 201.0 tok/s | 461.6 s | 91.3K (57%*) |
| **Hybrid (`swift-qwen4` + `claude-sonnet-5-6`)** | Hybrid (`1` esc) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | **`$0.0273`** | 244ms / 3.8s | 200.4 tok/s | 354.3 s | 67.5K (59%*) |
| **Hybrid (`qwen4` + `gemini-3.8-flash`)** | Hybrid (`4` esc) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | **`$0.0319`** | 230ms / 4.1s | 201.7 tok/s | 575.0 s | 107.0K (60%*) |
| **`gemini-3.7-flash`** | gemini (`low`, `8192`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | **`$0.0501`** | 1.4s / 1.4s | 97.5 tok/s | 98.2 s | 12.4K (7%) |
| **`gemini-3.8-flash`** | gemini (`low`, `8192`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | **`$0.0574`** | 1.3s / 1.3s | 103.4 tok/s | 106.4 s | 12.9K (8%) |
| **`gemini-4-helium`** | gemini (`low`, `8192`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | **`$0.1453`** | 1.7s / 2.5s | 204.9 tok/s | **86.9 s** | 18.2K (41%) |
| **`claude-sonnet-5-5`** | anthropic (`medium`, `8192`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | **`$0.1817`** | 791ms / 791ms | 152.7 tok/s | 111.9 s | 16.8K (split n/a+) |
| **`claude-sonnet-5-6`** | anthropic (`medium`, `8192`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | **`$0.1817`** | 1.4s / 1.4s | 146.2 tok/s | 108.0 s | 16.8K (split n/a+) |
| **`gemini-4-hydrogen`** | gemini (`low`, `8192`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | `$0.2290` | 1.9s / 3.7s | 218.1 tok/s | 125.0 s | 29.4K (65%) |
| **`gpt-5.6-terra`** | openai (`medium`, `8192`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | `$0.2520` | 2.0s / 2.0s | 58.3 tok/s | 353.0 s | 20.3K (55%) |
| **`gpt-5.3-codex`** | openai (`medium`, `8192`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | `$0.3151` | 3.5s / 3.5s | 101.1 tok/s | 214.0 s | 22.0K (52%) |
| **`claude-opus-5-6`** | anthropic (`medium`, `12288`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | `$0.3742` | 1.0s / 1.0s | 127.6 tok/s | 136.9 s | 17.4K (split n/a+) |
| **`claude-opus-5-5`** | anthropic (`medium`, `12288`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | `$0.5261` | 2.8s / 2.8s | 122.5 tok/s | 199.6 s | 24.9K (split n/a+) |
| **`gpt-5.4`** | openai (`medium`, `8192`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | `$0.5432` | 4.5s / 4.5s | 79.2 tok/s | 430.1 s | 35.5K (68%) |
| **`gemini-4-neon`** | gemini (`low`, `12288`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | `$0.5548` | 3.2s / 6.6s | 123.9 tok/s | 250.3 s | 35.9K (69%) |
| **`gpt-5.6-sol`** | openai (`medium`, `12288`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | `$0.7066` | 1.6s / 1.6s | 113.5 tok/s | 174.3 s | 20.7K (53%) |
| **`gpt-5.5`** | openai (`medium`, `12288`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | `$1.0513` | 5.1s / 5.1s | 75.3 tok/s | 437.0 s | 34.3K (70%) |
| **`qwen` (27B dense)** | local (`local`, `8192`, `r<=2`) | **19 / 20 (95%, fp 15)** | 12 / 12 | **7 / 8** | **`$0.0000`** | 391ms / 23.1s | 44.5 tok/s | 1,335.0 s | 58.2K (74%*) |
| **`deepseek/deepseek-v4.1-flash-1214`** | openrouter (`medium`, `12288`) | **19 / 20 (95%)** | 12 / 12 | **7 / 8** | **`$0.0057`** | 403ms / 3.4s | 247.5 tok/s | 228.0 s | 55.8K (84%) |
| **`claude-haiku-5-5`** | anthropic (`default`, `4K/8K`) | **19 / 20 (95%)** | 12 / 12 | **7 / 8** | **`$0.0194`** | 2.5s / 2.5s | 238.5 tok/s | 151.0 s | 37.4K (split n/a+) |
| **`gpt-5.6-luna`** | openai (`medium`, `8192`) | **19 / 20 (95%)** | 12 / 12 | **7 / 8** | **`$0.0263`** | 2.7s / 2.7s | 97.8 tok/s | 204.9 s | 21.2K (58%) |
| **`gemini-3.6-flash`** | gemini (`low`, `8192`) | 19 / 20 (95%) | 12 / 12 | 7 / 8 | `$0.0987` | 1.6s / 3.7s | 179.7 tok/s | 135.6 s | 25.3K (57%) |
| **`gemini-3.1-pro-preview`** | gemini (`low`, `12288`) | 19 / 20 (95%) | 12 / 12 | 7 / 8 | `$0.4807` | 3.4s / 9.0s | 140.5 tok/s | 273.2 s | 39.3K (73%) |
| **`claude-opus-4-8`** | anthropic (`medium`, `12288`) | 19 / 20 (95%) | 12 / 12 | 7 / 8 | `$0.6023` | 946ms / 946ms | 90.4 tok/s | 250.8 s | 22.7K (split n/a+) |
| **`qwen4` (35B-A3B MoE)** | local (`local`, `8192`, `r<=4`) | **18 / 20 (90%, fp 16)** | 12 / 12 | **6 / 8** | **`$0.0000`** | 242ms / 4.1s | 200.0 tok/s | 471.9 s | 92.2K (58%*) |
| **`deepseek/deepseek-v4.1-flash-1017`**^ | openrouter (`medium`, `16384`) | 18 / 20 (90%) | 12 / 12 | 6 / 8 | `$0.0225` | 483ms / 4.2s | 238.4 tok/s | 294.1 s | 74.5K (92%) |
| **`gpt-5.4-nano`** | openai (`medium`, `8192`) | 18 / 20 (90%) | 12 / 12 | 6 / 8 | `$0.0493` | 2.3s / 2.3s | 131.7 tok/s | 269.4 s | 38.7K (70%) |
| **`swift-qwen4` (35B-A3B MoE)** | local (`local`, `8192`, `r<=4`) | 17 / 20 (85%, fp 15) | 12 / 12 | 5 / 8 | **`$0.0000`** | 249ms / 3.6s | 201.0 tok/s | 512.8 s | 96.7K (65%*) |
| **`gemini-3.1-flash-lite`** | gemini (`low`, `8192`) | 17 / 20 (85%) | 12 / 12 | 5 / 8 | `$0.0224` | 901ms / 901ms | **300.6 tok/s** | 43.6 s | 14.1K (29%) |
| **`gemini-4-carbon`** | gemini (`low`, `12288`) | 17 / 20 (85%) | 12 / 12 | 5 / 8 | `$0.3142` | 2.6s / 2.6s | 67.9 tok/s | 165.7 s | 14.6K (0%) |
| **`claude-sonnet-4-6`** | anthropic (`medium`, `8192`) | 17 / 20 (85%) | 12 / 12 | 5 / 8 | `$0.8268` | 760ms / 4.0s | 73.7 tok/s | 726.7 s | 54.1K (61%*) |
| **`deepseek/deepseek-v4.1-flash`**^ | openrouter (`medium`, `16384`) | 16 / 20 (80%) | 12 / 12 | 4 / 8 | `$0.0142` | 458ms / 3.5s | 202.3 tok/s | 241.8 s | 58.4K (94%) |
| **`gemini-3.5-flash-lite`** | gemini (`low`, `8192`) | 15 / 20 (75%) | 12 / 12 | 3 / 8 | `$0.0319` | 475ms / 475ms | 299.3 tok/s | **40.5 s** | 12.2K (0%) |
| **`claude-haiku-4-5-20251001`** | anthropic (`default`, `4K/8K`) | 15 / 20 (75%) | 12 / 12 | 3 / 8 | `$0.0624` | 332ms / 332ms | 126.4 tok/s | 101.7 s | 11.4K (split n/a+) |
| **`gpt-5.4-mini`** | openai (`medium`, `8192`) | 15 / 20 (75%) | 11 / 12 | 4 / 8 | `$0.2360` | 3.1s / 3.1s | 152.2 tok/s | 336.8 s | 51.7K (92%) |
| **`qwen3-coder` (30B-A3B MoE)** | local (`local`, `4K..8K`, `r<=4`) | 14 / 20 (70%, fp 13) | 11 / 12 | 3 / 8 | **`$0.0000`** | **106ms / 106ms** | 184.2 tok/s | 155.1 s | 26.5K (0%) |
| **`deepseek/deepseek-v4-flash`** | openrouter (`medium`, `12288`) | 14 / 20 (70%) | 10 / 12 | 4 / 8 | `$0.0175` | 398ms / 17.5s | 126.6 tok/s | 794.8 s | 94.4K (95%) |
| **`qwen3-0.6b` (0.6B, local `slot1`)** | local (`local`, `2048`, `r<=2`) | 2 / 20 (10%, fp 2) | 2 / 12 | 0 / 8 | **`$0.0000`** | **56ms** / 4.0s | **517.6 tok/s** | 119.3 s | 61.2K (98%*) |
| **`qwen3-0.6b` (0.6B, LAN `worker-gpu`)** | local (`remote LAN`, `2048`, `r<=2`) | 1 / 20 (5%, fp 1) | 1 / 12 | 0 / 8 | **`$0.0000`** | 172ms / 10.1s | 201.0 tok/s | 319.4 s | 63.3K (95%*) |

`*` Thinking split estimated from streamed `reasoning_content` / `thinking_delta` character ratio where the API reports combined `output_tokens`.
`+` Anthropic adaptive thinking tokens are billed inside `output_tokens` without a separate wire-level count when `thinking_delta` is unstreamed.
`^` Reused identical-parameter `16,384`-token profile runs measured earlier on `2026-12-28` (`cloud-comparison-v0.10.json`) after the OpenRouter prepaid wallet reached `$0.0029` remaining following `deepseek-v4.1-flash-1214` (`19/20`) and `deepseek-v4-flash` (`14/20`).

---

## 4. Tier 2 Hard Suite Per-Task Outcome Matrix (8 Tasks)

Legend: `PASS` = passed round 1; `P(rN)` = local iterate loop rescued on round `N`; `ESC` = escalated to cloud target after local rounds exhausted and passed; `TRUNC` = exhausted active per-call output ceiling inside reasoning before closing code; `FAIL` = compile or unit-test assertion failure; `ERR` = transient OpenRouter HTTP 402 credit-reservation error; `REFUSE` = false-positive safety refusal on a defensive security audit prompt.

| Model | `glob` | `expr-eval` | `lru-ttl` | `deadlock` | `cron-next` | `interval` | `sec-review` | `diff-myers` | Hard Score |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | ---: |
| **Hybrid (`qwen4` + `haiku-5-5`)** | PASS | `P(r2)` | `P(r2)` | PASS | `P(r3)` | **ESC** | PASS | `P(r2)` | **8 / 8** |
| **Hybrid (`swift-qwen4` + `sonnet-5-6`)** | PASS | PASS | `P(r2)` | PASS | **ESC** | `P(r3)` | PASS | `P(r2)` | **8 / 8** |
| **Hybrid (`qwen4` + `gemini-3.8-flash`)** | **ESC** | PASS | **ESC** | PASS | `P(r2)` | **ESC** | PASS | **ESC** | **8 / 8** |
| `gemini-3.7-flash` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `gemini-3.8-flash` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `gemini-4-helium` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `claude-sonnet-5-5` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `claude-sonnet-5-6` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `gemini-4-hydrogen` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `gpt-5.6-terra` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `gpt-5.3-codex` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `claude-opus-5-6` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `claude-opus-5-5` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `gpt-5.4` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `gemini-4-neon` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `gpt-5.6-sol` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `gpt-5.5` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **8 / 8** |
| `qwen` (27B local) | PASS | PASS | `P(r2)` | `P(r2)` | PASS | FAIL | PASS | `P(r2)` | **7 / 8** |
| `deepseek-v4.1-flash-1214` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | TRUNC | **7 / 8** |
| `claude-haiku-5-5` | PASS | PASS | FAIL | PASS | PASS | PASS | PASS | PASS | **7 / 8** |
| `gpt-5.6-luna` | PASS | PASS | FAIL | PASS | PASS | PASS | PASS | PASS | **7 / 8** |
| `gemini-3.6-flash` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | FAIL | **7 / 8** |
| `gemini-3.1-pro-preview` | PASS | PASS | PASS | PASS | PASS | PASS | **REFUSE** | PASS | **7 / 8** |
| `claude-opus-4-8` | PASS | PASS | PASS | PASS | PASS | FAIL | PASS | PASS | **7 / 8** |
| `qwen4` (local) | PASS | PASS | FAIL | PASS | `P(r2)` | `P(r3)` | PASS | FAIL | **6 / 8** |
| `deepseek-v4.1-flash-1017` | PASS | PASS | PASS | PASS | TRUNC | PASS | PASS | TRUNC | **6 / 8** |
| `gpt-5.4-nano` | PASS | PASS | PASS | PASS | PASS | FAIL | PASS | FAIL | **6 / 8** |
| `swift-qwen4` (local) | PASS | FAIL | `P(r2)` | PASS | `P(r3)` | FAIL | PASS | FAIL | **5 / 8** |
| `gemini-3.1-flash-lite` | PASS | FAIL | PASS | PASS | FAIL | PASS | PASS | FAIL | **5 / 8** |
| `gemini-4-carbon` | FAIL | FAIL | PASS | PASS | PASS | PASS | FAIL | PASS | **5 / 8** |
| `claude-sonnet-4-6` | PASS | PASS | PASS | PASS | TRUNC | TRUNC | PASS | TRUNC | **5 / 8** |
| `deepseek-v4.1-flash` | TRUNC | TRUNC | PASS | PASS | ERR | PASS | PASS | ERR | **4 / 8** |
| `gpt-5.4-mini` | TRUNC | PASS | TRUNC | PASS | TRUNC | PASS | PASS | TRUNC | **4 / 8** |
| `deepseek-v4-flash` | TRUNC | PASS | TRUNC | PASS | TRUNC | PASS | PASS | TRUNC | **4 / 8** |
| `gemini-3.5-flash-lite` | FAIL | FAIL | FAIL | PASS | FAIL | FAIL | PASS | PASS | **3 / 8** |
| `claude-haiku-4-5-20251001` | FAIL | FAIL | PASS | PASS | FAIL | FAIL | PASS | FAIL | **3 / 8** |
| `qwen3-coder` (local) | `P(r2)` | FAIL | FAIL | PASS | FAIL | FAIL | PASS | FAIL | **3 / 8** |
| `qwen3-0.6b` (local `slot1`) | TRUNC | TRUNC | TRUNC | TRUNC | TRUNC | TRUNC | TRUNC | FAIL | **0 / 8** |
| `qwen3-0.6b` (LAN `worker-gpu`) | TRUNC | TRUNC | TRUNC | TRUNC | TRUNC | FAIL | FAIL | FAIL | **0 / 8** |

### 4.1 Distributed 2-Node LAN Worker (`worker-gpu`) Throughput & Parallel Non-Eviction Dispatch (`v0.11.5`)

To benchmark LocAIlity's distributed multi-node pooling alongside the local 24 GiB `slot1` sweep, `qwen3-0.6b` (`Qwen/Qwen3-0.6B-GGUF:Q8_0`, `32,768` context) was evaluated directly on the secondary 8 GiB LAN worker node (`worker-gpu`, `6.0 GiB` effective slot budget, HMAC-signed and identity-pinned LAN transport) across three workloads:

1. **5-repeat served throughput probe** (`locaility bench speed qwen3-0.6b --mode served --repeats 5 --pp 512 --tg 128 --now`)
2. **Full 20-task `v0.11` profile suite** (`--use-profile --posture balanced --expect-slot worker-gpu`, verifying `X-LOCAILITY-Slot: worker-gpu` on all 39 rounds)
3. **Dual-node concurrent non-eviction dispatch** (`qwen4` `35B-A3B` MoE resident on local `slot1` while `qwen3-0.6b` runs simultaneously on remote `worker-gpu`)

| Execution Target | Hardware Class | Served PP / TG (`locaility bench speed`, 5 reps) | Served Client / Server TG TTFT | 20-Task Profile Score | 20-Task Median Eff / Overall Speed | 20-Task Median 1st-Token TTFT | 20-Task Wall Time |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| **Local `slot1`** | 24 GiB RDNA3 (`20.4 GiB` budget, Vulkan `13732`) | 23,823.8 / 614.6 tok/s (`raw` baseline) | n/a (`raw`) | 2 / 20 (`R:2/12`, `H:0/8`) | 524.8 / 517.6 tok/s | 55.6 ms | 119.3 s |
| **LAN `worker-gpu`** | 8 GiB Pascal (`6.0 GiB` budget, signed LAN) | **2,734.3 / 220.6 tok/s** (`+/-3.35`) | **43.24 ms** / **25.47 ms** (`8.89 ms` `queue_wait_ms`) | 1 / 20 (`R:1/12`, `H:0/8`) | **205.1 / 201.0 tok/s** | 171.6 ms | 319.4 s |

**Dual-node parallel non-eviction verification (`slot1` + `worker-gpu` simultaneously warm):**

| Concurrent Request | Target Slot | HTTP Status | Queue Wait (`X-LOCAILITY-Queue-Ms`) | Completion Tokens | Individual Elapsed | Combined Parallel Wall Time | Slot Evictions |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| `qwen4` (`35B-A3B` MoE Rust task) | `slot1` (local 24 GiB) | `200` | `0 ms` | 96 | 2,033 ms | **2,033 ms** (`2,755 ms` sequential sum) | **0** |
| `qwen3-0.6b` (`0.6B` triage task) | `worker-gpu` (LAN 8 GiB) | `200` | `0 ms` | 96 | **722 ms** | (completed inside `qwen4` window) | **0** |

Key distributed takeaways:
- **Low signed LAN overhead:** End-to-end client TG TTFT on `worker-gpu` averaged **`43.24 ms`** against **`25.47 ms`** server-side TG prompt evaluation (`17.77 ms` client-minus-server TG delta including first-token decode; `8.89 ms` mean `queue_wait_ms` across all 10 PP and TG probes, `contended: false`).
- **Zero-eviction triage offload:** Keeping `qwen3-0.6b` pinned/warm on the 8 GiB LAN worker lets agents execute `triage` and `extract` classification calls in `~0.7 s` (`>200 tok/s`) in parallel with active `qwen4` coding sessions on `slot1`, eliminating the `10-20 s` model unload/reload penalty of swapping a `20 GiB` coder out of `slot1`.
- **Empirical `avoid_tasks` validation:** Both `slot1` (`2/20`) and `worker-gpu` (`1/20`) confirm that a `0.6B` thinking model spends `95-98%` of its `2,048`-token ceiling inside reasoning on multi-function Rust and Tier 2 Hard tasks, validating `locaility-profiles` setting `avoid_tasks: ["code", "hard"]` on `qwen3-0.6b*`.

---

## 5. Methodology Transparency, Spend Ledger & Excluded SKUs

- **Hard `$10.00` cumulative session budget (`$8.0343` actual spend):** Every cloud and Hybrid invocation shared one append-only JSONL spend ledger (`--budget-usd 10.00`) plus pre-call worst-case token reservation (`wouldExceedBudget` in [`scripts/lib/bench-profiles.mjs`](../../scripts/lib/bench-profiles.mjs)) so the final task could never overshoot `$10.00`. Total session cloud API spend across all Wave A, Wave B, smoke-test, and Hybrid calls finished at **`$8.0343`** (`$1.97` below the `$10.00` cap).
- **Hardware provenance:** Local coordinator runs executed sequentially on an anonymized Linux `x86_64` workstation (16-core desktop CPU, 32 GiB RAM, 24 GiB RDNA3 GPU `slot1` with `20.4 GiB` shared budget, `llama.cpp` Vulkan build `13732`). Distributed LAN worker runs executed through `locaility-gateway` over HMAC-signed, identity-pinned LAN transport to an anonymized secondary Linux `x86_64` node (12-core desktop CPU, 32 GiB RAM, 8 GiB Pascal GPU `worker-gpu` with `6.0 GiB` slot budget). `qwen3-0.6b` was benchmarked on both `slot1` (`517.6 tok/s` overall) and `worker-gpu` (`201.0 tok/s` overall; `2,734.3 tok/s` PP and `220.6 tok/s` TG in 5-repeat served speed probes) so both hardware brackets (`gpu-24g` and `gpu-8g`) are directly comparable on the exact same 20-task suite.
- **Wall-power electricity reference (`$0.16/kWh` USD):** When USB HID UPS wall-power telemetry is active on the serving node (`GET /admin/energy/sample`), `scripts/bench-cloud.mjs`, `locaility bench`, and `locaility bench speed` capture a `1 Hz` pre-run idle tare and per-task power window and compute `electricity_cost_usd` using `--cost-per-kwh <usd>`, else `energy.cost_per_kwh`, else the standard **`$0.16/kWh` USD reference default** (`cost_per_kwh_source: "default_reference_usd"`). Raw community run files in `TunedChaos/locaility-benchmarks` omit personal utility tariffs for privacy, while `leaderboard-v1.json` derives `est_electricity_cost_usd` at the same `$0.16/kWh` USD reference baseline (`reference_cost_per_kwh_usd: 0.16`).
- **Retired or credit-gated SKUs recorded in `unavailable_or_credit_gated`:**
  1. `gemini-4-argon`: Google's Generative Language API returned `HTTP 404 NOT_FOUND` (`"models/gemini-4-argon is no longer available to new users. Please update your code to use models/gemini-4-carbon"`). `gemini-4-carbon` is fully measured above (`17/20`, `$0.3142`).
  2. `deepseek/deepseek-r1-0528` & `deepseek/deepseek-v4-pro`: The prepaid OpenRouter test wallet reached `$0.0029` remaining (`HTTP 402 openrouter_credits`) after completing `deepseek-v4.1-flash-1214` (`19/20`, `$0.0057`) and `deepseek-v4-flash` (`14/20`, `$0.0175`). Both profiles remain seeded in `TunedChaos/locaility-profiles` at `suite_version: "catalog-v1"` with verified zero-drift pricing rather than fabricating unmeasured scores.
  3. Ultra-high-cost research SKUs (`gpt-5.4-pro` and `gpt-5.5-pro` at `$180 / 1M` output, `gpt-5.6-cyber` at `$75 / 1M`, `claude-opus-4-1` at `$75 / 1M`) were excluded by design.

### Reproducing This Sweep

```sh
# 1. Verify profile catalog merge, 33-variant rate table, 402 step-down, and 2D label solver
node scripts/bench-cloud.mjs --self-test

# 2. Local model with balanced family profile ($0.00 API spend)
node scripts/bench-cloud.mjs \
  --arm local --provider local --model qwen4 \
  --suite both --use-profile --posture balanced \
# 2b. Pin a 20-task run to a dedicated LAN worker slot (verifies X-LOCAILITY-Slot on every round)
llm-use load qwen3-0.6b --slot worker-gpu
node scripts/bench-cloud.mjs \
  --arm local --provider local --model qwen3-0.6b \
  --expect-slot worker-gpu --label-tag "LAN worker" \
  --suite both --use-profile --posture balanced \
  --out local-qwen3-0.6b-worker.json
llm-use down

# 3. Direct cloud or OpenRouter variant with shared spend circuit breaker
node scripts/bench-cloud.mjs \
  --arm cloud --provider gemini --model gemini-3.7-flash \
  --suite both --use-profile --posture balanced \
  --budget-usd 10.00 --ledger spend-ledger.jsonl \
  --out cloud-gemini-3.7-flash.json

# 4. LocAIlity Hybrid escalation arm (local iterate -> cloud rescue on unresolved tasks only)
node scripts/bench-cloud.mjs \
  --arm hybrid --model qwen4 \
  --escalate-provider anthropic --escalate-model claude-haiku-5-5 \
  --suite both --use-profile --posture balanced \
  --budget-usd 10.00 --ledger spend-ledger.jsonl \
  --out hybrid-qwen4-haiku-5-5.json
llm-use down

# 5. Render all 4 retina 2x PNG comparison charts
node scripts/bench-charts.mjs \
  --in docs/benchmarks/cloud-comparison-v0.11.json \
  --out-dir docs/images
```
