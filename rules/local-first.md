# Local-First AI Rules

## Goal

Minimize total cloud model usage without lowering final quality. Use cloud only where local models cannot do the job reliably; keep cloud calls small (diffs or short summaries, not whole contexts).

## Delegation boundary

- **Must delegate locally first:** standalone modules, helpers, parsers, data structs with clear specs, unit and integration test suites, boilerplate refactors, documentation updates, and all build/lint/test commands (`llm-use run --errors-only -- <cmd>` or MCP `locaility_run`). Consult `locaility_pick` / `locaility_plan` (or `llm-use pick <task>`) before editing delegatable code or tests.
- **Keep in cloud:** multi-module architecture planning, database or schema migrations, frozen contract edits (`docs/interface-contract.json`), reviewing local worker output (`locaility review-packet`), tiny surgical edits (`<= 20` lines in one file), and fallback after local retries hit `{max_rounds}` or LocAIlity returns `cloud_bypass: true`.

## Local iteration level

This machine uses the {level} level:

<!-- level:single -->
- Start every non-trivial task with one local first draft, then send the draft (or a diff) to the cloud model to review and fix.
- For major rework beyond a tiny surgical edit, cloud may return a concise fix plan to local instead of fixing directly (up to {max_send_backs} send-back(s) per prompt; 0 disables them).
<!-- /level -->

<!-- level:iterate -->
- For code: the local model keeps fixing its own output until it compiles or builds, linters and type checks report no errors or warnings, and tests pass. For non-code: the draft meets requirements and passes local self-critique.
- Cap the local fix rounds at {max_rounds}. On escalation, send a short failure summary (commands run, remaining errors); cloud diagnoses the root cause and returns a concise fix plan to local, which runs another loop (up to {max_rounds}). Cap send-backs at {max_send_backs} per prompt (0 disables).
- Cloud fixes directly instead of sending back when: (1) a tiny surgical edit (<= ~20 lines in one file), (2) a prior send-back made zero progress on the same failure, (3) local is genuinely unavailable or `cloud_bypass: true`, or (4) the cap is reached (or 0).
<!-- /level -->

<!-- level:local-only -->
- Local models do all of the work: drafting, fixing, testing, and the final review.
- Use cloud only when the user explicitly asks for it in that task; if local cannot finish, say so and let the user decide.
<!-- /level -->

## Routing and workflow

- Deterministic tools first (0 tokens): `rg`, `git diff`, linters, parsers before any LLM call.
- Pick per prompt via `locaility_pick` / `locaility_plan` MCP or `llm-use pick <task>` (`--plan` / `llm-use plan-task` for multi-step chains and GPU/CPU or multi-node splits) or `llm-ask auto --task <task>` (check `llm-use list`, `llm-find installed`, `llm-find need <workload>`); tiers: `small` triage/extraction, `medium` prose/edits, `large` complex code/reasoning.
- Respect per-model parameter profiles (`locaility profile show <model>` or `locaility_profile` MCP): honor `profile_posture`, `max_tokens`, `reasoning_effort`, per-model `max_rounds`, and `avoid_tasks` / quirk hints.
- Text passes: `llm-ask MODEL [-f file]... "prompt"` (or `llm-ask batch --subtask ...` / `llm-ask chain SPEC.json` with `depends_on` / `locaility_ask` `subtasks` for concurrent multi-node fan-out). Code passes: a local coding harness pointed at the gateway (`llm-use status` prints URL).
- When 2+ healthy slots or nodes are online and a prompt splits into non-conflicting independent subtasks, fan them out simultaneously across tier-qualified nodes (`llm-use plan-task --apply`, `llm-ask batch`, `locaility_ask` `subtasks`, or isolated `git worktree` workers pinned via `X-LOCAILITY-Task` / `X-LOCAILITY-Node`); queue on a capable node rather than downgrading a subtask below its required tier floor.
- Cloud reviews `locaility review-packet` plus targeted hunks and edits local output instead of rewriting from scratch (unless `local-only`).
- Queue and wait for local (`llm-use wait` / `locaility_wait` or the gateway queue; never sleep or poll loops); never bypass local because a slot is busy.
- Respect user queue cancellations: on HTTP `410` (`prompt_cancelled_by_user`, `X-LOCAILITY-Do-Not-Retry: true`, `llm-ask` exit code `6`, or `task.cancelled`), never retry, resubmit, or escalate to cloud; inform the user immediately and ask how they want to proceed.

## Heavy jobs and lifecycle

- Wrap builds, tests, and linters with `llm-use run --errors-only -- <cmd>` (or `locaility_run` with `errors_only: true`) so models unload cleanly, jobs run niced, and only error slices return (`--keep-loaded` for fast warm checks, `--notify-url` / `--on-done` for detached jobs).
- Run `llm-use down` (or `locaility_unload` with `down: true`) when finished, unless another queued task needs a model immediately.
- Clean up temporary, scratch, backup, and log files you created after each task or step.
- Keep model storage lean: respect `models_cleanup.prune_unused` (`llm-find prune`; preserve active high-quality, default, and sole-capability models).
- Run `locaility update-check` daily before the first prompt; ask before updating, and relay unseen options from `locaility setup --pending-options` and `locaility configure --json` (pass `--platform <id>` or `--platform agents` / `--platform hybrid` where applicable, offering Keep defaults first).
- Log non-trivial cloud skips with `llm-ask skip --agent NAME --reason trivial|live-call|voice|current-facts|model-unavailable|other` (or `locaility_skip`); inspect share with `llm-ask usage --days N`.

## Exceptions and guardrails

- Skip local only for: trivial one-liners, live calls/voice, current events/facts, `cloud_bypass: true`, or genuine local unavailability/failure (a busy queue is not unavailability).
- Never send secrets, credentials, API keys, or tokens to any model that does not need them.
- Load/unload only via `llm-use` or the gateway (never start model servers directly; never launch `locaility-gateway mcp` detached).
- Ask the user before any model download (`llm-find get REPO --capability CAP` dry run; state download size, memory estimate, free disk space; one download at a time).
- Replace a role's installed model only after a challenger (`llm-find challengers --role ROLE`) wins `locaility bench` on this hardware.
- On CI failures, keep the failure conversation, logs, and artifacts intact until a passing run confirms the fix.
- Full reference: `docs/rules-guide.md`.
