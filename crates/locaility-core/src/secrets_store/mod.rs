// crates/locaility-core/src/secrets_store/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! OS-keyring-first blind secrets store (`locaility secret` and internal
//! `secret_ref` resolution). Never writes secrets to `config.json`, never
//! persists OS `sudo`/root passwords, and never returns secret values or
//! lengths through listing or external APIs.

pub mod cli;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::fs_paths as runtime;
use crate::kit;

const VAULT_FILE: &str = "secrets.vault.json";
const INDEX_FILE: &str = "secrets_index.json";
const KEYRING_SERVICE: &str = "locaility";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VaultBackendKind {
    #[serde(rename = "os_keyring")]
    OsKeyring,
    #[serde(rename = "local_vault_0600")]
    LocalVaultFile,
}

impl VaultBackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OsKeyring => "os_keyring",
            Self::LocalVaultFile => "local_vault_0600",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultEntryMeta {
    pub name: String,
    pub backend: VaultBackendKind,
    pub updated_at_epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendAvailability {
    pub os_keyring_available: bool,
    pub os_keyring_tool: Option<String>,
    pub preferred: VaultBackendKind,
    pub local_vault_path: String,
}

pub trait KeyringProvider {
    fn tool_name(&self) -> Option<&str>;
    fn is_available(&self) -> bool;
    fn store(&self, name: &str, value: &str) -> Result<(), String>;
    fn lookup(&self, name: &str) -> Result<Option<String>, String>;
    fn delete(&self, name: &str) -> Result<bool, String>;
}

pub struct SystemKeyring {
    tool: Option<&'static str>,
}

impl SystemKeyring {
    pub fn detect() -> Self {
        if std::env::var("LOCAILITY_DISABLE_OS_KEYRING").as_deref() == Ok("1") {
            return Self { tool: None };
        }
        #[cfg(target_os = "linux")]
        {
            let has_dbus = std::env::var("DBUS_SESSION_BUS_ADDRESS")
                .ok()
                .is_some_and(|s| !s.trim().is_empty());
            if has_dbus && runtime::which("secret-tool").is_some() {
                return Self {
                    tool: Some("secret-tool"),
                };
            }
        }
        #[cfg(target_os = "macos")]
        {
            if runtime::which("security").is_some() {
                return Self {
                    tool: Some("security"),
                };
            }
        }
        Self { tool: None }
    }
}

impl KeyringProvider for SystemKeyring {
    fn tool_name(&self) -> Option<&str> {
        self.tool
    }

    fn is_available(&self) -> bool {
        self.tool.is_some()
    }

    fn store(&self, name: &str, value: &str) -> Result<(), String> {
        match self.tool {
            Some("secret-tool") => {
                let mut child = Command::new("secret-tool")
                    .args([
                        "store",
                        &format!("--label=LocAIlity ({name})"),
                        "service",
                        KEYRING_SERVICE,
                        "account",
                        name,
                    ])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|e| format!("failed to spawn secret-tool: {e}"))?;
                if let Some(mut stdin) = child.stdin.take() {
                    stdin
                        .write_all(value.as_bytes())
                        .map_err(|e| format!("failed writing to secret-tool stdin: {e}"))?;
                }
                let out = child
                    .wait_with_output()
                    .map_err(|e| format!("secret-tool wait error: {e}"))?;
                if !out.status.success() {
                    return Err(format!(
                        "secret-tool store failed: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    ));
                }
                Ok(())
            }
            Some("security") => {
                let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
                let line = format!(
                    "add-generic-password -U -s {KEYRING_SERVICE} -a \"{name}\" -w \"{escaped}\"\n"
                );
                let mut child = Command::new("security")
                    .arg("-i")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|e| format!("failed to spawn macOS security CLI: {e}"))?;
                if let Some(mut stdin) = child.stdin.take() {
                    stdin
                        .write_all(line.as_bytes())
                        .map_err(|e| format!("failed writing to security stdin: {e}"))?;
                }
                let out = child
                    .wait_with_output()
                    .map_err(|e| format!("security wait error: {e}"))?;
                if !out.status.success() {
                    return Err(format!(
                        "macOS keychain store failed: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    ));
                }
                Ok(())
            }
            _ => Err("OS keyring tool unavailable".to_string()),
        }
    }

    fn lookup(&self, name: &str) -> Result<Option<String>, String> {
        match self.tool {
            Some("secret-tool") => {
                let out = Command::new("secret-tool")
                    .args(["lookup", "service", KEYRING_SERVICE, "account", name])
                    .output()
                    .map_err(|e| format!("secret-tool lookup failed: {e}"))?;
                if !out.status.success() {
                    return Ok(None);
                }
                let text = String::from_utf8_lossy(&out.stdout)
                    .trim_end_matches(&['\r', '\n'][..])
                    .to_string();
                Ok((!text.is_empty()).then_some(text))
            }
            Some("security") => {
                let out = Command::new("security")
                    .args([
                        "find-generic-password",
                        "-s",
                        KEYRING_SERVICE,
                        "-a",
                        name,
                        "-w",
                    ])
                    .output()
                    .map_err(|e| format!("security lookup failed: {e}"))?;
                if !out.status.success() {
                    return Ok(None);
                }
                let text = String::from_utf8_lossy(&out.stdout)
                    .trim_end_matches(&['\r', '\n'][..])
                    .to_string();
                Ok((!text.is_empty()).then_some(text))
            }
            _ => Err("OS keyring tool unavailable".to_string()),
        }
    }

    fn delete(&self, name: &str) -> Result<bool, String> {
        match self.tool {
            Some("secret-tool") => {
                let status = Command::new("secret-tool")
                    .args(["clear", "service", KEYRING_SERVICE, "account", name])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map_err(|e| format!("secret-tool clear failed: {e}"))?;
                Ok(status.success())
            }
            Some("security") => {
                let status = Command::new("security")
                    .args(["delete-generic-password", "-s", KEYRING_SERVICE, "-a", name])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map_err(|e| format!("security delete failed: {e}"))?;
                Ok(status.success())
            }
            _ => Ok(false),
        }
    }
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn vault_path(state_dir: &Path) -> PathBuf {
    state_dir.join(VAULT_FILE)
}

fn index_path(state_dir: &Path) -> PathBuf {
    state_dir.join(INDEX_FILE)
}

pub fn validate_entry_label(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let upper = trimmed.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "SUDO_PASSWORD"
            | "ROOT_PASSWORD"
            | "SUDO_PASS"
            | "ROOT_PASS"
            | "OS_PASSWORD"
            | "ADMIN_SUDO_PASSWORD"
    ) || upper.contains("SUDO_PASS")
        || upper.contains("ROOT_PASS")
    {
        return Err(
            "OS sudo/root passwords must never be persisted in the secrets store (ephemeral one-time human input only)"
                .to_string(),
        );
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() < 2 || bytes.len() > 64 {
        return Err(format!(
            "invalid secret name '{trimmed}': expected 2..=64 characters matching ^[A-Z][A-Z0-9_]+$"
        ));
    }
    if !bytes[0].is_ascii_uppercase()
        || !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
    {
        return Err(format!(
            "invalid secret name '{trimmed}': must be uppercase ASCII matching ^[A-Z][A-Z0-9_]+$"
        ));
    }
    Ok(trimmed.to_string())
}

fn load_vault_map(state_dir: &Path) -> BTreeMap<String, String> {
    fs::read_to_string(vault_path(state_dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_vault_map(state_dir: &Path, map: &BTreeMap<String, String>) -> Result<(), String> {
    let p = vault_path(state_dir);
    if map.is_empty() {
        if p.exists() {
            let _ = fs::remove_file(&p);
        }
        return Ok(());
    }
    let bytes =
        serde_json::to_vec_pretty(map).map_err(|e| format!("serialize secrets vault: {e}"))?;
    kit::atomic_write_private(&p, &bytes)
}

pub fn list_vault_entries(state_dir: &Path) -> Vec<VaultEntryMeta> {
    let mut items: Vec<VaultEntryMeta> = fs::read_to_string(index_path(state_dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    items.sort_by(|a, b| a.name.cmp(&b.name));
    items.dedup_by(|a, b| a.name == b.name);
    items
}

fn save_index(state_dir: &Path, mut items: Vec<VaultEntryMeta>) -> Result<(), String> {
    items.sort_by(|a, b| a.name.cmp(&b.name));
    items.dedup_by(|a, b| a.name == b.name);
    let bytes =
        serde_json::to_vec_pretty(&items).map_err(|e| format!("serialize secrets index: {e}"))?;
    kit::atomic_write_private(&index_path(state_dir), &bytes)
}

pub fn detect_backends_with_provider(
    state_dir: &Path,
    provider: &dyn KeyringProvider,
) -> BackendAvailability {
    let avail = provider.is_available();
    BackendAvailability {
        os_keyring_available: avail,
        os_keyring_tool: provider.tool_name().map(str::to_string),
        preferred: if avail {
            VaultBackendKind::OsKeyring
        } else {
            VaultBackendKind::LocalVaultFile
        },
        local_vault_path: vault_path(state_dir).display().to_string(),
    }
}

pub fn detect_backends(state_dir: &Path) -> BackendAvailability {
    let kr = SystemKeyring::detect();
    detect_backends_with_provider(state_dir, &kr)
}

pub fn store_vault_entry_with_provider(
    state_dir: &Path,
    label: &str,
    value: &str,
    provider: &dyn KeyringProvider,
) -> Result<VaultEntryMeta, String> {
    let entry_label = validate_entry_label(label)?;
    let trimmed_val = value.trim_end_matches(&['\r', '\n'][..]);
    if trimmed_val.trim().is_empty() {
        return Err("secret value must not be empty".to_string());
    }
    if trimmed_val.contains('\n') || trimmed_val.contains('\r') {
        return Err(
            "secret value must be a single line (internal newlines are not allowed)".to_string(),
        );
    }

    let backend = if provider.is_available() && provider.store(&entry_label, trimmed_val).is_ok() {
        let mut vmap = load_vault_map(state_dir);
        if vmap.remove(&entry_label).is_some() {
            let _ = save_vault_map(state_dir, &vmap);
        }
        VaultBackendKind::OsKeyring
    } else {
        let mut vmap = load_vault_map(state_dir);
        vmap.insert(entry_label.clone(), trimmed_val.to_string());
        save_vault_map(state_dir, &vmap)?;
        VaultBackendKind::LocalVaultFile
    };

    let meta = VaultEntryMeta {
        name: entry_label.clone(),
        backend,
        updated_at_epoch: now_epoch().max(1),
    };
    let mut idx: Vec<VaultEntryMeta> = list_vault_entries(state_dir)
        .into_iter()
        .filter(|m| m.name != entry_label)
        .collect();
    idx.push(meta.clone());
    save_index(state_dir, idx)?;
    Ok(meta)
}

pub fn store_vault_entry(
    state_dir: &Path,
    label: &str,
    value: &str,
) -> Result<VaultEntryMeta, String> {
    let kr = SystemKeyring::detect();
    store_vault_entry_with_provider(state_dir, label, value, &kr)
}

pub fn remove_vault_entry_with_provider(
    state_dir: &Path,
    name: &str,
    provider: &dyn KeyringProvider,
) -> Result<bool, String> {
    let clean_name = validate_entry_label(name)?;
    let mut removed = false;
    if provider.is_available() && provider.delete(&clean_name).unwrap_or(false) {
        removed = true;
    }
    let mut vmap = load_vault_map(state_dir);
    if vmap.remove(&clean_name).is_some() {
        save_vault_map(state_dir, &vmap)?;
        removed = true;
    }
    let prev = list_vault_entries(state_dir);
    let next: Vec<VaultEntryMeta> = prev
        .iter()
        .filter(|m| m.name != clean_name)
        .cloned()
        .collect();
    if next.len() != prev.len() {
        removed = true;
        save_index(state_dir, next)?;
    }
    Ok(removed)
}

pub fn remove_vault_entry(state_dir: &Path, name: &str) -> Result<bool, String> {
    let kr = SystemKeyring::detect();
    remove_vault_entry_with_provider(state_dir, name, &kr)
}

pub fn resolve_secret_value_with_provider(
    state_dir: &Path,
    name: &str,
    provider: &dyn KeyringProvider,
) -> Result<String, String> {
    let clean_name = validate_entry_label(name)?;
    let indexed_backend = list_vault_entries(state_dir)
        .into_iter()
        .find(|m| m.name == clean_name)
        .map(|m| m.backend);

    if indexed_backend != Some(VaultBackendKind::LocalVaultFile) && provider.is_available() {
        if let Ok(Some(val)) = provider.lookup(&clean_name) {
            return Ok(val);
        }
    }
    if let Some(val) = load_vault_map(state_dir).remove(&clean_name) {
        return Ok(val);
    }
    Err(format!(
        "secret '{clean_name}' is not stored (set it via: locaility secret set {clean_name})"
    ))
}

pub fn resolve_secret_value(state_dir: &Path, name: &str) -> Result<String, String> {
    let kr = SystemKeyring::detect();
    resolve_secret_value_with_provider(state_dir, name, &kr)
}

pub fn resolve_env_or_secret(state_dir: &Path, name: &str) -> Option<String> {
    if let Ok(v) = std::env::var(name) {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    resolve_secret_value(state_dir, name).ok()
}
