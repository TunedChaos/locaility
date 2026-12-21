# Local-First AI Rules

## Goal

Minimize total cloud model usage as much as possible without lowering the quality of the final result. Use cloud models only where local models cannot do the job reliably, and make each cloud call necessary and as small as it can be (send diffs or summaries, not whole contexts).

Every rule below serves this goal: local models do the bulk of the work, cloud models add only the judgment local models cannot reliably provide, exceptions skip local runs that would cost more than they save, and the usage log shows whether cloud usage is actually going down.

## Local iteration level

In service of the goal above, this sets how far local models carry the work before a cloud model is used. This machine uses the {level} level:

<!-- level:single -->
- Start every non-trivial task with one local first draft, then send the draft (or a diff) to the cloud model, which reviews and fixes it.
<!-- /level -->

<!-- level:iterate -->
- For code: the local model keeps fixing its own output until it compiles or builds, linters and type checkers report no errors or warnings, and tests pass. Only then does the cloud model review the final result.
- For non-code work: the draft meets the stated requirements and passes a local self-critique. Only then does the cloud model review.
- Cap the local fix rounds at {max_rounds}. When the cap is hit, escalate to the cloud model with a short summary of what still fails (commands run, remaining errors), not the whole context.
<!-- /level -->

<!-- level:local-only -->
- Local models do all of the work: drafting, fixing, testing, and the final review.
- Use a cloud model only when the user explicitly asks for it in that task.
- If local models cannot finish the job, say so and let the user decide.
<!-- /level -->

## Local first pass, cloud final pass

- Start every non-trivial task with a local model: coding, writing, drafting replies, summaries, analysis, research write-ups, triage, and planning.
- Bring in a cloud model only after the local pass or passes finish, unless the iteration level is local-only. The cloud pass reviews, fixes, fact-checks, adjusts tone, and tests.
- Edit the local draft instead of rewriting it from scratch.
- Before any non-trivial task, identify what kind of work it is, then determine which installed local model works best for it. Check llm-use list, llm-find installed, and llm-find caps.
- If no installed model fits a step (or a small dedicated model fits a task much better), run llm-find need with plain words describing the task, dry-run with llm-find get <repo> --capability <cap>, and always ask the user before any model download, regardless of size (state the download size, memory estimate, and free disk space). Large downloads (>= large_download_gib, default 5 GiB) also wait for quiet hours unless the user explicitly approves --now.
- This applies to any task, coding or not: writing, drafting replies, summaries, analysis, planning, vision, speech, images, audio, translation, embeddings, and similar work.
- Chain local passes when useful, for example draft, critique, revise.
- Run text passes with llm-ask MODEL [-f file]... "prompt". For code passes, point a coding agent harness at the local gateway (llm-use status prints the URL).
- The cloud model may still fetch data (connectors, email, web) and hand it to the local model as files or stdin.
- Send the local draft or a diff to the cloud pass, not the whole context.
- Never send secrets, credentials, API keys, or tokens to any model that does not need them, local or cloud.

## Queue and wait for local

- Always prefer the local model over a cloud model whenever a local model can do the work, even when all local slots are busy and you must queue and wait.
- Do not take over work on a cloud model just because a slot is occupied, a model is loading, or another job is ahead in the queue. Send the request through the gateway queue and wait for the local system to finish or announce an open slot.
- Keep the cloud model for final examination, verification, and bug fixes after the local model completes (unless using the `local-only` iteration level).
- Fall back to a cloud model only when the local system is genuinely unavailable, fails after the local fix-round cap, or the step falls under `## Exceptions`.

## Review packet workflow

- For code review, run `locaility review-packet` in the repo first. It prints one compact markdown packet: changed files with diff stats (staged, unstaged, and untracked files), the last saved run's test/clippy results from `<state-dir>/logs/last-run.log`, TODO/FIXME/unsafe markers on added lines, and optionally a local-model risk summary (`--risk`, diff bounded to 400 lines).
- The cloud reviewer reads the review packet plus targeted hunks instead of whole files: use the packet to decide which files matter, then fetch only those diffs (`git diff <base> -- <path>`) or small line ranges.
- Use `--base REF` to review a branch against its base, and `--out PATH` to save the packet for handing off to another agent or session.
- If the risk summary is unavailable (no local model, gateway down), the packet says so and everything else still works; fall back to reading the targeted hunks directly.

## CI failure handling

- When a CI response or webhook reports a failure, do not delete, archive, or clean up the conversation, and do not remove the failure record, logs, or artifacts.
- Use the CI failure response and logs to diagnose, fix, and verify the root cause.
- Keep the failure conversation and failure state intact until a subsequent passing CI run confirms the failure is resolved.

## Decide local versus cloud per step

This serves the goal above: minimize cloud usage without lowering final quality. It applies to any agent, coding or not.

- Examine every unique prompt before executing: on every new distinct user prompt handled by a cloud agent, evaluate the prompt's task type, complexity, and required capabilities rather than carrying over the previous prompt's model choice by inertia.
  - Pick the best local model (or multi-model chain) for that specific prompt with `llm-use pick <task>` / `llm-ask auto --task <task>` / `locaility_pick` (and check `llm-find installed` / `llm-find need <workload>` for specialized capabilities such as vision, audio, speech, or embeddings).
  - Verify cloud model and effort fit when a cloud pass is needed: use a lighter/faster cloud model or lower effort for simple routing, checks, or subagents, reserve heavier reasoning models only for complex architecture, deep debugging, or high-stakes reviews, and switch models (or inform the user) when the active model is poorly matched to the prompt.
- Keep the per-step check cheap: do not write out a verbose analysis of every step, because that analysis itself spends cloud tokens.
- Step 0 -- Deterministic tools first (0 tokens): Before calling any LLM (local or cloud), use deterministic shell or code tools (`exit_code`, `rg`/`grep`, `git diff`, linters, parsers) for mechanical checks such as checking whether a log contains errors.
- Step 1 -- Right-size the local model tier per step: Match subtask complexity to model tier (`small` ~4B-12B for log triage, error extraction, classification, formatting, short summaries; `medium` ~13B-24B for general prose and medium edits; `large` ~27B-35B+ for complex coding, debugging, reasoning, and critique). Use `llm-use pick <task>` or `llm-ask auto --task <task>` (or `locaility_pick`) so model selection is fast and swap-aware.
- Step 2 -- Respect slot topology and swap cost: On multi-slot setups, route small steps to a warm or empty small slot without disturbing larger loaded models. On single-slot setups, reuse an already-loaded larger model rather than evicting it just for one tiny check; prefer a small fast model when slots are empty (such as cold starts or right after `llm-use run` unloaded VRAM) or when batching multiple small steps.
- Step 3 -- Remote cloud model only when needed: Hand text/code generation and heavy log reading to local models unless the step falls under the exceptions below or needs judgment local models cannot reliably provide. Each local step returns only its result or a bounded diff/summary, never raw logs or the whole context.
- The cloud model keeps planning, tool calls and data fetches that need its own access, and the final review. With the local-only iteration level, local models do these steps too unless the user asks for a cloud model.

## Small changes

- Tiny changes (e.g., under ~20 lines in one file) go to a single `llm-ask` edit or a direct edit, not a full opencode coding session.
- Reserve a full local coding session for larger or multi-file changes.

## Daily update check

- Before carrying out the first prompt of each day, check once for a LocAIlity update with locaility update-check. It compares the installed version with the version in the repository and records the date of the check in the state directory, so it runs at most once per day.
- If a newer version exists, tell the user and ask before updating. Never update without asking.
- Later prompts that same day skip the check.
- The check is cheap and never downloads models. This applies to any agent, coding or not.

## Exceptions

Skip the local pass only for:

- Trivial one-line answers, where loading a model costs more than it saves.
- Live calls and voice.
- Current events or facts. Do not rely on the local model alone; supply sourced facts or verify the result.
- A local model that is unavailable or failing. Say so, then do the work directly. A busy slot or active queue is not unavailability; queue and wait instead.

## Stay within the slot budget, one download at a time

- The machine has a configured model slot budget (llm-use status shows it). Never load more models, or larger models, than the slots allow.
- Send requests through the local gateway when it is running. It queues requests per model and only swaps a model out when nothing is using it, so several agents can share the local models safely.
- Load and unload models only through llm-use (or the gateway). Never start a model server directly.
- Download one model at a time, and check free disk first.
- Always ask the user before any model download, regardless of size.

## Resource headroom

- Keep enough headroom for the machine to stay responsive.
- Respect the resource reserves in the config's `resources` section (presets dedicated, shared, light; see docs/resources.md). The capacity planner already leaves room for them, and a model load is refused when free memory would drop below the reserve.
- Run heavy jobs niced, with capped threads.
- Do not flood the local models with parallel jobs beyond the slot concurrency caps; let the queue do its job.

## Resource-intensive tasks (builds, tests, and heavy jobs)

Any intensive task (compiles, builds, test suites, container builds, data processing or indexing, media rendering or transcoding, simulations, benchmarks, or GPU jobs) can compete with loaded local models for RAM, VRAM, CPU, or disk I/O. Keep the machine responsive and avoid flooding cloud context with raw logs:

- Unload local models before heavy tasks that compete for RAM, VRAM, or CPU (including most compiles/builds, large test suites, GPU workloads, media/data pipelines, or heavy jobs on CPU-only, unified-memory, or RAM-offloaded setups). Keep the lightweight gateway up so the next local call reloads the model on demand.
- A heavy-job unload never drops your slot claim: llm-ask and the gateway tag each run with a task id (X-LOCAILITY-Task), so the gateway holds that slot for the whole task and reloads the model into the same slot after the heavy job frees memory. The hold survives fix rounds, gateway restarts, and a crash of the owning process (released after the crash grace window). Release a hold you are done with using `llm-use release TASK`, or let it auto-release when the task finishes its steps or hits the fix-round cap.
- You may keep the model warm for fast, lightweight checks (linters, quick type checks, small unit tests, quick scripts) only when the model fits entirely in dedicated VRAM with ample free system RAM, still running the task niced with capped threads.
- Capture task output to a plain log file rather than pasting raw logs into cloud context. Prefer `llm-use run -- <command>` (which unloads models, runs the command niced, saves combined output to `<state-dir>/logs/last-run.log`, and echoes only the failure tail on error). For builds and tests, make `--errors-only` the default so only sliced error lines are printed on failure; pass `--keep-loaded` for small warm checks and `--log PATH` for a custom file. Never store task logs in `locaility.db` (it stays counts-only).
- Never use sleep loops, polling, or manual timers to check long-running tasks; pick the reactive completion mechanism that fits your caller:
  - Shell agents: run `llm-use run -- <command>` (add `--json` for machine-readable output) in the foreground and wait for process exit so the harness wakes you automatically when finished.
  - Detached, remote, or bot workflows: pass `--notify-url URL` (optional `--notify-token-env VAR`; posts the command and metadata only, add `--notify-include-tail` to include log tail lines) or `--on-done CMD` to push completion results when finished.
  - MCP-native or non-shell agents: invoke `locaility-gateway mcp` (`locaility_run`, `locaility_ask`, `locaility_status`, `locaility_list`, `locaility_pick`, `locaility_unload`, `locaility_skip`, `locaility_usage`, `locaility_log_errors`, `locaility_need`, `locaility_find_get`), keeping client tool timeouts in mind for very long jobs.
- When a task fails or produces logs to review, spin the local model back up (calling `llm-ask` or the gateway reloads it automatically) and have the local model examine the saved log file (passing only the relevant error lines or a bounded tail; MCP agents can call `locaility_log_errors` to get the error slice of the saved log directly) and iterate through fixes under the configured iteration level before escalating to a cloud model.

## MCP server (optional, client-managed)

- `locaility-gateway mcp` is an on-demand stdio MCP server spawned by an MCP client, not a standalone background daemon. Never launch it detached in the background (only the HTTP gateway stays up while needed).
- Decide whether MCP is worthwhile for your agent platform:
  - Shell-capable agents (CLI/IDE coding agents) should prefer `llm-ask`, `llm-use`, and `llm-use run` directly (faster, no client MCP tool timeouts); MCP is optional.
  - Non-shell or MCP-first agents benefit from registering `locaility-gateway` with args `["mcp"]` in the client's MCP config (MCP is provided by both the Rust binary and the Python backup via `bin/locaility-gateway mcp`).
- Always ask the user before editing any client MCP configuration file, or provide the config snippet when you do not have file access.

## Shut down when done

- When all local passes and the final pass are finished, run llm-use down before reporting back. It releases every task hold first, so no slot is left claimed, then unloads the models and stops the backends.
- Skip shutdown only if another queued task needs a model right away.

## Usage logging

- Local passes through llm-ask or the gateway are logged automatically.
- Log every non-trivial unit of work that skips the local pass:
  llm-ask skip --agent NAME --reason trivial|live-call|voice|current-facts|model-unavailable|other
- Check progress with llm-ask usage --days N, which shows the local versus non-local ratio.
- One-time model downloads and cold model-load or queue wait time (`queue_ms`) are recorded separately and excluded from inference execution time (`latency_ms`).

## Challengers and benchmarks

- Replace an installed model for a role only after a challenger wins a benchmark for that role on this hardware.
- Do not accept popularity or claimed scores as evidence.
- Use `locaility bench` to run the built-in challenger benchmark: it runs the same deterministic suite against both models through the gateway, scores them with a strict verifier, and promotes a challenger only when its pass rate is strictly higher (or equal with at least 10 percent higher throughput).
