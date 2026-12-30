# Local-First AI Rules

## Goal

Minimize total cloud model usage without lowering final quality. Use cloud only where local models cannot do the job reliably; keep cloud calls small (diffs or short summaries, not whole contexts).

## Local iteration level

This machine uses the {level} level:

<!-- level:single -->
- Start every non-trivial task with one local first draft, then send the draft (or a diff) to the cloud model to review and fix.
- For major rework beyond a tiny surgical edit, cloud may return a concise fix plan to local instead of fixing directly (up to {max_send_backs} send-back(s) per prompt; 0 disables them).
<!-- /level -->

<!-- level:iterate -->
- For code: the local model keeps fixing its own output until it compiles or builds, linters and type checks report no errors or warnings, and tests pass. For non-code: the draft meets requirements and passes local self-critique.
- Cap the local fix rounds at {max_rounds}. On escalation, send a short failure summary (commands run, remaining errors); cloud diagnoses the root cause and returns a concise fix plan to local, which runs another loop (up to {max_rounds}). Cap send-backs at {max_send_backs} per prompt (0 disables).
- Cloud fixes directly instead of sending back when: (1) a tiny surgical edit (<= ~20 lines in one file), (2) a prior send-back made zero progress on the same failure, (3) local is genuinely unavailable, or (4) the cap is reached (or 0).
<!-- /level -->

<!-- level:local-only -->
- Local models do all of the work: drafting, fixing, testing, and the final review.
- Use cloud only when the user explicitly asks for it in that task; if local cannot finish, say so and let the user decide.
<!-- /level -->

## Routing and workflow

- Deterministic tools first (0 tokens): `rg`, `git diff`, linters, parsers before any LLM call.
- Start every non-trivial task with a local model; pick per prompt via `llm-use pick <task>` (or `--plan` / `llm-use plan-task` for multi-step chains and GPU/CPU or multi-node splits) or `llm-ask auto --task <task>` (check `llm-use list`, `llm-find installed`, `llm-find need <workload>`); tiers: `small` triage/extraction, `medium` prose/edits, `large` complex code/reasoning.
- Respect per-model parameter profiles (`locaility profile show <model>` or `locaility_profile` MCP): use the configured `profile_posture` (`eco`, `balanced`, `quality`), honor `max_tokens`, `reasoning_effort`, and per-model `max_rounds`, and note `avoid_tasks` / quirk hints before sending cloud or hard local calls.
- Text passes: `llm-ask MODEL [-f file]... "prompt"` (or `llm-ask batch --subtask ...` / `llm-ask chain SPEC.json` with `depends_on` / `locaility_ask` `subtasks` for concurrent multi-node fan-out). Code passes: a local coding harness pointed at the gateway (`llm-use status` prints URL). Tiny edits (<= ~20 lines, one file): one `llm-ask` or direct edit.
- When 2+ healthy slots or nodes are online and a prompt splits into non-conflicting independent subtasks, fan them out simultaneously across tier-qualified nodes (`llm-use plan-task --apply`, `llm-ask batch`, `locaility_ask` `subtasks`, or isolated `git worktree` workers pinned via `X-LOCAILITY-Task` / `X-LOCAILITY-Node`); queue on a capable node rather than downgrading a subtask below its required tier floor.
- Cloud reviews `locaility review-packet` plus targeted hunks and edits the local output instead of rewriting from scratch (unless the level is local-only).
- Queue and wait for local (`llm-use wait` or the gateway queue; never sleep or poll loops); never bypass local because a slot is busy.
- Respect user queue cancellations: if a queued request returns HTTP `410` (`prompt_cancelled_by_user`, `X-LOCAILITY-Do-Not-Retry: true`, `llm-ask` exit code `6`, or `task.cancelled`), never retry, resubmit, or escalate that prompt to cloud; inform the user immediately and ask how they want to proceed.

## Heavy jobs and lifecycle

- Wrap builds, tests, and heavy jobs with `llm-use run --errors-only -- <cmd>` (unloads models, keeps the slot task hold, runs niced, prints only error lines; `--keep-loaded` for fast warm checks, `--notify-url` / `--on-done` for detached jobs).
- Run `llm-use down` when finished, unless another queued task needs a model immediately.
- Clean up temporary, scratch, backup, and log files you created that are not needed to continue or finish the project after each task or step.
- Keep model storage lean: respect `models_cleanup.prune_unused` (inspect unused models with `llm-find prune`; preserve active high-quality models, default models, and sole capability providers).
- Run `locaility update-check` daily before the first prompt; ask before updating, and relay any new configuration options reported by `locaility setup --pending-options` to the user. Also relay settings the user has never answered, reported by `locaility configure --json` (pass `--platform <id>` or `--platform agents` / `--platform hybrid` where applicable), and offer Keep defaults first (see the ASK section of INSTALL.md).
- Log non-trivial cloud skips with `llm-ask skip --agent NAME --reason trivial|live-call|voice|current-facts|model-unavailable|other`; inspect the share with `llm-ask usage --days N`.

## Exceptions and guardrails

- Skip local only for: trivial one-liners, live calls/voice, current events/facts (supply sourced facts or verify), or genuine local unavailability/failure (a busy queue is not unavailability).
- Never send secrets, credentials, API keys, or tokens to any model that does not need them.
- Stay within the slot budget; load/unload only via `llm-use` or the gateway (never start model servers directly; never launch `locaility-gateway mcp` detached).
- Ask the user before any model download (`llm-find get REPO --capability CAP` dry run; state download size, memory estimate, free disk space; one download at a time).
- Discover challenger models against external benchmarks (`llm-find challengers --role ROLE`) and replace a role's installed model only after a challenger wins `locaility bench` on this hardware.
- On CI failures, keep the failure conversation, logs, and artifacts intact until a passing run confirms the fix.
- Full workflows, resource reserves, MCP setup, and hook-based enforcement: see `docs/rules-guide.md`.