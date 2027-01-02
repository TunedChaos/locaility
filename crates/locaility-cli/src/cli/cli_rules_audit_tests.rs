// crates/locaility-cli/src/cli/cli_rules_audit_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and CLI tests for `locaility rules audit` and worker-harness role
//! profiles (issue #64).

use serde_json::json;

use crate::cli_kit;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
use crate::rules;
use crate::rules_audit::*;

#[test]
fn audit_detects_oversized_near_truncation_duplicates_and_backup_clutter() {
    let _lock = lock_env();
    let home = unique_temp_dir("locaility-audit-home");
    let state = unique_temp_dir("locaility-audit-state");
    let _h = EnvGuard::set("HOME", &home);

    // 1. Windsurf rule file approaching its 12,000-byte truncation limit + duplicate heading.
    let ws_dir = home.join(".codeium").join("windsurf").join("memories");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let ws_file = ws_dir.join("global_rules.md");
    let managed = rules::render_block("# Local-First AI Rules\nUse local models first.");
    let big_user = format!(
        "# Local AI Model Routing\nAlways call llm-ask before cloud.\n{}\n\n{managed}",
        "user preference line with extra detail for size testing\n".repeat(210)
    );
    std::fs::write(&ws_file, &big_user).unwrap();
    let before_bytes = std::fs::read(&ws_file).unwrap();

    // 2. Roo auto-loaded rules directory with stale .bak-* clutter.
    let roo_dir = home.join(".roo").join("rules");
    std::fs::create_dir_all(&roo_dir).unwrap();
    std::fs::write(roo_dir.join("local-first.md"), &managed).unwrap();
    std::fs::write(roo_dir.join("local-first.md.bak-20260101T000000Z"), "old").unwrap();

    // Write config.json so doctor surfaces rules_audit too.
    std::fs::write(
        state.join("config.json"),
        json!({"runtime": "static"}).to_string(),
    )
    .unwrap();

    let report = audit_rules(
        &state,
        &AuditOpts {
            platforms: vec!["windsurf".into(), "roo".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!report.ok);
    let codes: Vec<&str> = report.findings.iter().map(|f| f.code.as_str()).collect();
    assert!(codes.contains(&"near_truncation"), "codes: {codes:?}");
    assert!(codes.contains(&"oversized"), "codes: {codes:?}");
    assert!(codes.contains(&"duplicate_local_first"), "codes: {codes:?}");
    assert!(codes.contains(&"backup_clutter"), "codes: {codes:?}");

    // Read-only invariant: file bytes are completely untouched.
    assert_eq!(std::fs::read(&ws_file).unwrap(), before_bytes);

    // Doctor surfaces the warning.
    let doc = doctor_check(&state).expect("doctor rules_audit check present");
    assert_eq!(doc.id, "rules_audit");
    assert_eq!(doc.status, "warn");

    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&state);
}

#[test]
fn audit_clean_pass_returns_zero_warnings() {
    let _lock = lock_env();
    let home = unique_temp_dir("locaility-audit-clean-home");
    let state = unique_temp_dir("locaility-audit-clean-state");
    let _h = EnvGuard::set("HOME", &home);

    let claude_dir = home.join(".claude");
    std::fs::create_dir_all(&claude_dir).unwrap();
    let managed = rules::render_block("# Local-First AI Rules\nKeep it concise.");
    std::fs::write(
        claude_dir.join("CLAUDE.md"),
        format!("# Personal Style\nUse clear names.\n\n{managed}"),
    )
    .unwrap();
    std::fs::write(
        state.join("config.json"),
        json!({"runtime": "static"}).to_string(),
    )
    .unwrap();

    let report = audit_rules(
        &state,
        &AuditOpts {
            platforms: vec!["claude".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(report.ok, "unexpected findings: {:?}", report.findings);
    assert_eq!(
        cmd_rules_audit(
            &["--platform".into(), "claude".into(), "--json".into()],
            &state
        ),
        0
    );

    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&state);
}

#[test]
fn worker_role_profiles_install_minimal_block_or_skip_orchestrator_rules() {
    let _lock = lock_env();
    let home = unique_temp_dir("locaility-worker-role-home");
    let state = unique_temp_dir("locaility-worker-role-state");
    let _h = EnvGuard::set("HOME", &home);

    std::fs::create_dir_all(home.join(".config").join("opencode")).unwrap();
    std::fs::create_dir_all(home.join(".claude")).unwrap();

    // Case 1: opencode marked "worker" with worker_mode="minimal" gets tiny worker block;
    // claude keeps full orchestrator block.
    std::fs::write(
        state.join("config.json"),
        json!({
            "rules": {
                "platform_roles": {"opencode": "worker"},
                "worker_mode": "minimal"
            }
        })
        .to_string(),
    )
    .unwrap();

    let rc = cli_kit::run(
        vec![
            "rules".into(),
            "install".into(),
            "--platform".into(),
            "opencode".into(),
            "--platform".into(),
            "claude".into(),
        ],
        state.clone(),
    );
    assert_eq!(rc, 0);

    let opencode_md = std::fs::read_to_string(home.join(".config/opencode/AGENTS.md")).unwrap();
    let claude_md = std::fs::read_to_string(home.join(".claude/CLAUDE.md")).unwrap();
    assert!(opencode_md.contains("Local Worker Role"));
    assert!(!opencode_md.contains("llm-ask skip"));
    assert!(claude_md.contains("Local-First AI Rules"));

    // rules check reports 0 (both opencode worker block and claude orchestrator block match).
    let chk = cli_kit::run(
        vec![
            "rules".into(),
            "check".into(),
            "--platform".into(),
            "opencode".into(),
            "--platform".into(),
            "claude".into(),
        ],
        state.clone(),
    );
    assert_eq!(chk, 0);

    // Case 2: worker_mode="skip" (or role="skip") writes no rule file at all for opencode.
    let home2 = unique_temp_dir("locaility-worker-skip-home");
    let _h2 = EnvGuard::set("HOME", &home2);
    std::fs::create_dir_all(home2.join(".config").join("opencode")).unwrap();
    std::fs::write(
        state.join("config.json"),
        json!({
            "rules": {
                "worker_platforms": ["opencode"],
                "worker_mode": "skip"
            }
        })
        .to_string(),
    )
    .unwrap();
    let rc2 = cli_kit::run(
        vec![
            "rules".into(),
            "install".into(),
            "--platform".into(),
            "opencode".into(),
        ],
        state.clone(),
    );
    assert_eq!(rc2, 0);
    assert!(!home2.join(".config/opencode/AGENTS.md").exists());

    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&home2);
    let _ = std::fs::remove_dir_all(&state);
}

#[test]
fn prune_backups_dry_run_and_apply_removes_only_legacy_locaility_backups() {
    let _lock = lock_env();
    let home = unique_temp_dir("locaility-prune-home");
    let state = unique_temp_dir("locaility-prune-state");
    let _h = EnvGuard::set("HOME", &home);

    let claude_dir = home.join(".claude");
    std::fs::create_dir_all(&claude_dir).unwrap();
    let managed = rules::render_block("# Local-First AI Rules\nKeep it concise.");
    let active_file = claude_dir.join("CLAUDE.md");
    std::fs::write(&active_file, &managed).unwrap();
    let legacy_bak_1 = claude_dir.join("CLAUDE.md.locaility-bak-20261201-010000");
    let legacy_bak_2 = claude_dir.join("CLAUDE.md.locaility-bak-20261202-010000");
    let user_bak = claude_dir.join("CLAUDE.md.bak-manual");
    std::fs::write(&legacy_bak_1, "old1").unwrap();
    std::fs::write(&legacy_bak_2, "old2").unwrap();
    std::fs::write(&user_bak, "keep me").unwrap();

    std::fs::write(
        state.join("config.json"),
        json!({"runtime": "static"}).to_string(),
    )
    .unwrap();

    // Dry-run previews legacy backups without deleting anything.
    let dry_rc = cmd_rules_audit(
        &[
            "--platform".into(),
            "claude".into(),
            "--prune-backups".into(),
            "--dry-run".into(),
            "--json".into(),
        ],
        &state,
    );
    assert_eq!(dry_rc, 0);
    assert!(legacy_bak_1.is_file());
    assert!(legacy_bak_2.is_file());
    assert!(user_bak.is_file());
    assert!(active_file.is_file());

    // Real --prune-backups deletes only *.locaility-bak-* files, leaving active
    // rule files and unrelated user backups intact.
    let apply_rc = cmd_rules_audit(
        &[
            "--platform".into(),
            "claude".into(),
            "--prune-backups".into(),
        ],
        &state,
    );
    // Remaining warning is the unrelated manual .bak-manual file, so exit is 1.
    assert_eq!(apply_rc, 1);
    assert!(!legacy_bak_1.exists());
    assert!(!legacy_bak_2.exists());
    assert!(user_bak.is_file());
    assert_eq!(std::fs::read_to_string(&active_file).unwrap(), managed);

    // Removing the manual backup leaves rules audit and doctor completely clean.
    std::fs::remove_file(&user_bak).unwrap();
    let clean_rc = cmd_rules_audit(
        &[
            "--platform".into(),
            "claude".into(),
            "--prune-backups".into(),
        ],
        &state,
    );
    assert_eq!(clean_rc, 0);
    let doc = doctor_check(&state).expect("doctor check present");
    assert_eq!(doc.status, "ok", "{}", doc.detail);

    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&state);
}

#[test]
fn audit_validates_antigravity_frontmatter_standalone_files_and_token_budget() {
    let _lock = lock_env();
    let home = unique_temp_dir("locaility-agy-fm-home");
    let state = unique_temp_dir("locaility-agy-fm-state");
    let proj = unique_temp_dir("locaility-agy-fm-proj");
    let _h = EnvGuard::set("HOME", &home);

    let agy_dir = home.join(".gemini").join("config").join("rules");
    std::fs::create_dir_all(&agy_dir).unwrap();
    let agy_file = agy_dir.join("local-first.md");

    // 1. Missing YAML frontmatter on Antigravity rule file is flagged.
    std::fs::write(&agy_file, rules::render_block("# Local-First AI Rules")).unwrap();
    let rep1 = audit_rules(
        &state,
        &AuditOpts {
            platforms: vec!["antigravity".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(rep1
        .findings
        .iter()
        .any(|f| f.code == "agy_missing_frontmatter"));

    // 2. camelCase 'alwaysOn' is rejected; exact snake_case 'trigger: always_on' is required.
    std::fs::write(
        &agy_file,
        format!(
            "---\ntrigger: alwaysOn\ndescription: Broken camelCase\n---\n\n{}",
            rules::render_block("# Local-First AI Rules")
        ),
    )
    .unwrap();
    let rep2 = audit_rules(
        &state,
        &AuditOpts {
            platforms: vec!["antigravity".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(rep2
        .findings
        .iter()
        .any(|f| f.code == "agy_invalid_trigger"));

    // 3. Valid snake_case 'trigger: always_on' + 'description' passes cleanly.
    let valid_agy = rules::apply_block(None, "# Local-First AI Rules", "agy-md").unwrap();
    std::fs::write(&agy_file, &valid_agy).unwrap();
    let rep3 = audit_rules(
        &state,
        &AuditOpts {
            platforms: vec!["antigravity".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(rep3.ok, "unexpected findings: {:?}", rep3.findings);

    // 4. Standalone GEMINI.md / AGENTS.md must not carry rule-trigger YAML frontmatter.
    std::fs::write(
        home.join(".gemini").join("GEMINI.md"),
        "---\ntrigger: always_on\ndescription: Oops\n---\n\n# Global Rules\n",
    )
    .unwrap();
    let rep4 = audit_rules(
        &state,
        &AuditOpts {
            platforms: vec!["gemini".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(rep4
        .findings
        .iter()
        .any(|f| f.code == "unexpected_frontmatter"));

    // 5. Shared 20,000-token budget warning triggers when aggregate always_on rules exceed 80% (~64 KB).
    std::fs::write(
        home.join(".gemini").join("GEMINI.md"),
        "plain line without trigger frontmatter\n".repeat(1800),
    )
    .unwrap();
    let proj_rules = proj.join(".agents").join("rules");
    std::fs::create_dir_all(&proj_rules).unwrap();
    std::fs::write(proj_rules.join("local-first.md"), &valid_agy).unwrap();
    let rep5 = audit_rules(
        &state,
        &AuditOpts {
            platforms: vec!["antigravity".into()],
            project: Some(proj.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        rep5.findings.iter().any(|f| f.code == "agy_token_budget"),
        "expected agy_token_budget in {:?}",
        rep5.findings
    );

    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&state);
    let _ = std::fs::remove_dir_all(&proj);
}

#[test]
fn default_orchestrator_managed_block_fits_windsurf_budget_with_personal_rules() {
    let _lock = lock_env();
    let home = unique_temp_dir("locaility-windsurf-budget-home");
    let state = unique_temp_dir("locaility-windsurf-budget-state");
    let _h = EnvGuard::set("HOME", &home);

    std::fs::write(
        state.join("config.json"),
        json!({"runtime": "static"}).to_string(),
    )
    .unwrap();

    let mut rendered = rules::render_level(
        crate::kit::EMBEDDED_RULES_MD,
        rules::DEFAULT_LEVEL,
        rules::DEFAULT_MAX_ROUNDS,
        rules::DEFAULT_MAX_SEND_BACKS,
    )
    .expect("renders default iterate rules");
    rendered.push_str(&crate::setup::enforce::rules_preferences_section(&state));
    let block = rules::render_block(&rendered);

    assert!(
        block.len() <= 5_000,
        "managed orchestrator block is {} bytes (> 5000 budget)",
        block.len()
    );
    let crlf_input = crate::kit::EMBEDDED_RULES_MD
        .replace("\r\n", "\n")
        .replace('\n', "\r\n");
    let mut rendered_crlf = rules::render_level(
        &crlf_input,
        rules::DEFAULT_LEVEL,
        rules::DEFAULT_MAX_ROUNDS,
        rules::DEFAULT_MAX_SEND_BACKS,
    )
    .expect("renders crlf iterate rules");
    rendered_crlf.push_str(&crate::setup::enforce::rules_preferences_section(&state));
    let block_from_crlf = rules::render_block(&rendered_crlf);
    assert_eq!(block_from_crlf, block);
    let degenerate_crlf = crlf_input.replace("\r\n", "\r\r\n");
    let mut rendered_degenerate = rules::render_level(
        &degenerate_crlf,
        rules::DEFAULT_LEVEL,
        rules::DEFAULT_MAX_ROUNDS,
        rules::DEFAULT_MAX_SEND_BACKS,
    )
    .expect("renders degenerate crlf iterate rules");
    rendered_degenerate.push_str(&crate::setup::enforce::rules_preferences_section(&state));
    let block_from_degenerate = rules::render_block(&rendered_degenerate);
    assert_eq!(block_from_degenerate, block);
    let crlf_len = block.replace("\r\n", "\n").replace('\n', "\r\n").len();
    assert!(
        crlf_len <= 5_000,
        "managed orchestrator block with Windows CRLF is {crlf_len} bytes (> 5000 budget)"
    );
    assert!(!block.contains('\u{2014}') && !block.contains('\u{2013}'));
    for required in [
        "# Local-First AI Rules",
        "## Delegation boundary",
        "## Local iteration level",
        "## Routing and workflow",
        "## Heavy jobs and lifecycle",
        "## Exceptions and guardrails",
        "## Saved preferences",
        "locaility_pick",
        "locaility_run",
        "locaility review-packet",
        "X-LOCAILITY-Do-Not-Retry",
        "llm-use down",
        "llm-ask skip",
    ] {
        assert!(block.contains(required), "missing '{required}' in block");
    }

    // Combined with ~4.4 KB of personal rules on Windsurf (12,000-byte limit, 9,600-byte warn_at),
    // audit_rules must report 0 warnings (no false-positive near_truncation).
    let ws_dir = home.join(".codeium").join("windsurf").join("memories");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let personal = format!(
        "# Global Engineering Rules\n{}",
        "- Keep code modular, tested, and warning-free across repositories.\n".repeat(65)
    );
    assert!(personal.len() >= 4_350);
    std::fs::write(
        ws_dir.join("global_rules.md"),
        format!("{personal}\n{block}"),
    )
    .unwrap();

    let rep = audit_rules(
        &state,
        &AuditOpts {
            platforms: vec!["windsurf".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        rep.ok,
        "expected 0 windsurf warnings with 4.4KB personal rules + managed block, got: {:?}",
        rep.findings
    );

    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&state);
}

#[test]
fn normalize_newlines_handles_crlf_and_degenerate_artifacts() {
    assert_eq!(rules::normalize_newlines("").as_ref(), "");
    assert_eq!(
        rules::normalize_newlines("hello\nworld").as_ref(),
        "hello\nworld"
    );
    assert_eq!(
        rules::normalize_newlines("hello\r\nworld").as_ref(),
        "hello\nworld"
    );
    assert_eq!(
        rules::normalize_newlines("hello\r\r\nworld").as_ref(),
        "hello\nworld"
    );
    assert_eq!(
        rules::normalize_newlines("hello\rworld").as_ref(),
        "hello\nworld"
    );
    assert_eq!(
        rules::normalize_newlines("hello\r\n\r\nworld").as_ref(),
        "hello\n\nworld"
    );
    assert_eq!(
        rules::normalize_newlines("hello\n\r\nworld").as_ref(),
        "hello\n\nworld"
    );
}
