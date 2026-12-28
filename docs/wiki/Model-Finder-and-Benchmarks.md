`llm-find` answers two questions: do I already have a local model for this workload, and if not, which one fits this machine right now? It is read-only unless you pass `--download`. `locaility bench` answers the follow-up question: does a challenger actually beat the installed model for a role on this hardware?

Both exist to keep model choices evidence-based instead of popularity-based.

Related: [[CLI and MCP Reference|CLI-and-MCP-Reference]], [[Hardware Profiles and Resources|Hardware-Profiles-and-Resources]].

## Mental model

1. Ask what you have: status, installed, caps.
2. Ask what a workload needs: `llm-find need`.
3. Dry run a specific repo, then download only after asking the user.
4. Queue large downloads into quiet hours.
5. Replace an installed model only when a benchmark says so.

## Read-only discovery

```sh
llm-find status                         # memory budget, slots, disk, quiet hours, download lock
llm-find installed                      # configured models and tools, downloaded or not
llm-find caps                           # capability catalog and what covers each capability
```

`caps` is the fastest way to see a coverage gap before you go looking for a repo.

## Resolving a workload

```sh
llm-find need "transcribe meetings"     # resolve the workload, list Hugging Face candidates that fit
llm-find need code --explain            # same, with score parts and memory estimates
```

`--explain` is worth running before you commit to a repo, because it shows which part of the score is carrying the candidate and the per-candidate memory estimate.

## Downloading: dry run first

```sh
llm-find get org/repo --capability code                       # dry run: files, size, estimate, fitting slot, guards
llm-find get org/repo --capability code --download --agent NAME
llm-find get org/repo --capability code --download --schedule # queue for quiet hours
llm-find get org/repo --capability code --download --now      # skip the quiet-hour wait
llm-find need code --node worker-a                            # inspect fitting candidates for a remote worker
llm-find get org/repo --capability code --node worker-a       # dry-run remote plan (--download requires worker --allow-downloads and explicit approval)
```

A bare `get` never writes. Add `--download` only after the dry run reports a fitting slot and enough disk, and after the user has approved with the target node (if remote), size, memory estimate, and free disk stated.

## Queue, pending work, cleanup

```sh
llm-find pending                        # queued downloads
llm-find run-pending                    # run the oldest queued download if inside quiet hours
llm-find challengers --role code        # external challengers vs incumbents and bench history
llm-find prune [--apply --yes]          # flag or remove unused redundant model entries
llm-find remove NAME [--yes]            # only entries llm-find added
```

Drive the queue from cron or a timer, for example every 30 minutes calling `run-pending` against the kit binary. `remove` refuses anything the finder did not add itself.

## How fit is decided

Memory is estimated from the model, never from the download size:

- parameter count comes from Hugging Face metadata (`gguf.total` or `safetensors.total`), else from the repo name (7B, 8x7B);
- bits per weight come from the quant (Q4_K_M is about 4.85, Q8_0 about 8.5, BF16 16);
- the KV cache at the model's context plus runtime overhead are added, using the same formulas as the capacity planner in `gateway/src/planner.rs`;
- for mixture-of-experts models (names like 30B-A3B, or `num_experts` and `num_experts_per_tok` in the config), all weights still count toward the total, and the finder separately computes the slot memory needed when expert weights are offloaded to system RAM. Such a model can be marked `offload` when that part fits a slot and the rest fits free RAM;
- if parameters are unknown, file size is used instead and the method is shown as `file-size`.

The estimate is compared against your configured slots from `locaility plan` or `locaility install`. With no slots configured, one slot sized to the hardware memory budget is assumed. `--max-gb X` replaces every slot budget with X.

For GGUF repos the finder picks the most preferred quant (Q4_K_M first) whose estimate fits a slot, else the largest quant that fits, else an offload fit, else the smallest quant flagged too big.

## How candidates are ranked

score = 0.40 fit + 0.30 capability + 0.20 recency + 0.10 popularity

- **fit**: 1.0 fits a slot whose role matches the capability, 0.8 fits another slot, 0.4 only with expert offload, 0.3 size unknown, 0 does not fit;
- **capability**: 1.0 when the pipeline tag matches and the name or tags contain a catalog keyword, 0.7 pipeline match only, 0.3 otherwise;
- **recency**: 1.0 if updated within 90 days, falling to 0 at two years, 0.3 if unknown;
- **popularity**: log-scaled downloads (80 percent) and likes (20 percent).

Fitting candidates always sort ahead of ones that do not fit. Popularity is only a tiebreaker.

## Guards and exit codes

| Code | Meaning |
| --- | --- |
| 3 | repo missing or gated |
| 4 | another download running (one at a time, under a lock in the state directory) |
| 5 | not enough disk (size plus `finder.disk_margin_gib`) |
| 6 | estimate fits no slot |
| 7 | large download outside quiet hours |
| 8 | name taken |
| 9 | verification failed |

Config, all optional:

```json
"finder": {"quiet_hours": "02:00-08:00", "large_download_gib": 5, "disk_margin_gib": 30}
```

- Downloads of `finder.large_download_gib` (default 5) or more only run inside `finder.quiet_hours` (default 02:00-08:00 in the machine's local time; windows may wrap midnight) unless `--now` is passed and the user approves.
- `--schedule` queues such a download in the `downloads` table of the kit database. It still refuses models that do not fit memory or disk.
- `finder.disk_margin_gib` defaults to 30. When a `resources` section exists and this key is unset, the larger of 30 and the disk reserve is used. See [[Hardware Profiles and Resources|Hardware-Profiles-and-Resources]].
- Downloads run through the `hf` CLI with `nice` and `ionice` where available, and every file is size-checked in the Hugging Face cache before anything is registered.
- Always ask the user before any download, regardless of size.

## What registration does

- Text GGUF models are added to `models` in the kit config with `added_by: llm-find`, an estimated `memory_gib`, the capability as role, and `pin` when `--slot` is given. The config is backed up once per run.
- Other kinds (speech, image, audio tools) get a virtual environment under the state directory's `tools/` folder (uv when available, else `python -m venv`) plus an entry under `tools`. Install recipes are data in `rules/capabilities.json` under `recipes`; `--pip` and `--run` override them.
- If the gateway is running, the finder calls `POST /admin/reload` so the model is usable without a restart. With llama.cpp, the router picks up a new model the next time no other model is loaded.

## Replacing a model: llm-find challengers and locaility bench

Run `llm-find challengers --role ROLE` (or MCP `locaility_challengers`) to discover external challengers from Hugging Face, Ollama, and public benchmarks that fit your slots and disk budget, compared against installed incumbents and recorded `locaility.db` benchmark scores.

Replace an installed model for a role only after a challenger wins a benchmark for that role on this hardware. Claimed scores and download counts are not evidence.

`locaility bench` runs the same deterministic suite against both models through the gateway, scores them with a strict verifier, and promotes only when the challenger's pass rate is strictly higher, or its pass rate is equal with at least 10 percent higher throughput. With `--promote`, a winning challenger takes over the role.

A model review benchmarks one challenger at a time and keeps it only if it wins. Never remove a model without that review.

## Unified throughput benchmark: `locaility bench speed`

`locaility bench speed` measures both offline `raw` throughput (`llama-bench --offline` with preset flags forwarded) and live gateway `served` throughput (warmed, KV-prefix cache busted, decode-only `tg tok/s` and TTFT, excluded from usage ROI via `X-LOCAILITY-Agent: locaility-bench`) in one command.

```sh
locaility bench speed --mode both --now                     # measure all installed models (default window: quiet hours)
locaility bench speed show                                  # latest measured results per (model, mode)
locaility bench speed export --out speed.json --format json # fail-closed scrubbed JSON or CSV export
```

See [`docs/bench-speed.md`](https://github.com/TunedChaos/locaility/blob/main/docs/bench-speed.md) for profile coverage, safety holds, and dashboard integration.

## Measured local performance (`v0.10.8`, anonymized two-node Linux workstation)

Measured on `locaility-gateway` `0.10.8` (`2026-12-28`, `llama.cpp` Vulkan build `13732`) across a 24 GiB RDNA3 coordinator GPU (`slot1`, 20.4 GiB budget) and an 8 GiB LAN worker GPU (`worker-gpu`, 6.0 GiB budget, signed LAN transport). Full per-task tables and methodology live in [`docs/benchmarks/results-v0.10.md`](https://github.com/TunedChaos/locaility/blob/main/docs/benchmarks/results-v0.10.md) and [`docs/benchmarks/speed-v0.10.8.json`](https://github.com/TunedChaos/locaility/blob/main/docs/benchmarks/speed-v0.10.8.json).

### Unified throughput (`locaility bench speed --mode both`, pp512 / tg128, 5 repeats)

| Model | Quant | Type | Ctx | Raw PP / TG (tok/s) | Served Backend | Served PP / TG (tok/s) | Served TTFT (ms) |
| --- | --- | --- | ---: | ---: | --- | ---: | ---: |
| `qwen4` | `UD-IQ4_XS` | MoE | 131,072 | 3,014.6 / 143.9 | Vulkan (`13732`) | 1,525.0 / 164.4 | 164.9 |
| `swift-qwen4` | `IQ4_XS` | MoE | 131,072 | 3,052.0 / 143.7 | Vulkan (`13732`) | 1,442.2 / 162.3 | 168.4 |
| `qwen3-coder` | `UD-Q4_K_XL` | MoE | 81,920 | 4,030.0 / 234.9 | Vulkan (`13732`) | 3,068.4 / 198.2 | 58.0 |
| `qwen` | `Q4_K_M` | dense | 65,536 | 942.1 / 45.6 | Vulkan (`13732`) | 711.1 / 42.5 | 232.2 |
| `qwen3-0.6b` | `Q8_0` | dense | 32,768 | 23,823.8 / 614.6 | `remote` (LAN worker) | 2,858.5 / 226.7 | 46.6 |

### Real-task A/B quality, iterate fix-loop, and ROI (`scripts/bench-ab.sh`, 12 deterministic tasks)

Runs of `scripts/bench-ab.sh --mode local --max-rounds 5 --max-tokens 2400` at temperature `0.0`, verified with `rustc`, `jq`, and doc linters (`$3 / $15` per 1M reference cloud pricing):

| Model | Slot | Pass Rate | First-Pass | Retry Share | Wall Time | Gross Cloud-Equiv | Excluded Retry Churn |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `qwen4` | `slot1` | **12 / 12 (100%)** | 12 / 12 (100%) | 0.0% (0 retries) | 56.95 s | `$0.1699` | `$0.0000` |
| `swift-qwen4` | `slot1` | **12 / 12 (100%)** | 11 / 12 (91.7%) | 22.9% (2 retries) | 57.84 s | `$0.1464` | `$0.0280` |
| `qwen` | `slot1` | **12 / 12 (100%)** | 12 / 12 (100%) | 0.0% (0 retries) | 241.70 s | `$0.1645` | `$0.0000` |
| `qwen3-coder` | `slot1` | 11 / 12 (91.7%) | 11 / 12 (91.7%) | 55.9% (4 retries) | **15.46 s** | `$0.0331` | `$0.0138` |
| `qwen3-0.6b` | `worker-gpu` | 3 / 12 (25.0%) | 1 / 12 (8.3%) | 84.0% (38 retries) | 416.07 s | `$0.2661` | `$0.9629` |

For earlier `v0.9.x` multi-tier results plus two-host adaptive load balancing, KV-prefix affinity, and virtual model pool validation, see [`docs/benchmarks/results-v0.9.md`](https://github.com/TunedChaos/locaility/blob/main/docs/benchmarks/results-v0.9.md).

## Local vs. Direct Cloud vs. LocAIlity Hybrid Comparison (`v0.11.3`, 38 runs, 20 tasks)

To quantify the real-world quality, latency, thinking-token, and spend trade-offs beyond routine tasks, `v0.10.10` added an 8-task **Tier 2 Hard** deterministic suite ([`docs/benchmarks/ab-tasks-hard.json`](https://github.com/TunedChaos/locaility/blob/main/docs/benchmarks/ab-tasks-hard.json)) and a zero-Python multi-provider SSE runner ([`scripts/bench-cloud.mjs`](https://github.com/TunedChaos/locaility/blob/main/scripts/bench-cloud.mjs)) plus SVG/PNG chart renderer ([`scripts/bench-charts.mjs`](https://github.com/TunedChaos/locaility/blob/main/scripts/bench-charts.mjs)). `v0.11.3` benchmarks **38 complete 20-task runs** (`--use-profile --posture balanced`) across all 5 installed local models, 30 cloud variants (Gemini 3 & 4, OpenAI GPT-5, Anthropic Claude 4 & 5, and OpenRouter DeepSeek), and 3 live LocAIlity Hybrid arms. The full leaderboard, per-task matrix, and model buyer's guide are published in [`docs/benchmarks/cloud-comparison-v0.11.md`](https://github.com/TunedChaos/locaility/blob/main/docs/benchmarks/cloud-comparison-v0.11.md) (with the earlier `4K` unprofiled baseline preserved in [`docs/benchmarks/cloud-comparison-v0.10.md`](https://github.com/TunedChaos/locaility/blob/main/docs/benchmarks/cloud-comparison-v0.10.md)).

![Quality vs. API Cost Pareto Frontier (20 Deterministic Tasks)](https://github.com/TunedChaos/locaility/blob/main/docs/images/bench-pareto-cost-quality.png?raw=true)

| Arm / Model | Combined (20) | Routine (12) | Hard (8) | API Spend | Median TTFT (1st / Vis) | Overall Speed |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `gemini-3.8-flash` (`low`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | `$0.0542` | 1.3s / 1.3s | 110.2 tok/s |
| **Hybrid (`qwen4` + `claude-sonnet-5-6`)** | **20 / 20 (100%)** | 12 / 12 | 8 / 8 (4 esc) | **`$0.0740`** | 244 ms / 4.5s | 194.3 tok/s |
| `claude-sonnet-5-6` (`medium`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | `$0.1873` | 2.1s / 2.1s | 138.1 tok/s |
| `gemini-4-hydrogen` (`low`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | `$0.2125` | 1.7s / 3.1s | 222.3 tok/s |
| `gpt-5.6-sol` (`medium`) | **20 / 20 (100%)** | 12 / 12 | 8 / 8 | `$0.6075` | 1.5s / 1.5s | 118.5 tok/s |
| `gpt-5.6-terra` (`medium`) | 19 / 20 (95%) | 12 / 12 | 7 / 8 | `$0.2332` | 2.2s / 2.2s | 70.6 tok/s |
| `claude-opus-5-6` (`medium`) | 19 / 20 (95%) | 11 / 12 | 8 / 8 | `$0.4174` | 825 ms / 825 ms | 130.0 tok/s |
| `deepseek-v4.1-flash-1017` (`prof`) | **18 / 20 (90%)** | 12 / 12 | **6 / 8** | **`$0.0225`** | 483 ms / 4.2s | 238.4 tok/s |
| `swift-qwen4` (local `iterate`) | **17 / 20 (85%)** | 12 / 12 | 5 / 8 | **`$0.0000`** | 244 ms / 4.1s | 188.2 tok/s |
| `gpt-5.6-luna` (`medium`) | 17 / 20 (85%) | 12 / 12 | 5 / 8 | `$0.0275` | 2.9s / 2.9s | 90.8 tok/s |
| `qwen4` (local `iterate`) | 16 / 20 (80%) | 12 / 12 | 4 / 8 | **`$0.0000`** | 244 ms / 4.5s | 194.3 tok/s |
| `deepseek-v4.1-flash-1214` (`prof`) | 16 / 20 (80%) | 12 / 12 | 4 / 8 | **`$0.0068`** | 416 ms / 3.2s | **269.2 tok/s** |
| `claude-haiku-5-5` (`default`) | 16 / 20 (80%) | 12 / 12 | 4 / 8 | `$0.0171` | 2.9s / 2.9s | 228.1 tok/s |
| `qwen3-coder` (local `iterate`) | 15 / 20 (75%) | 12 / 12 | 3 / 8 | **`$0.0000`** | **107 ms / 107 ms** | 183.2 tok/s |

Key takeaways:
- **Routine saturation locally:** Four of five local models score `12 / 12` at `$0` API spend and `107-381 ms` first-token TTFT.
- **Hybrid economics:** LocAIlity Hybrid keeps `16 / 20` tasks (`80%`) completely local and hits `20 / 20` for `$0.0740` (2.5x cheaper than cloud-only `claude-sonnet-5-6`, 5.6x cheaper than `claude-opus-5-6`, and 8.2x cheaper than `gpt-5.6-sol`).
- **Per-model parameter profiles:** Gemini `medium` models spent `91-93%` of tokens in hidden thinking under `4,096` and dropped to `12-14 / 20`, whereas switching Gemini to `low` effort restored `20 / 20` (`$0.0542` on `gemini-3.8-flash`). In contrast, DeepSeek V4.1 Flash still burned `87-92%` reasoning tokens at `low` effort; enabling `locaility profile` (`--use-profile --posture quality`) raised `deepseek-v4.1-flash-1017` from `15 / 20` to **`18 / 20` (`$0.0225`, new Pareto frontier point)** and `deepseek-v4.1-flash-1214` to `16 / 20` at **`269.2 tok/s`** for `$0.0068`.

## Canonical files

- [`docs/model-finder.md`](https://github.com/TunedChaos/locaility/blob/main/docs/model-finder.md): full finder spec, TODO list, and known gaps.
- [`docs/bench-speed.md`](https://github.com/TunedChaos/locaility/blob/main/docs/bench-speed.md): unified `locaility bench speed` throughput benchmark spec and safety rails.
- [`docs/benchmarks/cloud-comparison-v0.11.md`](https://github.com/TunedChaos/locaility/blob/main/docs/benchmarks/cloud-comparison-v0.11.md): `v0.11.3` 38-run profile-tuned multi-variant benchmark report, model buyer's guide, and 4 retina PNG charts.
- [`docs/benchmarks/cloud-comparison-v0.11.json`](https://github.com/TunedChaos/locaility/blob/main/docs/benchmarks/cloud-comparison-v0.11.json): sanitized 38-run aggregate JSON dataset.
- [`docs/benchmarks/cloud-comparison-v0.10.md`](https://github.com/TunedChaos/locaility/blob/main/docs/benchmarks/cloud-comparison-v0.10.md): `v0.10.10` 20-task `4K` unprofiled baseline comparison report.
- [`docs/benchmarks/cloud-comparison-v0.10.json`](https://github.com/TunedChaos/locaility/blob/main/docs/benchmarks/cloud-comparison-v0.10.json): sanitized 20-task aggregate JSON dataset.
- [`docs/benchmarks/ab-tasks-hard.json`](https://github.com/TunedChaos/locaility/blob/main/docs/benchmarks/ab-tasks-hard.json): 8-task Tier 2 Hard deterministic suite.
- [`docs/benchmarks/results-v0.10.md`](https://github.com/TunedChaos/locaility/blob/main/docs/benchmarks/results-v0.10.md): anonymized `v0.10.8` 5-model throughput and 12-task A/B benchmark report.
- [`docs/benchmarks/speed-v0.10.8.json`](https://github.com/TunedChaos/locaility/blob/main/docs/benchmarks/speed-v0.10.8.json): fail-closed scrubbed `locaility bench speed export` JSON dataset.
- [`docs/benchmarks/results-v0.9.md`](https://github.com/TunedChaos/locaility/blob/main/docs/benchmarks/results-v0.9.md): historical `v0.9.x` A/B results and two-host load balancing, KV-affinity, and virtual pool validation.
- [`docs/benchmark-ab.md`](https://github.com/TunedChaos/locaility/blob/main/docs/benchmark-ab.md): A/B benchmark methodology and separated ROI accounting.
- [`rules/capabilities.json`](https://github.com/TunedChaos/locaility/blob/main/rules/capabilities.json): capability catalog and tool install recipes.
- [`rules/bench_suites.json`](https://github.com/TunedChaos/locaility/blob/main/rules/bench_suites.json): bench suite definitions.
- [`docs/rules-guide.md`](https://github.com/TunedChaos/locaility/blob/main/docs/rules-guide.md): routing steps, heavy jobs, enforcement hooks.

## Known gaps

- Model registry and capabilities live in `config.json` rather than SQLite tables.
- Scheduled download jobs live in the `downloads` SQLite table; completed download history is also appended to `downloads.jsonl` in the state directory.
- MoE active-parameter detection relies on the repo name or config fields; repos that publish neither are treated as dense, which is a safe overestimate for offload.

Troubleshooting for exit codes 4 through 9: [[Troubleshooting and FAQ|Troubleshooting-and-FAQ]].
