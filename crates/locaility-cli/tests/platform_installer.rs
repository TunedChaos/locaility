// crates/locaility-cli/tests/platform_installer.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! All-platform rule installer and uninstaller verification suite (issue #12).
//!
//! Dynamically reads `rules/platforms.json` and exercises EVERY supported agent
//! platform in an isolated temporary HOME / project directory:
//!   - `--dry-run` (zero writes, zero backups)
//!   - fresh install + double-install idempotency (`unchanged`, byte-identical)
//!   - `locaility rules check --json`
//!   - backup-first before modifying pre-existing user files
//!   - preservation of existing user content before and after the managed block
//!   - clean uninstall (`locaility rules remove`) leaving user content intact
//!     and deleting managed-only files (including Cursor `.mdc` front matter).

mod common;

use common::TempDir;
use serde::Deserialize;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BEGIN_MARKER: &str = "<!-- BEGIN locaility rules";
const END_MARKER: &str = "<!-- END locaility rules -->";

#[derive(Debug, Deserialize)]
struct PlatformsFile {
    platforms: Vec<PlatformEntry>,
}

#[derive(Debug, Deserialize)]
struct PlatformEntry {
    id: String,
    target: Option<String>,
    #[serde(default = "default_fmt")]
    format: String,
}

fn default_fmt() -> String {
    "md".to_string()
}

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_locaility-gateway"))
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("repo root")
        .to_path_buf()
}

fn load_repo_platforms() -> Vec<PlatformEntry> {
    let raw = fs::read_to_string(repo_root().join("rules").join("platforms.json"))
        .expect("read rules/platforms.json");
    let parsed: PlatformsFile = serde_json::from_str(&raw).expect("parse rules/platforms.json");
    parsed.platforms
}

fn expand_home(home: &Path, raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        home.join(rest)
    } else if raw == "~" {
        home.to_path_buf()
    } else {
        PathBuf::from(raw)
    }
}

fn run_rules(home: &Path, state: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin_path())
        .arg("kit")
        .arg("rules")
        .args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("LOCAILITY_STATE", state)
        .env("LOCAILITY_KIT", repo_root())
        .env("XDG_STATE_HOME", state)
        .stdin(Stdio::null())
        .output()
        .expect("run locaility rules");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status.code().unwrap_or(-1), stdout, stderr)
}

fn sanitize_backup_prefix(path: &Path) -> String {
    let abs = fs::canonicalize(path).unwrap_or_else(|_| {
        match (
            path.parent().and_then(|p| fs::canonicalize(p).ok()),
            path.file_name(),
        ) {
            (Some(parent), Some(name)) => parent.join(name),
            _ => path.to_path_buf(),
        }
    });
    let raw = abs.to_string_lossy();
    let stripped = raw
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw.strip_prefix(r"\\?\"))
        .unwrap_or(&raw);
    let sanitized: String = stripped
        .chars()
        .filter(|&c| c != ':')
        .map(|c| {
            if matches!(c, '/' | '\\' | '?' | '*' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    sanitized.trim_start_matches('_').to_string()
}

fn find_inline_backups(target: &Path) -> Vec<PathBuf> {
    let Some(parent) = target.parent() else {
        return Vec::new();
    };
    let Some(fname) = target.file_name().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let Ok(rd) = fs::read_dir(parent) else {
        return Vec::new();
    };
    let prefix = format!("{fname}.locaility-bak-");
    let mut found: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix))
        })
        .collect();
    found.sort();
    found
}

fn find_backups(state: &Path, target: &Path) -> Vec<PathBuf> {
    let backup_dir = state.join("backups").join("rules");
    let Ok(rd) = fs::read_dir(&backup_dir) else {
        return Vec::new();
    };
    let prefix = format!("{}.", sanitize_backup_prefix(target));
    let mut found: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix))
        })
        .collect();
    found.sort();
    found
}

fn clear_backups(state: &Path, target: &Path) {
    for b in find_backups(state, target) {
        let _ = fs::remove_file(b);
    }
}

#[test]
fn every_supported_platform_install_backup_dry_run_idempotent_and_uninstall() {
    let plats = load_repo_platforms();
    assert!(
        plats.len() >= 23,
        "expected at least 23 platforms in rules/platforms.json, got {}",
        plats.len()
    );

    let mut tested_global = 0usize;
    let mut tested_project_only = 0usize;

    for p in &plats {
        let tmp = TempDir::new(&format!("plat-{}", p.id));
        let home = tmp.path.join("home");
        let state = tmp.path.join("state");
        let project = tmp.path.join("project");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&project).unwrap();

        let (target, project_arg): (PathBuf, Option<String>) = match p.target.as_deref() {
            Some(t) => {
                tested_global += 1;
                (expand_home(&home, t), None)
            }
            None => {
                tested_project_only += 1;
                let proj_target = if p.id == "cursor" {
                    project
                        .join(".cursor")
                        .join("rules")
                        .join("local-first.mdc")
                } else {
                    project.join("AGENTS.md")
                };
                (proj_target, Some(project.display().to_string()))
            }
        };

        let mut base_args: Vec<&str> = vec!["--platform", p.id.as_str()];
        if let Some(ref proj) = project_arg {
            base_args.push("--project");
            base_args.push(proj.as_str());
        }

        // 1. Fresh --dry-run creates nothing and leaves zero backups.
        let mut dry_args = vec!["install"];
        dry_args.extend_from_slice(&base_args);
        dry_args.push("--dry-run");
        let (code, stdout, stderr) = run_rules(&home, &state, &dry_args);
        assert_eq!(code, 0, "[{}] dry-run failed: {stderr}", p.id);
        assert!(
            !target.exists(),
            "[{}] dry-run must not create {}",
            p.id,
            target.display()
        );
        assert!(
            stdout.contains("would create") && stdout.contains("dry run"),
            "[{}] expected dry-run output, got: {stdout}",
            p.id
        );
        assert!(find_backups(&state, &target).is_empty());
        assert!(find_inline_backups(&target).is_empty());

        // 2. Fresh install creates the target with managed markers.
        let mut inst_args = vec!["install"];
        inst_args.extend_from_slice(&base_args);
        let (code, stdout, stderr) = run_rules(&home, &state, &inst_args);
        assert_eq!(code, 0, "[{}] install failed: {stderr}", p.id);
        assert!(
            target.is_file(),
            "[{}] expected rule file at {}",
            p.id,
            target.display()
        );
        let installed_bytes = fs::read(&target).unwrap();
        let installed_text = String::from_utf8_lossy(&installed_bytes);
        assert!(
            installed_text.contains(BEGIN_MARKER) && installed_text.contains(END_MARKER),
            "[{}] missing BEGIN/END markers",
            p.id
        );
        if p.format == "mdc" {
            assert!(
                installed_text.starts_with("---\ndescription:"),
                "[{}] expected .mdc front matter",
                p.id
            );
        }
        if p.format == "agy-md" {
            assert!(
                installed_text.starts_with("---\ntrigger: always_on\ndescription:"),
                "[{}] expected Antigravity snake_case trigger: always_on front matter",
                p.id
            );
        }
        if p.id == "aider" {
            assert!(
                stdout.contains("~/.aider.conf.yml"),
                "[aider] expected ~/.aider.conf.yml read hint in output: {stdout}"
            );
        }
        assert!(
            find_backups(&state, &target).is_empty(),
            "[{}] fresh create should not create backup",
            p.id
        );
        assert!(
            find_inline_backups(&target).is_empty(),
            "[{}] fresh create must not leave inline backups in rule dir",
            p.id
        );

        // 3. Idempotent double-install: byte-for-byte identical, prints unchanged, no backup.
        let (code, stdout, stderr) = run_rules(&home, &state, &inst_args);
        assert_eq!(code, 0, "[{}] second install failed: {stderr}", p.id);
        assert!(
            stdout.contains("unchanged"),
            "[{}] second install must report unchanged, got: {stdout}",
            p.id
        );
        assert_eq!(
            fs::read(&target).unwrap(),
            installed_bytes,
            "[{}] second install changed file bytes",
            p.id
        );
        assert!(
            find_backups(&state, &target).is_empty(),
            "[{}] idempotent install must not create backup",
            p.id
        );
        assert!(find_inline_backups(&target).is_empty());

        // 4. `rules check --json` reports ok=true.
        let mut chk_args = vec!["check"];
        chk_args.extend_from_slice(&base_args);
        chk_args.push("--json");
        let (code, stdout, stderr) = run_rules(&home, &state, &chk_args);
        assert_eq!(code, 0, "[{}] rules check failed: {stderr}", p.id);
        let chk: Value = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("[{}] bad check json ({e}): {stdout}", p.id));
        assert_eq!(
            chk["ok"],
            Value::Bool(true),
            "[{}] check not ok: {chk}",
            p.id
        );

        // 5. Uninstall --dry-run touches nothing; real uninstall deletes managed-only file.
        let mut rm_dry_args = vec!["remove"];
        rm_dry_args.extend_from_slice(&base_args);
        rm_dry_args.push("--dry-run");
        let (code, stdout, stderr) = run_rules(&home, &state, &rm_dry_args);
        assert_eq!(code, 0, "[{}] remove --dry-run failed: {stderr}", p.id);
        assert!(
            stdout.contains("would remove"),
            "[{}] expected 'would remove', got: {stdout}",
            p.id
        );
        assert!(target.is_file(), "[{}] remove --dry-run deleted file", p.id);

        let mut rm_args = vec!["remove"];
        rm_args.extend_from_slice(&base_args);
        let (code, _stdout, stderr) = run_rules(&home, &state, &rm_args);
        assert_eq!(code, 0, "[{}] remove failed: {stderr}", p.id);
        assert!(
            !target.exists(),
            "[{}] managed-only rule file should be deleted on uninstall",
            p.id
        );
        assert_eq!(
            find_backups(&state, &target).len(),
            1,
            "[{}] uninstall should back up file into state backup dir before removal",
            p.id
        );
        assert!(
            find_inline_backups(&target).is_empty(),
            "[{}] uninstall must not create inline .locaility-bak-* files in rule dir",
            p.id
        );
        clear_backups(&state, &target);

        // 6. Pre-existing user content: backup-first, preserve header + footer across
        //    install, re-install, and uninstall.
        let user_header = if p.format == "mdc" {
            format!(
                "---\ndescription: Custom {} rules\nalwaysApply: true\n---\n\n# Personal Header ({})\nKeep my custom rules.\n",
                p.id, p.id
            )
        } else if p.format == "agy-md" {
            format!(
                "---\ntrigger: always_on\ndescription: Custom {} rules\n---\n\n# Personal Header ({})\nKeep my custom rules.\n",
                p.id, p.id
            )
        } else {
            format!("# Personal Header ({})\nKeep my custom rules.\n", p.id)
        };
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&target, &user_header).unwrap();

        // 6a. Dry-run on pre-existing file leaves content untouched and writes no backup.
        let (code, stdout, stderr) = run_rules(&home, &state, &dry_args);
        assert_eq!(code, 0, "[{}] pre-existing dry-run failed: {stderr}", p.id);
        assert!(
            stdout.contains("would update"),
            "[{}] expected 'would update', got: {stdout}",
            p.id
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), user_header);
        assert!(find_backups(&state, &target).is_empty());
        assert!(find_inline_backups(&target).is_empty());

        // 6b. Real install backs up exact original content first, then appends managed block.
        let (code, stdout, stderr) = run_rules(&home, &state, &inst_args);
        assert_eq!(code, 0, "[{}] update install failed: {stderr}", p.id);
        assert!(
            stdout.contains("update") && stdout.contains("backup:"),
            "[{}] expected update + backup in output, got: {stdout}",
            p.id
        );
        let baks = find_backups(&state, &target);
        assert_eq!(baks.len(), 1, "[{}] expected 1 backup before update", p.id);
        assert!(
            find_inline_backups(&target).is_empty(),
            "[{}] update must not create inline .locaility-bak-* files in rule dir",
            p.id
        );
        assert_eq!(
            fs::read_to_string(&baks[0]).unwrap(),
            user_header,
            "[{}] backup bytes must match original user file verbatim",
            p.id
        );
        let after_install = fs::read_to_string(&target).unwrap();
        assert!(
            after_install.starts_with(user_header.trim_end()),
            "[{}] user header was not preserved",
            p.id
        );
        assert!(
            after_install.contains(BEGIN_MARKER) && after_install.contains(END_MARKER),
            "[{}] managed block missing after update",
            p.id
        );

        // 6c. Add user footer after managed block, re-install idempotently, then uninstall.
        let user_footer = format!("\n## Personal Footer ({})\nNever remove this line.\n", p.id);
        let with_footer = format!("{after_install}{user_footer}");
        fs::write(&target, &with_footer).unwrap();

        let (code, stdout, stderr) = run_rules(&home, &state, &inst_args);
        assert_eq!(code, 0, "[{}] reinstall with footer failed: {stderr}", p.id);
        assert!(
            stdout.contains("unchanged"),
            "[{}] reinstall with footer should be unchanged, got: {stdout}",
            p.id
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), with_footer);

        // 6d. Uninstall removes ONLY the managed block and preserves both header and footer.
        let (code, _stdout, stderr) = run_rules(&home, &state, &rm_args);
        assert_eq!(
            code, 0,
            "[{}] uninstall with user content failed: {stderr}",
            p.id
        );
        assert!(
            target.is_file(),
            "[{}] file with user content must remain after uninstall",
            p.id
        );
        let after_remove = fs::read_to_string(&target).unwrap();
        assert!(
            !after_remove.contains(BEGIN_MARKER) && !after_remove.contains(END_MARKER),
            "[{}] managed markers must be removed on uninstall",
            p.id
        );
        assert!(
            after_remove.contains(&format!("# Personal Header ({})", p.id)),
            "[{}] user header lost on uninstall: {after_remove}",
            p.id
        );
        assert!(
            after_remove.contains(&format!("## Personal Footer ({})", p.id)),
            "[{}] user footer lost on uninstall: {after_remove}",
            p.id
        );
        assert!(
            after_remove.contains("Never remove this line."),
            "[{}] user footer body lost on uninstall",
            p.id
        );
    }

    assert_eq!(
        tested_global + tested_project_only,
        plats.len(),
        "every platform entry must be tested"
    );
    assert!(tested_global >= 22);
    assert!(tested_project_only >= 1);
}

#[test]
fn cursor_skips_without_project_and_all_flag_installs_and_removes_every_global_target() {
    let plats = load_repo_platforms();
    let global_targets: Vec<&PlatformEntry> = plats.iter().filter(|p| p.target.is_some()).collect();

    let tmp = TempDir::new("plat-all");
    let home = tmp.path.join("home");
    let state = tmp.path.join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();

    // Cursor without --project skips cleanly without creating any files.
    let (code, stdout, stderr) = run_rules(&home, &state, &["install", "--platform", "cursor"]);
    assert_eq!(code, 0, "cursor skip failed: {stderr}");
    assert!(
        stdout.contains("skip") && stdout.contains("cursor"),
        "expected cursor skip message, got: {stdout}"
    );

    // Install --all writes every global target and skips project-only entries.
    let (code, stdout, stderr) = run_rules(&home, &state, &["install", "--all"]);
    assert_eq!(code, 0, "install --all failed: {stderr}");
    assert!(stdout.contains("skip") && stdout.contains("cursor"));
    for p in &global_targets {
        let path = expand_home(&home, p.target.as_deref().unwrap());
        assert!(
            path.is_file(),
            "[{}] missing target after install --all: {}",
            p.id,
            path.display()
        );
    }

    // `rules check --all --json` passes across all global targets.
    let (code, stdout, stderr) = run_rules(&home, &state, &["check", "--all", "--json"]);
    assert_eq!(code, 0, "check --all failed: {stderr}");
    let chk: Value = serde_json::from_str(&stdout).expect("parse check --all json");
    assert_eq!(chk["ok"], Value::Bool(true));

    // `rules remove --all` cleans up every global managed-only rule file.
    let (code, _stdout, stderr) = run_rules(&home, &state, &["remove", "--all"]);
    assert_eq!(code, 0, "remove --all failed: {stderr}");
    for p in &global_targets {
        let path = expand_home(&home, p.target.as_deref().unwrap());
        assert!(
            !path.exists(),
            "[{}] target still exists after remove --all: {}",
            p.id,
            path.display()
        );
    }
}
