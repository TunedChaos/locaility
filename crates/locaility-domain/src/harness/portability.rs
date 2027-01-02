// crates/locaility-domain/src/harness/portability.rs
//! Pure-Rust One-`AGENTS.md` walk-away portability auditor (`locaility harness audit`)
//! and opt-in external MIT skill manager (`locaility harness skills`) for the
//! 10 skills published in `RyanAlberts/best-of-Agent-Harnesses`.

use std::fs;
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::clock::utc_compact_stamp;
use crate::config::DiscoveryTrustConfig;
use crate::finder::trust::{validate_discovery_url, DiscoveryRole};
use crate::kit::{atomic_write, backup_file};

use super::recommend::walk_away_score;
use super::{detect_all, load_harnesses, HarnessEntry, HookRating, RubricRating};

#[cfg(test)]
#[path = "portability_tests.rs"]
mod tests;

pub const CODEX_DOC_MAX_BYTES: usize = 32_768;
pub const UPSTREAM_SKILLS_REPO: &str = "https://github.com/RyanAlberts/best-of-Agent-Harnesses";
pub const UPSTREAM_SKILLS_LICENSE: &str = "MIT";
const RAW_SKILLS_BASE: &str =
    "https://raw.githubusercontent.com/RyanAlberts/best-of-Agent-Harnesses/main";
const FALLBACK_MIT_NOTICE: &str = "MIT License\n\nCopyright (c) RyanAlberts (best-of-Agent-Harnesses)\nSource: https://github.com/RyanAlberts/best-of-Agent-Harnesses\n\nPermission is hereby granted, free of charge, to any person obtaining a copy of this software and associated skill files to deal in the Software without restriction, subject to the above copyright notice and MIT permission notice.\n";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalSkillSpec {
    pub name: &'static str,
    pub summary: &'static str,
}

pub const EXTERNAL_MIT_SKILLS: &[ExternalSkillSpec] = &[
    ExternalSkillSpec {
        name: "harness-test-drive",
        summary: "Protocol for empirical harness comparisons holding model weights constant",
    },
    ExternalSkillSpec {
        name: "agents-md-checker",
        summary: "Audit AGENTS.md clarity, section structure, and cross-harness truncation safety",
    },
    ExternalSkillSpec {
        name: "tool-design-checker",
        summary: "Audit MCP and tool schemas for token bloat and weak-model ambiguity",
    },
    ExternalSkillSpec {
        name: "sandbox-check",
        summary: "Inspect filesystem, network, and container isolation boundaries",
    },
    ExternalSkillSpec {
        name: "guardrail-tester",
        summary: "Test lifecycle hooks and pre-tool safety guards against bypass vectors",
    },
    ExternalSkillSpec {
        name: "runaway-guard",
        summary: "Detect and cap infinite retry loops and runaway token burn",
    },
    ExternalSkillSpec {
        name: "claim-check",
        summary: "Verify agent completion claims against real command outputs and git diffs",
    },
    ExternalSkillSpec {
        name: "rules-to-guards",
        summary: "Convert prose instruction rules into deterministic lifecycle hook guards",
    },
    ExternalSkillSpec {
        name: "session-waste-report",
        summary: "Identify redundant file reads, failed tool loops, and context waste",
    },
    ExternalSkillSpec {
        name: "regression-finder",
        summary: "Trace behavioral regressions across recent commits and harness switches",
    },
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstructionFileStatus {
    pub rel_path: String,
    pub exists: bool,
    pub bytes: usize,
    pub truncated_on_32k_harnesses: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessPortabilityRow {
    pub id: String,
    pub installed: bool,
    pub loads_agents_md_natively: bool,
    pub instruction_file_used: String,
    pub lifecycle_hooks: String,
    pub walk_away_score: u8,
    pub needs_bridge: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeAction {
    pub path: String,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortabilityAuditReport {
    pub project_dir: String,
    pub portability_score: u8,
    pub agents_md_present: bool,
    pub instruction_files: Vec<InstructionFileStatus>,
    pub truncation_warnings: Vec<String>,
    pub harness_matrix: Vec<HarnessPortabilityRow>,
    pub bridge_actions: Vec<BridgeAction>,
}

fn harness_loads_agents_md_natively(entry: &HarnessEntry) -> (bool, &'static str) {
    match entry.id.as_str() {
        "claude-code" => (false, "CLAUDE.md"),
        "gemini-cli" => (false, "GEMINI.md"),
        "aider" => (false, ".aider.conf.yml (read: AGENTS.md)"),
        "goose" => (false, ".goosehints"),
        _ => {
            if let Some(rp) = entry.rules_path.as_deref() {
                if rp.ends_with("CLAUDE.md") {
                    return (false, "CLAUDE.md");
                }
                if rp.ends_with("GEMINI.md") {
                    return (false, "GEMINI.md");
                }
            }
            (true, "AGENTS.md")
        }
    }
}

fn bridge_satisfied(project_dir: &Path, expected: &str) -> bool {
    match expected {
        "AGENTS.md" => project_dir.join("AGENTS.md").is_file(),
        "CLAUDE.md" => project_dir.join("CLAUDE.md").is_file(),
        "GEMINI.md" => project_dir.join("GEMINI.md").is_file(),
        ".goosehints" => project_dir.join(".goosehints").is_file(),
        _ if expected.starts_with(".aider.conf.yml") => {
            fs::read_to_string(project_dir.join(".aider.conf.yml"))
                .is_ok_and(|t| t.contains("AGENTS.md"))
        }
        _ => false,
    }
}

fn apply_bridges(project_dir: &Path, dry_run: bool) -> Result<Vec<BridgeAction>, String> {
    let mut actions = Vec::new();
    if !project_dir.join("AGENTS.md").is_file() {
        return Ok(actions);
    }

    for rel in ["CLAUDE.md", "GEMINI.md", ".goosehints"] {
        let p = project_dir.join(rel);
        if p.exists() {
            actions.push(BridgeAction {
                path: p.display().to_string(),
                action: "unchanged".to_string(),
                backup: None,
            });
            continue;
        }
        if dry_run {
            actions.push(BridgeAction {
                path: p.display().to_string(),
                action: "would create".to_string(),
                backup: None,
            });
        } else {
            atomic_write(&p, b"@AGENTS.md\n", None)?;
            actions.push(BridgeAction {
                path: p.display().to_string(),
                action: "created".to_string(),
                backup: None,
            });
        }
    }

    let aider_cfg = project_dir.join(".aider.conf.yml");
    if aider_cfg.is_file() {
        let existing = fs::read_to_string(&aider_cfg)
            .map_err(|e| format!("cannot read {}: {e}", aider_cfg.display()))?;
        if existing.contains("AGENTS.md") {
            actions.push(BridgeAction {
                path: aider_cfg.display().to_string(),
                action: "unchanged".to_string(),
                backup: None,
            });
        } else if dry_run {
            actions.push(BridgeAction {
                path: aider_cfg.display().to_string(),
                action: "would update".to_string(),
                backup: None,
            });
        } else {
            let bak = backup_file(&aider_cfg, None, &utc_compact_stamp())?;
            let mut next = existing;
            if !next.ends_with('\n') {
                next.push('\n');
            }
            next.push_str("read:\n  - AGENTS.md\n");
            atomic_write(&aider_cfg, next.as_bytes(), Some(&aider_cfg))?;
            actions.push(BridgeAction {
                path: aider_cfg.display().to_string(),
                action: "updated".to_string(),
                backup: Some(bak.display().to_string()),
            });
        }
    }

    Ok(actions)
}

pub fn audit_project_portability(
    state_dir: &Path,
    project_dir: &Path,
    init_bridges: bool,
    dry_run: bool,
) -> Result<PortabilityAuditReport, String> {
    let bridge_actions = if init_bridges {
        apply_bridges(project_dir, dry_run)?
    } else {
        Vec::new()
    };

    let tracked_files = [
        "AGENTS.md",
        "CLAUDE.md",
        "GEMINI.md",
        ".aider.conf.yml",
        ".cecli.conf.yml",
        ".goosehints",
        ".cursor/rules",
    ];
    let mut instruction_files = Vec::with_capacity(tracked_files.len());
    let mut truncation_warnings = Vec::new();
    for rel in tracked_files {
        let p = project_dir.join(rel);
        let exists = p.exists();
        let bytes = if p.is_file() {
            fs::metadata(&p).map(|m| m.len() as usize).unwrap_or(0)
        } else {
            0
        };
        let trunc = bytes > CODEX_DOC_MAX_BYTES;
        if trunc && matches!(rel, "AGENTS.md" | "CLAUDE.md" | "GEMINI.md") {
            truncation_warnings.push(format!(
                "{rel} is {bytes} bytes (> {CODEX_DOC_MAX_BYTES}-byte default project_doc_max_bytes cap in Codex/truncated-context harnesses); split detailed references into docs/ links"
            ));
        }
        instruction_files.push(InstructionFileStatus {
            rel_path: rel.to_string(),
            exists,
            bytes,
            truncated_on_32k_harnesses: trunc,
        });
    }

    let agents_md_present = project_dir.join("AGENTS.md").is_file();
    let entries = load_harnesses(state_dir)?;
    let detected = detect_all(state_dir);

    let mut harness_matrix = Vec::new();
    for entry in &entries {
        let inst = detected.iter().any(|d| d.id == entry.id && d.installed);
        let is_core = matches!(
            entry.id.as_str(),
            "opencode"
                | "cecli"
                | "aider"
                | "codex"
                | "claude-code"
                | "gemini-cli"
                | "goose"
                | "crush"
        );
        if !inst && !is_core {
            continue;
        }
        let (native, expected_file) = harness_loads_agents_md_natively(entry);
        let needs_bridge = !native && !bridge_satisfied(project_dir, expected_file);
        if (entry.rubric.context_memory <= RubricRating::Basic || entry.id == "codex")
            && agents_md_present
            && instruction_files[0].bytes > CODEX_DOC_MAX_BYTES
            && !truncation_warnings.iter().any(|w| w.contains(&entry.id))
        {
            truncation_warnings.push(format!(
                "harness '{}' truncates instruction files above {} bytes",
                entry.id, CODEX_DOC_MAX_BYTES
            ));
        }
        let hooks_label = match entry.rubric.lifecycle_hooks {
            HookRating::Full => "full",
            HookRating::Partial => "partial",
            HookRating::None | HookRating::Unknown => "none",
        };
        harness_matrix.push(HarnessPortabilityRow {
            id: entry.id.clone(),
            installed: inst,
            loads_agents_md_natively: native,
            instruction_file_used: expected_file.to_string(),
            lifecycle_hooks: hooks_label.to_string(),
            walk_away_score: walk_away_score(entry),
            needs_bridge,
        });
    }

    let mut score: u8 = 0;
    if agents_md_present {
        score = score.saturating_add(45);
        if instruction_files[0].bytes <= CODEX_DOC_MAX_BYTES {
            score = score.saturating_add(15);
        }
    }
    let missing_bridges = harness_matrix.iter().filter(|r| r.needs_bridge).count();
    if agents_md_present {
        let bridge_pts = 25u8.saturating_sub((missing_bridges as u8).saturating_mul(6));
        score = score.saturating_add(bridge_pts);
    }
    if harness_matrix
        .iter()
        .any(|r| r.installed && r.lifecycle_hooks == "full")
    {
        score = score.saturating_add(15);
    }

    Ok(PortabilityAuditReport {
        project_dir: project_dir.display().to_string(),
        portability_score: score.min(100),
        agents_md_present,
        instruction_files,
        truncation_warnings,
        harness_matrix,
        bridge_actions,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillInstallOutcome {
    pub name: String,
    pub path: String,
    pub action: String,
    pub license_preserved: bool,
}

fn validate_skill_names(names: &[String]) -> Result<Vec<&'static str>, String> {
    if names.is_empty() {
        return Err("specify at least one skill name or --all".to_string());
    }
    let mut out = Vec::with_capacity(names.len());
    for n in names {
        let spec = EXTERNAL_MIT_SKILLS
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(n.trim()))
            .ok_or_else(|| format!("unknown external MIT skill '{n}'"))?;
        if !out.contains(&spec.name) {
            out.push(spec.name);
        }
    }
    Ok(out)
}

fn fetch_remote_text(url: &str) -> Result<String, String> {
    validate_discovery_url(
        url,
        DiscoveryRole::ExternalIntelFeed,
        &DiscoveryTrustConfig::default(),
    )?;
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--proto",
            "=https",
            "--tlsv1.2",
            "--max-time",
            "15",
            "--max-filesize",
            "524288",
            url,
        ])
        .output()
        .map_err(|e| format!("cannot invoke curl for {url}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "GET {url} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("invalid UTF-8 from {url}: {e}"))
}

pub fn install_external_skills_from_source(
    names: &[String],
    target_root: &Path,
    local_fixture_root: Option<&Path>,
    approved: bool,
    dry_run: bool,
) -> Result<Vec<SkillInstallOutcome>, String> {
    let resolved = validate_skill_names(names)?;
    if !dry_run && !approved {
        return Err(
            "external skill installation requires explicit user consent (--yes or interactive [y/N])"
                .to_string(),
        );
    }

    let mut outcomes = Vec::with_capacity(resolved.len());
    for skill_name in resolved {
        let skill_dir = target_root.join(skill_name);
        if dry_run {
            outcomes.push(SkillInstallOutcome {
                name: skill_name.to_string(),
                path: skill_dir.display().to_string(),
                action: "would install".to_string(),
                license_preserved: true,
            });
            continue;
        }

        let (skill_md, license_txt) = if let Some(root) = local_fixture_root {
            let md = fs::read_to_string(root.join(skill_name).join("SKILL.md")).map_err(|e| {
                format!(
                    "cannot read fixture {}: {e}",
                    root.join(skill_name).join("SKILL.md").display()
                )
            })?;
            let lic = fs::read_to_string(root.join(skill_name).join("LICENSE.txt"))
                .or_else(|_| fs::read_to_string(root.join("LICENSE.txt")))
                .unwrap_or_else(|_| FALLBACK_MIT_NOTICE.to_string());
            (md, lic)
        } else {
            let md_url = format!("{RAW_SKILLS_BASE}/skills/{skill_name}/SKILL.md");
            let lic_url = format!("{RAW_SKILLS_BASE}/LICENSE");
            let md = fetch_remote_text(&md_url)?;
            let lic =
                fetch_remote_text(&lic_url).unwrap_or_else(|_| FALLBACK_MIT_NOTICE.to_string());
            (md, lic)
        };

        fs::create_dir_all(&skill_dir)
            .map_err(|e| format!("cannot create {}: {e}", skill_dir.display()))?;
        atomic_write(&skill_dir.join("SKILL.md"), skill_md.as_bytes(), None)?;
        atomic_write(&skill_dir.join("LICENSE.txt"), license_txt.as_bytes(), None)?;
        outcomes.push(SkillInstallOutcome {
            name: skill_name.to_string(),
            path: skill_dir.display().to_string(),
            action: "installed".to_string(),
            license_preserved: true,
        });
    }
    Ok(outcomes)
}

pub fn remove_external_skills(
    names: &[String],
    target_root: &Path,
    dry_run: bool,
) -> Result<Vec<SkillInstallOutcome>, String> {
    let resolved = validate_skill_names(names)?;
    let mut outcomes = Vec::with_capacity(resolved.len());
    for skill_name in resolved {
        let skill_dir = target_root.join(skill_name);
        if !skill_dir.exists() {
            outcomes.push(SkillInstallOutcome {
                name: skill_name.to_string(),
                path: skill_dir.display().to_string(),
                action: "not_installed".to_string(),
                license_preserved: false,
            });
            continue;
        }
        if dry_run {
            outcomes.push(SkillInstallOutcome {
                name: skill_name.to_string(),
                path: skill_dir.display().to_string(),
                action: "would remove".to_string(),
                license_preserved: false,
            });
        } else {
            fs::remove_dir_all(&skill_dir)
                .map_err(|e| format!("cannot remove {}: {e}", skill_dir.display()))?;
            outcomes.push(SkillInstallOutcome {
                name: skill_name.to_string(),
                path: skill_dir.display().to_string(),
                action: "removed".to_string(),
                license_preserved: false,
            });
        }
    }
    Ok(outcomes)
}
