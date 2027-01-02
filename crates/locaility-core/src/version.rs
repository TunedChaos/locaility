// crates/locaility-core/src/version.rs
//! Repository vs installed version tracking and daily update check.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::clock;
use crate::kit;

pub const FALLBACK: &str = "0.0.0";

pub fn parse_semver(text: &str) -> Option<(u64, u64, u64)> {
    let parts: Vec<&str> = text.trim().split('.').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    Some((
        parts[0].parse().ok()?,
        parts[1].parse().ok()?,
        parts[2].parse().ok()?,
    ))
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    let Some(a) = parse_semver(candidate) else {
        return false;
    };
    match parse_semver(current) {
        Some(b) => a > b,
        None => true,
    }
}

pub fn kit_version(state_dir: &Path) -> String {
    let raw = kit::read_kit_text(state_dir, "VERSION", kit::EMBEDDED_VERSION);
    let t = raw.trim();
    if t.is_empty() {
        FALLBACK.to_string()
    } else {
        t.to_string()
    }
}

pub fn installed_version(state_dir: &Path) -> Option<String> {
    let raw = fs::read_to_string(state_dir.join("installed-version")).ok()?;
    let t = raw.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

pub fn record_installed(state_dir: &Path, ver: &str) -> Result<(), String> {
    kit::atomic_write(
        &state_dir.join("installed-version"),
        format!("{}\n", ver.trim()).as_bytes(),
        None,
    )
}

pub fn version_text(state_dir: &Path) -> String {
    let inst = installed_version(state_dir);
    format!(
        "locaility {} (installed: {})",
        kit_version(state_dir),
        inst.as_deref().unwrap_or("not installed")
    )
}

pub fn backup_config(state_dir: &Path) -> Result<Option<PathBuf>, String> {
    let cfg = state_dir.join("config.json");
    if !cfg.is_file() {
        return Ok(None);
    }
    let stamp = clock::utc_compact_stamp();
    kit::backup_file(&cfg, None, &stamp).map(Some)
}

pub fn update_check(state_dir: &Path, today: Option<&str>, force: bool) -> Value {
    update_check_with_hook(state_dir, today, force, None)
}

pub fn update_check_with_hook(
    state_dir: &Path,
    today: Option<&str>,
    force: bool,
    on_fresh_check: Option<fn(&Path)>,
) -> Value {
    let today_s = today
        .map(str::to_string)
        .unwrap_or_else(clock::utc_today_iso);
    let check_path = state_dir.join("update-check.json");
    let last = fs::read_to_string(&check_path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("date").and_then(Value::as_str).map(str::to_string));

    let kit_v = kit_version(state_dir);
    let inst = installed_version(state_dir);

    if last.as_deref() == Some(today_s.as_str()) && !force {
        return json!({
            "status": "skipped",
            "kit": kit_v,
            "installed": inst,
            "last_check": last,
            "message": format!("already checked today ({today_s}); skipping"),
        });
    }

    let _ = fs::create_dir_all(state_dir);
    if !cfg!(test) {
        if let Some(hook) = on_fresh_check {
            hook(state_dir);
        }
    }
    let _ = kit::atomic_write(
        &check_path,
        serde_json::to_string_pretty(&json!({"date": today_s}))
            .unwrap_or_default()
            .as_bytes(),
        None,
    );

    let (status, msg) = match inst.as_deref() {
        None => (
            "not-installed",
            "LocAIlity is not installed; run locaility install".to_string(),
        ),
        Some(iv) if is_newer(&kit_v, iv) => (
            "update-available",
            format!("update available: installed {iv}, repository {kit_v}; ask the user before updating"),
        ),
        Some(iv) if is_newer(iv, &kit_v) => (
            "newer-installed",
            format!("installed {iv} is newer than this checkout {kit_v}"),
        ),
        Some(_) => ("current", format!("LocAIlity is up to date ({kit_v})")),
    };

    json!({
        "status": status,
        "kit": kit_v,
        "installed": inst,
        "last_check": today_s,
        "message": msg,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_and_daily_check_work() {
        assert_eq!(parse_semver("0.2.0"), Some((0, 2, 0)));
        assert!(is_newer("0.2.0", "0.1.10"));
        assert!(!is_newer("0.1.10", "0.2.0"));

        let dir = std::env::temp_dir().join("locaility-version-test");
        let _ = fs::remove_dir_all(&dir);
        let r1 = update_check(&dir, Some("2026-12-16"), false);
        assert_eq!(r1["status"], "not-installed");
        let r2 = update_check(&dir, Some("2026-12-16"), false);
        assert_eq!(r2["status"], "skipped");
        let r3 = update_check(&dir, Some("2026-12-16"), true);
        assert_eq!(r3["status"], "not-installed");
        record_installed(&dir, "0.2.0").unwrap();
        assert_eq!(installed_version(&dir).as_deref(), Some("0.2.0"));
        let _ = fs::remove_dir_all(&dir);
    }
}
