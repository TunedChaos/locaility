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

## Measured local performance (`v0.9.x`, 12 deterministic tasks)

Real-hardware runs of `scripts/bench-ab.sh --mode local --max-rounds 5 --max-tokens 2400` on a two-node Linux setup demonstrate why tier routing and separated retry accounting matter (full tables in [`docs/benchmarks/results-v0.9.md`](https://github.com/flyingmongoose/locaility/blob/main/docs/benchmarks/results-v0.9.md)):

| Local Tier | Pass Rate | First-Pass | Retry Ratio | Wall Time | Gross Cloud-Equiv | Excluded Retry Churn |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Large (35B-A3B MoE, local 24 GiB GPU) | 12 / 12 (100%) | 11 / 12 (91.7%) | 12.3% (1 retry) | 56.71 s | `$0.1479` | `$0.0131` |
| Small (0.6B dense, LAN 8 GiB worker GPU) | 3 / 12 (25%) | 1 / 12 (8.3%) | 84.2% (38 retries) | 428.20 s | `$0.2661` | `$0.9846` |

## Canonical files

- [`docs/model-finder.md`](https://github.com/flyingmongoose/locaility/blob/main/docs/model-finder.md): full finder spec, TODO list, and known gaps.
- [`docs/benchmarks/results-v0.9.md`](https://github.com/flyingmongoose/locaility/blob/main/docs/benchmarks/results-v0.9.md): anonymized real-hardware multi-tier A/B benchmark results.
- [`docs/benchmark-ab.md`](https://github.com/flyingmongoose/locaility/blob/main/docs/benchmark-ab.md): A/B benchmark methodology and separated ROI accounting.
- [`rules/capabilities.json`](https://github.com/flyingmongoose/locaility/blob/main/rules/capabilities.json): capability catalog and tool install recipes.
- [`rules/bench_suites.json`](https://github.com/flyingmongoose/locaility/blob/main/rules/bench_suites.json): bench suite definitions.
- [`docs/rules-guide.md`](https://github.com/flyingmongoose/locaility/blob/main/docs/rules-guide.md): routing steps, heavy jobs, enforcement hooks.

## Known gaps

- Model registry and capabilities live in `config.json` rather than SQLite tables.
- Scheduled download jobs live in the `downloads` SQLite table; completed download history is also appended to `downloads.jsonl` in the state directory.
- MoE active-parameter detection relies on the repo name or config fields; repos that publish neither are treated as dense, which is a safe overestimate for offload.

Troubleshooting for exit codes 4 through 9: [[Troubleshooting and FAQ|Troubleshooting-and-FAQ]].
