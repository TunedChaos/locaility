# Model finder (llm-find)

`llm-find` answers "do I have a local model for this workload, and if not, which one fits this machine?" It is read-only unless you pass `--download`.

## Commands

```sh
llm-find status                         # memory budget, slots, disk, quiet hours, download lock
llm-find installed                      # configured models and tools, downloaded or not
llm-find caps                           # capability catalog and what covers each capability
llm-find need "transcribe meetings"     # resolve a workload, list Hugging Face candidates that fit
llm-find need code --node worker-a      # rank candidates against a remote worker's slots and free disk
llm-find need code --explain            # same, with score parts and memory estimates
llm-find harvest [--apply] [--remote]   # dry-run or backfill local GGUF + registry facets/modalities
llm-find challengers --role code        # discover external challengers vs installed incumbents + bench history
llm-find get org/repo --capability code # dry run: files, size, estimate, fitting slot, guards
llm-find get org/repo --capability code --node worker-a  # remote dry run against worker-a
llm-find get org/repo --capability code --download --agent NAME
llm-find get org/repo --capability code --adapter-of qwen --lora-scale 0.8 # hot-mounted GGUF LoRA adapter
llm-find get ggerganov/whisper.cpp --capability audio/speech/stt --runtime whispercpp # managed ASR slot
llm-find get rhasspy/piper-voices --capability audio/speech/tts --runtime piper       # managed C++/ONNX TTS slot
llm-find get org/sd-gguf --capability art-2d/raster/illustration --runtime sdcpp      # managed diffusion slot
llm-find get org/repo --capability code --node worker-a --download  # only after user approval
llm-find get org/repo --capability code --download --schedule   # queue for quiet hours
llm-find get org/repo --capability 3d --reinstall-venv --download --yes # rebuild tool venv cleanly
llm-find repair-tools [--tool NAME] [--force] [--dry-run] [--yes]       # migrate/repair tool venvs (AMD ROCm / CUDA / CPU) without re-downloading HF weights
llm-find prune [--days 30] [--min-requests 1] [--apply --yes]  # list or remove unused model entries
llm-find pending                        # queued downloads
llm-find run-pending                    # run the oldest queued download if inside quiet hours
llm-find remove NAME [--yes]            # only entries llm-find added
```

## How fit is decided

Memory is estimated from the model, not from the download size:

- parameters come from Hugging Face metadata (`gguf.total` or `safetensors.total`), else from the repo name (7B, 8x7B);
- bits per weight come from the quant (for example Q4_K_M is about 4.85, Q8_0 about 8.5, BF16 16);
- the KV cache at the model's context and the runtime overhead are added, using the same formulas as the capacity planner (`crates/locaility-domain/src/config/planner.rs`);
- for mixture-of-experts models (names like 30B-A3B, or `num_experts` and `num_experts_per_tok` in the config), all weights still count toward the total, and the finder also computes how much memory the slot needs when the expert weights are offloaded to system RAM. Such a model can be marked "offload" when that part fits a slot and the rest fits free RAM;
- if parameters are unknown, the file size is used instead (shown as method "file-size").

The estimate is compared with your configured slots (`locaility plan` / `locaility install`). With no slots configured, the finder uses one slot sized to the hardware memory budget. `--max-gb X` replaces every slot budget with X.

For GGUF repos, the finder picks the most preferred quant (Q4_K_M first) whose estimate fits a slot, else the largest quant that fits, else an offload fit, else the smallest quant flagged too big.

## How candidates are ranked

score = 0.40 fit + 0.30 capability + 0.20 recency + 0.10 popularity

- fit: 1.0 fits a slot whose role matches the capability, 0.8 fits another slot, 0.4 only with expert offload, 0.3 size unknown, 0 does not fit;
- capability: 1.0 when the pipeline tag matches and the name or tags contain a catalog keyword, 0.7 pipeline match only, 0.3 otherwise, blended with hierarchical capability facet affinity harvested from Hugging Face `pipeline_tag`, `tags`, `library_name` (`peft`/`lora`), and `cardData`;
- recency: 1.0 if updated within 90 days, falling to 0 at two years, 0.3 if unknown;
- popularity: log-scaled downloads (80 percent) and likes (20 percent).

Fitting candidates are always listed before ones that do not fit. Popularity is only a tiebreaker; replace an installed model only after a challenger wins a benchmark on your hardware (see rules/local-first.md).

## Guards

Exit codes: 3 repo missing or gated, 4 another download running (one download at a time, under a lock in the state directory), 5 not enough disk (size plus `finder.disk_margin_gib`, default 30; when a `resources` section exists and this key is not set, the larger of 30 and the disk reserve, see resources.md), 6 estimate fits no slot, 7 large download outside quiet hours, 8 name taken, unverified namespace confirmation required (`--allow-unverified-org --yes`), or restricted upstream model license acknowledgement required (`--accept-license`), 9 post-download SHA-256 or streaming GGUF `chat_template` header verification failed. Downloads only accept `.gguf` and `.safetensors` weights (plus `ggml-*.bin` verified against the 4-byte C GGML tensor header solely under `--runtime whispercpp`, and `.onnx` + `.onnx.json` voice pairs verified against ONNX Protobuf headers and voice schema keys solely under `--runtime piper`; pickle/PyTorch `.pkl`, `.pt`, `.bin`, `.ckpt` formats are blocked), pin commit revisions (`--revision <40-hex-sha>` or HF commit `sha`) and `lfs.oid` SHA-256 digests, intersect Hugging Face repo tags with base-family `licensing` metadata in `rules/model_profiles.json` (so quantized GGUFs never launder upstream Llama, Gemma, or `CC-BY-NC-4.0` restrictions), write an atomic `<weight>.license.json` sidecar next to downloaded and LAN-staged weights, and inspect GGUF v2/v3 `tokenizer.chat_template` headers in O(1) memory before anything is registered. Downloads run through the `hf` CLI with `nice` and `ionice` where available.

## Quiet hours and scheduling

Downloads of `finder.large_download_gib` (default 5) or more only run inside `finder.quiet_hours` (default 02:00-08:00, in the machine's local time; windows may wrap midnight) unless you pass `--now`. `--schedule` queues such a download in the `downloads` table of the kit database instead (it still refuses models that do not fit memory or disk). Run the queue from cron or a timer:

```
*/30 * * * * $HOME/.local/bin/llm-find run-pending
```

Config, all optional:

```json
"finder": {"quiet_hours": "02:00-08:00", "large_download_gib": 5, "disk_margin_gib": 30}
```

## Registration

- Text and multimodal GGUF models are added to `models` in the kit config with `added_by: llm-find`, an estimated `memory_gib`, their capability (or canonical/custom hierarchical `domain/subdomain/specialty` facet path passed via `--capability`) as role, `pin` when `--slot` is given, and automatically harvested `facets`, `modalities`, and `base_model` / `adapter_of` provenance extracted from the Hugging Face model card and streaming O(1)-memory GGUF KV header (`general.architecture`, `general.name`, `general.finetune`, `general.tags`, `general.languages`, `general.base_model.0.name`). The config is backed up once per run.
- Other model kinds (speech, image, 3D mesh, video, audio tools) get a virtual environment under the state directory's `tools/` folder (`uv venv --clear` when `--yes` or `--reinstall-venv` is passed, else `python -m venv`) and an entry under `tools`. `gateway/src/finder/tool_recipe.rs` automatically selects the hardware-matched PyTorch wheel index from `HardwareInfo` (ROCm `rocm7.2` on Linux AMD GPUs, default PyPI CUDA on NVIDIA GPUs, MPS on macOS, or `cpu` on zero-GPU hosts, overridable via `LOCAILITY_PYTORCH_INDEX_URL`), and `llm-find repair-tools --yes` rebuilds mismatched or broken tool virtual environments in place without re-downloading cached Hugging Face snapshots. Registered `3d` and `video-generation` tools auto-project in memory as VRAM-scheduled `tool_venv` (`__tool-media-serve`) models served over `POST /v1/3d/generations` and `POST /v1/videos/generations` (calibrated via `locaility bench calibrate --role 3d-gen` and `--role video-gen`). Install recipes (Python version, packages, run template) are data in `rules/capabilities.json` under `recipes` (including consent-gated local `3d` `.glb` mesh generation and `video-generation`, alongside workload mappings for `dcc-3d` Blender/Maya/3ds Max/Houdini/OpenUSD, `shaders-render`, `cad-eda`, `game-engines`, `audio-dsp`, `gis-geospatial`, `quantum-physics`, `security-re`, and `office-automation`); `--pip` and `--run` override them.
- If the gateway is running, the finder calls `POST /admin/reload`, so the new model is usable without a restart. With llama.cpp, the router picks up a new model the next time no other model is loaded (the kit restarts the router with the new presets automatically at that point).

## Remote worker downloads (`--node`)

When remote `locaility-node` workers are configured on the coordinator, pass `--node <name>` (or `node` in MCP `locaility_need` / `locaility_find_get`) to evaluate candidates and plan or run downloads on that worker through the coordinator admin API:

- Workers reject remote downloads with HTTP `403` by default unless opted in with `locaility-node --allow-downloads` or `allow_downloads: true` in worker `config.json`. Authentication (`401`) is always enforced before checking `allow_downloads`.
- `llm-find get ... --node <name>` is always dry-run by default (`POST /admin/nodes/<name>/download/plan` -> worker `POST /models/plan`), writing zero files and reporting target node name, download size, memory estimate vs slot budget, free disk before/after, quiet-hours status, and blockers.
- Agents must present all four figures (target node name, download size, memory estimate vs target worker slot budget, and remote worker free disk space) and obtain explicit user approval before running `--download` (or `--schedule` / `--now`). Only one download runs at a time per worker node.

## External challenger discovery (`llm-find challengers`)

`llm-find challengers` compares your installed role incumbents (and their recorded local `locaility bench` pass rates and throughput in `locaility.db`) against external model sources (Hugging Face, Ollama library metadata, and curated public coding/reasoning/triage/writing benchmark leaderboards, plus optional `LOCAILITY_BENCHMARK_FEED` JSON files):

```sh
llm-find challengers --role code                    # query all sources for fitting code challengers
llm-find challengers --source leaderboard --json    # machine-readable report from leaderboard data
llm-find challengers --role reasoning --node worker-a  # evaluate against a remote worker's budgets
```

The command is strictly read-only and is also available as the `locaility_challengers` MCP tool. Every candidate includes download size, estimated memory vs slot budget, free disk space, score delta vs the incumbent, and the exact `llm-find get` dry-run and `locaility bench` commands. Installed incumbents also include the latest measured `speed_benchmarks` throughput (mode and date) when available; see [docs/bench-speed.md](bench-speed.md). Always ask the user before downloading, and promote a challenger only after it wins `locaility bench INCUMBENT CHALLENGER --role ROLE --promote` locally on your hardware.

For offline testing, set `LOCAILITY_CHALLENGER_FIXTURE` to a JSON fixture file.

### Pareto challenger trials (`locaility bench trial`)

`locaility bench trial` turns Pareto challenger discovery into a consent-gated verification workflow:

```sh
locaility bench trial [--role code] [--json]                         # zero-download dry-run plan of worthy uninstalled Pareto candidates
locaility bench trial --role code --apply --yes [--promote]          # download, 1-turn load smoke, 2-3 micro-bench cases, auto-clean losers
```

By default (`preferences.auto_trial = "off"`), weekly `intel_sync` records fitting uninstalled Pareto candidates (`tier_gap_fill`, `efficiency_pareto`, and `quality_upgrade`) in `<state_dir>/weekly_verify.json` without downloading weights. When invoked with `--apply --yes` (or during quiet/idle hours when opted into `preferences.auto_trial = "all"`), `bench trial` downloads the top fitting GGUF, runs a 1-turn `/v1/chat/completions` load smoke test plus 2 to 3 deterministic micro-benchmark cases, records empirical results to `model_scorecards`, unloads the slot, optionally promotes winners (`--promote`), and automatically removes losing trial config entries and cached weights unless `--keep-loser` is passed.

## Unused-model pruning (`llm-find prune`)

`llm-find prune` reads local request history plus local and remote worker empirical `model_scorecards` and `facet_scorecards` from `locaility.db` and recommends removing configured models that had fewer than `min_requests` (default `1`) requests in the last `window_days` (default `30`) or are empirically dominated:

- Always preserves active models regardless of size, `default_model`, models listed in `models_cleanup.keep_models`, empirical leaders per active task tier or leaf specialty facet (`depth >= 2`, including dedicated media runtimes `piper`, `whispercpp`, and `sdcpp`), and any model that is the sole provider of a capability, role, or media modality.
- Surfaces dominated or high-escalation second/third challengers first with empirical pass posterior, escalation rate, and average Wh rationale across CLI, MCP (`locaility_find_manage`), `/admin/control/models`, and worker `/control/models`.
- When `locaility.db` has no local request history or empirical scorecards yet, preserves all models safely.
- Dry run by default; applying requires `--apply --yes` and backs up `config.json` before removing candidate entries (weight files in the Hugging Face cache are left untouched).
- Controlled by `models_cleanup.prune_unused` (default `true`, configurable via `locaility install --prune-unused true|false` or `locaility setup --set prune_unused=false`). When `false`, `--apply` refuses unless `--force` is passed.

## Known notes

- Configured models and their capabilities live in `config.json` (or `config.toml`), which remains human-editable and version-controlled under `schema_version: 1`; download state is tracked in the `downloads` table of `locaility.db` (with an append-only `downloads.jsonl` audit record in the state directory).
- MoE active-parameter detection relies on the repo name or config fields; repos that publish neither are treated as dense (a safe overestimate for offload).
