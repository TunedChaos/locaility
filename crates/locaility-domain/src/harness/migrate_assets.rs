// crates/locaility-domain/src/harness/migrate_assets.rs
//! Skill and custom-agent apply logic for `locaility harness migrate`:
//! symlinks (or copies, with --copy-skills) skill directories, skipping any
//! skill root the harness already scans natively, and copies agent markdown
//! files. Rules and MCP merging live in migrate_apply.rs and migrate_mcp.rs.

use std::fs;
use std::path::Path;

use crate::runtime;

use super::migrate_apply::{ApplyOptions, ApplyReport};
use super::migrate_scan::ScanInventory;
use super::HarnessEntry;

/// True when `root` (the skill's source root) canonicalizes to one of the
/// harness's native skill directories: such skills are already visible to the
/// harness, so copying them would only duplicate them.
pub(super) fn is_native_skill_root(root: &Path, native_dirs: &[String]) -> bool {
    let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    native_dirs.iter().any(|dir| {
        let expanded = runtime::expand_home(dir);
        canon == expanded || fs::canonicalize(&expanded).is_ok_and(|c| c == canon)
    })
}

#[cfg(unix)]
fn try_symlink(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(src, dst)
}

#[cfg(not(unix))]
fn try_symlink(_src: &Path, _dst: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "symlinks unavailable on this platform",
    ))
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("cannot create {}: {e}", dst.display()))?;
    let entries = fs::read_dir(src).map_err(|e| format!("cannot read {}: {e}", src.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else {
            fs::copy(&from, &to)
                .map_err(|e| format!("cannot copy {} to {}: {e}", from.display(), to.display()))?;
        }
    }
    Ok(())
}

pub(super) fn apply_skills(
    inv: &ScanInventory,
    entry: &HarnessEntry,
    opts: &ApplyOptions,
    report: &mut ApplyReport,
) -> Result<(), String> {
    if inv.skills.is_empty() {
        return Ok(());
    }
    let dest_root = runtime::expand_home(entry.skills_dir.as_deref().unwrap_or(""));
    for skill in &inv.skills {
        let target = dest_root.join(&skill.name);
        // The harness already scans this root natively: no copy needed.
        if is_native_skill_root(&skill.root, &entry.native_skill_dirs) {
            report.actions.push(format!(
                "skipped skill '{}': skipped (native scan)",
                skill.name
            ));
            continue;
        }
        if fs::symlink_metadata(&target).is_ok() {
            report.actions.push(format!(
                "skipped skill '{}': {} already exists",
                skill.name,
                target.display()
            ));
            continue;
        }
        let how = if opts.copy_skills { "copy" } else { "symlink" };
        if opts.dry_run {
            report.actions.push(format!(
                "would {how} skill '{}' to {}",
                skill.name,
                target.display()
            ));
            continue;
        }
        fs::create_dir_all(&dest_root)
            .map_err(|e| format!("cannot create {}: {e}", dest_root.display()))?;
        let linked = !opts.copy_skills && try_symlink(&skill.path, &target).is_ok();
        if !linked {
            copy_dir_recursive(&skill.path, &target)?;
        }
        report.actions.push(format!(
            "{} skill '{}' to {}",
            if linked { "symlinked" } else { "copied" },
            skill.name,
            target.display()
        ));
    }
    Ok(())
}

pub(super) fn apply_agents(
    inv: &ScanInventory,
    entry: &HarnessEntry,
    opts: &ApplyOptions,
    report: &mut ApplyReport,
) -> Result<(), String> {
    if inv.agents.is_empty() {
        return Ok(());
    }
    let dest_root = runtime::expand_home(entry.agents_dir.as_deref().unwrap_or(""));
    for agent in &inv.agents {
        let target = dest_root.join(format!("{}.md", agent.name));
        if target.is_file() {
            report.actions.push(format!(
                "skipped agent '{}.md': {} already exists",
                agent.name,
                target.display()
            ));
            continue;
        }
        if opts.dry_run {
            report.actions.push(format!(
                "would copy agent '{}' to {}",
                agent.name,
                target.display()
            ));
            continue;
        }
        fs::create_dir_all(&dest_root)
            .map_err(|e| format!("cannot create {}: {e}", dest_root.display()))?;
        fs::copy(&agent.path, &target).map_err(|e| {
            format!(
                "cannot copy {} to {}: {e}",
                agent.path.display(),
                target.display()
            )
        })?;
        report.actions.push(format!(
            "copied agent '{}' to {}",
            agent.name,
            target.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn native_skill_roots_are_detected_by_canonical_path() {
        let home = std::env::temp_dir().join("locaility-migrate-assets-native");
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&home).unwrap();
        let root: PathBuf = home.join(".claude/skills");
        fs::create_dir_all(&root).unwrap();
        assert!(is_native_skill_root(&root, &[root.display().to_string()]));
        assert!(!is_native_skill_root(
            &root,
            &["~/.codex/skills".to_string()]
        ));
        let _ = fs::remove_dir_all(&home);
    }
}
