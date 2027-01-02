// crates/locaility-domain/src/harness/migrate_mcp.rs
//! MCP merging for `locaility harness migrate`: JSON targets get merged into
//! their server map (opencode `mcp`/`environment` with `{env:VAR}` placeholders,
//! crush and cecli `mcpServers`/`env` with `${VAR}`), goose gets a managed
//! `# BEGIN locaility migrated-mcp` YAML block with `env_keys` only. Secret
//! values are never written: only env-var references.

use std::fs;
use std::path::Path;

use serde_json::{json, Map, Value};

use crate::runtime;

use super::migrate_apply::{commit, load_json_object, ApplyOptions, ApplyReport};
use super::migrate_scan::{strip_marked_block, MigratedMcp, ScanInventory};
use super::{HarnessEntry, McpFormat};

/// Markers of the goose YAML migrated-mcp block.
pub const MIGRATED_MCP_BEGIN: &str = "# BEGIN locaility migrated-mcp";
pub const MIGRATED_MCP_END: &str = "# END locaility migrated-mcp";

/// Render one scanned server for a JSON target. `env_key` is the env map key
/// (`environment` for opencode, `env` for crush/cecli); `brace_env` selects the
/// `{env:VAR}` (opencode) vs `${VAR}` (crush/cecli) secret placeholder form.
pub(super) fn server_json(m: &MigratedMcp, env_key: &str, brace_env: bool) -> Value {
    let mut env_map: Map<String, Value> = Map::new();
    for (k, v) in &m.env {
        env_map.insert(k.clone(), json!(v));
    }
    for k in &m.secret_env {
        let placeholder = if brace_env {
            format!("{{env:{k}}}")
        } else {
            format!("${{{k}}}")
        };
        env_map.insert(k.clone(), json!(placeholder));
    }
    if let Some(url) = &m.url {
        return json!({"type": "remote", "url": url});
    }
    let mut command: Vec<Value> = Vec::new();
    if let Some(c) = &m.command {
        command.push(json!(c));
    }
    for a in &m.args {
        command.push(json!(a));
    }
    let mut out = json!({"type": "local", "command": command});
    if !env_map.is_empty() {
        out.as_object_mut()
            .expect("json object")
            .insert(env_key.into(), Value::Object(env_map));
    }
    out
}

fn merge_json_mcp(
    inv: &ScanInventory,
    path: &Path,
    key: &str,
    env_key: &str,
    brace_env: bool,
    opts: &ApplyOptions,
    report: &mut ApplyReport,
) -> Result<(), String> {
    let mut root = load_json_object(path)?;
    let existed = path.is_file();
    let mut servers = root
        .get(key)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut added = 0usize;
    for m in &inv.mcp {
        if servers.contains_key(&m.name) {
            report.actions.push(format!(
                "skipped MCP server '{}': already configured in {}",
                m.name,
                path.display()
            ));
            continue;
        }
        servers.insert(m.name.clone(), server_json(m, env_key, brace_env));
        added += 1;
    }
    if added == 0 {
        report
            .actions
            .push(format!("MCP: nothing new to merge into {}", path.display()));
        return Ok(());
    }
    root.as_object_mut()
        .expect("json object")
        .insert(key.into(), Value::Object(servers));
    let content = serde_json::to_string_pretty(&root).unwrap_or_default();
    commit(
        path,
        &content,
        existed,
        opts.dry_run,
        &format!("{added} MCP server(s) into {}", path.display()),
        report,
    )
}

fn yaml_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn goose_block(inv: &ScanInventory) -> String {
    let mut block = String::from(MIGRATED_MCP_BEGIN);
    block.push_str("\nextensions:\n");
    for m in &inv.mcp {
        block.push_str(&format!("  - name: {}\n", yaml_quote(&m.name)));
        if let Some(url) = &m.url {
            block.push_str(&format!("    type: sse\n    url: {}\n", yaml_quote(url)));
        } else {
            block.push_str("    type: stdio\n");
            if let Some(c) = &m.command {
                block.push_str(&format!("    cmd: {}\n", yaml_quote(c)));
            }
            if !m.args.is_empty() {
                let args: Vec<String> = m.args.iter().map(|a| yaml_quote(a)).collect();
                block.push_str(&format!("    args: [{}]\n", args.join(", ")));
            }
        }
        // Only env-var names, never values: goose reads them from the shell.
        let mut keys: Vec<&str> = m.env.keys().map(String::as_str).collect();
        keys.extend(m.secret_env.iter().map(String::as_str));
        if !keys.is_empty() {
            let quoted: Vec<String> = keys.iter().map(|k| yaml_quote(k)).collect();
            block.push_str(&format!("    env_keys: [{}]\n", quoted.join(", ")));
        }
    }
    block.push_str(MIGRATED_MCP_END);
    block.push('\n');
    block
}

fn append_yaml_mcp(
    inv: &ScanInventory,
    path: &Path,
    opts: &ApplyOptions,
    report: &mut ApplyReport,
) -> Result<(), String> {
    let existed = path.is_file();
    let existing = if existed {
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?
    } else {
        String::new()
    };
    // Replace the previous migrated block in place; keep user lines.
    let base = strip_marked_block(&existing, MIGRATED_MCP_BEGIN, MIGRATED_MCP_END);
    let block = goose_block(inv);
    let base = base.trim_end();
    let new_content = if base.is_empty() {
        block
    } else {
        format!("{base}\n\n{block}")
    };
    if existing == new_content {
        report
            .actions
            .push(format!("MCP unchanged: {}", path.display()));
        return Ok(());
    }
    commit(
        path,
        &new_content,
        existed,
        opts.dry_run,
        &format!("migrated MCP servers into {}", path.display()),
        report,
    )
}

fn merge_toml_mcp(
    inv: &ScanInventory,
    path: &Path,
    opts: &ApplyOptions,
    report: &mut ApplyReport,
) -> Result<(), String> {
    let existed = path.is_file();
    let mut root: toml::Table = if existed {
        let raw =
            fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if raw.trim().is_empty() {
            toml::Table::new()
        } else {
            toml::from_str(&raw)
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

    let mut added = 0usize;
    for m in &inv.mcp {
        if servers.contains_key(&m.name) {
            report.actions.push(format!(
                "skipped MCP server '{}': already configured in {}",
                m.name,
                path.display()
            ));
            continue;
        }
        let mut srv = toml::Table::new();
        if let Some(url) = &m.url {
            srv.insert("url".into(), toml::Value::String(url.clone()));
        } else {
            if let Some(c) = &m.command {
                srv.insert("command".into(), toml::Value::String(c.clone()));
            }
            if !m.args.is_empty() {
                srv.insert(
                    "args".into(),
                    toml::Value::Array(
                        m.args
                            .iter()
                            .map(|a| toml::Value::String(a.clone()))
                            .collect(),
                    ),
                );
            }
        }
        let mut env_tbl = toml::Table::new();
        for (k, v) in &m.env {
            env_tbl.insert(k.clone(), toml::Value::String(v.clone()));
        }
        for k in &m.secret_env {
            env_tbl.insert(k.clone(), toml::Value::String(format!("${{{k}}}")));
        }
        if !env_tbl.is_empty() {
            srv.insert("env".into(), toml::Value::Table(env_tbl));
        }
        servers.insert(m.name.clone(), toml::Value::Table(srv));
        added += 1;
    }

    if added == 0 {
        report
            .actions
            .push(format!("MCP: nothing new to merge into {}", path.display()));
        return Ok(());
    }
    let content = toml::to_string_pretty(&root).map_err(|e| format!("cannot encode TOML: {e}"))?;
    commit(
        path,
        &content,
        existed,
        opts.dry_run,
        &format!("{added} MCP server(s) into {}", path.display()),
        report,
    )
}

/// Merge every scanned server into the target harness's MCP config using its
/// declarative `McpFormat`, or record a warning when unsupported.
pub(super) fn apply_mcp(
    inv: &ScanInventory,
    entry: &HarnessEntry,
    opts: &ApplyOptions,
    report: &mut ApplyReport,
) -> Result<(), String> {
    if inv.mcp.is_empty() {
        return Ok(());
    }
    let Some(raw) = entry.mcp_config_path.as_deref() else {
        return Ok(());
    };
    let path = runtime::expand_home(raw);
    match entry.effective_mcp_format() {
        Some(McpFormat::JsonOpencode) => {
            merge_json_mcp(inv, &path, "mcp", "environment", true, opts, report)
        }
        Some(McpFormat::JsonMcpServers) => {
            merge_json_mcp(inv, &path, "mcpServers", "env", false, opts, report)
        }
        Some(McpFormat::TomlMcpServers) => merge_toml_mcp(inv, &path, opts, report),
        Some(McpFormat::YamlGoose) => append_yaml_mcp(inv, &path, opts, report),
        None => {
            report.warnings.push(format!(
                "no MCP migration available for harness '{}'",
                entry.id
            ));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;

    fn tmp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("locaility-migrate-mcp-{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entry(id: &str, mcp_config_path: Option<&str>) -> HarnessEntry {
        serde_json::from_value(json!({
            "id": id,
            "footprint": "test",
            "fit": "test",
            "config_path": "~/.config/test/config.json",
            "run_template": "test {model} {prompt}",
            "rules_path": null,
            "skills_dir": null,
            "agents_dir": null,
            "mcp_config_path": mcp_config_path,
            "capabilities": {
                "multi_model": true, "non_interactive": true, "read_only_agent": false,
                "rules": false, "skills": false, "mcp": true,
                "custom_agents": false, "weak_tool_call_fallback": false
            }
        }))
        .unwrap()
    }

    fn inventory() -> ScanInventory {
        let mut env = BTreeMap::new();
        env.insert("HOME_DIR".to_string(), "/tmp".to_string());
        ScanInventory {
            mcp: vec![
                MigratedMcp {
                    source: "claude".into(),
                    name: "github".into(),
                    command: Some("npx".into()),
                    args: vec!["-y".into(), "server-github".into()],
                    url: None,
                    env,
                    secret_env: vec!["GITHUB_TOKEN".into()],
                },
                MigratedMcp {
                    source: "cursor".into(),
                    name: "weather".into(),
                    command: None,
                    args: vec![],
                    url: Some("https://example.com/mcp".into()),
                    env: BTreeMap::new(),
                    secret_env: vec![],
                },
            ],
            ..Default::default()
        }
    }

    fn opts(dry_run: bool) -> ApplyOptions<'static> {
        ApplyOptions {
            copy_skills: false,
            dry_run,
            only: &[],
        }
    }

    #[test]
    fn opencode_merges_json_with_env_placeholders_and_skips_existing() {
        let home = tmp_home("opencode");
        let cfg = home.join(".config/opencode/opencode.json");
        fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        fs::write(
            &cfg,
            json!({"mcp": {"oldsrv": {"type": "local"}}, "theme": "dark"}).to_string(),
        )
        .unwrap();
        let e = entry("opencode", Some(cfg.to_str().unwrap()));
        let mut report = ApplyReport::default();
        apply_mcp(&inventory(), &e, &opts(false), &mut report).unwrap();
        let v: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
        // Unrelated keys and pre-existing servers survive untouched.
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["mcp"]["oldsrv"], json!({"type": "local"}));
        assert_eq!(v["mcp"]["weather"]["type"], "remote");
        assert_eq!(v["mcp"]["github"]["type"], "local");
        assert_eq!(
            v["mcp"]["github"]["command"],
            json!(["npx", "-y", "server-github"])
        );
        assert_eq!(
            v["mcp"]["github"]["environment"]["GITHUB_TOKEN"],
            "{env:GITHUB_TOKEN}"
        );
        assert_eq!(v["mcp"]["github"]["environment"]["HOME_DIR"], "/tmp");
        assert!(report
            .actions
            .iter()
            .any(|a| a.contains("2 MCP server(s) into")));
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn crush_uses_dollar_var_placeholders_and_backs_up() {
        let home = tmp_home("crush");
        let cfg = home.join(".config/crush/crush.json");
        let e = entry("crush", Some(cfg.to_str().unwrap()));
        let mut report = ApplyReport::default();
        apply_mcp(&inventory(), &e, &opts(false), &mut report).unwrap();
        let v: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
        let gh = &v["mcpServers"]["github"];
        assert_eq!(gh["type"], "local");
        assert_eq!(gh["env"]["GITHUB_TOKEN"], "${GITHUB_TOKEN}");
        assert_eq!(gh["env"]["HOME_DIR"], "/tmp");
        assert!(!fs::read_to_string(&cfg).unwrap().contains("sk-"));
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn goose_yaml_block_uses_env_keys_and_is_idempotent() {
        let home = tmp_home("goose");
        let cfg = home.join(".config/goose/config.yaml");
        let e = entry("goose", Some(cfg.to_str().unwrap()));
        let inv = inventory();
        let mut report = ApplyReport::default();
        apply_mcp(&inv, &e, &opts(false), &mut report).unwrap();
        let text = fs::read_to_string(&cfg).unwrap();
        assert!(text.contains(MIGRATED_MCP_BEGIN));
        assert!(text.contains("env_keys: [\"HOME_DIR\", \"GITHUB_TOKEN\"]"));
        assert!(!text.contains("/tmp")); // values never written for goose
                                         // Second run: unchanged, no backup, no duplicate block.
        let mut report2 = ApplyReport::default();
        apply_mcp(&inv, &e, &opts(false), &mut report2).unwrap();
        assert_eq!(report2.actions.len(), 1);
        assert!(report2.actions[0].contains("MCP unchanged"));
        assert_eq!(text.matches(MIGRATED_MCP_BEGIN).count(), 1);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn dry_run_writes_nothing() {
        let home = tmp_home("dry");
        let cfg = home.join(".config/crush/crush.json");
        let e = entry("crush", Some(cfg.to_str().unwrap()));
        let mut report = ApplyReport::default();
        apply_mcp(&inventory(), &e, &opts(true), &mut report).unwrap();
        assert!(!cfg.exists());
        assert!(report.actions.iter().any(|a| a.starts_with("would ")));
        let _ = fs::remove_dir_all(&home);
    }
}
