// crates/locaility-domain/src/harness/docs.rs
//! Per-harness config document builders. Each builder reads the existing file
//! (when present), merges in the locaility block, and reports the action taken
//! ("create", "update", "unchanged") plus the new file content. Actual writes
//! and backups happen in wire.rs, so dry runs never touch disk here.

use std::fs;
use std::path::Path;

use serde_json::{json, Map, Value};

const BEGIN_MARK: &str = "# BEGIN locaility harness";
const END_MARK: &str = "# END locaility harness";

fn model_map(models: &[(String, usize)]) -> Map<String, Value> {
    let mut map = Map::new();
    for (name, ctx) in models {
        map.insert(name.clone(), json!({"name": name, "context": ctx}));
    }
    map
}

fn load_json_object(path: &Path) -> Result<Value, String> {
    if !path.is_file() {
        return Ok(json!({}));
    }
    let text =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| {
        format!(
            "cannot parse {} as JSON: {e} (fix or remove it, then re-run)",
            path.display()
        )
    })?;
    if !v.is_object() {
        return Err(format!("{} is not a JSON object", path.display()));
    }
    Ok(v)
}

fn action_for(existed: bool, changed: bool) -> String {
    if !existed {
        "create".to_string()
    } else if changed {
        "update".to_string()
    } else {
        "unchanged".to_string()
    }
}

/// opencode: merge `provider.locaility` into the existing config, preserving
/// every other key (`mcp`, `$schema`, other providers, options).
pub(super) fn opencode_doc(
    agent_id: &str,
    path: &Path,
    gw_base: &str,
    models: &[(String, usize)],
) -> Result<(String, Option<String>), String> {
    let mut root = load_json_object(path)?;
    let existed = path.is_file();
    let mut provider = root
        .get("provider")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let block = json!({
        "npm": "@ai-sdk/openai-compatible",
        "name": "LocAIlity",
        "options": {
            "baseURL": gw_base,
            "apiKey": "locaility",
            // Tag every request from the harness as the calling agent (issue #19).
            "headers": {"X-LOCAILITY-Agent": agent_id},
        },
        "models": Value::Object(model_map(models)),
    });
    let changed = provider.get("locaility") != Some(&block);
    provider.insert("locaility".into(), block);
    root.as_object_mut()
        .unwrap()
        .insert("provider".into(), Value::Object(provider));
    Ok((
        action_for(existed, changed),
        Some(serde_json::to_string_pretty(&root).unwrap_or_default()),
    ))
}

/// goose: dedicated custom provider file with the OpenAI engine pointed at the
/// gateway chat completions endpoint.
pub(super) fn goose_doc(
    path: &Path,
    gw_base: &str,
    models: &[(String, usize)],
) -> Result<(String, Option<String>), String> {
    let existed = path.is_file();
    let doc = json!({
        "name": "locaility",
        "engine": "openai",
        "base_url": format!("{gw_base}/chat/completions"),
        "api_key_env": "LOCAILITY_API_KEY",
        "models": models
            .iter()
            .map(|(n, c)| json!({"name": n, "context_limit": c}))
            .collect::<Vec<Value>>(),
    });
    let changed = existed
        && fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .is_none_or(|v| v != doc);
    Ok((
        action_for(existed, changed),
        Some(serde_json::to_string_pretty(&doc).unwrap_or_default()),
    ))
}

/// crush: merge `providers.locaility` into the existing config, preserving
/// every other key.
pub(super) fn crush_doc(
    path: &Path,
    gw_base: &str,
    models: &[(String, usize)],
) -> Result<(String, Option<String>), String> {
    let mut root = load_json_object(path)?;
    let existed = path.is_file();
    let mut providers = root
        .get("providers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let block = json!({
        "type": "openai-compat",
        "base_url": gw_base,
        "models": models
            .iter()
            .map(|(n, c)| json!({"name": n, "context": c}))
            .collect::<Vec<Value>>(),
    });
    let changed = providers.get("locaility") != Some(&block);
    providers.insert("locaility".into(), block);
    root.as_object_mut()
        .unwrap()
        .insert("providers".into(), Value::Object(providers));
    Ok((
        action_for(existed, changed),
        Some(serde_json::to_string_pretty(&root).unwrap_or_default()),
    ))
}

/// cecli/aider: replace the marked block in the YAML config idempotently,
/// preserving every user line outside the markers.
pub(super) fn yaml_doc(
    path: &Path,
    gw_base: &str,
    models: &[(String, usize)],
) -> Result<(String, Option<String>), String> {
    let existed = path.is_file();
    let first_model = models
        .first()
        .map_or_else(|| "auto".to_string(), |(n, _)| n.clone());
    let block = format!(
        "{BEGIN_MARK}\nopenai-api-base: {gw_base}\nopenai-api-key: locaility\nmodel: {first_model}\n{END_MARK}\n"
    );
    let Some(existing) = (if existed {
        Some(fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?)
    } else {
        None
    }) else {
        return Ok(("create".to_string(), Some(block)));
    };
    let new_text = match (existing.find(BEGIN_MARK), existing.find(END_MARK)) {
        (Some(s), Some(e)) if s < e => {
            // Keep everything after the END marker's line.
            let after = e + END_MARK.len();
            let end = existing[after..]
                .find('\n')
                .map_or(existing.len(), |i| after + i + 1);
            let mut out = String::with_capacity(existing.len() + block.len());
            out.push_str(&existing[..s]);
            out.push_str(&block);
            out.push_str(&existing[end..]);
            out
        }
        (Some(_), Some(_)) => {
            return Err(format!(
                "corrupt locaility block markers in {}",
                path.display()
            ))
        }
        _ => {
            let mut out = existing.clone();
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&block);
            out
        }
    };
    let action = if !existed {
        "create"
    } else if new_text == existing {
        "unchanged"
    } else {
        "update"
    };
    Ok((action.to_string(), Some(new_text)))
}
