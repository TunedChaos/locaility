// gateway/src/harness/bridges.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Companion MCP & CLI Tool-Bridge catalog, consent-gated backup-first MCP
//! wiring/removal across JSON/TOML/YAML harness configs, and dismissal storage.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::clock;
use crate::kit;
use crate::runtime;

use super::bridges_detect::bridge_server_key;
use super::{HarnessEntry, McpFormat};

pub const DISMISSED_BRIDGES_FILE: &str = "dismissed_bridges.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeExecutionMode {
    WiredMcp,
    HeadlessBatchCli,
    GuiComputerUse,
    OfflineAuthoring,
}

impl BridgeExecutionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WiredMcp => "wired_mcp",
            Self::HeadlessBatchCli => "headless_batch_cli",
            Self::GuiComputerUse => "gui_computer_use",
            Self::OfflineAuthoring => "offline_authoring",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeEntry {
    pub id: String,
    pub name: String,
    pub domain: String,
    #[serde(default)]
    pub facets: Vec<String>,
    #[serde(default)]
    pub host_binaries: Vec<String>,
    #[serde(default)]
    pub search_roots_unix: Vec<String>,
    #[serde(default)]
    pub search_roots_macos: Vec<String>,
    #[serde(default)]
    pub search_roots_windows: Vec<String>,
    #[serde(default)]
    pub batch_cli_hint: Option<String>,
    #[serde(default)]
    pub mcp_server_name: Option<String>,
    #[serde(default)]
    pub mcp_command: Option<String>,
    #[serde(default)]
    pub mcp_args: Vec<String>,
    #[serde(default)]
    pub mcp_url: Option<String>,
    #[serde(default)]
    pub mcp_env: BTreeMap<String, String>,
    #[serde(default)]
    pub prereqs: Vec<String>,
    #[serde(default)]
    pub install_cmd: Option<String>,
    #[serde(default)]
    pub commercial_addon_notice: bool,
    #[serde(default)]
    pub addon_setup_note: Option<String>,
    #[serde(default)]
    pub prefers_vlm_critic: bool,
}

#[derive(Deserialize)]
struct BridgesCatalogFile {
    #[serde(default)]
    bridges: Vec<BridgeEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedBridge {
    pub id: String,
    pub name: String,
    pub domain: String,
    pub facets: Vec<String>,
    pub host_installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_binary: Option<PathBuf>,
    pub mcp_wired_harnesses: Vec<String>,
    pub mode: BridgeExecutionMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch_cli_hint: Option<String>,
    pub commercial_addon_notice: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub addon_setup_note: Option<String>,
    pub prefers_vlm_critic: bool,
    pub dismissed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeWireOutcome {
    pub bridge_id: String,
    pub harness_id: String,
    pub path: PathBuf,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup: Option<PathBuf>,
}

pub fn load_bridges(state_dir: &Path) -> Result<Vec<BridgeEntry>, String> {
    let raw = kit::read_kit_text(
        state_dir,
        "rules/mcp_bridges.json",
        kit::EMBEDDED_MCP_BRIDGES_JSON,
    );
    let mut catalog: BridgesCatalogFile =
        serde_json::from_str(&raw).map_err(|e| format!("bad mcp_bridges.json: {e}"))?;

    let dropin_dir = state_dir.join("mcp_bridges.d");
    if dropin_dir.is_dir() {
        if let Ok(rd) = fs::read_dir(&dropin_dir) {
            let mut files: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|s| s.to_str())
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
                })
                .collect();
            files.sort();
            for f in files {
                let Ok(txt) = fs::read_to_string(&f) else {
                    continue;
                };
                let Ok(overlay) = serde_json::from_str::<BridgesCatalogFile>(&txt) else {
                    continue;
                };
                for b in overlay.bridges {
                    if let Some(pos) = catalog.bridges.iter().position(|x| x.id == b.id) {
                        catalog.bridges[pos] = b;
                    } else {
                        catalog.bridges.push(b);
                    }
                }
            }
        }
    }
    Ok(catalog.bridges)
}

fn commit_bridge_file(
    bridge_id: &str,
    harness_id: &str,
    path: &Path,
    content: &str,
    existed: bool,
    dry_run: bool,
    verb: &str,
) -> Result<BridgeWireOutcome, String> {
    if dry_run {
        return Ok(BridgeWireOutcome {
            bridge_id: bridge_id.to_string(),
            harness_id: harness_id.to_string(),
            path: path.to_path_buf(),
            action: format!("would {verb}"),
            backup: None,
        });
    }
    let backup = if existed {
        Some(kit::backup_file(path, None, &clock::utc_compact_stamp())?)
    } else {
        None
    };
    kit::atomic_write(path, content.as_bytes(), None)?;
    Ok(BridgeWireOutcome {
        bridge_id: bridge_id.to_string(),
        harness_id: harness_id.to_string(),
        path: path.to_path_buf(),
        action: verb.to_string(),
        backup,
    })
}

fn build_json_server_entry(bridge: &BridgeEntry, opencode_style: bool) -> Value {
    if let Some(ref url) = bridge.mcp_url {
        return if opencode_style {
            json!({"type": "remote", "url": url})
        } else {
            json!({"url": url})
        };
    }
    let cmd = bridge.mcp_command.clone().unwrap_or_default();
    if opencode_style {
        let mut arr = vec![json!(cmd)];
        for a in &bridge.mcp_args {
            arr.push(json!(a));
        }
        let mut obj = json!({"type": "local", "command": arr});
        if !bridge.mcp_env.is_empty() {
            obj["environment"] = serde_json::to_value(&bridge.mcp_env).unwrap_or_else(|_| json!({}));
        }
        obj
    } else {
        let mut obj = json!({
            "command": cmd,
            "args": bridge.mcp_args,
        });
        if !bridge.mcp_env.is_empty() {
            obj["env"] = serde_json::to_value(&bridge.mcp_env).unwrap_or_else(|_| json!({}));
        }
        obj
    }
}

fn remove_goose_yaml_extension(existing: &str, bridge_id: &str, srv_key: &str) -> (String, bool) {
    let begin = format!("# BEGIN locaility-bridge {bridge_id}");
    let end = format!("# END locaility-bridge {bridge_id}");
    let stripped = super::migrate_scan::strip_marked_block(existing, &begin, &end);
    let mut changed = stripped != existing;

    let lines: Vec<&str> = stripped.lines().collect();
    let mut out: Vec<&str> = Vec::with_capacity(lines.len());
    let mut in_ext = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        let indent = line.len() - line.trim_start().len();
        if indent == 0 && !trimmed.is_empty() && !trimmed.starts_with('#') {
            in_ext = trimmed == "extensions:";
            out.push(line);
            i += 1;
            continue;
        }
        if in_ext && indent == 2 {
            let matches_map_key = trimmed == format!("{srv_key}:")
                || trimmed == format!("{bridge_id}:")
                || trimmed == format!("\"{srv_key}\":");
            let matches_seq_name = trimmed == format!("- name: \"{srv_key}\"")
                || trimmed == format!("- name: {srv_key}")
                || trimmed == format!("- name: \"{bridge_id}\"");
            if matches_map_key || matches_seq_name {
                changed = true;
                i += 1;
                while i < lines.len() {
                    let nl = lines[i];
                    let nt = nl.trim();
                    let ni = nl.len() - nl.trim_start().len();
                    if !nt.is_empty() && ni <= 2 {
                        break;
                    }
                    i += 1;
                }
                continue;
            }
        }
        out.push(line);
        i += 1;
    }
    let mut res = out.join("\n");
    if !res.trim().is_empty() {
        res.push('\n');
    }
    (res, changed)
}

fn upsert_goose_yaml_extension(
    existing: &str,
    bridge_id: &str,
    srv_key: &str,
    cmd: &str,
    args_yaml: &str,
) -> String {
    let (cleaned, _) = remove_goose_yaml_extension(existing, bridge_id, srv_key);
    let lines: Vec<&str> = cleaned.lines().collect();
    let Some(ext_idx) = lines.iter().position(|l| l.trim() == "extensions:" && !l.starts_with(' '))
    else {
        let entry = format!(
            "extensions:\n  {srv_key}:\n    name: \"{srv_key}\"\n    enabled: true\n    type: stdio\n    cmd: \"{cmd}\"\n    args: [{args_yaml}]\n"
        );
        let base = cleaned.trim_end();
        return if base.is_empty() {
            entry
        } else {
            format!("{base}\n\n{entry}")
        };
    };

    let mut end_idx = ext_idx + 1;
    let mut is_seq = false;
    while end_idx < lines.len() {
        let l = lines[end_idx];
        let t = l.trim();
        let ind = l.len() - l.trim_start().len();
        if !t.is_empty() && !t.starts_with('#') {
            if ind == 0 {
                break;
            }
            if ind == 2 && t.starts_with("- ") {
                is_seq = true;
            }
        }
        end_idx += 1;
    }

    let item_lines: Vec<String> = if is_seq {
        vec![
            format!("  - name: \"{srv_key}\""),
            "    enabled: true".to_string(),
            "    type: stdio".to_string(),
            format!("    cmd: \"{cmd}\""),
            format!("    args: [{args_yaml}]"),
        ]
    } else {
        vec![
            format!("  {srv_key}:"),
            format!("    name: \"{srv_key}\""),
            "    enabled: true".to_string(),
            "    type: stdio".to_string(),
            format!("    cmd: \"{cmd}\""),
            format!("    args: [{args_yaml}]"),
        ]
    };

    let mut out: Vec<String> = Vec::with_capacity(lines.len() + item_lines.len());
    for l in &lines[..end_idx] {
        out.push((*l).to_string());
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    out.extend(item_lines);
    for l in &lines[end_idx..] {
        out.push((*l).to_string());
    }
    format!("{}\n", out.join("\n").trim_end())
}

/// Wire a Companion MCP Bridge into a target harness's MCP config file, creating
/// a `.locaility-bak-<stamp>` backup first and preserving all user MCP servers.
pub fn wire_bridge_into_harness(
    bridge: &BridgeEntry,
    harness: &HarnessEntry,
    allow_commercial_addon: bool,
    dry_run: bool,
) -> Result<BridgeWireOutcome, String> {
    if bridge.commercial_addon_notice && !allow_commercial_addon {
        return Err(format!(
            "commercial DCC safety notice: '{}' requires explicit user consent (--allow-commercial-addon) acknowledging manual host listener setup ({})",
            bridge.id,
            bridge
                .addon_setup_note
                .as_deref()
                .unwrap_or("LocAIlity never injects plugins into commercial DCC directories")
        ));
    }
    if bridge.mcp_command.is_none() && bridge.mcp_url.is_none() {
        return Err(format!(
            "bridge '{}' is a headless batch CLI bridge and has no MCP server to wire",
            bridge.id
        ));
    }
    let raw_cfg = harness.mcp_config_path.as_deref().ok_or_else(|| {
        format!(
            "harness '{}' has no mcp_config_path configured",
            harness.id
        )
    })?;
    let fmt = harness.effective_mcp_format().ok_or_else(|| {
        format!(
            "harness '{}' does not declare a supported MCP config format",
            harness.id
        )
    })?;
    let path = runtime::expand_home(raw_cfg);
    let existed = path.is_file();
    let srv_key = bridge_server_key(bridge);

    match fmt {
        McpFormat::JsonOpencode | McpFormat::JsonMcpServers => {
            let opencode_style = fmt == McpFormat::JsonOpencode;
            let top_key = if opencode_style { "mcp" } else { "mcpServers" };
            let mut root: Value = if existed {
                let txt = fs::read_to_string(&path)
                    .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                serde_json::from_str(&txt)
                    .map_err(|e| format!("cannot parse {} as JSON: {e}", path.display()))?
            } else {
                json!({})
            };
            let obj = root
                .as_object_mut()
                .ok_or_else(|| format!("{} is not a JSON object", path.display()))?;
            let mut servers = obj
                .get(top_key)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_else(Map::new);
            let mut new_entry = build_json_server_entry(bridge, opencode_style);
            let env_field = if opencode_style { "environment" } else { "env" };
            if let Some(prev_env) = servers
                .get(srv_key)
                .and_then(|v| v.get(env_field))
                .and_then(Value::as_object)
            {
                let mut merged_env = prev_env.clone();
                if let Some(bridge_env) = new_entry.get(env_field).and_then(Value::as_object) {
                    for (k, v) in bridge_env {
                        merged_env.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                }
                if !merged_env.is_empty() {
                    new_entry[env_field] = Value::Object(merged_env);
                }
            }
            if servers.get(srv_key) == Some(&new_entry) {
                return Ok(BridgeWireOutcome {
                    bridge_id: bridge.id.clone(),
                    harness_id: harness.id.clone(),
                    path,
                    action: "unchanged".to_string(),
                    backup: None,
                });
            }
            servers.insert(srv_key.to_string(), new_entry);
            obj.insert(top_key.to_string(), Value::Object(servers));
            let content = serde_json::to_string_pretty(&root).unwrap_or_default() + "\n";
            commit_bridge_file(
                &bridge.id,
                &harness.id,
                &path,
                &content,
                existed,
                dry_run,
                "wired",
            )
        }
        McpFormat::TomlMcpServers => {
            let mut root: toml::Table = if existed {
                let txt = fs::read_to_string(&path)
                    .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                if txt.trim().is_empty() {
                    toml::Table::new()
                } else {
                    toml::from_str(&txt)
                        .map_err(|e| format!("cannot parse {} as TOML: {e}", path.display()))?
                }
            } else {
                toml::Table::new()
            };
            let servers = root
                .entry("mcp_servers")
                .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                .as_table_mut()
                .ok_or_else(|| format!("{}: mcp_servers is not a TOML table", path.display()))?;
            let mut srv = toml::Table::new();
            if let Some(ref url) = bridge.mcp_url {
                srv.insert("url".into(), toml::Value::String(url.clone()));
            } else if let Some(ref cmd) = bridge.mcp_command {
                srv.insert("command".into(), toml::Value::String(cmd.clone()));
                if !bridge.mcp_args.is_empty() {
                    srv.insert(
                        "args".into(),
                        toml::Value::Array(
                            bridge
                                .mcp_args
                                .iter()
                                .map(|a| toml::Value::String(a.clone()))
                                .collect(),
                        ),
                    );
                }
            }
            let mut env_tbl = servers
                .get(srv_key)
                .and_then(toml::Value::as_table)
                .and_then(|t| t.get("env"))
                .and_then(toml::Value::as_table)
                .cloned()
                .unwrap_or_default();
            for (k, v) in &bridge.mcp_env {
                env_tbl
                    .entry(k.clone())
                    .or_insert_with(|| toml::Value::String(v.clone()));
            }
            if !env_tbl.is_empty() {
                srv.insert("env".into(), toml::Value::Table(env_tbl));
            }
            let new_toml_val = toml::Value::Table(srv);
            if servers.get(srv_key) == Some(&new_toml_val) {
                return Ok(BridgeWireOutcome {
                    bridge_id: bridge.id.clone(),
                    harness_id: harness.id.clone(),
                    path,
                    action: "unchanged".to_string(),
                    backup: None,
                });
            }
            servers.insert(srv_key.to_string(), new_toml_val);
            let content =
                toml::to_string_pretty(&root).map_err(|e| format!("cannot encode TOML: {e}"))?;
            commit_bridge_file(
                &bridge.id,
                &harness.id,
                &path,
                &content,
                existed,
                dry_run,
                "wired",
            )
        }
        McpFormat::YamlGoose => {
            let existing = if existed {
                fs::read_to_string(&path)
                    .map_err(|e| format!("cannot read {}: {e}", path.display()))?
            } else {
                String::new()
            };
            let cmd = bridge.mcp_command.as_deref().unwrap_or("");
            let args_yaml = bridge
                .mcp_args
                .iter()
                .map(|a| format!("\"{}\"", a.replace('"', "\\\"")))
                .collect::<Vec<_>>()
                .join(", ");
            let content =
                upsert_goose_yaml_extension(&existing, &bridge.id, srv_key, cmd, &args_yaml);
            if existed && content == existing {
                return Ok(BridgeWireOutcome {
                    bridge_id: bridge.id.clone(),
                    harness_id: harness.id.clone(),
                    path,
                    action: "unchanged".to_string(),
                    backup: None,
                });
            }
            commit_bridge_file(
                &bridge.id,
                &harness.id,
                &path,
                &content,
                existed,
                dry_run,
                "wired",
            )
        }
    }
}

/// Remove a Companion MCP Bridge from a target harness's MCP config file, creating
/// a `.locaility-bak-<stamp>` backup first and preserving all unrelated settings.
pub fn remove_bridge_from_harness(
    bridge: &BridgeEntry,
    harness: &HarnessEntry,
    dry_run: bool,
) -> Result<BridgeWireOutcome, String> {
    let raw_cfg = harness.mcp_config_path.as_deref().ok_or_else(|| {
        format!(
            "harness '{}' has no mcp_config_path configured",
            harness.id
        )
    })?;
    let fmt = harness.effective_mcp_format().ok_or_else(|| {
        format!(
            "harness '{}' does not declare a supported MCP config format",
            harness.id
        )
    })?;
    let path = runtime::expand_home(raw_cfg);
    if !path.is_file() {
        return Ok(BridgeWireOutcome {
            bridge_id: bridge.id.clone(),
            harness_id: harness.id.clone(),
            path,
            action: "not_present".to_string(),
            backup: None,
        });
    }
    let srv_key = bridge_server_key(bridge);
    match fmt {
        McpFormat::JsonOpencode | McpFormat::JsonMcpServers => {
            let top_key = if fmt == McpFormat::JsonOpencode {
                "mcp"
            } else {
                "mcpServers"
            };
            let txt = fs::read_to_string(&path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let mut root: Value = serde_json::from_str(&txt)
                .map_err(|e| format!("cannot parse {} as JSON: {e}", path.display()))?;
            let removed = root
                .get_mut(top_key)
                .and_then(Value::as_object_mut)
                .map(|m| m.remove(srv_key).is_some() | m.remove(&bridge.id).is_some())
                .unwrap_or(false);
            if !removed {
                return Ok(BridgeWireOutcome {
                    bridge_id: bridge.id.clone(),
                    harness_id: harness.id.clone(),
                    path,
                    action: "not_present".to_string(),
                    backup: None,
                });
            }
            let content = serde_json::to_string_pretty(&root).unwrap_or_default() + "\n";
            commit_bridge_file(
                &bridge.id,
                &harness.id,
                &path,
                &content,
                true,
                dry_run,
                "removed",
            )
        }
        McpFormat::TomlMcpServers => {
            let txt = fs::read_to_string(&path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let mut root: toml::Table = toml::from_str(&txt)
                .map_err(|e| format!("cannot parse {} as TOML: {e}", path.display()))?;
            let removed = root
                .get_mut("mcp_servers")
                .and_then(toml::Value::as_table_mut)
                .map(|m| m.remove(srv_key).is_some() | m.remove(&bridge.id).is_some())
                .unwrap_or(false);
            if !removed {
                return Ok(BridgeWireOutcome {
                    bridge_id: bridge.id.clone(),
                    harness_id: harness.id.clone(),
                    path,
                    action: "not_present".to_string(),
                    backup: None,
                });
            }
            let content =
                toml::to_string_pretty(&root).map_err(|e| format!("cannot encode TOML: {e}"))?;
            commit_bridge_file(
                &bridge.id,
                &harness.id,
                &path,
                &content,
                true,
                dry_run,
                "removed",
            )
        }
        McpFormat::YamlGoose => {
            let existing = fs::read_to_string(&path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let (content, removed) = remove_goose_yaml_extension(&existing, &bridge.id, srv_key);
            if !removed {
                return Ok(BridgeWireOutcome {
                    bridge_id: bridge.id.clone(),
                    harness_id: harness.id.clone(),
                    path,
                    action: "not_present".to_string(),
                    backup: None,
                });
            }
            commit_bridge_file(
                &bridge.id,
                &harness.id,
                &path,
                &content,
                true,
                dry_run,
                "removed",
            )
        }
    }
}

pub fn load_dismissed_bridges(state_dir: &Path) -> Vec<String> {
    let path = state_dir.join(DISMISSED_BRIDGES_FILE);
    let Ok(txt) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&txt).unwrap_or_default()
}

pub fn dismiss_bridge_recommendation(
    state_dir: &Path,
    bridge_id: Option<&str>,
    reset: bool,
) -> Result<Vec<String>, String> {
    let path = state_dir.join(DISMISSED_BRIDGES_FILE);
    let mut list = if reset {
        Vec::new()
    } else {
        let mut cur = load_dismissed_bridges(state_dir);
        let id = bridge_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "provide a bridge ID to dismiss or pass reset=true".to_string())?;
        if !cur.iter().any(|x| x.eq_ignore_ascii_case(id)) {
            cur.push(id.to_string());
        }
        cur
    };
    list.sort();
    kit::atomic_write(
        &path,
        serde_json::to_string_pretty(&list)
            .unwrap_or_else(|_| "[]".to_string())
            .as_bytes(),
        None,
    )?;
    Ok(list)
}
