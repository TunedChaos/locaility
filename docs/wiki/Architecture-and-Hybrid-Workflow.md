How a LocAIlity session works: local models do the bulk, the cloud model adds only judgment local models cannot reliably provide, and every layer is built to keep the machine responsive.

## The local-first loop

1. **Local draft.** The agent starts every non-trivial task with a local model: coding, writing, drafting, summaries, analysis, triage, planning.
2. **Local iteration.** At the `iterate` level (the default), the local model keeps fixing its own output until it compiles or builds, linters and type checkers report nothing, and tests pass. For non-code work: the draft meets the requirements and passes a local self-critique. Local fix rounds are capped (default 5).
3. **Cloud final pass.** Only then does a cloud model review the final result: it reviews, fixes, fact-checks, adjusts tone, and tests. Send it the local draft or a diff, not the whole context.
4. **Usage logging.** Work that skips the local pass on purpose is recorded with `llm-ask skip`, so `llm-ask usage` can show the local share.

## Iteration levels

The level decides how far local models go before a cloud model is used. Pick at install time with `--iteration-level`; the default is `iterate` (2):

| Level | Name | Behavior |
|---|---|---|
| 1 | `single` | One local first draft, then the cloud model reviews and fixes. |
| 2 | `iterate` (default) | Local model fixes its own output until checks pass (cap: `--max-rounds`, default 5). |
| 3 | `local-only` | Local models do all of the work; cloud only when the user asks. |

`locaility install`, `locaility update`, and `locaility rules install` accept `--iteration-level`, `--max-rounds`, and `--max-send-backs`. The choice is saved in the config under `rules`, and each agent only sees the rendered variant it should follow.

## Send-backs

At any level, the cloud model can send failures back to the local model as a concise fix plan instead of fixing directly, up to `--max-send-backs` per prompt (default 3; `0` disables). When the local fix-round cap is hit, the cloud model gets a short summary of what still fails (commands run, remaining errors), not the whole context. Full loop details: [`docs/rules-guide.md`](https://github.com/flyingmongoose/locaility/blob/main/docs/rules-guide.md).

## Components

- **Capacity planner** (`locaility detect` / `locaility plan`): detects VRAM, GPU count, RAM, and disk, then offers slot layouts that fit with headroom: one large model, two medium, three or four small, or multi-GPU splits.
- **Gateway** (`llm-use up`, default port 18765): one local endpoint for all agents, powered by a single standalone Rust multi-call binary (`locaility-gateway`, available as signed prebuilt binaries or built from source). Per-model FIFO queues with crash-durable `queue.db` (or optional Valkey) queued-prompt inspection and non-retryable cancellation (`POST /admin/queue/{request_id}/cancel` / `llm-use cancel`), concurrency caps per slot, safe swaps, native runtime process management, per-model external OpenAI URL passthrough (`url` + `api_model` + optional `allow_plaintext` for Ollama, LM Studio, KTransformers, or AirLLM HTTP servers), opt-in `allow_disk_offload: true` (`llama.cpp` `mmap` disk streaming excluded from automatic fast-tier picks), secret guard on request bodies, idle auto-unload after `gateway.idle_timeout_s` (default 900 seconds), and a SQLite usage log (counts only, never prompt or response text).
- **Rule files**: `rules/local-first.md` written into each platform's global rule file between BEGIN and END markers, rendered for the chosen iteration level. Re-runs do nothing when nothing changed; `locaility rules remove` takes the block out.
- **Review packets**: `locaility review-packet` prints one compact markdown packet (changed files with diff stats, last saved run's test/clippy results, TODO/FIXME markers on added lines) so reviewers read the packet plus targeted hunks instead of whole files.
- **Task holds**: heavy jobs run through `llm-use run -- <cmd>`, which unloads models, runs the command niced, and tags the run with a task id. The gateway holds that slot for the whole task and reloads the model into the same slot afterwards. Holds survive fix rounds, gateway restarts, and crashes. Release with `llm-use release TASK`.

## Choosing local versus cloud per step

- Step 0: deterministic tools first (exit codes, grep, git diff, linters, parsers). Zero tokens.
- Step 1: right-size the local model tier per step (`small` roughly 4B-12B for triage and classification, `medium` roughly 13B-24B for general prose and edits, `large` roughly 27B-35B+ for complex coding and reasoning). `llm-use pick TASK` and `llm-ask auto --task TASK` do this swap-aware.
- Step 2: respect slot topology; route small steps to warm or empty slots, avoid evicting a loaded large model for a tiny check.
- Step 3: cloud only when the step needs it (final review, current facts, live calls). Each local step returns only its result or a bounded diff or summary.

## Exceptions (skip the local pass)

- Trivial one-line answers where loading a model costs more than it saves.
- Live calls and voice.
- Current events or facts: supply sourced facts or verify the result.
- A local model that is unavailable or failing (say so; a busy slot or queue is not unavailability, wait instead).

## Heavy jobs and resources

Compiles, test suites, container builds, and GPU jobs can compete with loaded models for RAM, VRAM, CPU, and disk I/O. Run them through `llm-use run --errors-only -- <cmd>` so models unload, the job runs niced with capped threads, and output lands in a log file instead of agent context. Resource reserves for the rest of the machine are set with `locaility install --resources PRESET`; see [[Hardware Profiles and Resources|Hardware-Profiles-and-Resources]].

## Canonical references

- [`docs/gateway-spec.md`](https://github.com/flyingmongoose/locaility/blob/main/docs/gateway-spec.md): queue rules, swap semantics, config keys, SQLite schema.
- [`docs/rules-guide.md`](https://github.com/flyingmongoose/locaility/blob/main/docs/rules-guide.md): rendered variants, send-back loop, routing steps, benchmark promotion.