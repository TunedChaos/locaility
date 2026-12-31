# Local-First AI Rules

## Goal

Minimize cloud model usage without lowering quality. Use cloud only when local cannot do the job reliably; keep cloud inputs small (diffs or summaries, not full contexts).

## Delegation boundary

- **Delegate locally first:** standalone modules, helpers, parsers, data structs, unit/integration tests, refactors, docs, and all build/lint/test runs (`llm-use run --errors-only -- <cmd>` or MCP `locaility_run`). Consult `locaility_pick` / `locaility_plan` (`llm-use pick <task>`) first.
- **Keep in cloud:** multi-module architecture, DB/schema migrations, frozen contracts (`docs/interface-contract.json`), worker review (`locaility review-packet`), tiny edits (`<= 20` lines in 1 file), and fallback after `{max_rounds}` local retries or `cloud_bypass: true`.

## Local iteration level

This machine uses the {level} level:

<!-- level:single -->
- Start every non-trivial task with one local draft, then send the draft or diff to cloud to review and fix.
- For major rework beyond a tiny edit, cloud may return a concise fix plan to local (up to {max_send_backs} send-back(s) per prompt; 0 disables).
<!-- /level -->

<!-- level:iterate -->
- Code: local fixes its output until build, lint, type checks, and tests pass. Non-code: meets specs and local self-critique.
- Max local fix rounds: {max_rounds}. On escalation, send commands run + remaining errors; cloud diagnoses root cause and returns a concise fix plan for another local loop (<= {max_rounds}). Max send-backs: {max_send_backs}/prompt (0 disables).
- Cloud fixes directly when: (1) tiny edit (`<= 20` lines, 1 file), (2) prior send-back made zero progress, (3) local unavailable or `cloud_bypass: true`, or (4) cap reached.
<!-- /level -->

<!-- level:local-only -->
- Local models do all drafting, fixing, testing, and final review.
- Use cloud only when explicitly requested in that task; if local cannot finish, tell the user and let them decide.
<!-- /level -->

## Routing and workflow

- Deterministic tools first (0 tokens): `rg`, `git diff`, linters, parsers.
- Route via `locaility_pick` / `locaility_plan` MCP, `llm-use pick <task>` (`--plan` / `llm-use plan-task`), or `llm-ask auto --task <task>` (`llm-use list`, `llm-find installed`, `llm-find need <workload>`); tiers: `small` triage/extract, `medium` prose/edits, `large` code/reasoning.
- Honor profiles (`locaility profile show <model>` / `locaility_profile`): `profile_posture`, `max_tokens`, `reasoning_effort`, `max_rounds`, `avoid_tasks`.
- Text: `llm-ask MODEL [-f file]... "prompt"` (`llm-ask batch --subtask`, `llm-ask chain SPEC.json` `depends_on`, `locaility_ask` `subtasks`). Code: local harness via gateway (`llm-use status`).
- With 2+ healthy slots/nodes and independent subtasks, fan out concurrently (`llm-use plan-task --apply`, `llm-ask batch`, `locaility_ask` `subtasks`, or worktrees pinned via `X-LOCAILITY-Task` / `X-LOCAILITY-Node`); queue on a capable node instead of downgrading tier.
- Review `locaility review-packet` + targeted hunks; edit local output rather than rewriting (unless `local-only`).
- Queue via `llm-use wait` / `locaility_wait` (no sleep/poll loops; busy slot != bypass).
- On user cancel (HTTP `410`, `prompt_cancelled_by_user`, `X-LOCAILITY-Do-Not-Retry: true`, `llm-ask` exit `6`, `task.cancelled`), never retry, resubmit, or escalate to cloud; ask the user.

## Heavy jobs and lifecycle

- Wrap builds/tests/linters in `llm-use run --errors-only -- <cmd>` (`locaility_run` `errors_only: true`; `--keep-loaded`, `--notify-url`, `--on-done`).
- Run `llm-use down` (`locaility_unload` `down: true`) when done unless queued work is waiting.
- Delete temporary, scratch, backup, and log files you created after each step.
- Honor `models_cleanup.prune_unused` (`llm-find prune`; keep active, default, and sole-capability models).
- Daily `locaility update-check` before first prompt; ask before updating, and relay `locaility setup --pending-options` + `locaility configure --json` (`--platform <id>|agents|hybrid`, Keep defaults first).
- Log cloud skips via `llm-ask skip --agent NAME --reason trivial|live-call|voice|current-facts|model-unavailable|other` (`locaility_skip`); check `llm-ask usage --days N`.

## Exceptions and guardrails

- Skip local only for: trivial one-liners, live/voice, current facts, `cloud_bypass: true`, or true local unavailability/failure.
- Never send secrets, credentials, API keys, or tokens to models that do not need them.
- Load/unload only via `llm-use` or gateway (never run model servers directly or `locaility-gateway mcp` detached).
- Ask before any download (`llm-find get REPO --capability CAP` dry run: size, RAM/VRAM, free disk; one at a time).
- Replace a role's model only after `llm-find challengers --role ROLE` wins `locaility bench`.
- On CI failure, keep failure conversation, logs, and artifacts until a green run confirms the fix.
- Reference: `docs/rules-guide.md`.
