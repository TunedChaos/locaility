// crates/locaility-domain/src/harness/migrate_apply.rs
//! Applies a sanitized migration inventory to the selected harness: writes the
//! managed migrated-rules block, symlinks or copies skills, and copies custom
//! agents. MCP merging lives in migrate_mcp.rs. Every write is atomic, existing
//! files are backed up as `.locaility-bak-<stamp>` first, and dry runs never
//! touch disk. Categories the harness cannot take are recorded, not forced.

use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use crate::clock;
use crate::kit;
use crate::runtime;

use super::migrate_assets::{apply_agents, apply_skills};
use super::migrate_mcp::apply_mcp;
use super::migrate_scan::{
    strip_marked_block, ScanInventory, MIGRATED_RULES_BEGIN, MIGRATED_RULES_END,
};
use super::HarnessEntry;

#[derive(Debug, Default)]
pub struct ApplyReport {
    /// One line per action ("created ...", "would ...", "skipped ...").
    pub actions: Vec<String>,
    /// Categories the harness does not support (or has no destination for).
    pub skipped_categories: Vec<String>,
    pub warnings: Vec<String>,
}

pub struct ApplyOptions<'a> {
    pub copy_skills: bool,
    pub dry_run: bool,
    /// Empty means "every category the harness supports".
    pub only: &'a [String],
}

fn selected(only: &[String], category: &str) -> bool {
    only.is_empty() || only.iter().any(|o| o == category)
}

/// Read a JSON object file, or an empty object when it does not exist yet.
/// Invalid JSON is a hard error: the user must fix it before merging.
pub(super) fn load_json_object(path: &Path) -> Result<Value, String> {
    if !path.is_file() {
        return Ok(json!({}));
    }
    let text =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| {
        format!(
            "cannot parse {} as JSON: {e} (fix or remove it, then re-run)",
            path.display()
        )
    })?;
    if !v.is_object() {
        return Err(format!("{} is not a JSON object", path.display()));
    }
    Ok(v)
}

/// Back up (when the file exists) and atomically write `content`, or record a
/// "would ..." action under `dry_run`. This is the only write path: existing
/// files are never replaced without a `.locaility-bak-<stamp>` backup first.
pub(super) fn commit(
    path: &Path,
    content: &str,
    existed: bool,
    dry_run: bool,
    verb: &str,
    report: &mut ApplyReport,
) -> Result<(), String> {
    let action = if existed { "updated" } else { "created" };
    if dry_run {
        report
            .actions
            .push(format!("would {verb} {}", path.display()));
        return Ok(());
    }
    let backup = if existed {
        Some(kit::backup_file(path, None, &clock::utc_compact_stamp())?)
    } else {
        None
    };
    kit::atomic_write(path, content.as_bytes(), None)?;
    report.actions.push(match backup {
        Some(b) => format!("{action} {verb} (backup: {})", b.display()),
        None => format!("{action} {verb}"),
    });
    Ok(())
}

fn rules_block(inv: &ScanInventory) -> String {
    let mut block = format!(
        "{MIGRATED_RULES_BEGIN}\nMigrated from other agent harnesses by `locaility harness migrate`.\n"
    );
    for rule in &inv.rules {
        block.push_str(&format!(
            "\n## from {} ({})\n\n{}\n",
            rule.source, rule.path, rule.text
        ));
    }
    block.push_str(MIGRATED_RULES_END);
    block.push('\n');
    block
}

fn apply_rules(
    inv: &ScanInventory,
    entry: &HarnessEntry,
    opts: &ApplyOptions,
    report: &mut ApplyReport,
) -> Result<(), String> {
    if inv.rules.is_empty() {
        return Ok(());
    }
    let path = runtime::expand_home(entry.rules_path.as_deref().unwrap_or(""));
    let existing = if path.is_file() {
        Some(
            fs::read_to_string(&path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?,
        )
    } else {
        None
    };
    // Replace the previous migrated block in place; keep everything else.
    let base = match existing.as_deref() {
        Some(text) => strip_marked_block(text, MIGRATED_RULES_BEGIN, MIGRATED_RULES_END)
            .trim_end()
            .to_string(),
        None => String::new(),
    };
    let block = rules_block(inv);
    let new_content = if base.is_empty() {
        block
    } else {
        format!("{base}\n\n{block}")
    };
    if existing.as_deref() == Some(new_content.as_str()) {
        report
            .actions
            .push(format!("rules unchanged: {}", path.display()));
        return Ok(());
    }
    commit(
        &path,
        &new_content,
        existing.is_some(),
        opts.dry_run,
        &format!("migrated rules into {}", path.display()),
        report,
    )
}

/// Apply `inv` to `entry`, filtered by the harness capabilities and `only`.
/// Categories the harness cannot take are recorded in `skipped_categories`.
type CategoryApply =
    fn(&ScanInventory, &HarnessEntry, &ApplyOptions, &mut ApplyReport) -> Result<(), String>;

pub fn apply_inventory(
    inv: &ScanInventory,
    entry: &HarnessEntry,
    opts: &ApplyOptions,
) -> Result<ApplyReport, String> {
    let mut report = ApplyReport::default();
    report.warnings.extend(inv.warnings.iter().cloned());
    let categories: [(&str, bool, bool, CategoryApply); 4] = [
        (
            "rules",
            entry.capabilities.rules,
            entry.rules_path.is_some(),
            apply_rules,
        ),
        (
            "skills",
            entry.capabilities.skills,
            entry.skills_dir.is_some(),
            apply_skills,
        ),
        (
            "mcp",
            entry.capabilities.mcp,
            entry.mcp_config_path.is_some(),
            apply_mcp,
        ),
        (
            "agents",
            entry.capabilities.custom_agents,
            entry.agents_dir.is_some(),
            apply_agents,
        ),
    ];
    for (name, capable, has_dest, apply) in categories {
        if !selected(opts.only, name) {
            continue;
        }
        if !capable || !has_dest {
            report.skipped_categories.push(name.to_string());
            continue;
        }
        apply(inv, entry, opts, &mut report)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::migrate_scan::{MigratedRule, MigratedSkill};
    use serde_json::json;
    use std::path::PathBuf;

    fn tmp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("locaility-migrate-apply-{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Entry with absolute temp destinations: expand_home passes them through.
    fn entry(rules: bool, skills: bool, mcp: bool, agents: bool, home: &Path) -> HarnessEntry {
        serde_json::from_value(json!({
            "id": "test",
            "footprint": "t",
            "fit": "t",
            "config_path": "~/.config/t/c.json",
            "run_template": "t {model} {prompt}",
            "rules_path": home.join("RULES.md").display().to_string(),
            "skills_dir": home.join("skills").display().to_string(),
            "agents_dir": home.join("agents").display().to_string(),
            "mcp_config_path": home.join("mcp.json").display().to_string(),
            "capabilities": {
                "multi_model": true, "non_interactive": true, "read_only_agent": false,
                "rules": rules, "skills": skills, "mcp": mcp,
                "custom_agents": agents, "weak_tool_call_fallback": false
            }
        }))
        .unwrap()
    }

    fn inv() -> ScanInventory {
        ScanInventory {
            rules: vec![MigratedRule {
                source: "claude".into(),
                path: "CLAUDE.md".into(),
                text: "User rules".into(),
            }],
            ..Default::default()
        }
    }

    fn opts(dry: bool, copy: bool) -> ApplyOptions<'static> {
        ApplyOptions {
            copy_skills: copy,
            dry_run: dry,
            only: &[],
        }
    }

    #[test]
    fn capability_filtering_and_dry_run_write_nothing() {
        let home = tmp_home("caps");
        let rules_path = home.join("RULES.md");
        fs::write(&rules_path, "User content\n").unwrap();
        // Rules-only target: everything else is recorded as skipped.
        let report = apply_inventory(
            &inv(),
            &entry(true, false, false, false, &home),
            &opts(true, false),
        )
        .unwrap();
        assert_eq!(report.skipped_categories, ["skills", "mcp", "agents"]);
        assert!(report.actions.iter().any(|a| a.starts_with("would ")));
        assert_eq!(fs::read_to_string(&rules_path).unwrap(), "User content\n");
        // Full target: nothing skipped.
        let report = apply_inventory(
            &inv(),
            &entry(true, true, true, true, &home),
            &opts(true, false),
        )
        .unwrap();
        assert!(report.skipped_categories.is_empty());
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn rules_block_replaces_previous_and_is_idempotent() {
        let home = tmp_home("rules");
        let rules_path = home.join("RULES.md");
        fs::write(&rules_path, "User content\n").unwrap();
        let e = entry(true, false, false, false, &home);
        apply_inventory(&inv(), &e, &opts(false, false)).unwrap();
        let text = fs::read_to_string(&rules_path).unwrap();
        assert!(text.starts_with("User content\n"));
        assert!(text.contains(MIGRATED_RULES_BEGIN) && text.contains("User rules"));
        // Second apply with the same inventory: unchanged.
        let report = apply_inventory(&inv(), &e, &opts(false, false)).unwrap();
        assert!(report.actions.iter().any(|a| a.contains("rules unchanged")));
        // A changed inventory replaces the block in place, once.
        let mut inv2 = inv();
        inv2.rules[0].text = "Updated rules".into();
        apply_inventory(&inv2, &e, &opts(false, false)).unwrap();
        let text2 = fs::read_to_string(&rules_path).unwrap();
        assert!(text2.contains("Updated rules") && !text2.contains("User rules\n"));
        assert_eq!(text2.matches(MIGRATED_RULES_BEGIN).count(), 1);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn skills_symlink_by_default_copy_with_flag_and_skip_existing() {
        let home = tmp_home("skills");
        let src = home.join("src-skill");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("SKILL.md"), "# Demo\n").unwrap();
        let e = entry(false, true, false, false, &home);
        let skill = |name: &str| MigratedSkill {
            source: "codex".into(),
            name: name.into(),
            root: src.clone(),
            path: src.clone(),
        };
        let mut inv = ScanInventory::default();
        inv.skills.push(skill("demo"));
        apply_inventory(&inv, &e, &opts(false, false)).unwrap();
        #[cfg(unix)]
        assert!(fs::symlink_metadata(home.join("skills/demo"))
            .unwrap()
            .file_type()
            .is_symlink());
        #[cfg(not(unix))]
        {
            assert!(home.join("skills/demo").is_dir());
            assert!(home.join("skills/demo/SKILL.md").is_file());
        }
        // --copy-skills copies a new skill; an existing target is skipped.
        inv.skills.push(skill("copyme"));
        apply_inventory(&inv, &e, &opts(false, true)).unwrap();
        let copied = home.join("skills/copyme");
        assert!(!fs::symlink_metadata(&copied)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(copied.join("SKILL.md").is_file());
        let report = apply_inventory(&inv, &e, &opts(false, false)).unwrap();
        assert!(report.actions.iter().any(|a| a.contains("already exists")));
        let _ = fs::remove_dir_all(&home);
    }
}
