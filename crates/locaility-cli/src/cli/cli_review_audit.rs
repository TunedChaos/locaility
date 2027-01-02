// crates/locaility-cli/src/cli/cli_review_audit.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Author-distinct adaptive post-edit diff auditor for `locaility review-packet`
//! and MCP `locaility_telemetry(action="review_packet")`.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OpenFlags};
use serde_json::Value;

use crate::cli_ask::{ask_single, SingleAskParams};
use crate::cli_kit::load_config_json;
use crate::clock;
use crate::config::{Config, ModelSpec, OptimizationProfile};
use crate::optimization::resolve_optimization_policy;
use crate::selector::Tier;
use crate::strategy::assess_diff_audit_risk;
use crate::strategy::critic::{lookup_author_posterior_confidence, select_distinct_critic};
use crate::strategy_history::load_model_perf_from_state_dir;
use crate::verify_receipt::{compute_repo_code_fingerprint, resolve_git_toplevel};

use super::{RISK_DIFF_CAP, RISK_MAX_TOKENS};

const RECENT_AUTHOR_WINDOW_SECS: i64 = 7_200;

/// Audit execution policy for `locaility review-packet`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditMode {
    Auto,
    Always,
    Off,
}

impl AuditMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "always" | "on" | "force" | "risk" => Some(Self::Always),
            "off" | "none" | "false" | "skip" => Some(Self::Off),
            _ => None,
        }
    }
}

/// Result of evaluating and optionally running a cross-model diff audit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PacketAuditOutcome {
    SilentSkip,
    Deduplicated {
        critic_model: String,
        author_model: Option<String>,
    },
    DeferredToCloud {
        author_model: Option<String>,
        trigger_reasons: Vec<String>,
        defer_reason: String,
    },
    Executed {
        critic_model: String,
        independence: String,
        author_model: Option<String>,
        trigger_reasons: Vec<String>,
        summary: String,
    },
    LegacyNote(String),
}

fn now_epoch_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Infer which local model most recently authored changes in this workspace:
/// explicit `--author-model` override, then recent non-critic `usage` row in
/// `locaility.db`, then `hook-state.json` `active_model`.
pub fn infer_recent_author_model(state_dir: &Path, explicit: Option<&str>) -> Option<String> {
    if let Some(exp) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(exp.to_string());
    }
    let db_path = state_dir.join("locaility.db");
    if db_path.is_file() {
        if let Ok(conn) = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            let _ = crate::db_pragmas::apply_readonly_pragmas(&conn);
            let cutoff = clock::epoch_to_utc_iso(now_epoch_s() - RECENT_AUTHOR_WINDOW_SECS);
            let found: Option<String> = conn
                .query_row(
                    "SELECT model FROM usage
                     WHERE kind = 'local'
                       AND model IS NOT NULL
                       AND TRIM(model) != ''
                       AND COALESCE(agent, '') != 'locaility-bench'
                       AND LOWER(TRIM(COALESCE(tag, ''))) NOT IN ('review-packet', 'review-packet-audit', 'critique', 'critic')
                       AND ts >= ?1
                     ORDER BY id DESC LIMIT 1",
                    params![cutoff],
                    |r| r.get(0),
                )
                .ok();
            if let Some(m) = found.filter(|s| !s.trim().is_empty()) {
                return Some(m);
            }
        }
    }
    crate::hooks::state::latest_active_author_model(state_dir)
}

fn invoke_critic_summary(
    state_dir: &Path,
    model_target: &str,
    allow_swap: bool,
    author_model: Option<&str>,
    diff: &str,
) -> Result<String, String> {
    let bounded: String = diff
        .lines()
        .take(RISK_DIFF_CAP)
        .collect::<Vec<_>>()
        .join("\n");
    let author_ctx = author_model
        .map(|a| format!(" authored by '{a}'"))
        .unwrap_or_default();
    let prompt = format!(
        "You are an independent critic model auditing a Git diff{author_ctx} before cloud review. Summarize concrete risks in at most 6 short bullets: logic bugs, unsafe/security/concurrency hazards, untested edge cases, and hunks the reviewer should inspect closely. If the diff is empty, say there is nothing to review.\n\n{bounded}"
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let params = SingleAskParams {
        model: model_target.to_string(),
        prompt,
        system: None,
        files: vec![],
        max_tokens: Some(RISK_MAX_TOKENS),
        temp: None,
        json_mode: false,
        tag: Some("review-packet-audit".to_string()),
        task: Some("review".to_string()),
        tier: Some(Tier::Large),
        agent: Some("review-packet".to_string()),
        node: None,
        slot: None,
        strict_pin: false,
        allow_swap,
        optimize: None,
        down: false,
    };
    let text = rt.block_on(ask_single(state_dir, params))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        Err("empty answer".to_string())
    } else {
        Ok(trimmed.to_string())
    }
}

/// Evaluate adaptive diff-audit triggers, author exclusion, fingerprint
/// deduplication, and cold-swap ROI gates for `locaility review-packet`.
pub fn run_packet_audit(
    repo: &Path,
    diff: &str,
    untracked: &[String],
    state_dir: &Path,
    mode: AuditMode,
    explicit_author: Option<&str>,
) -> PacketAuditOutcome {
    if mode == AuditMode::Off {
        return PacketAuditOutcome::SilentSkip;
    }

    let diff_risk = assess_diff_audit_risk(diff, untracked);
    if mode == AuditMode::Auto
        && ((diff.trim().is_empty() && untracked.is_empty()) || diff_risk.code_files_changed == 0)
    {
        return PacketAuditOutcome::SilentSkip;
    }

    let repo_root = resolve_git_toplevel(repo).unwrap_or_else(|| repo.to_path_buf());
    let repo_fp = compute_repo_code_fingerprint(&repo_root);
    if mode == AuditMode::Auto {
        if let Some(ref fp) = repo_fp {
            if let Some(prior) = crate::hooks::state::lookup_audited_tree(state_dir, &repo_root, fp)
            {
                return PacketAuditOutcome::Deduplicated {
                    critic_model: prior.critic_model,
                    author_model: prior.author_model,
                };
            }
        }
    }

    let cfg_path = state_dir.join("config.json");
    if !cfg_path.is_file() {
        return match mode {
            AuditMode::Always => PacketAuditOutcome::LegacyNote(format!(
                "risk summary unavailable: cannot read {}",
                cfg_path.display()
            )),
            AuditMode::Auto | AuditMode::Off => PacketAuditOutcome::SilentSkip,
        };
    }
    let cfg = match Config::load(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            return match mode {
                AuditMode::Always => {
                    PacketAuditOutcome::LegacyNote(format!("risk summary unavailable: {e}"))
                }
                AuditMode::Auto | AuditMode::Off => PacketAuditOutcome::SilentSkip,
            };
        }
    };

    let (gateway_online, slots) = crate::hooks::probe::probe_live_slots(&cfg);
    let author = infer_recent_author_model(state_dir, explicit_author);
    let history = load_model_perf_from_state_dir(state_dir);
    let policy = resolve_optimization_policy(
        &cfg,
        Some("review"),
        None,
        crate::energy::ups::latest_ups_snapshot().on_battery_active,
    );
    let raw_cfg = load_config_json(state_dir);
    let local_only = raw_cfg
        .pointer("/rules/iteration_level")
        .and_then(Value::as_str)
        == Some("local-only");

    let bounded_chars: usize = diff.lines().take(RISK_DIFF_CAP).map(|l| l.len() + 1).sum();
    let est_in_tok = (bounded_chars / 4).saturating_add(128).max(1_024);
    let is_dl = |sp: &ModelSpec| {
        (cfg.runtime == "static" && sp.source.is_none()) || crate::runtime::is_downloaded(sp)
    };
    let critic_opt = select_distinct_critic(
        &cfg,
        &slots,
        &is_dl,
        Some(state_dir),
        author.as_deref(),
        None,
        Tier::Large,
        est_in_tok + 512,
        true,
        true,
        est_in_tok,
        &history,
        None,
    );

    if mode == AuditMode::Always {
        let (target_model, allow_swap, indep) = match critic_opt.as_ref() {
            Some(c) => (
                c.model.as_str(),
                c.would_swap,
                c.independence.as_str().to_string(),
            ),
            None => ("auto", false, "fallback_auto".to_string()),
        };
        return match invoke_critic_summary(
            state_dir,
            target_model,
            allow_swap,
            author.as_deref(),
            diff,
        ) {
            Ok(summary) => {
                if let (Some(fp), Some(c)) = (repo_fp.as_deref(), critic_opt.as_ref()) {
                    crate::hooks::state::record_critic_audit(
                        state_dir,
                        &repo_root,
                        fp,
                        &c.model,
                        author.as_deref(),
                    );
                }
                if let Some(c) = critic_opt {
                    PacketAuditOutcome::Executed {
                        critic_model: c.model,
                        independence: indep,
                        author_model: author,
                        trigger_reasons: vec!["explicit_always".to_string()],
                        summary,
                    }
                } else {
                    PacketAuditOutcome::LegacyNote(summary)
                }
            }
            Err(e) => PacketAuditOutcome::LegacyNote(format!("risk summary unavailable: {e}")),
        };
    }

    // AuditMode::Auto evaluation.
    if !local_only
        && !policy.allow_auto_chain
        && (policy.profile != OptimizationProfile::Balanced || !cfg.router.auto_audit_enabled)
    {
        return PacketAuditOutcome::SilentSkip;
    }

    let author_conf = author.as_deref().and_then(|a| {
        lookup_author_posterior_confidence(&cfg, &slots, Some(state_dir), a, None, Tier::Large)
    });
    let mut trigger_reasons = diff_risk.reasons.clone();
    if let Some(conf) = author_conf.filter(|&c| c < cfg.router.audit_confidence_threshold) {
        trigger_reasons.push(format!(
            "borderline_author_confidence({:.0}%)",
            conf * 100.0
        ));
    }
    if gateway_online && critic_opt.as_ref().is_some_and(|c| !c.would_swap) {
        trigger_reasons.push("warm_zero_eviction_critic".to_string());
    }
    if policy.allow_auto_chain {
        trigger_reasons.push("accuracy_profile".to_string());
    }
    if trigger_reasons.is_empty() {
        return PacketAuditOutcome::SilentSkip;
    }

    let Some(critic) = critic_opt else {
        return PacketAuditOutcome::DeferredToCloud {
            author_model: author,
            trigger_reasons,
            defer_reason: "no_distinct_qualified_local_critic".to_string(),
        };
    };

    let force_local = local_only || policy.allow_auto_chain;
    if !force_local && critic.would_swap && !critic.beats_cloud_roi {
        return PacketAuditOutcome::DeferredToCloud {
            author_model: author,
            trigger_reasons,
            defer_reason: format!(
                "cold_swap_exceeds_cloud_roi (critic={}, local_est=${:.4} > cloud_ref=${:.4})",
                critic.model, critic.expected_audit_cost_usd, critic.direct_cloud_review_cost_usd
            ),
        };
    }
    if !gateway_online {
        return PacketAuditOutcome::DeferredToCloud {
            author_model: author,
            trigger_reasons,
            defer_reason: format!("gateway_offline (selected_critic={})", critic.model),
        };
    }

    match invoke_critic_summary(
        state_dir,
        &critic.model,
        critic.would_swap,
        author.as_deref(),
        diff,
    ) {
        Ok(summary) => {
            if let Some(ref fp) = repo_fp {
                crate::hooks::state::record_critic_audit(
                    state_dir,
                    &repo_root,
                    fp,
                    &critic.model,
                    author.as_deref(),
                );
            }
            PacketAuditOutcome::Executed {
                critic_model: critic.model,
                independence: critic.independence.as_str().to_string(),
                author_model: author,
                trigger_reasons,
                summary,
            }
        }
        Err(e) => PacketAuditOutcome::DeferredToCloud {
            author_model: author,
            trigger_reasons,
            defer_reason: format!("local_critic_failed ({}: {e})", critic.model),
        },
    }
}

/// Format a non-silent `PacketAuditOutcome` markdown section for the review packet.
pub fn render_audit_section(outcome: &PacketAuditOutcome) -> String {
    match outcome {
        PacketAuditOutcome::SilentSkip => String::new(),
        PacketAuditOutcome::Deduplicated {
            critic_model,
            author_model,
        } => {
            let auth = author_model
                .as_deref()
                .map(|a| format!(" (author: {a})"))
                .unwrap_or_default();
            format!(
                "\n## Cross-model audit\n\n- status: skipped (already audited by {critic_model} on current code tree{auth})\n"
            )
        }
        PacketAuditOutcome::DeferredToCloud {
            author_model,
            trigger_reasons,
            defer_reason,
        } => {
            let mut s = String::from("\n## Cross-model audit (deferred to cloud reviewer)\n\n");
            if let Some(ref a) = author_model {
                s.push_str(&format!("- author model: {a}\n"));
            }
            s.push_str(&format!(
                "- triggered signals: {}\n",
                trigger_reasons.join(", ")
            ));
            s.push_str(&format!("- local critic skipped: {defer_reason}\n"));
            s.push_str("- cloud reviewer focus: inspect added hunks matching the triggered signals directly.\n");
            s
        }
        PacketAuditOutcome::Executed {
            critic_model,
            independence,
            author_model,
            trigger_reasons,
            summary,
        } => {
            let auth = author_model
                .as_deref()
                .map(|a| format!(" auditing {a}"))
                .unwrap_or_default();
            format!(
                "\n## Cross-model audit ({critic_model}{auth}, {independence}, triggers: {})\n\n{}\n",
                trigger_reasons.join(", "),
                summary.trim()
            )
        }
        PacketAuditOutcome::LegacyNote(text) => {
            format!("\n## Risk summary (local model)\n\n{}\n", text.trim())
        }
    }
}
