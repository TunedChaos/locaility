// crates/locaility-domain/src/profiles/attestation.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Supply-chain SLSA v1 build-provenance verification for downloaded release
//! artifacts (`profiles-v1.json` and `locaility` binary archives).
//!
//! Delegates cryptographic Sigstore certificate and transparency-log checks to
//! `gh attestation verify` when the GitHub CLI is installed and authenticated.
//! Never executes during inference: invoked only from explicit download paths
//! (`locaility install`, `locaility update`, `llm-find get --download`, and
//! `locaility profile sync`).
//!
//! Fail-closed policy:
//! - Whenever `gh` is available and authenticated against the official upstream
//!   repository, a failed or missing SLSA attestation is always a hard error.
//! - When `require` is `true` (`--require-attestation` or
//!   `preferences.require_attestation`), any inability to verify provenance
//!   (custom mirror, missing `gh`, unauthenticated `gh`) also fails closed.

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

pub const GH_BIN: &str = "gh";
pub const GITHUB_HOST: &str = "github.com";
pub const GH_REMEDIATION: &str =
    "install GitHub CLI (https://cli.github.com), run 'gh auth login --hostname github.com', and retry";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttestationStatus {
    Verified,
    Skipped(String),
}

impl AttestationStatus {
    pub fn is_verified(&self) -> bool {
        matches!(self, Self::Verified)
    }

    pub fn skipped_reason(&self) -> Option<&str> {
        match self {
            Self::Verified => None,
            Self::Skipped(reason) => Some(reason.as_str()),
        }
    }
}

/// Return true when `cli_require` is set or `preferences.require_attestation`
/// in `<state_dir>/config.json` is truthy (`true`, non-zero integer, `"true"`,
/// `"on"`, or `"1"`).
pub fn is_attestation_required(state_dir: &Path, cli_require: bool) -> bool {
    if cli_require {
        return true;
    }
    let Ok(raw) = fs::read_to_string(state_dir.join("config.json")) else {
        return false;
    };
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    match doc.pointer("/preferences/require_attestation") {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => {
            let t = s.trim();
            t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("on") || t == "1"
        }
        _ => false,
    }
}

fn gh_available(gh_bin: &Path) -> bool {
    Command::new(gh_bin)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn gh_authenticated(gh_bin: &Path) -> bool {
    Command::new(gh_bin)
        .args(["auth", "status", "--hostname", GITHUB_HOST])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Verify a downloaded release artifact against its GitHub OIDC SLSA v1
/// provenance attestation (`--signer-workflow`, `--source-ref refs/heads/main`,
/// `--deny-self-hosted-runners`).
pub fn verify_github_release_artifact(
    artifact: &Path,
    expected_repo: &str,
    signer_workflow_rel: &str,
    using_custom_source: bool,
    require: bool,
) -> Result<AttestationStatus, String> {
    verify_github_release_artifact_with_bin(
        Path::new(GH_BIN),
        artifact,
        expected_repo,
        signer_workflow_rel,
        using_custom_source,
        require,
    )
}

pub fn verify_github_release_artifact_with_bin(
    gh_bin: &Path,
    artifact: &Path,
    expected_repo: &str,
    signer_workflow_rel: &str,
    using_custom_source: bool,
    require: bool,
) -> Result<AttestationStatus, String> {
    if using_custom_source {
        let msg = format!(
            "SLSA attestation unavailable for custom mirror or repository override (expected '{expected_repo}')"
        );
        if require {
            return Err(msg);
        }
        return Ok(AttestationStatus::Skipped(msg));
    }
    if !artifact.is_file() {
        return Err(format!(
            "attestation target file missing: {}",
            artifact.display()
        ));
    }
    if !gh_available(gh_bin) {
        let msg = format!("'{GH_BIN}' CLI not installed; {GH_REMEDIATION}");
        if require {
            return Err(msg);
        }
        return Ok(AttestationStatus::Skipped(msg));
    }
    if !gh_authenticated(gh_bin) {
        let msg = format!("'{GH_BIN}' CLI not authenticated for {GITHUB_HOST}; {GH_REMEDIATION}");
        if require {
            return Err(msg);
        }
        return Ok(AttestationStatus::Skipped(msg));
    }

    let workflow = format!(
        "{expected_repo}/{}",
        signer_workflow_rel.trim_start_matches('/')
    );
    let out = Command::new(gh_bin)
        .arg("attestation")
        .arg("verify")
        .arg(artifact)
        .arg("--hostname")
        .arg(GITHUB_HOST)
        .arg("--repo")
        .arg(expected_repo)
        .arg("--signer-workflow")
        .arg(&workflow)
        .arg("--source-ref")
        .arg("refs/heads/main")
        .arg("--deny-self-hosted-runners")
        .output()
        .map_err(|e| format!("failed to invoke '{GH_BIN} attestation verify': {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        } else {
            stderr
        };
        return Err(format!(
            "SLSA build-provenance verification failed for {}: {detail}",
            artifact.display()
        ));
    }
    Ok(AttestationStatus::Verified)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    struct Tmp(std::path::PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir()
                .join(format!("locaility-attest-{tag}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).expect("mkdir tmp");
            Self(p)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn preference_parsing_handles_bool_string_number_and_cli_override() {
        let empty = Tmp::new("empty");
        assert!(!is_attestation_required(&empty.0, false));
        assert!(is_attestation_required(&empty.0, true));

        for (raw, expected) in [
            (r#"{"preferences":{"require_attestation":true}}"#, true),
            (r#"{"preferences":{"require_attestation":1}}"#, true),
            (r#"{"preferences":{"require_attestation":"on"}}"#, true),
            (r#"{"preferences":{"require_attestation":"TRUE"}}"#, true),
            (r#"{"preferences":{"require_attestation":false}}"#, false),
            (r#"{"preferences":{"require_attestation":"off"}}"#, false),
            (r#"{invalid"#, false),
        ] {
            let d = Tmp::new("pref");
            fs::write(d.0.join("config.json"), raw).unwrap();
            assert_eq!(is_attestation_required(&d.0, false), expected, "raw={raw}");
        }
    }

    #[test]
    fn custom_source_skips_by_default_and_fails_closed_when_required() {
        let d = Tmp::new("mirror");
        let skipped = verify_github_release_artifact(
            &d.0.join("profiles-v1.json"),
            "TunedChaos/locaility-profiles",
            ".github/workflows/publish-bundle.yml",
            true,
            false,
        )
        .expect("non-strict custom mirror skips");
        assert!(!skipped.is_verified());
        assert!(skipped
            .skipped_reason()
            .unwrap_or("")
            .contains("custom mirror"));

        let err = verify_github_release_artifact(
            &d.0.join("profiles-v1.json"),
            "TunedChaos/locaility-profiles",
            ".github/workflows/publish-bundle.yml",
            true,
            true,
        )
        .expect_err("strict custom mirror must fail closed");
        assert!(err.contains("custom mirror"));
    }

    #[cfg(unix)]
    #[test]
    fn fake_gh_state_machine_enforces_github_com_hostname_and_fail_closed_transitions() {
        use std::os::unix::fs::PermissionsExt;

        let d = Tmp::new("gh-fsm");
        let artifact = d.0.join("profiles-v1.json");
        fs::write(&artifact, "{}\n").unwrap();

        let write_stub = |name: &str, body: &str| -> std::path::PathBuf {
            let p = d.0.join(name);
            fs::write(&p, body).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
            p
        };

        // 1. Missing gh binary: skips when require=false, errors with remediation when require=true.
        let missing = d.0.join("no-such-gh");
        let s1 = verify_github_release_artifact_with_bin(
            &missing,
            &artifact,
            "TunedChaos/locaility-profiles",
            ".github/workflows/publish-bundle.yml",
            false,
            false,
        )
        .expect("missing gh skips when not required");
        assert!(!s1.is_verified());
        let e1 = verify_github_release_artifact_with_bin(
            &missing,
            &artifact,
            "TunedChaos/locaility-profiles",
            ".github/workflows/publish-bundle.yml",
            false,
            true,
        )
        .expect_err("missing gh fails closed when required");
        assert!(e1.contains("not installed"));

        // 2. Installed gh that is NOT authenticated on github.com (requires --hostname github.com):
        let unauth_gh = write_stub(
            "gh-unauth",
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then exit 0; fi\nif [ \"$1\" = \"auth\" ] && [ \"$2\" = \"status\" ] && [ \"$3\" = \"--hostname\" ] && [ \"$4\" = \"github.com\" ]; then exit 1; fi\nexit 0\n",
        );
        let s2 = verify_github_release_artifact_with_bin(
            &unauth_gh,
            &artifact,
            "TunedChaos/locaility-profiles",
            ".github/workflows/publish-bundle.yml",
            false,
            false,
        )
        .expect("unauth github.com skips when not required");
        assert!(!s2.is_verified());
        let e2 = verify_github_release_artifact_with_bin(
            &unauth_gh,
            &artifact,
            "TunedChaos/locaility-profiles",
            ".github/workflows/publish-bundle.yml",
            false,
            true,
        )
        .expect_err("unauth github.com fails closed when required");
        assert!(e2.contains("not authenticated"));

        // 3. Authenticated on github.com, attestation verify fails -> MUST fail closed even when require=false!
        let bad_attest_gh = write_stub(
            "gh-bad-attest",
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then exit 0; fi\nif [ \"$1\" = \"auth\" ]; then exit 0; fi\necho 'tampered sigstore bundle' >&2\nexit 1\n",
        );
        let e3 = verify_github_release_artifact_with_bin(
            &bad_attest_gh,
            &artifact,
            "TunedChaos/locaility-profiles",
            ".github/workflows/publish-bundle.yml",
            false,
            false,
        )
        .expect_err("bad attestation must fail closed even when require=false");
        assert!(e3.contains("tampered sigstore bundle"));

        // 4. Authenticated on github.com, attestation verify requires --hostname github.com and exact workflow/ref flags:
        let ok_gh = write_stub(
            "gh-ok",
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then exit 0; fi\nif [ \"$1\" = \"auth\" ] && [ \"$3\" = \"--hostname\" ] && [ \"$4\" = \"github.com\" ]; then exit 0; fi\ncase \"$*\" in\n  *\"attestation verify\"*\"--hostname github.com\"*\"--repo TunedChaos/locaility-profiles\"*\"--signer-workflow TunedChaos/locaility-profiles/.github/workflows/publish-bundle.yml\"*\"--source-ref refs/heads/main\"*\"--deny-self-hosted-runners\"*) exit 0 ;;\nesac\necho \"unexpected args: $*\" >&2\nexit 1\n",
        );
        let s4 = verify_github_release_artifact_with_bin(
            &ok_gh,
            &artifact,
            "TunedChaos/locaility-profiles",
            ".github/workflows/publish-bundle.yml",
            false,
            false,
        )
        .expect("valid attestation succeeds");
        assert!(s4.is_verified());
    }
}
