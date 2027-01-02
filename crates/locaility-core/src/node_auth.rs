// crates/locaility-core/src/node_auth.rs
//! Bearer-token, worker-identity, and config-hygiene helpers shared by the
//! gateway and the worker node agent (extracted from node.rs to keep files
//! small). Token comparison is constant time throughout; reasons and warnings
//! never contain token values.

use std::collections::BTreeMap;
use std::sync::{OnceLock, RwLock};

use serde_json::Value;

static PAIRED_SECRETS: OnceLock<RwLock<BTreeMap<String, String>>> = OnceLock::new();

fn paired_secret_map() -> &'static RwLock<BTreeMap<String, String>> {
    PAIRED_SECRETS.get_or_init(|| RwLock::new(BTreeMap::new()))
}

/// Register a coordinator->worker paired secret in memory so live node checks
/// and signed transport resolve `LOCAILITY_PAIRED_*` keys immediately without
/// writing raw secrets to `config.json` or process env.
pub fn register_paired_secret(key: &str, value: &str) {
    let trimmed = key.trim();
    if trimmed.is_empty() || value.trim().is_empty() {
        return;
    }
    let mut map = paired_secret_map()
        .write()
        .unwrap_or_else(|e| e.into_inner());
    map.insert(trimmed.to_string(), value.trim().to_string());
}

/// Remove a paired secret from memory (used on worker revocation).
pub fn unregister_paired_secret(key: &str) {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return;
    }
    let mut map = paired_secret_map()
        .write()
        .unwrap_or_else(|e| e.into_inner());
    map.remove(trimmed);
}

fn resolve_paired_store_secret(trimmed: &str) -> Option<String> {
    if !trimmed.starts_with("LOCAILITY_PAIRED_") {
        return None;
    }
    {
        let map = paired_secret_map()
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(v) = map.get(trimmed) {
            if !v.is_empty() {
                return Some(v.clone());
            }
        }
    }
    let cred_path = crate::resources::state_dir()
        .join("pairing")
        .join("credentials.json");
    let text = std::fs::read_to_string(cred_path).ok()?;
    let parsed: Value = serde_json::from_str(&text).ok()?;
    parsed
        .get("secrets")
        .and_then(Value::as_object)
        .and_then(|m| m.get(trimmed))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
}

/// Resolve a coordinator node secret variable (`token_env` or `signing_key_env`):
/// process environment takes precedence; falls back to the isolated `0600`
/// paired credentials store (`LOCAILITY_PAIRED_*`) and then
/// `~/.config/locaility/remote-node.env` so newly added or rotated remote nodes
/// work immediately on `/admin/reload` without restarting `locaility-gateway`.
/// Never logs the resolved value.
pub fn resolve_node_env(var_name: &str) -> String {
    let trimmed = var_name.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(val) = std::env::var(trimmed) {
        if !val.trim().is_empty() {
            return val;
        }
    }
    if let Some(paired) = resolve_paired_store_secret(trimmed) {
        return paired;
    }
    let Some(home) = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
    else {
        return String::new();
    };
    let path = std::path::PathBuf::from(home)
        .join(".config")
        .join("locaility")
        .join("remote-node.env");
    let Ok(text) = std::fs::read_to_string(path) else {
        return String::new();
    };
    crate::crypto::env_value(&text, trimmed).unwrap_or_default()
}

/// Split a comma-separated token string into non-empty trimmed tokens.
/// Supports zero-downtime key rotation: a worker may hold "old,new" while
/// both coordinators switch over, then drop "old".
pub fn parse_tokens(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Constant-time byte comparison. Length is checked first (a length leak is
/// unavoidable for variable-length secrets); content comparison never
/// short-circuits on a differing byte.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Constant-time bearer token check against ALL comma-separated tokens in
/// `expected` (rotation support). Never short-circuits on a mismatch, so the
/// comparison pattern does not reveal which token position matched. When
/// `expected` is empty or None the node is open (loopback-only setups).
pub fn check_bearer(auth_header: Option<&str>, expected: Option<&str>) -> bool {
    let tokens = match expected {
        Some(raw) => parse_tokens(raw),
        None => Vec::new(),
    };
    if tokens.is_empty() {
        return true;
    }
    let Some(hdr) = auth_header else {
        return false;
    };
    let Some((scheme, tok)) = hdr.trim().split_once(' ') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("bearer") {
        return false;
    }
    let got = tok.trim().as_bytes();
    let mut ok = false;
    for want in &tokens {
        ok |= constant_time_eq(got, want.as_bytes());
    }
    ok
}

/// Bearer check that reports WHY it failed, for 401 messages and stderr logs.
/// Reasons never contain token values.
pub fn check_bearer_reason(
    auth_header: Option<&str>,
    expected: Option<&str>,
) -> Result<(), &'static str> {
    let tokens = match expected {
        Some(raw) => parse_tokens(raw),
        None => Vec::new(),
    };
    if tokens.is_empty() {
        return Ok(());
    }
    let Some(hdr) = auth_header else {
        return Err("missing authorization header");
    };
    let Some((scheme, tok)) = hdr.trim().split_once(' ') else {
        return Err("invalid authorization scheme");
    };
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err("invalid authorization scheme");
    }
    let got = tok.trim().as_bytes();
    let mut ok = false;
    for want in &tokens {
        ok |= constant_time_eq(got, want.as_bytes());
    }
    if ok {
        Ok(())
    } else {
        Err("invalid bearer token")
    }
}

/// Verify a worker's identity against the configured `node_id` for that node.
/// The worker sends its identity in the "X-Locaility-Node-Id" response header
/// or the "node_id" response body field. When `expected` is None or empty the
/// check is skipped (identity is optional). Comparison is constant time.
/// Returns Ok(()) when the identity matches or no identity is configured;
/// otherwise an Err describing the mismatch for logging.
pub fn verify_worker_identity(
    expected: Option<&str>,
    header_id: Option<&str>,
    body_id: Option<&str>,
    node_name: &str,
) -> Result<(), String> {
    let Some(exp) = expected.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let got = header_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| body_id.map(str::trim).filter(|s| !s.is_empty()));
    match got {
        Some(actual) if constant_time_eq(actual.as_bytes(), exp.as_bytes()) => Ok(()),
        _ => Err(format!(
            "node '{node_name}' identity mismatch: expected '{exp}', got '{}'",
            got.unwrap_or("")
        )),
    }
}

/// Warn if a config file embeds literal `token` values in its `nodes` section
/// instead of referencing environment variables via `token_env`. Never logs
/// the token value itself. Returns one warning string listing the offending
/// node names, or None when every node entry is clean.
pub fn check_nodes_for_plaintext_tokens(config_path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(config_path).ok()?;
    let parsed: Value = serde_json::from_str(&text).ok()?;
    let nodes = parsed.get("nodes").and_then(Value::as_object)?;
    let mut offenders: Vec<&str> = Vec::new();
    for (name, entry) in nodes {
        if entry.get("token").and_then(Value::as_str).is_some() {
            offenders.push(name.as_str());
        }
    }
    if offenders.is_empty() {
        return None;
    }
    Some(format!(
        "warning: config {} embeds plaintext node token(s) for: {}. Use token_env to reference environment variables instead.",
        config_path.display(),
        offenders.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_bearer_matches_any_configured_token() {
        assert!(check_bearer(Some("Bearer sec"), Some("sec")));
        assert!(!check_bearer(Some("Bearer wrong"), Some("sec")));
        assert!(!check_bearer(None, Some("sec")));
    }

    #[test]
    fn parse_tokens_splits_and_trims() {
        assert_eq!(parse_tokens("a,b"), vec!["a".to_string(), "b".to_string()]);
        assert_eq!(
            parse_tokens(" a , , b "),
            vec!["a".to_string(), "b".to_string()]
        );
        assert!(parse_tokens("").is_empty());
        assert!(parse_tokens(" , ,").is_empty());
        assert_eq!(parse_tokens("solo"), vec!["solo".to_string()]);
    }

    #[test]
    fn multi_token_rotation_and_revocation() {
        // Rotation: worker holds "old,new"; both tokens are accepted.
        assert!(check_bearer(Some("Bearer old"), Some("old,new")));
        assert!(check_bearer(Some("Bearer new"), Some("old,new")));
        assert!(!check_bearer(Some("Bearer revoked"), Some("old,new")));
        // Revocation complete: only "new" remains, "old" is rejected.
        assert!(check_bearer(Some("Bearer new"), Some("new")));
        assert!(!check_bearer(Some("Bearer old"), Some("new")));
        // No token configured: open (loopback-only setups).
        assert!(check_bearer(None, None));
        assert!(check_bearer(None, Some("")));
        assert!(check_bearer(Some("Bearer anything"), Some("")));
    }

    #[test]
    fn check_bearer_reason_reports_why() {
        assert_eq!(
            check_bearer_reason(None, Some("sec")),
            Err("missing authorization header")
        );
        assert_eq!(
            check_bearer_reason(Some("Basic dXNlcjpwYXNz"), Some("sec")),
            Err("invalid authorization scheme")
        );
        assert_eq!(
            check_bearer_reason(Some("Bearer wrong"), Some("sec")),
            Err("invalid bearer token")
        );
        assert_eq!(check_bearer_reason(Some("Bearer sec"), Some("sec")), Ok(()));
        assert_eq!(
            check_bearer_reason(Some("Bearer new"), Some("old,new")),
            Ok(())
        );
        // No expected token: open.
        assert_eq!(check_bearer_reason(None, None), Ok(()));
    }

    #[test]
    fn verify_worker_identity_match_and_mismatch() {
        // No expected id: skip.
        assert!(verify_worker_identity(None, None, None, "gpu1").is_ok());
        assert!(verify_worker_identity(Some(""), None, None, "gpu1").is_ok());
        // Header id matches.
        assert!(verify_worker_identity(Some("gpu1"), Some("gpu1"), None, "gpu1").is_ok());
        // Body id matches when header is missing.
        assert!(verify_worker_identity(Some("gpu1"), None, Some("gpu1"), "gpu1").is_ok());
        // Header wins over body.
        assert!(verify_worker_identity(Some("gpu1"), Some("gpu1"), Some("gpu2"), "gpu1").is_ok());
        // Mismatch errors with both ids named.
        let err = verify_worker_identity(Some("gpu1"), Some("gpu2"), None, "gpu1").unwrap_err();
        assert!(err.contains("identity mismatch"));
        assert!(err.contains("gpu1"));
        assert!(err.contains("gpu2"));
        // Missing id when one is expected.
        let err = verify_worker_identity(Some("gpu1"), None, None, "gpu1").unwrap_err();
        assert!(err.contains("identity mismatch"));
        assert!(err.contains("got ''"));
    }

    #[test]
    fn warns_on_plaintext_node_tokens() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-node-auth-cfg");
        let p = dir.join("config.json");
        std::fs::write(
            &p,
            r#"{"nodes": {"gpu1": {"url": "http://h:1", "token": "secret"}, "gpu2": {"url": "http://h:2", "token_env": "T2"}}}"#,
        )
        .unwrap();
        let warn = check_nodes_for_plaintext_tokens(&p).unwrap();
        assert!(warn.contains("gpu1"));
        assert!(!warn.contains("gpu2"));
        assert!(
            !warn.contains("secret"),
            "warning must not leak the token value"
        );
        std::fs::write(
            &p,
            r#"{"nodes": {"gpu1": {"url": "http://h:1", "token_env": "T1"}}}"#,
        )
        .unwrap();
        assert!(check_nodes_for_plaintext_tokens(&p).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
