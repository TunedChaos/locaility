// gateway/src/secrets_store/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for the OS-keyring-first blind secrets store.

use std::collections::BTreeMap;
use std::fs;
use std::sync::Mutex;

use serde_json::json;

use super::{
    cli::cmd_secret, list_vault_entries, remove_vault_entry_with_provider, resolve_env_or_secret,
    resolve_secret_value_with_provider, store_vault_entry_with_provider, validate_entry_label,
    KeyringProvider, VaultBackendKind,
};
use crate::harness::intel_sync::apply_feed_refresh_with_reader;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};

struct MockKeyring {
    available: bool,
    entries: Mutex<BTreeMap<String, String>>,
}

impl MockKeyring {
    fn unavailable() -> Self {
        Self {
            available: false,
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    fn available() -> Self {
        Self {
            available: true,
            entries: Mutex::new(BTreeMap::new()),
        }
    }
}

impl KeyringProvider for MockKeyring {
    fn tool_name(&self) -> Option<&str> {
        self.available.then_some("mock-secret-tool")
    }

    fn is_available(&self) -> bool {
        self.available
    }

    fn store(&self, name: &str, value: &str) -> Result<(), String> {
        if !self.available {
            return Err("keyring unavailable".to_string());
        }
        self.entries
            .lock()
            .unwrap()
            .insert(name.to_string(), value.to_string());
        Ok(())
    }

    fn lookup(&self, name: &str) -> Result<Option<String>, String> {
        if !self.available {
            return Err("keyring unavailable".to_string());
        }
        Ok(self.entries.lock().unwrap().get(name).cloned())
    }

    fn delete(&self, name: &str) -> Result<bool, String> {
        if !self.available {
            return Err("keyring unavailable".to_string());
        }
        Ok(self.entries.lock().unwrap().remove(name).is_some())
    }
}

#[test]
fn local_vault_0600_roundtrip_hides_values_and_leaves_config_untouched() {
    let dir = unique_temp_dir("locaility-secrets-vault");
    let cfg_path = dir.join("config.json");
    let initial_cfg = b"{\n  \"runtime\": \"static\"\n}\n";
    fs::write(&cfg_path, initial_cfg).unwrap();

    let kr = MockKeyring::unavailable();
    let secret_val = "aa_live_super_secret_token_99887766";
    let meta =
        store_vault_entry_with_provider(&dir, "ARTIFICIAL_ANALYSIS_API_KEY", secret_val, &kr)
            .expect("store_vault_entry should succeed on local 0600 fallback");
    assert_eq!(meta.name, "ARTIFICIAL_ANALYSIS_API_KEY");
    assert_eq!(meta.backend, VaultBackendKind::LocalVaultFile);
    assert!(meta.updated_at_epoch > 0);

    // config.json must remain byte-for-byte identical.
    assert_eq!(fs::read(&cfg_path).unwrap(), initial_cfg);

    // secrets_index.json and list_vault_entries must never contain the secret value or length.
    let listed = list_vault_entries(&dir);
    assert_eq!(listed.len(), 1);
    let listed_json = serde_json::to_string(&listed).unwrap();
    assert!(!listed_json.contains(secret_val));
    assert!(!listed_json.contains("aa_live"));
    let listed_val = serde_json::to_value(&listed[0]).unwrap();
    let listed_obj = listed_val.as_object().expect("entry meta object");
    assert_eq!(listed_obj.len(), 3);
    assert!(listed_obj.contains_key("name"));
    assert!(listed_obj.contains_key("backend"));
    assert!(listed_obj.contains_key("updated_at_epoch"));
    let index_raw = fs::read_to_string(dir.join("secrets_index.json")).unwrap();
    assert!(!index_raw.contains(secret_val));

    // On Unix, secrets.vault.json must have strict 0600 permissions.
    let vault_path = dir.join("secrets.vault.json");
    assert!(vault_path.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&vault_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "vault file must be 0600, got {mode:o}");
    }

    // Internal resolver returns the exact secret value.
    let resolved =
        resolve_secret_value_with_provider(&dir, "ARTIFICIAL_ANALYSIS_API_KEY", &kr).unwrap();
    assert_eq!(resolved, secret_val);

    // Deleting removes from both vault and index while leaving config.json untouched.
    assert!(remove_vault_entry_with_provider(&dir, "ARTIFICIAL_ANALYSIS_API_KEY", &kr).unwrap());
    assert!(list_vault_entries(&dir).is_empty());
    assert!(resolve_secret_value_with_provider(&dir, "ARTIFICIAL_ANALYSIS_API_KEY", &kr).is_err());
    assert_eq!(fs::read(&cfg_path).unwrap(), initial_cfg);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_sudo_root_passwords_and_malformed_names() {
    let dir = unique_temp_dir("locaility-secrets-forbidden");
    let kr = MockKeyring::available();

    for forbidden in [
        "SUDO_PASSWORD",
        "sudo_password",
        "ROOT_PASSWORD",
        "SUDO_PASS",
        "OS_PASSWORD",
        "MY_SUDO_PASS_KEY",
    ] {
        let err = validate_entry_label(forbidden).expect_err("forbidden sudo name must fail");
        assert!(
            err.to_ascii_lowercase().contains("sudo") || err.to_ascii_lowercase().contains("root"),
            "unexpected error for {forbidden}: {err}"
        );
        assert!(store_vault_entry_with_provider(&dir, forbidden, "hunter2", &kr).is_err());
    }

    for malformed in ["", "1BAD_START", "lower_case", "HAS-DASH", "HAS SPACE", "A"] {
        assert!(
            validate_entry_label(malformed).is_err(),
            "expected malformed name '{malformed}' to fail"
        );
    }

    assert!(!dir.join("secrets.vault.json").exists());
    assert!(!dir.join("secrets_index.json").exists());
    assert!(kr.entries.lock().unwrap().is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prefers_os_keyring_over_local_vault_file_when_available() {
    let dir = unique_temp_dir("locaility-secrets-keyring");
    let kr = MockKeyring::available();

    let meta = store_vault_entry_with_provider(&dir, "HF_TOKEN", "hf_secret_value_123456", &kr)
        .expect("keyring store should succeed");
    assert_eq!(meta.backend, VaultBackendKind::OsKeyring);
    assert!(
        !dir.join("secrets.vault.json").exists(),
        "local vault file must not be created when OS keyring succeeds"
    );

    let listed = list_vault_entries(&dir);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "HF_TOKEN");
    assert_eq!(listed[0].backend, VaultBackendKind::OsKeyring);

    let val = resolve_secret_value_with_provider(&dir, "HF_TOKEN", &kr).unwrap();
    assert_eq!(val, "hf_secret_value_123456");

    assert!(remove_vault_entry_with_provider(&dir, "HF_TOKEN", &kr).unwrap());
    assert!(list_vault_entries(&dir).is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_rejects_inline_value_flag_and_intel_sync_resolves_stored_aa_key() {
    let _lock = lock_env();
    let _unset_aa = EnvGuard::remove("ARTIFICIAL_ANALYSIS_API_KEY");
    let dir = unique_temp_dir("locaility-secrets-intel");

    // Passing --value on argv must be rejected so secrets never leak in ps output.
    let rc = cmd_secret(
        &[
            "set".into(),
            "HF_TOKEN".into(),
            "--value".into(),
            "bad".into(),
        ],
        &dir,
    );
    assert_eq!(rc, 2);

    // Store ARTIFICIAL_ANALYSIS_API_KEY in local vault fallback and verify intel_sync uses it.
    let kr = MockKeyring::unavailable();
    store_vault_entry_with_provider(&dir, "ARTIFICIAL_ANALYSIS_API_KEY", "aa_vault_key_777", &kr)
        .unwrap();
    assert_eq!(
        resolve_env_or_secret(&dir, "ARTIFICIAL_ANALYSIS_API_KEY").as_deref(),
        Some("aa_vault_key_777")
    );

    let mut saw_aa_bearer: Option<String> = None;
    let res = apply_feed_refresh_with_reader(&dir, 1_700_000_000, |url, _max, bearer, _trust| {
        if url.contains("artificialanalysis.ai") {
            saw_aa_bearer = bearer.map(str::to_string);
            return Ok(json!({
                "data": [{
                    "slug": "qwen3-coder-30b",
                    "name": "Qwen3 Coder 30B",
                    "evaluations": {
                        "artificial_analysis_coding_index": 82.5,
                        "artificial_analysis_intelligence_index": 79.0
                    }
                }]
            }));
        }
        if url.contains("openrouter.ai") {
            return Ok(json!({"data": []}));
        }
        Err("skip".to_string())
    });
    assert!(res.is_ok(), "feed refresh failed: {res:?}");
    assert_eq!(saw_aa_bearer.as_deref(), Some("aa_vault_key_777"));

    let _ = fs::remove_dir_all(&dir);
}
