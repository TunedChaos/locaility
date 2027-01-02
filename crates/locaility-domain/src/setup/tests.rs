// crates/locaility-domain/src/setup/tests.rs
//! Unit tests for the gap-aware setup registry and status recording.

use std::path::{Path, PathBuf};

use serde_json::json;

use super::{inspect_with_service_path, mark_status};

#[test]
fn legacy_config_reports_everything_unconfigured() {
    let cfg = json!({"runtime": "llamacpp", "gateway": {"port": 18765}});
    let items = inspect_with_service_path(
        Path::new("/nonexistent"),
        &cfg,
        Some(PathBuf::from("/nonexistent/locaility-gateway.service")),
    );
    let statuses: Vec<(&str, &str)> = items.iter().map(|it| (it.id, it.status.as_str())).collect();
    assert_eq!(
        statuses,
        vec![
            ("idle_timeout", "unconfigured"),
            ("secret_guard", "unconfigured"),
            ("cloud_send_backs", "unconfigured"),
            ("service", "unconfigured"),
            ("harness", "unconfigured"),
            ("harness_migrate", "unconfigured"),
            ("models_cleanup", "unconfigured"),
            ("energy_ups", "unconfigured"),
        ]
    );
    assert!(!items[5].applicable);
}

#[test]
fn auto_detection_marks_configured() {
    let cfg = json!({
        "gateway": {"idle_timeout_s": 600},
        "harness": {"id": "opencode", "config_path": "/tmp/x"},
    });
    let items = inspect_with_service_path(
        Path::new("/nonexistent"),
        &cfg,
        Some(PathBuf::from("/nonexistent/locaility-gateway.service")),
    );
    assert_eq!(items[0].status, "configured");
    assert_eq!(items[4].status, "configured");
    assert_eq!(items[4].command, "locaility harness select opencode");
}

#[test]
fn cloud_send_backs_zero_is_configured_and_reports_disabled() {
    let cfg = json!({"rules": {"max_send_backs": 0}});
    let items = inspect_with_service_path(
        Path::new("/nonexistent"),
        &cfg,
        Some(PathBuf::from("/nonexistent/locaility-gateway.service")),
    );
    let item = items.iter().find(|it| it.id == "cloud_send_backs").unwrap();
    assert_eq!(item.status, "configured");
    assert!(item.applicable);
    assert_eq!(
        item.summary,
        "cloud-to-local send-backs disabled (rules.max_send_backs = 0)"
    );
}

#[test]
fn cloud_send_backs_value_reports_cap() {
    let cfg = json!({"rules": {"max_send_backs": 3}});
    let items = inspect_with_service_path(
        Path::new("/nonexistent"),
        &cfg,
        Some(PathBuf::from("/nonexistent/locaility-gateway.service")),
    );
    let item = items.iter().find(|it| it.id == "cloud_send_backs").unwrap();
    assert_eq!(item.status, "configured");
    assert_eq!(
        item.summary,
        "cloud-to-local send-backs capped at 3 per prompt"
    );
}

#[test]
fn cloud_send_backs_unset_is_unconfigured_with_default_summary() {
    let cfg = json!({"rules": {"iteration_level": "iterate"}});
    let items = inspect_with_service_path(
        Path::new("/nonexistent"),
        &cfg,
        Some(PathBuf::from("/nonexistent/locaility-gateway.service")),
    );
    let item = items.iter().find(|it| it.id == "cloud_send_backs").unwrap();
    assert_eq!(item.status, "unconfigured");
    assert!(item.applicable);
    assert_eq!(
        item.summary,
        "cloud-to-local send-backs use the default (3)"
    );
}

#[test]
fn cloud_send_backs_not_applicable_in_local_only_mode() {
    let cfg = json!({"rules": {"iteration_level": "local-only"}});
    let items = inspect_with_service_path(
        Path::new("/nonexistent"),
        &cfg,
        Some(PathBuf::from("/nonexistent/locaility-gateway.service")),
    );
    let item = items.iter().find(|it| it.id == "cloud_send_backs").unwrap();
    assert!(!item.applicable);
    assert_eq!(item.summary, "not used in local-only mode");
}

#[test]
fn secret_guard_configured_when_valid_mode_set() {
    let cfg = json!({"gateway": {"secret_guard": "block"}});
    let items = inspect_with_service_path(
        Path::new("/nonexistent"),
        &cfg,
        Some(PathBuf::from("/nonexistent/locaility-gateway.service")),
    );
    let guard = items.iter().find(|it| it.id == "secret_guard").unwrap();
    assert_eq!(guard.status, "configured");
    assert!(guard.summary.contains("block"));
    let bad = json!({"gateway": {"secret_guard": "nope"}});
    let items = inspect_with_service_path(
        Path::new("/nonexistent"),
        &bad,
        Some(PathBuf::from("/nonexistent/locaility-gateway.service")),
    );
    let guard = items.iter().find(|it| it.id == "secret_guard").unwrap();
    assert_eq!(guard.status, "unconfigured");
}

#[test]
fn mark_status_persists_and_skipped_excluded_unless_reconfigure() {
    let mut cfg = json!({});
    mark_status(&mut cfg, "service", "skipped").unwrap();
    assert_eq!(cfg["setup"]["service"], json!("skipped"));
    let items = inspect_with_service_path(
        Path::new("/nonexistent"),
        &cfg,
        Some(PathBuf::from("/nonexistent/locaility-gateway.service")),
    );
    let service_item = items.iter().find(|it| it.id == "service").unwrap();
    assert_eq!(service_item.status, "skipped");
    // Skipped items are not re-targeted without --reconfigure.
    let targets: Vec<&str> = items
        .iter()
        .filter(|it| it.status == "unconfigured")
        .map(|it| it.id)
        .collect();
    assert!(!targets.contains(&"service"));
    assert!(targets.contains(&"idle_timeout"));
}

#[test]
fn mark_status_rejects_bad_id_and_status() {
    let mut cfg = json!({});
    assert!(mark_status(&mut cfg, "bogus", "configured").is_err());
    assert!(mark_status(&mut cfg, "service", "bogus").is_err());
    assert!(mark_status(&mut cfg, "service", "configured").is_ok());
}

#[test]
fn existing_service_file_marks_service_configured() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-setup-svc-test");
    let svc = dir.join("locaility-gateway.service");
    std::fs::write(&svc, "[Unit]\n").unwrap();
    let cfg = json!({});
    let items = inspect_with_service_path(Path::new("/nonexistent"), &cfg, Some(svc));
    let item = items.iter().find(|it| it.id == "service").unwrap();
    assert_eq!(item.status, "configured");
    let _ = std::fs::remove_dir_all(&dir);
}
