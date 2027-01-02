// crates/locaility-domain/src/finder/get_types.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Request, blocked-reason, and structured outcome types for `llm-find get`.

use serde::Serialize;
use serde_json::{json, Value};

use crate::finder::GIB;

/// Everything `llm-find get` can be told, after CLI or MCP argument parsing.
#[derive(Debug, Clone, Default)]
pub struct GetRequest {
    pub repo: String,
    pub capability: String,
    pub quant: Option<String>,
    pub name: Option<String>,
    pub ctx: Option<usize>,
    pub slot: Option<String>,
    pub agent: Option<String>,
    pub download: bool,
    pub now: bool,
    pub schedule: bool,
    /// Explicit user confirmation (`--yes`) for the download policy.
    pub yes: bool,
    pub max_gb: Option<f64>,
    pub includes: Vec<String>,
    pub pip: Option<String>,
    pub python: String,
    pub run: Option<String>,
    /// Optional explicit commit SHA (`--revision`) overriding HF `detail["sha"]`.
    pub revision: Option<String>,
    /// Explicit confirmation (`--allow-unverified-org`) for non-allowlisted HF namespaces.
    pub allow_unverified_org: bool,
    /// Explicit acknowledgement (`--accept-license`) for restricted/community/non-commercial upstream model terms.
    pub accept_license: bool,
    /// Allow interactive `[y/N]` terminal prompting when invoked from a human CLI TTY (`false` for HTTP/MCP/JSON).
    pub allow_tty_prompt: bool,
    /// Optional managed runtime override (`whispercpp`, `sdcpp`, `llamacpp`, `vllm`, etc.).
    pub runtime: Option<String>,
    /// Optional base model alias (or `<org>/<repo>`) when registering a hot-mounted GGUF LoRA adapter.
    pub adapter_of: Option<String>,
    /// Optional positive LoRA adapter scaling weight (`> 0.0`).
    pub lora_scale: Option<f64>,
    /// Clear any existing tool virtualenv non-interactively (`--reinstall-venv`).
    pub reinstall_venv: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlockedItem {
    pub code: i32,
    pub message: String,
}

/// Structured result of the `get` pipeline.
#[derive(Debug, Clone)]
pub struct GetOutcome {
    pub code: i32,
    pub repo: String,
    pub capability: String,
    pub kind: String,
    pub name: String,
    pub quant: Option<String>,
    pub size_bytes: u64,
    pub files: Vec<String>,
    pub blocked: Vec<BlockedItem>,
    pub commands: Vec<String>,
    pub scheduled: bool,
    pub scheduled_msg: Option<String>,
    pub downloaded: bool,
    pub registered: bool,
    pub registered_msg: Option<String>,
    pub run_cmd: Option<String>,
    pub harness_msg: Option<String>,
    pub notify_msg: Option<String>,
    pub profile_matched: Option<String>,
    pub profile_contribute_hint: Option<String>,
    pub est_memory_gib: Option<f64>,
    pub memory_budget_gib: f64,
    pub disk_free_gib: f64,
    pub disk_margin_gib: f64,
    pub quiet_hours: String,
    pub inside_quiet: bool,
    pub large_download_gib: f64,
    pub download_running: bool,
    pub pinned_revision: Option<String>,
    pub unverified_namespace: bool,
    pub provenance_warning: Option<String>,
    pub resolved_license: Option<crate::licensing::ResolvedModelLicense>,
    pub harness_hints: Option<crate::licensing::ModelHarnessHints>,
    pub fit_mode: Option<String>,
    pub fit_slot: Option<String>,
}

impl GetOutcome {
    /// Structured JSON result for MCP `locaility_find_get` and `--json` consumers.
    pub fn to_json(&self) -> Value {
        let size_gib = ((self.size_bytes as f64 / GIB) * 100.0).round() / 100.0;
        let disk_before = (self.disk_free_gib * 100.0).round() / 100.0;
        let disk_after = ((self.disk_free_gib - (self.size_bytes as f64 / GIB)).max(0.0) * 100.0)
            .round()
            / 100.0;
        let mem_est = self
            .est_memory_gib
            .map(|v| (v * 100.0).round() / 100.0)
            .unwrap_or(size_gib);
        let slot_budget = (self.memory_budget_gib * 100.0).round() / 100.0;
        let mut val = json!({
            "repo": self.repo,
            "capability": self.capability,
            "kind": self.kind,
            "name": self.name,
            "quant": self.quant,
            "size_gib": size_gib,
            "download_size_gib": size_gib,
            "download_size_bytes": self.size_bytes,
            "memory_estimate_gib": mem_est,
            "slot_budget_gib": slot_budget,
            "disk_free_before_gib": disk_before,
            "disk_free_after_gib": disk_after,
            "disk_margin_gib": (self.disk_margin_gib * 100.0).round() / 100.0,
            "quiet_hours": self.quiet_hours,
            "inside_quiet": self.inside_quiet,
            "large_download_gib": self.large_download_gib,
            "download_running": self.download_running,
            "fits": self.blocked.is_empty(),
            "files": self.files,
            "blocked": self.blocked,
            "commands": self.commands,
            "downloaded": self.downloaded,
            "scheduled": self.scheduled,
            "registered": self.registered,
            "dry_run": self.code == 0 && !self.downloaded && !self.scheduled,
            "run": self.run_cmd,
            "profile_matched": self.profile_matched,
            "profile_contribute_hint": self.profile_contribute_hint,
        });
        if let Some(ref rev) = self.pinned_revision {
            val["pinned_revision"] = json!(rev);
        }
        if self.unverified_namespace {
            val["unverified_namespace"] = json!(true);
        }
        if let Some(ref warn) = self.provenance_warning {
            val["provenance_warning"] = json!(warn);
        }
        if let Some(ref lic) = self.resolved_license {
            val["licensing"] = json!(lic);
        }
        if let Some(ref fm) = self.fit_mode {
            val["fit_mode"] = json!(fm);
        }
        if let Some(ref fs) = self.fit_slot {
            val["fit_slot"] = json!(fs);
        }
        if let Some(ref hints) = self.harness_hints {
            val["harness_hints"] = json!(hints);
        }
        val
    }
}
