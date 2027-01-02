// crates/locaility-server/src/lan/client_store.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M2: atomic 0600 `client_coordinator.json` persistence, backups
//! before modification, trust pins, and ordered fallback storage.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::kit::atomic_write_private;
use crate::lan::dns_wire::sanitize_display_text;

pub const CLIENT_STORE_FILE: &str = "client_coordinator.json";
pub const DEFAULT_FAILBACK_COOLDOWN_S: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionMode {
    #[default]
    Local,
    Manual,
    Auto,
}

impl SelectionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Manual => "manual",
            Self::Auto => "auto",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustMode {
    #[default]
    Pinned,
    Tofu,
    ItPolicy,
    PlaintextConsent,
}

impl TrustMode {
    pub fn badge(self, allow_plaintext: bool) -> &'static str {
        if allow_plaintext {
            return "plaintext-insecure";
        }
        match self {
            Self::Pinned => "pinned",
            Self::Tofu => "tofu",
            Self::ItPolicy => "it_policy",
            Self::PlaintextConsent => "plaintext-insecure",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedCoordinatorPin {
    pub id: String,
    pub name: String,
    pub url: String,
    pub fingerprint: String,
    pub trust_mode: TrustMode,
    #[serde(default)]
    pub allow_plaintext: bool,
    pub source: String,
    pub pinned_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientCoordinatorStore {
    pub schema_version: u32,
    pub mode: SelectionMode,
    pub selected_id: Option<String>,
    pub selected_url: Option<String>,
    pub dns_domain: Option<String>,
    pub it_config_file: Option<String>,
    pub it_config_url: Option<String>,
    pub require_pinned: bool,
    pub failback_cooldown_s: u64,
    pub trusted: Vec<TrustedCoordinatorPin>,
    pub fallback_order: Vec<String>,
    pub sticky_target_id: Option<String>,
    pub sticky_since_unix_s: Option<u64>,
}

impl Default for ClientCoordinatorStore {
    fn default() -> Self {
        Self {
            schema_version: 1,
            mode: SelectionMode::Local,
            selected_id: None,
            selected_url: None,
            dns_domain: None,
            it_config_file: None,
            it_config_url: None,
            require_pinned: false,
            failback_cooldown_s: DEFAULT_FAILBACK_COOLDOWN_S,
            trusted: Vec::new(),
            fallback_order: Vec::new(),
            sticky_target_id: None,
            sticky_since_unix_s: None,
        }
    }
}

fn normalize_url_key(url: &str) -> String {
    url.trim().trim_end_matches('/').to_ascii_lowercase()
}

impl ClientCoordinatorStore {
    pub fn store_path(state_dir: &Path) -> PathBuf {
        state_dir.join(CLIENT_STORE_FILE)
    }

    pub fn load_or_default(state_dir: &Path) -> Self {
        let path = Self::store_path(state_dir);
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        let Ok(mut parsed) = serde_json::from_str::<Self>(&raw) else {
            return Self::default();
        };
        if parsed.schema_version == 0 {
            parsed.schema_version = 1;
        }
        if parsed.failback_cooldown_s == 0 {
            parsed.failback_cooldown_s = DEFAULT_FAILBACK_COOLDOWN_S;
        }
        parsed
    }

    /// Atomically persist `client_coordinator.json` with mode `0600`, backing
    /// up any existing file under `<state_dir>/backups/` first.
    pub fn save(&self, state_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(state_dir)
            .map_err(|e| format!("create state dir {}: {e}", state_dir.display()))?;
        let path = Self::store_path(state_dir);
        if path.is_file() {
            if let Ok(existing) = std::fs::read(&path) {
                let bdir = state_dir.join("backups");
                let _ = std::fs::create_dir_all(&bdir);
                let stamp = crate::clock::utc_now_iso().replace([':', '.'], "-");
                let bak = bdir.join(format!("client_coordinator.{stamp}.json.bak"));
                let _ = atomic_write_private(&bak, &existing);
            }
        }
        let mut clean = self.clone();
        clean.schema_version = 1;
        for pin in &mut clean.trusted {
            let s = sanitize_display_text(&pin.name);
            pin.name = if s.is_empty() {
                "coordinator".to_string()
            } else {
                s
            };
            pin.url = pin.url.trim().trim_end_matches('/').to_string();
        }
        let serialized = serde_json::to_string_pretty(&clean)
            .map_err(|e| format!("serialize client_coordinator.json: {e}"))?;
        atomic_write_private(&path, format!("{serialized}\n").as_bytes())
            .map_err(|e| format!("write {}: {e}", path.display()))
    }

    pub fn upsert_trusted(&mut self, mut pin: TrustedCoordinatorPin) {
        let s = sanitize_display_text(&pin.name);
        pin.name = if s.is_empty() {
            "coordinator".to_string()
        } else {
            s
        };
        pin.url = pin.url.trim().trim_end_matches('/').to_string();
        let ukey = normalize_url_key(&pin.url);
        if let Some(existing) = self
            .trusted
            .iter_mut()
            .find(|p| p.id == pin.id || normalize_url_key(&p.url) == ukey)
        {
            *existing = pin;
        } else {
            self.trusted.push(pin);
        }
    }

    pub fn find_trusted(&self, needle: &str) -> Option<&TrustedCoordinatorPin> {
        let trimmed = needle.trim();
        if trimmed.is_empty() {
            return None;
        }
        let ukey = normalize_url_key(trimmed);
        self.trusted.iter().find(|p| {
            p.id.eq_ignore_ascii_case(trimmed)
                || normalize_url_key(&p.url) == ukey
                || p.name.eq_ignore_ascii_case(trimmed)
        })
    }

    pub fn find_trusted_mut(&mut self, needle: &str) -> Option<&mut TrustedCoordinatorPin> {
        let trimmed = needle.trim();
        if trimmed.is_empty() {
            return None;
        }
        let ukey = normalize_url_key(trimmed);
        self.trusted.iter_mut().find(|p| {
            p.id.eq_ignore_ascii_case(trimmed)
                || normalize_url_key(&p.url) == ukey
                || p.name.eq_ignore_ascii_case(trimmed)
        })
    }

    pub fn forget(&mut self, needle: &str) -> bool {
        let Some(target_id) = self.find_trusted(needle).map(|p| p.id.clone()) else {
            return false;
        };
        let target_url = self
            .find_trusted(&target_id)
            .map(|p| normalize_url_key(&p.url))
            .unwrap_or_default();
        self.trusted.retain(|p| p.id != target_id);
        self.fallback_order
            .retain(|f| !f.eq_ignore_ascii_case(&target_id) && normalize_url_key(f) != target_url);
        if self
            .sticky_target_id
            .as_deref()
            .is_some_and(|s| s == target_id)
        {
            self.sticky_target_id = None;
            self.sticky_since_unix_s = None;
        }
        let selected_matches = self
            .selected_id
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(&target_id))
            || self
                .selected_url
                .as_deref()
                .is_some_and(|u| normalize_url_key(u) == target_url);
        if selected_matches {
            self.mode = SelectionMode::Local;
            self.selected_id = None;
            self.selected_url = None;
        }
        true
    }

    pub fn forget_all(&mut self) {
        self.mode = SelectionMode::Local;
        self.selected_id = None;
        self.selected_url = None;
        self.trusted.clear();
        self.fallback_order.clear();
        self.sticky_target_id = None;
        self.sticky_since_unix_s = None;
    }
}
