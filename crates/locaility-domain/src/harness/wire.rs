// crates/locaility-domain/src/harness/wire.rs
//! Sync the local gateway endpoint and the model list into the config file of
//! a selected agent harness. Every real write is atomic, backs an existing
//! file up as `.locaility-bak-<stamp>`, and is a no-op under `--dry-run`.

use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::clock;
use crate::kit;
use crate::runtime;

use super::docs;
use super::docs_ext;
use super::{SyncResult, WireStrategy};

const DEFAULT_CONTEXT: u64 = 32768;
const AUTO_MODELS: &[&str] = &[
    "auto",
    "auto:code",
    "auto:triage",
    "auto:writing",
    "auto:reasoning",
];

/// Root HTTP URL of the local gateway (`http://<host>:<port>`), used by
/// Anthropic-protocol harnesses (`ANTHROPIC_BASE_URL`).
pub fn gateway_root_url(cfg: &Value) -> String {
    let host = cfg
        .pointer("/gateway/host")
        .and_then(Value::as_str)
        .filter(|h| !h.is_empty())
        .unwrap_or("127.0.0.1");
    let port = cfg
        .pointer("/gateway/port")
        .and_then(Value::as_u64)
        .unwrap_or(18765);
    format!("http://{host}:{port}")
}

/// OpenAI-compatible base URL of the local gateway (`http://<host>:<port>/v1`).
pub fn gateway_base_url(cfg: &Value) -> String {
    format!("{}/v1", gateway_root_url(cfg))
}

pub fn sync_installed_harnesses(
    state_dir: &Path,
    cfg: &Value,
    dry_run: bool,
) -> Result<Vec<SyncResult>, String> {
    let entries = super::load_harnesses(state_dir)?;
    let detected = super::detect_all(state_dir);
    let gw_base = gateway_base_url(cfg);
    let h_block = super::load_harness_config_block(cfg);
    let pinned_id = (!h_block.is_auto()).then_some(h_block.id.as_str());

    let mut out = Vec::new();
    for entry in &entries {
        if h_block
            .exclude
            .iter()
            .any(|ex| ex.eq_ignore_ascii_case(&entry.id))
        {
            continue;
        }
        let is_inst = detected.iter().any(|d| d.id == entry.id && d.installed);
        let is_pinned = pinned_id == Some(entry.id.as_str());
        if (is_inst && is_wired(entry, &gw_base)) || is_pinned {
            out.push(sync_harness_config(entry, cfg, dry_run)?);
        }
    }
    Ok(out)
}

/// Model ids a harness can be pointed at: every configured model (map or list
/// form, `context` defaulting to 32768) plus the auto router aliases.
pub fn collect_model_entries(cfg: &Value) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    match cfg.get("models") {
        Some(Value::Object(map)) => {
            for (name, spec) in map {
                let ctx = spec
                    .get("context")
                    .and_then(Value::as_u64)
                    .unwrap_or(DEFAULT_CONTEXT);
                out.push((name.clone(), ctx as usize));
            }
        }
        Some(Value::Array(items)) => {
            for item in items {
                let Some(name) = item.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let ctx = item
                    .get("context")
                    .and_then(Value::as_u64)
                    .unwrap_or(DEFAULT_CONTEXT);
                out.push((name.to_string(), ctx as usize));
            }
        }
        _ => {}
    }
    for alias in AUTO_MODELS {
        out.push(((*alias).to_string(), DEFAULT_CONTEXT as usize));
    }
    if let Some(def) = cfg.get("default_model").and_then(Value::as_str) {
        if let Some(pos) = out
            .iter()
            .position(|(n, _)| n.eq_ignore_ascii_case(def.trim()))
        {
            if pos > 0 {
                let item = out.remove(pos);
                out.insert(0, item);
            }
        }
    }
    out
}

/// Expand `~` or `~/...` against `home_override` when provided, falling back
/// to the process `HOME` / `USERPROFILE` via `runtime::expand_home`.
pub fn expand_home_with_override(raw: &str, home_override: Option<&Path>) -> std::path::PathBuf {
    if let Some(home) = home_override {
        if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
            let mut out = home.to_path_buf();
            for seg in rest.split(['/', '\\']).filter(|s| !s.is_empty()) {
                out.push(seg);
            }
            return out;
        }
        if raw == "~" {
            return home.to_path_buf();
        }
    }
    runtime::expand_home(raw)
}

/// True when the harness config already mentions the gateway base URL,
/// proving the harness is explicitly wired to this gateway instance.
pub fn is_wired(entry: &super::HarnessEntry, gw_base: &str) -> bool {
    is_wired_with_home(entry, gw_base, None)
}

/// Sandbox-aware variant of [`is_wired`] that resolves `~/` against `home_override`.
pub fn is_wired_with_home(
    entry: &super::HarnessEntry,
    gw_base: &str,
    home_override: Option<&Path>,
) -> bool {
    let path = expand_home_with_override(&entry.config_path, home_override);
    fs::read_to_string(&path).is_ok_and(|text| text.contains(gw_base))
}

/// Create or update the harness config file for `entry` across all 16 formats.
/// Never touches keys it does not own; returns the action taken ("created",
/// "updated", "unchanged", or the "would ..." forms under `dry_run`).
pub fn sync_harness_config(
    entry: &super::HarnessEntry,
    cfg: &Value,
    dry_run: bool,
) -> Result<SyncResult, String> {
    sync_harness_config_with_home(entry, cfg, dry_run, None)
}

/// Sandbox-aware variant of [`sync_harness_config`] resolving `~/` against `home_override`.
pub fn sync_harness_config_with_home(
    entry: &super::HarnessEntry,
    cfg: &Value,
    dry_run: bool,
    home_override: Option<&Path>,
) -> Result<SyncResult, String> {
    let gw_root = gateway_root_url(cfg);
    let gw_base = gateway_base_url(cfg);
    let models = collect_model_entries(cfg);
    let path = expand_home_with_override(&entry.config_path, home_override);
    let (action, content) = match entry.effective_wire_strategy() {
        WireStrategy::JsonOpencode => docs::opencode_doc(&entry.id, &path, &gw_base, &models)?,
        WireStrategy::JsonGoose => docs::goose_doc(&path, &gw_base, &models)?,
        WireStrategy::JsonCrush => docs::crush_doc(&path, &gw_base, &models)?,
        WireStrategy::YamlAider => docs::yaml_doc(&path, &gw_base, &models)?,
        _ => docs_ext::build_ext_doc(entry, &path, &gw_base, &gw_root, &models)?,
    };
    commit(&path, &action, content.as_deref(), dry_run).map(|(action, backup)| SyncResult {
        id: entry.id.clone(),
        path,
        action,
        backup,
    })
}

/// Write `content` unless the plan is "unchanged" or `dry_run` is set. An
/// existing file is backed up first; new files need no backup.
fn commit(
    path: &Path,
    action: &str,
    content: Option<&str>,
    dry_run: bool,
) -> Result<(String, Option<std::path::PathBuf>), String> {
    match action {
        "unchanged" => return Ok(("unchanged".to_string(), None)),
        "create" if dry_run => return Ok(("would create".to_string(), None)),
        "update" if dry_run => return Ok(("would update".to_string(), None)),
        _ => {}
    }
    let content = content.ok_or_else(|| "nothing to write".to_string())?;
    let backup = if path.is_file() {
        Some(kit::backup_file(path, None, &clock::utc_compact_stamp())?)
    } else {
        None
    };
    kit::atomic_write(path, content.as_bytes(), None)?;
    let verb = if action == "create" {
        "created"
    } else {
        "updated"
    };
    Ok((verb.to_string(), backup))
}

/// Re-sync the harness saved in `config.json["harness"]["id"]`. Returns the
/// harness id, or `None` when no harness is saved (or the id is unknown).
pub fn sync_saved_harness(
    state_dir: &Path,
    cfg: &Value,
    dry_run: bool,
) -> Result<Option<String>, String> {
    let Some(id) = cfg.pointer("/harness/id").and_then(Value::as_str) else {
        return Ok(None);
    };
    if super::is_valid_auto_selector(id) {
        let synced = sync_installed_harnesses(state_dir, cfg, dry_run)?;
        return Ok((!synced.is_empty()).then(|| id.to_string()));
    }
    let entries = super::load_harnesses(state_dir)?;
    let Some(entry) = entries.iter().find(|e| e.id == id) else {
        return Ok(None);
    };
    if super::load_harness_config_block(cfg).auto_sync_installed {
        let _ = sync_installed_harnesses(state_dir, cfg, dry_run);
    }
    sync_harness_config(entry, cfg, dry_run)?;
    Ok(Some(entry.id.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::HarnessEntry;
    use serde_json::json;

    const BEGIN_MARK: &str = "# BEGIN locaility harness";
    const END_MARK: &str = "# END locaility harness";

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("locaility-harness-wire-{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entry(id: &str, config_path: &str) -> HarnessEntry {
        serde_json::from_value(json!({
            "id": id,
            "footprint": "test",
            "fit": "test",
            "binaries": [],
            "extra_dirs": [],
            "config_path": config_path,
            "install_cmd": null,
            "run_template": "{prompt}",
            "read_only_template": null,
            "native_skill_dirs": [],
            "capabilities": {
                "multi_model": true, "non_interactive": true, "read_only_agent": false,
                "rules": true, "skills": false, "mcp": true, "custom_agents": false,
                "weak_tool_call_fallback": false
            }
        }))
        .unwrap()
    }

    fn cfg_with_models() -> Value {
        json!({
            "gateway": {"host": "127.0.0.1", "port": 18765},
            "models": {
                "qwen4": {"context": 16384},
                "small": {}
            }
        })
    }

    #[test]
    fn gateway_base_url_defaults_and_overrides() {
        assert_eq!(gateway_base_url(&json!({})), "http://127.0.0.1:18765/v1");
        assert_eq!(
            gateway_base_url(&json!({"gateway": {"host": "0.0.0.0", "port": 9000}})),
            "http://0.0.0.0:9000/v1"
        );
    }

    #[test]
    fn collects_models_and_auto_aliases() {
        let m = collect_model_entries(&cfg_with_models());
        assert_eq!(
            m,
            vec![
                ("qwen4".to_string(), 16384),
                ("small".to_string(), 32768),
                ("auto".to_string(), 32768),
                ("auto:code".to_string(), 32768),
                ("auto:triage".to_string(), 32768),
                ("auto:writing".to_string(), 32768),
                ("auto:reasoning".to_string(), 32768),
            ]
        );
        let list = json!({"models": [{"name": "alpha", "context": 8192}, {"nope": 1}]});
        let m = collect_model_entries(&list);
        assert_eq!(m[0], ("alpha".to_string(), 8192));
        assert_eq!(m.len(), 6);
    }

    #[test]
    fn opencode_sync_preserves_other_keys_and_backs_up() {
        let dir = tmp_dir("opencode");
        let path = dir.join("opencode.json");
        fs::write(
            &path,
            r#"{"$schema": "x", "mcp": {"srv": true}, "provider": {"other": {"npm": "y"}}}"#,
        )
        .unwrap();
        let e = entry("opencode", path.to_str().unwrap());
        let cfg = cfg_with_models();
        let res = sync_harness_config(&e, &cfg, false).unwrap();
        assert_eq!(res.action, "updated");
        assert!(res.backup.is_some());
        let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["mcp"], json!({"srv": true}));
        assert_eq!(v["$schema"], "x");
        assert_eq!(v["provider"]["other"]["npm"], "y");
        assert_eq!(
            v["provider"]["locaility"]["npm"],
            "@ai-sdk/openai-compatible"
        );
        assert_eq!(
            v["provider"]["locaility"]["options"]["baseURL"],
            "http://127.0.0.1:18765/v1"
        );
        assert_eq!(v["provider"]["locaility"]["options"]["apiKey"], "locaility");
        // The generated provider tags opencode requests (issue #19).
        assert_eq!(
            v["provider"]["locaility"]["options"]["headers"]["X-LOCAILITY-Agent"],
            "opencode"
        );
        assert_eq!(
            v["provider"]["locaility"]["models"]["qwen4"]["context"],
            16384
        );
        // Second run is idempotent: unchanged, no new backup.
        let res2 = sync_harness_config(&e, &cfg, false).unwrap();
        assert_eq!(res2.action, "unchanged");
        assert!(res2.backup.is_none());
        assert!(is_wired(&e, "http://127.0.0.1:18765/v1"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn opencode_dry_run_writes_nothing() {
        let dir = tmp_dir("opencode-dry");
        let path = dir.join("opencode.json");
        let e = entry("opencode", path.to_str().unwrap());
        let res = sync_harness_config(&e, &cfg_with_models(), true).unwrap();
        assert_eq!(res.action, "would create");
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn goose_sync_writes_provider_file() {
        let dir = tmp_dir("goose");
        let path = dir.join("custom_providers").join("locaility.json");
        let e = entry("goose", path.to_str().unwrap());
        let res = sync_harness_config(&e, &cfg_with_models(), false).unwrap();
        assert_eq!(res.action, "created");
        let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["engine"], "openai");
        assert_eq!(v["base_url"], "http://127.0.0.1:18765/v1/chat/completions");
        assert_eq!(v["api_key_env"], "LOCAILITY_API_KEY");
        assert_eq!(v["models"][0]["name"], "qwen4");
        assert_eq!(v["models"][0]["context_limit"], 16384);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn crush_sync_preserves_other_keys() {
        let dir = tmp_dir("crush");
        let path = dir.join("crush.json");
        fs::write(&path, r#"{"theme": "dark", "mcp": {"a": 1}}"#).unwrap();
        let e = entry("crush", path.to_str().unwrap());
        let res = sync_harness_config(&e, &cfg_with_models(), false).unwrap();
        assert_eq!(res.action, "updated");
        let v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["providers"]["locaility"]["type"], "openai-compat");
        assert_eq!(
            v["providers"]["locaility"]["base_url"],
            "http://127.0.0.1:18765/v1"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn yaml_block_is_idempotent_and_preserves_user_lines() {
        let dir = tmp_dir("yaml");
        let path = dir.join("cecli.conf.yml");
        fs::write(&path, "user_line: keep me\n").unwrap();
        let e = entry("cecli", path.to_str().unwrap());
        let cfg = cfg_with_models();
        let res = sync_harness_config(&e, &cfg, false).unwrap();
        assert_eq!(res.action, "updated");
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("user_line: keep me\n"));
        assert!(text.contains("openai-api-base: http://127.0.0.1:18765/v1"));
        assert!(text.contains("model: qwen4"));
        // Same models again: unchanged, no rewrite.
        let res2 = sync_harness_config(&e, &cfg, false).unwrap();
        assert_eq!(res2.action, "unchanged");
        // New default model: block replaced in place, user line preserved.
        let cfg2 = json!({"models": {"zzz": {}}, "gateway": {"port": 19000}});
        let res3 = sync_harness_config(&e, &cfg2, false).unwrap();
        assert_eq!(res3.action, "updated");
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("user_line: keep me\n"));
        assert!(text.contains("model: zzz"));
        assert!(!text.contains("model: qwen4"));
        assert_eq!(text.matches(BEGIN_MARK).count(), 1);
        assert_eq!(text.matches(END_MARK).count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn yaml_unreadable_existing_file_is_an_error_not_an_overwrite() {
        let dir = tmp_dir("yaml-unreadable");
        let path = dir.join("aider.conf.yml");
        // A directory at the config path exists but cannot be read as text.
        fs::create_dir(&path).unwrap();
        let e = entry("aider", path.to_str().unwrap());
        assert!(sync_harness_config(&e, &cfg_with_models(), false).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_saved_harness_no_pointer_or_unknown_id_is_none() {
        let dir = tmp_dir("saved");
        // No "harness" key: None without touching any file.
        assert_eq!(sync_saved_harness(&dir, &json!({}), false).unwrap(), None);
        // Unknown id: resolves against the catalog, finds nothing, None.
        assert_eq!(
            sync_saved_harness(&dir, &json!({"harness": {"id": "nope"}}), false).unwrap(),
            None
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
