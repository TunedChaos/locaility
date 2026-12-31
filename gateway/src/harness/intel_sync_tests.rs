// gateway/src/harness/intel_sync_tests.rs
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

    // 3. preferences.require_attestation = true skips unattested third-party feeds unless explicitly allowed.
    std::fs::write(
        dir.join("config.json"),
        r#"{"preferences":{"intel_sync":"on","require_attestation":true}}"#,
    )
    .unwrap();
    let res = sync_weekly_intel_with_fetcher(&dir, false, false, false, 1_700_000_000, |_| {
        panic!("fetcher must not run without allow_unattested")
    })
    .unwrap();
    assert!(!res.synced);
    assert_eq!(
        res.skipped_reason.as_deref(),
        Some("attestation_required_for_third_party_feeds")
    );

    // Passing allow_unattested_cli = true permits the sync and writes fresh metadata.
    let res = sync_weekly_intel_with_fetcher(&dir, false, false, true, 1_700_000_000, |sd| {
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
    assert!(res.synced);
    assert_eq!(res.harness_entries, 4);
    assert_eq!(res.model_entries, 12);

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
