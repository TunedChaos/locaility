// crates/locaility-domain/src/harness/intel_sync_tests.rs
//! Unit tests for 7-day weekly remote intel TTL, attestation & lockfile guards,
//! `curation-queue.json` isolation (`unvetted: true`), and radar notices.

use super::*;
use crate::profiles::model_intel::{write_verified_model_intel, ModelIntelBundle};
use serde_json::json;

#[test]
fn weekly_ttl_respects_freshness_offline_disabled_attestation_and_lockfile() {
    let dir = std::env::temp_dir().join("locaility-weekly-intel-guards");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 1. Offline skips immediately without calling fetcher.
    let res = sync_weekly_intel_with_fetcher(&dir, false, true, false, 1_700_000_000, |_| {
        panic!("fetcher must not run offline")
    })
    .unwrap();
    assert!(!res.synced);
    assert_eq!(res.skipped_reason.as_deref(), Some("offline"));

    // 2. preferences.intel_sync = "off" skips.
    std::fs::write(
        dir.join("config.json"),
        r#"{"preferences":{"intel_sync":"off"}}"#,
    )
    .unwrap();
    let res = sync_weekly_intel_with_fetcher(&dir, false, false, false, 1_700_000_000, |_| {
        panic!("fetcher must not run when intel_sync is off")
    })
    .unwrap();
    assert!(!res.synced);
    assert_eq!(res.skipped_reason.as_deref(), Some("intel_sync_disabled"));

    // 3. Built-in vetted sources sync out-of-the-box even when preferences.require_attestation = true!
    std::fs::write(
        dir.join("config.json"),
        r#"{"preferences":{"intel_sync":"on","require_attestation":"on"}}"#,
    )
    .unwrap();
    let res = sync_weekly_intel_with_fetcher(&dir, false, false, false, 1_700_000_000, |sd| {
        write_verified_harness_intel(
            sd,
            &HarnessIntelBundle {
                schema_version: 1,
                fetched_at_epoch: 1_700_000_000,
                attribution: UPSTREAM_HARNESS_ATTR.to_string(),
                ..HarnessIntelBundle::default()
            },
        )?;
        write_verified_model_intel(
            sd,
            &ModelIntelBundle {
                schema_version: 1,
                fetched_at_epoch: 1_700_000_000,
                ..ModelIntelBundle::default()
            },
        )?;
        Ok((4, 12))
    })
    .unwrap();
    assert!(
        res.synced,
        "built-in allowlisted intel feeds must sync under require_attestation='on', got {:?}",
        res.skipped_reason
    );
    assert_eq!(res.harness_entries, 4);
    assert_eq!(res.model_entries, 12);

    // 3b. Custom third-party mirror hosts under require_attestation = true still require explicit opt-in.
    std::fs::write(
        dir.join("config.json"),
        r#"{"preferences":{"intel_sync":"on","require_attestation":true},"router":{"discovery":{"allowed_mirror_hosts":["custom-mirror.example.com"]}}}"#,
    )
    .unwrap();
    let res_custom =
        sync_weekly_intel_with_fetcher(&dir, true, false, false, 1_700_000_100, |_| {
            panic!("custom mirror must not run without allow_unattested under require_attestation")
        })
        .unwrap();
    assert!(!res_custom.synced);
    assert_eq!(
        res_custom.skipped_reason.as_deref(),
        Some("attestation_required_for_custom_intel_mirror")
    );
    let res_custom_ok =
        sync_weekly_intel_with_fetcher(&dir, true, false, true, 1_700_000_100, |_| Ok((4, 12)))
            .unwrap();
    assert!(res_custom_ok.synced);

    // 4. Within 7-day weekly TTL (e.g. +2 days), non-forced sync skips cleanly.
    std::fs::write(
        dir.join("config.json"),
        r#"{"preferences":{"intel_sync":"on"}}"#,
    )
    .unwrap();
    let res_fresh =
        sync_weekly_intel_with_fetcher(&dir, false, false, false, 1_700_000_000 + 172_800, |_| {
            panic!("fetcher must not run when caches are fresh within 7 days")
        })
        .unwrap();
    assert!(!res_fresh.synced);
    assert_eq!(
        res_fresh.skipped_reason.as_deref(),
        Some("fresh_within_weekly_ttl")
    );

    // 5. Lockfile held by concurrent SessionStart/idle task skips without blocking.
    std::fs::write(dir.join(INTEL_SYNC_LOCK_FILE), "pid=99999\n").unwrap();
    let res_locked = sync_weekly_intel_with_fetcher(
        &dir,
        true,
        false,
        false,
        1_700_000_000 + WEEKLY_TTL_SECS + 10,
        |_| panic!("fetcher must not run while lockfile is fresh"),
    )
    .unwrap();
    assert!(!res_locked.synced);
    assert_eq!(
        res_locked.skipped_reason.as_deref(),
        Some("sync_in_progress")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn harness_intel_isolates_curation_queue_as_unvetted_and_computes_graveyard_and_upgrade_notices() {
    let dir = std::env::temp_dir().join("locaility-harness-intel-radar");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let upstream_harnesses = json!({
        "projects": [
            {"id": "codewhale", "github_id": "codewhale-ai/codewhale", "score": 94.0},
            {"id": "aider", "github_id": "Aider-AI/aider", "score": 82.0},
            {
                "id": "shady-cli",
                "github_id": "badactor/shady-cli",
                "flagged": true,
                "flag_reason": "Suspected automated star ring"
            }
        ]
    });
    let changes = json!({
        "changes": [
            {"summary": "Promoted codewhale sandboxing score after Linux Landlock audit"}
        ]
    });
    // Even if upstream payload claims unvetted: false on curation-queue, we MUST force unvetted: true.
    let queue = json!({
        "items": [
            {"id": "brand-new-agent", "github_id": "neworg/brand-new-agent", "unvetted": false}
        ]
    });

    let installed = vec!["aider".to_string(), "shady-cli".to_string()];
    let bundle = build_harness_intel_from_upstream(
        &upstream_harnesses,
        Some(&changes),
        Some(&queue),
        &dir,
        &installed,
        1_700_000_000,
    );
    assert!(bundle.attribution.contains("CC-BY-SA-4.0"));
    assert_eq!(bundle.curation_queue.len(), 1);
    assert!(
        bundle.curation_queue[0].unvetted,
        "curation-queue items must always remain isolated as unvetted: true"
    );
    assert!(bundle
        .newly_graveyard_installed
        .contains(&"shady-cli".to_string()));
    let upg = bundle
        .top_uninstalled_upgrade
        .as_ref()
        .expect("codewhale (94.0) beats installed aider (82.0) by >= 5 pts");
    assert_eq!(upg.id, "codewhale");
    assert!(upg.preview_cmd.contains("--dry-run"));

    write_verified_harness_intel(&dir, &bundle).unwrap();
    let loaded = load_verified_harness_intel(&dir).expect("verified harness_intel");
    assert_eq!(loaded.remote_scores.get("codewhale"), Some(&94.0));
    assert!(loaded.curation_queue[0].unvetted);

    // Tampered file must fail SHA-256 verification.
    std::fs::write(dir.join(HARNESS_INTEL_FILE), b"{}").unwrap();
    assert!(load_verified_harness_intel(&dir).is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parses_live_upstream_root_urls_rubric_ranks_top_level_graveyard_weeks_and_candidates() {
    assert_eq!(
        DEFAULT_HARNESS_INTEL_URL,
        "https://raw.githubusercontent.com/RyanAlberts/best-of-Agent-Harnesses/main/harnesses.json"
    );
    assert_eq!(
        DEFAULT_HARNESS_CHANGES_URL,
        "https://raw.githubusercontent.com/RyanAlberts/best-of-Agent-Harnesses/main/changes.json"
    );
    assert_eq!(
        DEFAULT_HARNESS_QUEUE_URL,
        "https://raw.githubusercontent.com/RyanAlberts/best-of-Agent-Harnesses/main/curation-queue.json"
    );

    let dir = std::env::temp_dir().join("locaility-harness-live-schema");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let real_harnesses = json!({
        "projects": [
            {
                "name": "opencode",
                "github_id": "anomalyco/opencode",
                "slug": "opencode",
                "autonomy_rank": 4,
                "recovery_rank": 3,
                "license_signal": "open-source",
                "tags": ["mcp", "provider-agnostic", "cli"],
                "deep_dive": {
                    "tooling_sandboxing": {"rank": 2},
                    "context_memory": {"rank": 3},
                    "lifecycle_hooks": {"rank": 3},
                    "prompt_optimization": {"rank": 2}
                },
                "archived": null
            }
        ],
        "graveyard": [
            {
                "github_id": "affaan-m/ECC",
                "name": "everything-claude-code",
                "reason": "suspected star manipulation \u{2014} fork-to-star anomaly"
            }
        ]
    });
    let real_changes = json!({
        "weeks": [
            {
                "date": "2026-12-27",
                "added": [{"name": "jcode", "github_id": "1jehuang/jcode"}],
                "gainers": [{"name": "opencode", "github_id": "anomalyco/opencode", "delta": 2109}]
            }
        ]
    });
    let real_queue = json!({
        "candidates": [
            {"id": "langchain-ai/langgraph-bigtool", "since": "2026-12-20", "stars": 564}
        ]
    });

    let bundle = build_harness_intel_from_upstream(
        &real_harnesses,
        Some(&real_changes),
        Some(&real_queue),
        &dir,
        &[],
        1_700_000_000,
    );
    let open_score = bundle
        .remote_scores
        .get("opencode")
        .copied()
        .expect("opencode rubric ranks must produce a remote score");
    assert!(
        open_score >= 85.0,
        "expected opencode >= 85, got {open_score}"
    );
    let ecc = bundle
        .graveyard_updates
        .iter()
        .find(|g| g.id == "everything-claude-code")
        .expect("top-level graveyard array must be ingested");
    assert!(
        !ecc.reason.contains('\u{2014}') && !ecc.reason.contains('\u{2013}'),
        "upstream em/en-dashes must be sanitized: {}",
        ecc.reason
    );
    assert!(
        !bundle.recent_changes.is_empty(),
        "weeks[0] changes must populate recent_changes"
    );
    assert_eq!(bundle.curation_queue.len(), 1);
    assert_eq!(
        bundle.curation_queue[0].id,
        "langchain-ai/langgraph-bigtool"
    );
    assert!(bundle.curation_queue[0].unvetted);

    let _ = std::fs::remove_dir_all(&dir);
}
