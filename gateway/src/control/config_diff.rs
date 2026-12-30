// gateway/src/control/config_diff.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure config secret scrubbing, dotted-path patching, candidate schema
//! validation, delta replay, host-privilege path classification, leaf-level
//! diffing, and setup/preference view builders for `/admin/control/*`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path as FsPath;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::admin;
use crate::config::Config;
use crate::control::locks::{
    classify_config_path, matching_locks, split_named_collection, ExecutionLock, LockScope,
    MutabilityTier, HOT_RELOAD_EXACT, HOT_RELOAD_PREFIXES, LOCAL_HOST_EXACT, LOCAL_HOST_PREFIXES,
    RESTART_REQUIRED_EXACT, RESTART_REQUIRED_PREFIXES,
};

const MAX_PATCH_DEPTH: usize = 16;

const HOST_PRIVILEGE_PREFIXES: &[&str] = &[
    "server_bin",
    "server_args",
    "python",
    "tools",
    "harness",
    "webhooks",
    "discovery",
    "gateway.admin_token",
    "gateway.admin_token_env",
    "gateway.allow_insecure_lan",
    "gateway.event_socket",
    "gateway.coordinator_event_url",
    "gateway.coordinator_signing_key_env",
    "gateway.allowed_hosts",
    "gateway.webhook_allowed_hosts",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConfigMutationDelta {
    #[serde(default)]
    pub keep_defaults: bool,
    #[serde(default)]
    pub setup_set: Map<String, Value>,
    #[serde(default)]
    pub preferences_set: Map<String, Value>,
    #[serde(default)]
    pub ack_options: bool,
    #[serde(default)]
    pub patch: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ConfigChange {
    pub path: String,
    pub before: Value,
    pub after: Value,
    pub tier: MutabilityTier,
    pub locked_by: Vec<String>,
}

fn matches_prefix_or_exact(path: &str, prefix: &str) -> bool {
    path == prefix
        || (path.len() > prefix.len()
            && path.starts_with(prefix)
            && path.as_bytes()[prefix.len()] == b'.')
}

/// True when `dotted_path` modifies host-execution binaries/arguments/scripts
/// or security-boundary gateway/node/webhook credentials and allowlists.
pub(crate) fn is_host_privilege_config_path(dotted_path: &str) -> bool {
    let path = dotted_path.trim();
    if HOST_PRIVILEGE_PREFIXES
        .iter()
        .any(|p| matches_prefix_or_exact(path, p))
    {
        return true;
    }
    if let Some(rest) = path.strip_prefix("models.") {
        if let Some((_, Some(tail))) = split_named_collection("models", rest) {
            let field = tail.split('.').next().unwrap_or("");
            return matches!(field, "args" | "source" | "run" | "pip" | "python");
        }
    }
    if let Some(rest) = path.strip_prefix("nodes.") {
        if let Some((_, Some(tail))) = split_named_collection("nodes", rest) {
            let field = tail.split('.').next().unwrap_or("");
            return matches!(
                field,
                "token"
                    | "token_env"
                    | "signing_key_env"
                    | "ca_cert"
                    | "ssh_target"
                    | "ssh_port"
                    | "service_scope"
            );
        }
    }
    false
}

pub(crate) fn delta_touches_host_privilege(delta: &ConfigMutationDelta) -> bool {
    for (raw_path, val) in &delta.patch {
        let trimmed = raw_path.trim();
        if is_host_privilege_config_path(trimmed) {
            return true;
        }
        if matches!(trimmed, "models" | "nodes") {
            if let Some(coll_map) = val.as_object() {
                for (entry_name, entry_val) in coll_map {
                    let base = format!("{trimmed}.{entry_name}");
                    let mut leaves = BTreeMap::new();
                    flatten_value_leaves(&base, entry_val, &mut leaves);
                    if leaves.keys().any(|k| is_host_privilege_config_path(k)) {
                        return true;
                    }
                }
            }
        } else if val.is_object() {
            let mut leaves = BTreeMap::new();
            flatten_value_leaves(trimmed, val, &mut leaves);
            if leaves.keys().any(|k| is_host_privilege_config_path(k)) {
                return true;
            }
        }
    }
    false
}

pub(crate) fn scrub_config_secrets(cfg: &mut Value) {
    if let Some(gw) = cfg.get_mut("gateway").and_then(Value::as_object_mut) {
        gw.remove("admin_token");
    }
    if let Some(nodes) = cfg.get_mut("nodes").and_then(Value::as_object_mut) {
        for node_val in nodes.values_mut() {
            if let Some(node_obj) = node_val.as_object_mut() {
                node_obj.remove("token");
            }
        }
    }
}

pub(crate) fn build_setup_options(state_dir: &FsPath, cfg: &Value) -> Vec<Value> {
    let seen = crate::setup::options::load_seen_options(state_dir, cfg);
    crate::setup::options::SCHEMA_OPTIONS
        .iter()
        .map(|opt| {
            let ptr = format!("/{}", opt.path.replace('.', "/"));
            let current = cfg.pointer(&ptr).cloned().unwrap_or(Value::Null);
            json!({
                "id": opt.id,
                "path": opt.path,
                "label": opt.label,
                "description": opt.description,
                "kind": opt.kind,
                "choices": opt.choices,
                "default": opt.default_value,
                "introduced_in": opt.introduced_in,
                "current": current,
                "seen": seen.contains(opt.id),
            })
        })
        .collect()
}

pub(crate) fn build_preferences(state_dir: &FsPath, cfg: &Value) -> Vec<Value> {
    let answers = crate::setup::preferences::load_answers(state_dir);
    crate::setup::preferences::PREF_KEYS
        .iter()
        .chain(crate::setup::preferences::OPTIONAL_PREF_KEYS.iter())
        .map(|k| {
            json!({
                "id": k.id,
                "path": format!("preferences.{}", k.id),
                "label": k.label,
                "description": k.description,
                "kind": k.kind,
                "choices": k.choices,
                "default": k.default,
                "value": crate::setup::preferences::effective_value(cfg, k),
                "status": crate::setup::preferences::key_status(&answers, k.id),
            })
        })
        .collect()
}

pub(crate) fn build_field_tiers(cfg: &Value) -> BTreeMap<String, MutabilityTier> {
    let mut out = BTreeMap::new();
    for p in HOT_RELOAD_PREFIXES
        .iter()
        .chain(HOT_RELOAD_EXACT.iter())
        .chain(RESTART_REQUIRED_PREFIXES.iter())
        .chain(RESTART_REQUIRED_EXACT.iter())
        .chain(LOCAL_HOST_PREFIXES.iter())
        .chain(LOCAL_HOST_EXACT.iter())
    {
        out.insert((*p).to_string(), classify_config_path(p).0);
    }
    for opt in crate::setup::options::SCHEMA_OPTIONS {
        out.insert(opt.path.to_string(), classify_config_path(opt.path).0);
    }
    for pref in crate::setup::preferences::PREF_KEYS
        .iter()
        .chain(crate::setup::preferences::OPTIONAL_PREF_KEYS.iter())
    {
        let p = format!("preferences.{}", pref.id);
        out.insert(p.clone(), classify_config_path(&p).0);
    }
    let mut leaves = BTreeMap::new();
    flatten_config_leaves(cfg, &mut leaves);
    for k in leaves.keys() {
        out.insert(k.clone(), classify_config_path(k).0);
    }
    out
}

pub(crate) fn scalar_to_str(val: &Value) -> Result<String, String> {
    match val {
        Value::String(s) => Ok(s.clone()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Number(n) => Ok(n.to_string()),
        _ => Err("expected string, boolean, or number value".to_string()),
    }
}

fn is_forbidden_secret_patch(path: &str, val: &Value) -> bool {
    if path.eq_ignore_ascii_case("gateway.admin_token") {
        return true;
    }
    if path.eq_ignore_ascii_case("gateway") && val.get("admin_token").is_some_and(|v| !v.is_null())
    {
        return true;
    }
    if path.eq_ignore_ascii_case("nodes")
        && val.as_object().is_some_and(|m| {
            m.values()
                .any(|n| n.get("token").is_some_and(|v| !v.is_null()))
        })
    {
        return true;
    }
    if let Some(rest) = path.strip_prefix("nodes.") {
        if let Some((_, opt_tail)) = split_named_collection("nodes", rest) {
            match opt_tail {
                Some(tail)
                    if tail.eq_ignore_ascii_case("token")
                        || tail.to_ascii_lowercase().starts_with("token.") =>
                {
                    return true;
                }
                None if val.get("token").is_some_and(|v| !v.is_null()) => return true,
                _ => {}
            }
        }
    }
    false
}

fn validate_dotted_path(raw: &str) -> Result<&str, String> {
    let p = raw.trim();
    if p.is_empty()
        || p.len() > 256
        || p.starts_with('.')
        || p.ends_with('.')
        || p.bytes().any(|b| b.is_ascii_control())
        || p.split('.').any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Err(format!("invalid config path '{raw}'"));
    }
    if p.split('.').count() > MAX_PATCH_DEPTH {
        return Err(format!("config path '{raw}' exceeds maximum depth"));
    }
    Ok(p)
}

fn apply_segments(target: &mut Value, segments: &[&str], value: Value) -> Result<(), String> {
    if segments.is_empty() {
        return Err("empty path segment".to_string());
    }
    if segments.len() == 1 {
        let last = segments[0];
        match target {
            Value::Object(map) => {
                if value.is_null() {
                    map.remove(last);
                } else {
                    map.insert(last.to_string(), value);
                }
                return Ok(());
            }
            Value::Array(arr) => {
                let idx: usize = last
                    .parse()
                    .map_err(|_| format!("array segment '{last}' is not a valid index"))?;
                if idx >= arr.len() {
                    return Err(format!(
                        "array index {idx} out of bounds (len {})",
                        arr.len()
                    ));
                }
                if value.is_null() {
                    return Err(
                        "cannot delete array element via null; patch the array directly"
                            .to_string(),
                    );
                }
                arr[idx] = value;
                return Ok(());
            }
            _ => return Err(format!("cannot traverse into non-container at '{last}'")),
        }
    }

    let head = segments[0];
    let rest = &segments[1..];
    let is_delete = value.is_null();
    match target {
        Value::Object(map) => {
            if is_delete && !map.contains_key(head) {
                return Ok(());
            }
            {
                let child = map.entry(head.to_string()).or_insert_with(|| json!({}));
                if !child.is_object() && !child.is_array() {
                    if is_delete {
                        return Err(format!("config section '{head}' is not an object"));
                    }
                    *child = json!({});
                }
                apply_segments(child, rest, value)?;
            }
            if is_delete
                && map
                    .get(head)
                    .and_then(Value::as_object)
                    .is_some_and(Map::is_empty)
            {
                map.remove(head);
            }
            Ok(())
        }
        Value::Array(arr) => {
            let idx: usize = head
                .parse()
                .map_err(|_| format!("array segment '{head}' is not a valid index"))?;
            if idx >= arr.len() {
                return Err(format!(
                    "array index {idx} out of bounds (len {})",
                    arr.len()
                ));
            }
            apply_segments(&mut arr[idx], rest, value)
        }
        _ => Err(format!("config section '{head}' is not an object")),
    }
}

pub(crate) fn apply_dotted_patch(
    cfg: &mut Value,
    raw_path: &str,
    value: Value,
) -> Result<(), String> {
    let path = validate_dotted_path(raw_path)?;
    if is_forbidden_secret_patch(path, &value) {
        return Err(format!(
            "refusing to write literal secret at '{path}'; store tokens in environment variables via *_token_env"
        ));
    }
    let is_delete = value.is_null();
    for coll in ["models", "nodes", "model_profiles"] {
        let prefix = format!("{coll}.");
        if let Some(rest) = path.strip_prefix(&prefix) {
            let Some((entry_name, opt_tail)) = split_named_collection(coll, rest) else {
                return Err(format!("invalid {coll} path '{path}'"));
            };
            let root = cfg
                .as_object_mut()
                .ok_or_else(|| "config root is not an object".to_string())?;
            if is_delete && !root.contains_key(coll) {
                return Ok(());
            }
            let res = {
                let coll_obj = root
                    .entry(coll.to_string())
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or_else(|| format!("config '{coll}' section must be an object"))?;
                match opt_tail {
                    None => {
                        if is_delete {
                            coll_obj.remove(entry_name);
                        } else {
                            coll_obj.insert(entry_name.to_string(), value);
                        }
                        Ok(())
                    }
                    Some(tail) => {
                        if is_delete && !coll_obj.contains_key(entry_name) {
                            return Ok(());
                        }
                        let entry_val = coll_obj
                            .entry(entry_name.to_string())
                            .or_insert_with(|| json!({}));
                        if !entry_val.is_object() {
                            *entry_val = json!({});
                        }
                        let segs: Vec<&str> = tail.split('.').collect();
                        apply_segments(entry_val, &segs, value)
                    }
                }
            };
            res?;
            if is_delete
                && opt_tail.is_none()
                && root
                    .get(coll)
                    .and_then(Value::as_object)
                    .is_some_and(Map::is_empty)
            {
                root.remove(coll);
            }
            return Ok(());
        }
    }
    let segs: Vec<&str> = path.split('.').collect();
    apply_segments(cfg, &segs, value)
}

pub(crate) fn validate_candidate_config(candidate: &Value) -> Result<Config, String> {
    let serialized =
        serde_json::to_string(candidate).map_err(|e| format!("cannot serialize config: {e}"))?;
    let roundtripped: Value =
        serde_json::from_str(&serialized).map_err(|e| format!("invalid config JSON: {e}"))?;
    let parsed = Config::from_value(&roundtripped)?;
    crate::queue_store::QueueStoreConfig::from_value(&roundtripped).map_err(|e| e.to_string())?;
    if let Some(energy_val) = roundtripped.get("energy") {
        if !energy_val.is_null() {
            serde_json::from_value::<crate::energy::EnergyConfig>(energy_val.clone())
                .map_err(|e| format!("invalid energy config: {e}"))?;
        }
    }
    Ok(parsed)
}

/// Apply `delta` onto `base_cfg` (without touching disk), stamp `schema_version`,
/// and validate the resulting document against all typed config schemas.
pub(crate) fn apply_config_mutation_delta(
    state_dir: &FsPath,
    base_cfg: &Value,
    delta: &ConfigMutationDelta,
) -> Result<(Value, Config, Vec<String>, Vec<String>), String> {
    let mut next_cfg = base_cfg.clone();
    let mut seen_options: Vec<String> = Vec::new();
    let mut answered_prefs: Vec<String> = Vec::new();

    if delta.keep_defaults {
        let kept = crate::setup::preferences::keep_defaults(state_dir, &mut next_cfg, None, true)?;
        answered_prefs.extend(kept);
    }
    for (opt_id, raw_val) in &delta.setup_set {
        let val_str = scalar_to_str(raw_val).map_err(|e| format!("setup_set.{opt_id}: {e}"))?;
        crate::setup::options::apply_option_setting(&mut next_cfg, opt_id, &val_str)?;
        seen_options.push(opt_id.clone());
    }
    for (pref_id, raw_val) in &delta.preferences_set {
        let Some(key) = crate::setup::preferences::find_key(pref_id) else {
            return Err(format!("unknown preference '{pref_id}'"));
        };
        let val_str =
            scalar_to_str(raw_val).map_err(|e| format!("preferences_set.{pref_id}: {e}"))?;
        let validated = crate::setup::preferences::validate(key, &val_str)?;
        apply_dotted_patch(&mut next_cfg, &format!("preferences.{}", key.id), validated)?;
        answered_prefs.push(key.id.to_string());
    }
    if delta.ack_options {
        for opt in crate::setup::options::SCHEMA_OPTIONS {
            seen_options.push(opt.id.to_string());
        }
    }
    for (dotted, val) in &delta.patch {
        apply_dotted_patch(&mut next_cfg, dotted, val.clone())?;
    }

    crate::schema::stamp_config_schema_version(&mut next_cfg);
    let new_parsed = validate_candidate_config(&next_cfg)?;
    Ok((next_cfg, new_parsed, seen_options, answered_prefs))
}

pub(crate) fn persist_setup_tracking(
    state_dir: &FsPath,
    stamped_cfg: &Value,
    seen_options: &[String],
    answered_prefs: &[String],
) -> Result<(), String> {
    if !seen_options.is_empty() {
        let mut seen = crate::setup::options::load_seen_options(state_dir, stamped_cfg);
        for id in seen_options {
            let trimmed = id.trim();
            if !trimmed.is_empty() {
                seen.insert(trimmed.to_string());
            }
        }
        crate::setup::options::save_seen_options(state_dir, &seen)?;
    }
    if !answered_prefs.is_empty() {
        crate::setup::preferences::mark_answered(state_dir, answered_prefs)?;
    }
    Ok(())
}

fn flatten_value_leaves(prefix: &str, val: &Value, out: &mut BTreeMap<String, Value>) {
    match val {
        Value::Object(map) => {
            for (k, child) in map {
                let path = format!("{prefix}.{k}");
                flatten_value_leaves(&path, child, out);
            }
        }
        Value::Array(arr) if !arr.is_empty() && arr.iter().all(Value::is_object) => {
            for (idx, child) in arr.iter().enumerate() {
                let path = format!("{prefix}.{idx}");
                flatten_value_leaves(&path, child, out);
            }
        }
        _ => {
            out.insert(prefix.to_string(), val.clone());
        }
    }
}

pub(crate) fn flatten_config_leaves(cfg: &Value, out: &mut BTreeMap<String, Value>) {
    let Some(root) = cfg.as_object() else {
        return;
    };
    for (k, v) in root {
        if k == "schema_version" {
            continue;
        }
        if matches!(k.as_str(), "models" | "nodes" | "model_profiles") {
            if let Some(map) = v.as_object() {
                for (entry_name, entry_val) in map {
                    let base = format!("{k}.{entry_name}");
                    if entry_val.as_object().is_some_and(Map::is_empty) {
                        out.insert(base, json!({}));
                    } else {
                        flatten_value_leaves(&base, entry_val, out);
                    }
                }
                continue;
            }
        }
        flatten_value_leaves(k, v, out);
    }
}

pub(crate) fn compute_diff_and_locks(
    old_raw: &Value,
    new_raw: &Value,
    old_parsed: &Config,
    new_parsed: &Config,
    active_locks: &[ExecutionLock],
) -> (
    Vec<ConfigChange>,
    Value,
    Vec<LockScope>,
    Vec<ExecutionLock>,
    bool,
) {
    let mut old_clean = old_raw.clone();
    let mut new_clean = new_raw.clone();
    scrub_config_secrets(&mut old_clean);
    scrub_config_secrets(&mut new_clean);

    let mut old_leaves = BTreeMap::new();
    let mut new_leaves = BTreeMap::new();
    flatten_config_leaves(&old_clean, &mut old_leaves);
    flatten_config_leaves(&new_clean, &mut new_leaves);

    let all_paths: BTreeSet<&String> = old_leaves.keys().chain(new_leaves.keys()).collect();
    let mut changes = Vec::new();
    let mut scope_set: BTreeSet<LockScope> = BTreeSet::new();

    for path in all_paths {
        let before = old_leaves.get(path).cloned().unwrap_or(Value::Null);
        let after = new_leaves.get(path).cloned().unwrap_or(Value::Null);
        if before == after {
            continue;
        }
        let (tier, scopes) = classify_config_path(path);
        let locked_by: Vec<String> = matching_locks(&scopes, active_locks)
            .into_iter()
            .map(|l| l.reason.clone())
            .collect();
        for s in scopes {
            scope_set.insert(s);
        }
        changes.push(ConfigChange {
            path: path.clone(),
            before,
            after,
            tier,
            locked_by,
        });
    }

    let required_scopes: Vec<LockScope> = scope_set.into_iter().collect();
    let blocking_locks: Vec<ExecutionLock> = matching_locks(&required_scopes, active_locks)
        .into_iter()
        .cloned()
        .collect();
    let reload_diff = admin::diff_configs(old_parsed, new_parsed);
    let restart_needed = changes
        .iter()
        .any(|c| c.tier == MutabilityTier::RestartRequired)
        || reload_diff.get("restart_needed").and_then(Value::as_bool) == Some(true);

    (
        changes,
        reload_diff,
        required_scopes,
        blocking_locks,
        restart_needed,
    )
}
