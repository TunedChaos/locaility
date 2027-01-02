// crates/locaility-server/src/node/node_cli/ssh.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! OpenSSH transport for remote worker provisioning, token rotation, and updates.
//!
//! Security invariants:
//! - SSH targets are allowlist-validated and never start with `-` (option injection).
//! - Host-key verification is `yes` in batch/AI/MCP mode and `accept-new` in
//!   interactive human CLI mode, never `no`.
//! - Every remote invocation explicitly runs `sh -c <fixed_script>` so non-POSIX
//!   login shells (such as `fish`) work identically and stdin carries ONLY pure
//!   data (either secrets or verified binary bytes, never mixed with script code).
//! - Secrets never appear in command-line `argv`, logs, or return payloads.

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

use crate::cli_self_update::{current_target_triple, target_triple_for};
use crate::kit;
use crate::node_staging::sha256_file;

pub fn validate_ssh_target(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("ssh target must not be empty".to_string());
    }
    if s.len() > 128 {
        return Err("ssh target exceeds 128 characters".to_string());
    }
    if s.starts_with('-') {
        return Err("ssh target must not start with '-' (option injection)".to_string());
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'@' | b'%' | b'-'))
    {
        return Err("ssh target contains characters outside [A-Za-z0-9._:@%-]".to_string());
    }
    if let Some((user, host)) = s.split_once('@') {
        if user.is_empty() || host.is_empty() || user.starts_with('-') || host.starts_with('-') {
            return Err(
                "ssh target user and host parts must be non-empty and not start with '-'"
                    .to_string(),
            );
        }
    }
    Ok(s.to_string())
}

/// Extract the host part of `[user@]host` (stripping optional IPv6 brackets).
pub fn host_from_ssh_target(target: &str) -> &str {
    let host = target.split_once('@').map_or(target, |(_, h)| h);
    host.trim_matches(|c| c == '[' || c == ']')
}

fn ssh_bin() -> String {
    std::env::var("LOCAILITY_SSH_BIN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "ssh".to_string())
}

#[derive(Debug, Clone)]
pub struct SshOpts {
    pub target: String,
    pub port: Option<u16>,
    pub batch_mode: bool,
}

/// Frame a POSIX `sh -c` script into a single OpenSSH remote command string
/// that decodes identically across POSIX login shells (`sh`, `bash`, `zsh`,
/// `dash`) and `fish`. Because `fish` processes `\'` and `\\` inside single
/// quotes whereas POSIX `sh` treats single quotes as strictly literal, both
/// `'` (`'\''`) and `\` (`'\\'`) are emitted outside single-quoted spans.
pub fn quote_sh_c_for_any_shell(sh_c_script: &str) -> String {
    let mut out = String::with_capacity(sh_c_script.len() + 16);
    out.push_str("sh -c '");
    for ch in sh_c_script.chars() {
        match ch {
            '\'' => out.push_str("'\\''"),
            '\\' => out.push_str("'\\\\'"),
            _ => out.push(ch),
        }
    }
    out.push('\'');
    out
}

impl SshOpts {
    fn command_for_sh_c(&self, sh_c_script: &str) -> Command {
        let mut cmd = Command::new(ssh_bin());
        let strict = if self.batch_mode { "yes" } else { "accept-new" };
        cmd.arg("-o").arg(format!("StrictHostKeyChecking={strict}"));
        if self.batch_mode {
            cmd.arg("-o")
                .arg("BatchMode=yes")
                .arg("-o")
                .arg("ConnectTimeout=10");
        }
        if let Some(port) = self.port {
            cmd.arg("-p").arg(port.to_string());
        }
        cmd.arg("--")
            .arg(&self.target)
            .arg(quote_sh_c_for_any_shell(sh_c_script));
        cmd
    }
}

/// Run a secret-free POSIX `sh -c` command on the remote host with optional
/// pure data bytes piped to `stdin`.
pub fn run_remote_cmd(
    opts: &SshOpts,
    sh_c_script: &str,
    stdin_data: &[u8],
) -> Result<String, String> {
    let mut child = opts
        .command_for_sh_c(sh_c_script)
        .stdin(if stdin_data.is_empty() {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn ssh for {}: {e}", opts.target))?;
    if !stdin_data.is_empty() {
        let mut stdin = child.stdin.take().ok_or("cannot open ssh stdin")?;
        stdin
            .write_all(stdin_data)
            .map_err(|e| format!("failed writing to ssh stdin: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("ssh wait failed: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "remote command failed on {} (exit {}): {}",
            opts.target,
            out.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub struct RemoteProvisionReq {
    pub ssh: SshOpts,
    pub node_id: String,
    pub token: String,
    pub coordinator_uuid: Option<String>,
    pub node_port: u16,
    pub advertise_host: String,
    pub service_scope: String,
    pub allow_downloads: bool,
    pub layout: Option<String>,
    pub from_source: bool,
}

pub struct RemoteProvisionOut {
    pub os: String,
    pub arch: String,
    pub delivery: String,
    pub version: String,
    pub worker_uuid: Option<String>,
    pub slots: Vec<Value>,
}

fn normalize_os(raw: &str) -> Result<String, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "linux" => Ok("linux".to_string()),
        "darwin" => Ok("macos".to_string()),
        other => Err(format!("unsupported remote OS '{other}'")),
    }
}

fn normalize_arch(raw: &str) -> Result<String, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" => Ok("x86_64".to_string()),
        "aarch64" | "arm64" => Ok("aarch64".to_string()),
        other => Err(format!("unsupported remote arch '{other}'")),
    }
}

fn parse_remote_version(raw: &str) -> String {
    raw.split_whitespace()
        .last()
        .unwrap_or("")
        .trim_start_matches('v')
        .to_string()
}

fn validate_clean_token(raw: &str, label: &str) -> Result<(), String> {
    if raw.is_empty() || raw.chars().any(|c| c.is_control() || c == '\'' || c == '"') {
        return Err(format!("{label} contains invalid characters"));
    }
    Ok(())
}

fn stream_local_binary(ssh: &SshOpts) -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("cannot resolve coordinator executable: {e}"))?;
    let (digest, _) = sha256_file(&exe)?;
    let bytes = std::fs::read(&exe).map_err(|e| format!("cannot read {}: {e}", exe.display()))?;
    let script = format!(
        "set -eu; umask 077; mkdir -p \"$HOME/.local/bin\"; tmp=\"$HOME/.local/bin/.locaility-stage.$$\"; \
         cat > \"$tmp\"; \
         if command -v sha256sum >/dev/null 2>&1; then printf '%s  %s\\n' '{digest}' \"$tmp\" | sha256sum -c - >/dev/null; \
         elif command -v shasum >/dev/null 2>&1; then printf '%s  %s\\n' '{digest}' \"$tmp\" | shasum -a 256 -c - >/dev/null; \
         else rm -f \"$tmp\"; exit 4; fi; \
         chmod 0755 \"$tmp\"; mv -f \"$tmp\" \"$HOME/.local/bin/locaility-gateway\"; \
         \"$HOME/.local/bin/locaility-gateway\" kit install --no-build --no-rules --yes >/dev/null"
    );
    run_remote_cmd(ssh, &script, &bytes)?;
    Ok(())
}

fn deliver_binary(
    ssh: &SshOpts,
    os: &str,
    arch: &str,
    from_source: bool,
) -> Result<String, String> {
    let ver = kit::VERSION;
    let self_upd = format!(
        "if [ -x \"$HOME/.local/bin/locaility\" ]; then \"$HOME/.local/bin/locaility\" update --self --version '{ver}'; else exit 1; fi"
    );
    if run_remote_cmd(ssh, &self_upd, &[]).is_ok() {
        return Ok("release-self-update".to_string());
    }
    let inst = format!(
        "curl -fsSL --proto '=https' --tlsv1.2 https://raw.githubusercontent.com/TunedChaos/locaility/main/scripts/install.sh | sh -s -- --yes --version '{ver}'"
    );
    if run_remote_cmd(ssh, &inst, &[]).is_ok() {
        return Ok("release-installer".to_string());
    }
    if current_target_triple().ok() == target_triple_for(os, arch).ok()
        && current_target_triple().is_ok()
    {
        stream_local_binary(ssh)?;
        return Ok("streamed-coordinator-binary".to_string());
    }
    if from_source {
        run_remote_cmd(
            ssh,
            "curl -fsSL --proto '=https' --tlsv1.2 https://raw.githubusercontent.com/TunedChaos/locaility/main/scripts/install.sh | sh -s -- --yes --from-source",
            &[],
        )?;
        return Ok("from-source".to_string());
    }
    Err(format!(
        "could not deliver v{ver} to {os}/{arch} (release unavailable and architecture differs from coordinator); retry with --from-source"
    ))
}

/// Write `0600` `~/.config/locaility/node.env` on the remote host via stdin.
pub fn write_remote_node_token(
    ssh: &SshOpts,
    node_id: &str,
    token_csv: &str,
    restart_scope: Option<&str>,
) -> Result<(), String> {
    validate_clean_token(node_id, "node_id")?;
    validate_clean_token(token_csv, "token")?;
    let env_body = format!("LOCAILITY_NODE_ID={node_id}\nLOCAILITY_NODE_TOKEN={token_csv}\n");
    let write_cmd = "set -eu; umask 077; mkdir -p \"$HOME/.config/locaility\"; cat > \"$HOME/.config/locaility/node.env\"; chmod 0600 \"$HOME/.config/locaility/node.env\"";
    run_remote_cmd(ssh, write_cmd, env_body.as_bytes())?;
    if let Some(scope) = restart_scope
        .map(str::trim)
        .filter(|s| *s == "user" || *s == "system")
    {
        let prefix = if scope == "system" { "sudo " } else { "" };
        let cmd =
            format!("{prefix}\"$HOME/.local/bin/locaility\" service restart --node --{scope}");
        run_remote_cmd(ssh, &cmd, &[])?;
    }
    Ok(())
}

fn probe_remote_health(ssh: &SshOpts, node_port: u16) -> Result<Value, String> {
    let cmd = format!("curl -fsS --max-time 5 http://127.0.0.1:{node_port}/health");
    let body = run_remote_cmd(ssh, &cmd, &[])?;
    serde_json::from_str(&body).map_err(|e| format!("invalid remote /health JSON: {e}"))
}

pub fn provision_remote_worker(req: &RemoteProvisionReq) -> Result<RemoteProvisionOut, String> {
    let probe = run_remote_cmd(
        &req.ssh,
        "uname -s; uname -m; \"$HOME/.local/bin/locaility-gateway\" --version 2>/dev/null || true",
        &[],
    )?;
    let mut lines = probe.lines();
    let os = normalize_os(lines.next().unwrap_or(""))?;
    let arch = normalize_arch(lines.next().unwrap_or(""))?;
    let remote_ver = parse_remote_version(lines.next().unwrap_or(""));
    let delivery = if remote_ver == kit::VERSION {
        "already-current".to_string()
    } else {
        deliver_binary(&req.ssh, &os, &arch, req.from_source)?
    };

    write_remote_node_token(&req.ssh, &req.node_id, &req.token, None)?;

    let mut install_cmd =
        String::from("\"$HOME/.local/bin/locaility\" install --role worker --no-build --yes");
    if let Some(lay) = req
        .layout
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
    {
        install_cmd.push_str(&format!(" --layout '{lay}'"));
    }
    run_remote_cmd(&req.ssh, &install_cmd, &[])?;

    let mut cfg_raw = run_remote_cmd(
        &req.ssh,
        "cat \"$HOME/.local/state/locaility/config.json\" 2>/dev/null || printf '{}'",
        &[],
    )?;
    if let Some(coord_uuid) = req
        .coordinator_uuid
        .as_deref()
        .map(str::trim)
        .filter(|u| crate::slot_identity::is_valid_uuid(u))
    {
        if let Ok(mut cfg_val) = serde_json::from_str::<Value>(&cfg_raw) {
            if let Some(root) = cfg_val.as_object_mut() {
                let node_obj = root.entry("node".to_string()).or_insert_with(|| json!({}));
                if !node_obj.is_object() {
                    *node_obj = json!({});
                }
                if let Some(nm) = node_obj.as_object_mut() {
                    let arr = nm
                        .entry("allowed_coordinators".to_string())
                        .or_insert_with(|| json!([]));
                    if !arr.is_array() {
                        *arr = json!([]);
                    }
                    if let Some(list) = arr.as_array_mut() {
                        if !list
                            .iter()
                            .filter_map(Value::as_str)
                            .any(|x| x.eq_ignore_ascii_case(coord_uuid))
                        {
                            list.push(json!(coord_uuid.to_ascii_lowercase()));
                        }
                    }
                }
                if let Ok(updated) = serde_json::to_string_pretty(&cfg_val) {
                    let write_cfg =
                        "set -eu; umask 077; mkdir -p \"$HOME/.local/state/locaility\"; \
                        tmp=\"$HOME/.local/state/locaility/.config.json.$$\"; cat > \"$tmp\"; \
                        mv -f \"$tmp\" \"$HOME/.local/state/locaility/config.json\"";
                    if run_remote_cmd(&req.ssh, write_cfg, updated.as_bytes()).is_ok() {
                        cfg_raw = updated;
                    }
                }
            }
        }
    }

    if req.service_scope == "user" || req.service_scope == "system" {
        validate_clean_token(&req.advertise_host, "advertise_host")?;
        let prefix = if req.service_scope == "system" {
            "sudo "
        } else {
            ""
        };
        let dl_flag = if req.allow_downloads {
            " --allow-downloads"
        } else {
            ""
        };
        let svc_cmd = format!(
            "{prefix}\"$HOME/.local/bin/locaility\" service install --node --{} --port {} --advertise-host '{}'{}",
            req.service_scope, req.node_port, req.advertise_host, dl_flag
        );
        run_remote_cmd(&req.ssh, &svc_cmd, &[])?;
    }

    let parsed_cfg = serde_json::from_str::<Value>(&cfg_raw).ok();
    let cfg_worker_uuid = parsed_cfg
        .as_ref()
        .and_then(|v| v.pointer("/gateway/uuid"))
        .and_then(Value::as_str)
        .filter(|u| crate::slot_identity::is_valid_uuid(u))
        .map(str::to_ascii_lowercase);
    let slots = parsed_cfg
        .and_then(|v| v.get("slots").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    let health = if req.service_scope == "none" {
        json!({"version": kit::VERSION})
    } else {
        probe_remote_health(&req.ssh, req.node_port)?
    };
    let worker_uuid = health
        .get("worker_uuid")
        .and_then(Value::as_str)
        .filter(|u| crate::slot_identity::is_valid_uuid(u))
        .map(str::to_ascii_lowercase)
        .or(cfg_worker_uuid);
    let ver = health
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or(kit::VERSION)
        .to_string();
    Ok(RemoteProvisionOut {
        os,
        arch,
        delivery,
        version: ver,
        worker_uuid,
        slots,
    })
}

/// Safely update a remote worker over SSH only when `busy_slots == 0`.
pub fn remote_health_and_update(
    ssh: &SshOpts,
    node_port: u16,
    service_scope: &str,
    from_source: bool,
    dry_run: bool,
) -> Result<Value, String> {
    let health = probe_remote_health(ssh, node_port)?;
    let old_ver = health
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let busy = health
        .get("busy_slots")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if old_ver == kit::VERSION {
        return Ok(json!({"status": "up_to_date", "version": old_ver}));
    }
    if busy > 0 {
        return Ok(json!({
            "status": "skipped_busy",
            "old_version": old_ver,
            "target_version": kit::VERSION,
            "busy_slots": busy
        }));
    }
    if dry_run {
        return Ok(json!({
            "status": "dry_run",
            "old_version": old_ver,
            "target_version": kit::VERSION
        }));
    }
    let uname = run_remote_cmd(ssh, "uname -s; uname -m", &[])?;
    let mut lines = uname.lines();
    let os = normalize_os(lines.next().unwrap_or(""))?;
    let arch = normalize_arch(lines.next().unwrap_or(""))?;
    let delivery = deliver_binary(ssh, &os, &arch, from_source)?;
    let scope = if service_scope == "system" {
        "system"
    } else {
        "user"
    };
    let prefix = if scope == "system" { "sudo " } else { "" };
    let restart =
        format!("{prefix}\"$HOME/.local/bin/locaility\" service restart --node --{scope}");
    run_remote_cmd(ssh, &restart, &[])?;
    let after = probe_remote_health(ssh, node_port).unwrap_or_else(|_| json!({}));
    let new_ver = after
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or(kit::VERSION);
    Ok(json!({
        "status": "updated",
        "old_version": old_ver,
        "version": new_ver,
        "delivery": delivery
    }))
}

pub fn purge_remote_worker(ssh: &SshOpts, scope: &str) -> Result<(), String> {
    if scope == "user" || scope == "system" {
        let prefix = if scope == "system" { "sudo " } else { "" };
        let cmd = format!(
            "{prefix}\"$HOME/.local/bin/locaility\" service remove --node --{scope} 2>/dev/null || true"
        );
        let _ = run_remote_cmd(ssh, &cmd, &[]);
    }
    run_remote_cmd(ssh, "rm -f \"$HOME/.config/locaility/node.env\"", &[])?;
    Ok(())
}
