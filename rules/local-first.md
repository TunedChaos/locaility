# Local-First AI Rules

## Goal

Prefer LocAIlity first to cut cloud usage without lowering quality. Use cloud only when local cannot finish reliably; send small diffs/summaries, not full contexts.

## Delegation boundary

- **Delegate locally first:** modules, helpers, parsers, structs, tests, refactors, docs, builds/tests (`llm-use run --errors-only -- <cmd>` / `locaility_run`); call `locaility_pick` / `locaility_plan` (`llm-use pick <task>`) first.
- **Subagents:** prefer direct `locaility_ask`, `llm-ask batch`/`chain`, or `locaility harness run`. Before `invoke_subagent`/`Task`/`Agent`/`swarm`/`run_workflow`, call `locaility_pick`, use LocAIlity-capable subagents (never `research`/`Explore`/`Plan`), and require them to use LocAIlity.
- **Keep in cloud:** multi-module architecture, migrations, `docs/interface-contract.json`, `locaility review-packet` review, tiny edits (`<= 20` lines, 1 file), host-UI subagents (`browser`), fallback after `{max_rounds}` retries or `cloud_bypass: true`.

## Local iteration level

This machine uses the {level} level:

<!-- level:single -->
- Start every non-trivial task with one local draft, then send the draft or diff to cloud to review and fix.
- For major rework beyond a tiny edit, cloud may return a concise fix plan to local (up to {max_send_backs} send-back(s) per prompt; 0 disables).
<!-- /level -->

<!-- level:iterate -->
- Code: local iterates until build, lint, types, and tests pass. Non-code: meets specs + self-critique.
- Max fix rounds: {max_rounds}. On escalation, send commands + errors; cloud returns a concise fix plan for another local loop (<= {max_rounds}). Max send-backs: {max_send_backs}/prompt (0 disables).
- Cloud fixes directly on: (1) tiny edit (`<= 20` lines, 1 file), (2) zero progress after send-back, (3) local unavailable or `cloud_bypass: true`, or (4) cap reached.
<!-- /level -->

<!-- level:local-only -->
- Local models do all drafting, fixing, testing, and final review.
- Use cloud only when explicitly requested in that task; if local cannot finish, tell the user and let them decide.
<!-- /level -->

## Routing and workflow

- Deterministic tools first (0 tokens): `rg`, `git diff`, linters, parsers.
- Route via `locaility_pick` / `locaility_plan`, `llm-use pick <task>` (`--plan` / `plan-task`), or `llm-ask auto --task <task>` (`llm-use list`, `llm-find installed`/`need`); tiers: `small` triage, `medium` prose/edits, `large` code/reasoning.
- Profiles (`locaility profile show <model>` / `locaility_profile`): honor `profile_posture`, `max_tokens`, `reasoning_effort`, `max_rounds`, `avoid_tasks`.
- Text: `llm-ask MODEL [-f file]... "prompt"` (`llm-ask batch`/`chain`, `locaility_ask` `subtasks`). Code: local harness via gateway (`llm-use status`).
- Fan out independent subtasks across 2+ slots/nodes (`llm-use plan-task --apply`, `llm-ask batch`, `locaility_ask` `subtasks`, `X-LOCAILITY-Task` / `X-LOCAILITY-Node`); queue over downgrading tier.
- Review `locaility review-packet` + targeted hunks; edit local output instead of rewriting (unless `local-only`).
- Queue via `llm-use wait` / `locaility_wait` (no sleep/poll loops; busy slot != bypass).
- On cancel (HTTP `410`, `prompt_cancelled_by_user`, `X-LOCAILITY-Do-Not-Retry: true`, `llm-ask` exit `6`, `task.cancelled`), never retry or escalate; ask user.

## Heavy jobs and lifecycle

- Wrap compiles/tests/linters in `llm-use run --errors-only -- <cmd>` (`locaility_run` `errors_only: true`; unloads idle local models; `--keep-loaded`, `--notify-url`, `--on-done`).
- Verify via `llm-use run`: incremental compile + tests after major changes; full preflight/tests on the final tree before `git push` or PRs.
- Run `llm-use down` (`locaility_unload` `down: true`) when done unless queued work waits; delete temporary/scratch/backup/log files after each step.
- Honor `models_cleanup.prune_unused` (`llm-find prune`; keep active, default, and sole-capability models).
- Daily `locaility update-check` (ask first); relay `locaility setup --pending-options` + `locaility configure --json` (`--platform <id>|agents|hybrid`, Keep defaults first).
- Log skips via `llm-ask skip --agent NAME --reason trivial|live-call|voice|current-facts|model-unavailable|other` (`locaility_skip`); check `llm-ask usage --days N`.

## Exceptions and guardrails

- Skip local only for: trivial one-liners, live/voice, current facts, `cloud_bypass: true`, or local unavailability/failure.
- Never send secrets, credentials, API keys, or tokens to models needlessly.
- Load/unload only via `llm-use` or gateway (never run model servers directly or `locaility-gateway mcp` detached).
- Ask before downloads (`llm-find get REPO --capability CAP` dry run: size, RAM/VRAM, free disk; 1 at a time).
- Replace a role model only after `llm-find challengers --role ROLE` wins `locaility bench`.
- On CI failure, keep conversation, logs, and artifacts until a green run confirms the fix (`docs/rules-guide.md`).
