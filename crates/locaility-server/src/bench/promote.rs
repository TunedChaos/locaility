// crates/locaility-server/src/bench/promote.rs
//! Config mutation for `locaility bench --promote`: back up config.json,
//! move the won role from the incumbent to the challenger (so the selector
//! prefers the challenger), leave a pick note on the winner, write the file
//! back atomically, and re-sync any saved harness. Best-effort by design:
//! every failure is a plain message, nothing here panics.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::bench::stream::round1;
use crate::cli_kit;
use crate::clock;
use crate::harness;
use crate::kit;
use crate::version;

/// What a promotion changed, for reporting.
#[derive(Debug, Clone, Default)]
pub struct PromoteResult {
    pub backup: Option<PathBuf>,
    pub harness_synced: Option<String>,
    pub harness_error: Option<String>,
}

/// Move `role` from `incumbent` to `challenger` in <state_dir>/config.json.
/// The challenger gains the role and a pick note; the incumbent keeps every
/// other role it has (its entry is never removed, only de-roled). Returns
/// the backup path when one was written.
pub fn promote_role(
    state_dir: &Path,
    role: &str,
    incumbent: &str,
    challenger: &str,
    stats_note: &str,
) -> Result<PromoteResult, String> {
    let backup = version::backup_config(state_dir)?;
    let cfg_path = state_dir.join("config.json");
    let mut cfg = cli_kit::load_config_json(state_dir);
    let models = cfg
        .get_mut("models")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "config.json has no \"models\" object".to_string())?;
    // Both existence checks happen before any mutable borrow of `models`.
    models
        .get(incumbent)
        .ok_or_else(|| format!("model '{incumbent}' is not in config.json"))?;
    let challenger_entry = models
        .get_mut(challenger)
        .ok_or_else(|| format!("model '{challenger}' is not in config.json"))?;

    // Challenger: add the role (once) and set the pick note.
    let roles = challenger_entry
        .as_object_mut()
        .ok_or_else(|| format!("model '{challenger}' entry is not an object"))?
        .entry("roles")
        .or_insert_with(|| json!([]));
    if !roles.is_array() {
        *roles = json!([]);
    }
    if let Some(arr) = roles.as_array_mut() {
        if !arr.iter().any(|v| v.as_str() == Some(role)) {
            arr.push(json!(role));
        }
    }
    let note = format!(
        "benchmark winner for {role} on {} ({stats_note})",
        clock::utc_today_iso()
    );
    if let Some(entry) = challenger_entry.as_object_mut() {
        entry.insert("pick".to_string(), json!(note));
    }

    // Incumbent: drop the role so the selector prefers the challenger. The
    // model entry itself stays (it may still serve other roles).
    if let Some(inc) = models.get_mut(incumbent).and_then(Value::as_object_mut) {
        if let Some(arr) = inc.get_mut("roles").and_then(Value::as_array_mut) {
            arr.retain(|v| v.as_str() != Some(role));
        }
    }

    let text =
        serde_json::to_string_pretty(&cfg).map_err(|e| format!("cannot serialize config: {e}"))?;
    kit::atomic_write(&cfg_path, format!("{text}\n").as_bytes(), None)?;

    // Best-effort harness re-sync for whatever harness this install saved.
    let (harness_synced, harness_error) =
        match harness::wire::sync_saved_harness(state_dir, &cfg, false) {
            Ok(id) => (id, None),
            Err(e) => (None, Some(e)),
        };

    Ok(PromoteResult {
        backup,
        harness_synced,
        harness_error,
    })
}

/// Round a pass rate or tok/s for the stats note embedded in the pick hint.
pub fn stats_note(inc_pass: f64, ch_pass: f64, inc_tok_s: f64, ch_tok_s: f64) -> String {
    format!(
        "pass {:.0}% vs {:.0}%, {:.1} vs {:.1} tok/s",
        inc_pass * 100.0,
        ch_pass * 100.0,
        round1(inc_tok_s),
        round1(ch_tok_s)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("locaility-bench-promote-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_config(dir: &Path) {
        let cfg = json!({
            "gateway": {"host": "127.0.0.1", "port": 18765},
            "models": {
                "qwen4": {
                    "source": "qwen4.gguf",
                    "roles": ["code", "reasoning"],
                    "pick": "default coder"
                },
                "qwen3-coder": {
                    "source": "qwen3-coder.gguf",
                    "roles": [],
                    "pick": "added for code; not benchmarked"
                }
            }
        });
        std::fs::write(
            dir.join("config.json"),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();
    }

    fn read_config(dir: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap()
    }

    #[test]
    fn promote_moves_role_and_sets_pick_note() {
        let dir = tmp_dir("move");
        write_config(&dir);
        let res = promote_role(&dir, "code", "qwen4", "qwen3-coder", "test run").unwrap();
        let cfg = read_config(&dir);
        let ch_roles = cfg["models"]["qwen3-coder"]["roles"].as_array().unwrap();
        assert_eq!(ch_roles, &vec![json!("code")]);
        let inc_roles = cfg["models"]["qwen4"]["roles"].as_array().unwrap();
        assert_eq!(inc_roles, &vec![json!("reasoning")]);
        let pick = cfg["models"]["qwen3-coder"]["pick"].as_str().unwrap();
        assert!(pick.contains("benchmark winner for code"));
        assert!(pick.contains(&clock::utc_today_iso()));
        assert!(pick.contains("test run"));
        // Backup exists and holds the pre-promotion config.
        let backup = res.backup.expect("backup written");
        let old: Value = serde_json::from_str(&std::fs::read_to_string(backup).unwrap()).unwrap();
        assert_eq!(
            old["models"]["qwen4"]["roles"],
            json!(["code", "reasoning"])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn promote_keeps_incumbent_with_other_roles() {
        let dir = tmp_dir("keep");
        write_config(&dir);
        promote_role(&dir, "code", "qwen4", "qwen3-coder", "t").unwrap();
        let cfg = read_config(&dir);
        // Incumbent still exists, de-roled for code, keeps reasoning.
        assert!(cfg["models"]["qwen4"].is_object());
        assert_eq!(cfg["models"]["qwen4"]["roles"], json!(["reasoning"]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn promote_removes_role_when_it_was_incumbents_only_role() {
        let dir = tmp_dir("only");
        std::fs::write(
            dir.join("config.json"),
            serde_json::to_string_pretty(&json!({
                "models": {
                    "old": {"roles": ["triage"]},
                    "new": {"roles": []}
                }
            }))
            .unwrap(),
        )
        .unwrap();
        promote_role(&dir, "triage", "old", "new", "t").unwrap();
        let cfg = read_config(&dir);
        assert_eq!(cfg["models"]["old"]["roles"], json!([]));
        assert_eq!(cfg["models"]["new"]["roles"], json!(["triage"]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn promote_is_idempotent_on_roles() {
        let dir = tmp_dir("idem");
        write_config(&dir);
        promote_role(&dir, "code", "qwen4", "qwen3-coder", "t").unwrap();
        promote_role(&dir, "code", "qwen4", "qwen3-coder", "t2").unwrap();
        let cfg = read_config(&dir);
        assert_eq!(cfg["models"]["qwen3-coder"]["roles"], json!(["code"]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn promote_errors_when_models_missing() {
        let dir = tmp_dir("nomodels");
        std::fs::write(dir.join("config.json"), "{}").unwrap();
        let err = promote_role(&dir, "code", "a", "b", "t").unwrap_err();
        assert!(err.contains("models"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn promote_errors_when_model_unknown() {
        let dir = tmp_dir("unknown");
        write_config(&dir);
        let err = promote_role(&dir, "code", "qwen4", "ghost", "t").unwrap_err();
        assert!(err.contains("ghost"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
