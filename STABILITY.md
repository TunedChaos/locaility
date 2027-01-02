<!-- STABILITY.md -->
<!-- SPDX-License-Identifier: Apache-2.0 -->

# LocAIlity 1.x Stability Promise

This document defines what LocAIlity guarantees to keep backward-compatible across `1.x` releases, what may evolve additively, how deprecations work, and what each hardware verification tier means.

Licensed under the Apache License, Version 2.0. See [`LICENSE-APACHE`](LICENSE-APACHE).

## 1. Semantic Versioning in `1.x`

LocAIlity follows Semantic Versioning (`MAJOR.MINOR.PATCH`):

- **Patch releases (`1.x.y`):** Bug fixes, security fixes, dependency updates, documentation improvements, and non-breaking internal refactors. Zero breaking changes to configuration, databases, HTTP APIs, CLI flags, or MCP tools.
- **Minor releases (`1.x.0`):** Backward-compatible new features, optional configuration keys, nullable or additive database columns and tables, new `/admin/*` endpoints, new optional CLI subcommands or flags, and new MCP tools. Every existing `1.0` config, script, and client continues working unchanged.
- **Major releases (`2.0.0`):** Reserved for breaking changes to any frozen contract listed below, accompanied by an explicit migration path in [`docs/migrations.md`](docs/migrations.md).

## 2. Frozen Public Contracts

Six public interfaces are frozen in [`docs/interface-contract.json`](docs/interface-contract.json) and enforced automatically in CI by `cargo xtask check-interface-freeze` ([`crates/xtask/src/interface_freeze.rs`](crates/xtask/src/interface_freeze.rs)), `cargo xtask check-docs-sync` ([`crates/xtask/src/docs_sync.rs`](crates/xtask/src/docs_sync.rs)), and `crates/locaility-cli/tests/interface_freeze.rs`:

| Contract | Version Key | Frozen Version | Guaranteed Across `1.x` |
| --- | --- | --- | --- |
| Configuration schema | `config_schema_version` | `1` | Existing `config.json` and `config.toml` keys, types, and defaults remain valid; unversioned legacy `0.x` configs continue loading transparently. |
| Usage database | `usage_db_schema_version` | `3` | All 13 tables in `<state_dir>/locaility.db` migrate forward automatically without data loss and fail closed on unknown future schema versions. |
| Queue database | `queue_db_schema_version` | `1` | All 3 tables in `<state_dir>/queue.db` (mode `0600`) preserve crash-recovery semantics without auto-replay and fail closed on future schema versions. |
| Admin and Inference HTTP API | `admin_api_version` | `1` | OpenAI (`/v1/*`), Anthropic (`/v1/messages`), Responses (`/v1/responses`), `/events/*`, `/health`, and all 30 `/admin/*` endpoints keep their paths, methods, error codes, and `X-LOCAILITY-API-Version: 1` header. |
| CLI binary and flag surface | `cli_contract_version` | `1` | All 7 multi-call entry points (`locaility-gateway`, `locaility`, `llm-use`, `llm-ask`, `llm-find`, `locaility-node`, `locaility-mcp`), their documented subcommands, JSON output shapes, and exit codes (including `6` on user-cancelled queued prompt and `124` on `wait` timeout). |
| MCP server contract | `mcp_contract_version` | `1` | All 14 stdio JSON-RPC 2.0 tools retain their names, required parameters, and backward-compatible response shapes. |

Inspect live contract versions at any time with `locaility version --json` or `GET /admin/version`.

## 3. Security Defaults Promise

Across `1.x`, LocAIlity will never silently weaken its default security posture:

- **Loopback-only by default:** The gateway binds to `127.0.0.1` with a strict `Host` header allowlist, CSRF checks on mutating and WebSocket requests, and explicit opt-in (`admin_token_env` or `allow_insecure_lan`) required for non-loopback binds.
- **No prompt text in telemetry:** `locaility.db` and logs store counts, timings, and metadata only. Queued prompt inspection uses a separate `0600` `queue.db` (redacted by `secret_guard` before persistence) that can be disabled via `queue_store.persist_queued_prompts: false`.
- **Fail-closed installs and downloads:** Prebuilt installers (`scripts/install.sh`, `scripts/install.ps1`, and `locaility update --self`) verify `SHA256SUMS` and abort on any mismatch. `llm-find` never downloads models without explicit `--download` approval.
- **Permissive dependency supply chain:** Third-party Rust crates are audited in CI via `cargo-deny` (`deny.toml`) for security advisories, permissive-only licenses, and crates.io provenance.

## 4. Deprecation Policy

When an option, subcommand, or field is superseded in `1.x`:

1. **Announcement:** Marked deprecated in release notes, [`docs/migrations.md`](docs/migrations.md), and CLI/log warnings for at least **one full minor release** (and never removed before `2.0.0`).
2. **Continued operation:** Deprecated inputs continue to work with identical behavior throughout `1.x`, emitting a clear migration hint pointing to the replacement.
3. **Never silent breaks:** No config key, CLI flag, JSON key, HTTP route, or MCP tool is renamed or removed without a major version bump.

## 5. What Is Outside the Stability Promise

The following internal or presentation details may change in minor or patch releases without breaking `1.x` compatibility:

- Human-readable terminal formatting, table alignment, and prose wording (scripts should pass `--json` where provided).
- Visual layout, CSS styling, and card arrangement of `/dashboard` (the underlying `/admin/*` JSON endpoints remain frozen).
- Internal Rust module layout under `crates/*/src/` (LocAIlity ships a binary and protocol surface, not a stable Rust library crate API).
- Log message formatting on stderr/stdout.

## 6. Hardware Verification Tiers

LocAIlity clearly separates what is tested on real physical hardware from what is verified in automated CI or community-validated:

| Tier | Scope | Verification Standard |
| --- | --- | --- |
| **Tier 1: Real-hardware verified** | `llamacpp-single` on Linux `x86_64` (AMD ROCm/Vulkan and NVIDIA CUDA GPUs), `cpu` / `1-hybrid` CPU slots, and `distributed` networked multi-node GPU pooling (`locaility-node` with signed/pinned transport, failover, and LAN staging) | Exercised end-to-end on physical workstations across every release, including live A/B benchmarks ([`docs/benchmarks/results-v0.9.md`](docs/benchmarks/results-v0.9.md)). |
| **Tier 2: CI-verified** | Prebuilt release binaries and installers for Linux (`x86_64`, `aarch64`), macOS (`arm64`), and Windows (`x86_64`); Mode B cross-node `llama.cpp` RPC model sharding (`slots[].shard_nodes`, loopback `rpc-server` over ChaCha20-Poly1305 AEAD tunnel, coordinator allowlist, and `< 1s` shard-drop teardown); chaos and soak integration tests (`crates/locaility-cli/tests/chaos_soak.rs`); headless Playwright `/dashboard` verification; clean-room `/bin/sh` walkthrough; NUT/`upower` UPS parser and on-battery unload logic | Built and verified automatically on GitHub Actions runners on every PR and release (live USB HID UPS hardware testing is tracked separately). |
| **Tier 3: Experimental / community-verified** | `mlx-apple` (Apple Silicon unified memory with `mlx_lm.server`), `multi-gpu` (single-host multi-GPU vLLM and SGLang tensor/pipeline parallel), and Mode B multi-node `vLLM` + Ray / `SGLang` distributed orchestration (`--allow-experimental-distributed`) | Detection, capacity sizing, GPU pinning, weight preflight, and orchestration are unit-tested and mock-tested in CI; real-hardware validation reports are tracked on GitHub issues `#7` and `#8`. |

## 7. Related Documents

- [`docs/migrations.md`](docs/migrations.md): Upgrade, compatibility, and rollback procedures.
- [`docs/release-checklist.md`](docs/release-checklist.md): Pre-release and post-release verification checklist.
- [`docs/interface-contract.json`](docs/interface-contract.json): Normative machine-readable v1 interface contract.
- [`CONTRIBUTING.md`](CONTRIBUTING.md): Contribution standards, dual-license policy, and CLA.
