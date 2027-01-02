// crates/locaility-core/src/licensing/consent.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tiered local consent store (`<state_dir>/license_consents.json`, `0600`) for
//! non-permissive/community-threshold/non-commercial models, proprietary or
//! source-available harnesses, and same-entity LAN cluster staging.

use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::clock;
use crate::kit;

use super::registry::{CommercialUsePosture, RedistributionPosture, ResolvedModelLicense};

pub const CONSENTS_FILE: &str = "license_consents.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsentSubjectKind {
    Model,
    Harness,
    LanClusterStaging,
}

impl ConsentSubjectKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Harness => "harness",
            Self::LanClusterStaging => "lan_cluster_staging",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsentMethod {
    CliFlag,
    InteractivePrompt,
    ApiConfirmation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsentRecord {
    pub subject_kind: ConsentSubjectKind,
    pub subject_id: String,
    pub license_id: String,
    pub accepted_at: String,
    pub method: ConsentMethod,
    #[serde(default)]
    pub same_entity_cluster: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ConsentStoreFile {
    #[serde(default = "default_schema_v1")]
    schema_version: u32,
    #[serde(default)]
    records: Vec<ConsentRecord>,
}

fn default_schema_v1() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConsentRequiredError {
    pub code: &'static str,
    pub subject_kind: &'static str,
    pub subject_id: String,
    pub license_id: String,
    pub display_name: String,
    pub official_url: String,
    pub message: String,
    pub cli_hint: String,
}

pub fn load_consents(state_dir: &Path) -> Vec<ConsentRecord> {
    let path = state_dir.join(CONSENTS_FILE);
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str::<ConsentStoreFile>(&raw)
        .map(|f| f.records)
        .unwrap_or_default()
}

pub fn has_consent(
    state_dir: &Path,
    kind: ConsentSubjectKind,
    subject_id: &str,
    license_id: &str,
) -> bool {
    let needle_subj = subject_id.trim();
    let needle_lic = license_id.trim();
    load_consents(state_dir).into_iter().any(|r| {
        r.subject_kind == kind
            && (r.subject_id.eq_ignore_ascii_case(needle_subj) || r.subject_id == "*")
            && r.license_id.eq_ignore_ascii_case(needle_lic)
    })
}

pub fn record_consent(
    state_dir: &Path,
    kind: ConsentSubjectKind,
    subject_id: &str,
    license_id: &str,
    method: ConsentMethod,
    same_entity_cluster: bool,
) -> Result<ConsentRecord, String> {
    let mut records = load_consents(state_dir);
    let now = clock::utc_now_iso();
    let rec = ConsentRecord {
        subject_kind: kind,
        subject_id: subject_id.trim().to_string(),
        license_id: license_id.trim().to_string(),
        accepted_at: now,
        method,
        same_entity_cluster,
    };
    records.retain(|r| {
        !(r.subject_kind == kind
            && r.subject_id.eq_ignore_ascii_case(&rec.subject_id)
            && r.license_id.eq_ignore_ascii_case(&rec.license_id))
    });
    records.push(rec.clone());
    let file = ConsentStoreFile {
        schema_version: 1,
        records,
    };
    let text = serde_json::to_string_pretty(&file)
        .map_err(|e| format!("serialize license consents: {e}"))?;
    kit::atomic_write_private(
        &state_dir.join(CONSENTS_FILE),
        format!("{text}\n").as_bytes(),
    )?;
    Ok(rec)
}

thread_local! {
    static TEST_TTY_PROMPT_REPLY: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[doc(hidden)]
pub fn set_test_tty_prompt_reply(val: Option<bool>) {
    TEST_TTY_PROMPT_REPLY.with(|c| c.set(val));
}

fn prompt_tty_accept(banner: &str) -> bool {
    if let Some(sim) = TEST_TTY_PROMPT_REPLY.with(|c| c.get()) {
        return sim;
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return false;
    }
    println!("{banner}");
    print!("  Acknowledge upstream terms and user responsibility? [y/N]: ");
    let _ = io::stdout().flush();
    let mut line = String::new();
    if io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Enforce tiered consent for downloading a model when `resolved.requires_explicit_consent`
/// is true. Permissive licenses (`Apache-2.0`, `MIT`, `BSD-*`, `CC0-1.0`) pass immediately.
pub fn ensure_model_consent(
    state_dir: &Path,
    repo_id: &str,
    capability: &str,
    resolved: &ResolvedModelLicense,
    accept_flag: bool,
    method_if_flag: ConsentMethod,
    allow_tty_prompt: bool,
) -> Result<(), Box<ConsentRequiredError>> {
    if !resolved.requires_explicit_consent {
        return Ok(());
    }
    if has_consent(
        state_dir,
        ConsentSubjectKind::Model,
        repo_id,
        &resolved.license_id,
    ) {
        return Ok(());
    }
    if accept_flag {
        let _ = record_consent(
            state_dir,
            ConsentSubjectKind::Model,
            repo_id,
            &resolved.license_id,
            method_if_flag,
            false,
        );
        return Ok(());
    }
    let banner = format!(
        "Model '{}' carries upstream license: {} ({})\n  Terms URL: {}\n  Summary: {}\n  Notice: Tuned Chaos LLC does not distribute weights or grant rights under third-party model licenses.",
        repo_id, resolved.display_name, resolved.license_id, resolved.official_url, resolved.summary
    );
    if allow_tty_prompt && prompt_tty_accept(&banner) {
        let _ = record_consent(
            state_dir,
            ConsentSubjectKind::Model,
            repo_id,
            &resolved.license_id,
            ConsentMethod::InteractivePrompt,
            false,
        );
        return Ok(());
    }
    let cap_flag = if capability.trim().is_empty() {
        String::new()
    } else {
        format!(" --capability {capability}")
    };
    let cli_hint = format!("llm-find get {repo_id}{cap_flag} --download --yes --accept-license");
    Err(Box::new(ConsentRequiredError {
        code: "license_consent_required",
        subject_kind: ConsentSubjectKind::Model.as_str(),
        subject_id: repo_id.to_string(),
        license_id: resolved.license_id.clone(),
        display_name: resolved.display_name.clone(),
        official_url: resolved.official_url.clone(),
        message: format!(
            "model '{}' uses {} ({}): {}. Acknowledge upstream terms once with --accept-license (or accept_license: true).",
            repo_id, resolved.display_name, resolved.official_url, resolved.summary
        ),
        cli_hint,
    }))
}

/// Minimal harness metadata needed to evaluate and persist explicit user consent.
#[derive(Debug, Clone, Copy)]
pub struct HarnessConsentSubject<'a> {
    pub id: &'a str,
    pub display_name: &'a str,
    pub requires_explicit_consent: bool,
    pub spdx_id: Option<&'a str>,
    pub copyright_owner: Option<&'a str>,
    pub license_url: Option<&'a str>,
    pub tos_notice: Option<&'a str>,
}

/// Enforce tiered consent before installing or wiring a non-permissive, copyleft,
/// source-available, or proprietary coding harness.
pub fn ensure_harness_consent_subject(
    state_dir: &Path,
    subj: HarnessConsentSubject<'_>,
    accept_flag: bool,
    method_if_flag: ConsentMethod,
    allow_tty_prompt: bool,
) -> Result<(), Box<ConsentRequiredError>> {
    if !subj.requires_explicit_consent {
        return Ok(());
    }
    let spdx = subj.spdx_id.unwrap_or("Custom");
    let owner = subj.copyright_owner.unwrap_or("upstream publisher");
    let url = subj
        .license_url
        .unwrap_or("https://github.com/TunedChaos/locaility/blob/main/ATTRIBUTIONS.md");
    let tos = subj
        .tos_notice
        .unwrap_or("Subject to upstream publisher license and Terms of Service.");

    if has_consent(state_dir, ConsentSubjectKind::Harness, subj.id, spdx) {
        return Ok(());
    }
    if accept_flag {
        let _ = record_consent(
            state_dir,
            ConsentSubjectKind::Harness,
            subj.id,
            spdx,
            method_if_flag,
            false,
        );
        return Ok(());
    }
    let banner = format!(
        "Harness '{}' ({}) is third-party user-fetched software.\n  Publisher: {}\n  License / Terms: {} ({})\n  Boundary: {}",
        subj.display_name, subj.id, owner, spdx, url, tos
    );
    if allow_tty_prompt && prompt_tty_accept(&banner) {
        let _ = record_consent(
            state_dir,
            ConsentSubjectKind::Harness,
            subj.id,
            spdx,
            ConsentMethod::InteractivePrompt,
            false,
        );
        return Ok(());
    }
    let cli_hint = format!(
        "locaility harness select {} --install --accept-license",
        subj.id
    );
    Err(Box::new(ConsentRequiredError {
        code: "license_consent_required",
        subject_kind: ConsentSubjectKind::Harness.as_str(),
        subject_id: subj.id.to_string(),
        license_id: spdx.to_string(),
        display_name: format!("{} ({spdx})", subj.display_name),
        official_url: url.to_string(),
        message: format!(
            "harness '{}' ({spdx}, {owner}): {tos} Acknowledge once with --accept-license (or accept_license: true).",
            subj.id
        ),
        cli_hint,
    }))
}

/// Gate LAN worker staging (`POST /models/stage` and `POST /admin/nodes/{name}/stage`):
/// - `Prohibited` redistribution is rejected outright (`redistribution_prohibited`).
/// - `Restricted` redistribution or `NonCommercial` use requires one-time `same_entity_cluster`
///   confirmation (`cluster_attestation_required`).
/// - `Permissive` and `WithNotice` pass immediately (accompanying `.license.json` sidecar
///   satisfies notice preservation).
pub fn ensure_lan_staging_consent(
    state_dir: &Path,
    model_name: &str,
    resolved: &ResolvedModelLicense,
    same_entity_flag: bool,
    method_if_flag: ConsentMethod,
) -> Result<(), Box<ConsentRequiredError>> {
    if resolved.redistribution == RedistributionPosture::Prohibited {
        return Err(Box::new(ConsentRequiredError {
            code: "redistribution_prohibited",
            subject_kind: ConsentSubjectKind::LanClusterStaging.as_str(),
            subject_id: model_name.to_string(),
            license_id: resolved.license_id.clone(),
            display_name: resolved.display_name.clone(),
            official_url: resolved.official_url.clone(),
            message: format!(
                "model '{}' ({}) prohibits weight redistribution across machines; download directly on the target worker node instead.",
                model_name, resolved.display_name
            ),
            cli_hint: "POST /admin/nodes/<worker>/download".to_string(),
        }));
    }
    let needs_cluster_attestation = resolved.redistribution == RedistributionPosture::Restricted
        || resolved.commercial_use == CommercialUsePosture::NonCommercial
        || (resolved.license_id != "unlisted"
            && resolved.commercial_use == CommercialUsePosture::CustomReview);
    if !needs_cluster_attestation {
        return Ok(());
    }
    let already = load_consents(state_dir).into_iter().any(|r| {
        r.subject_kind == ConsentSubjectKind::LanClusterStaging
            && (r.subject_id.eq_ignore_ascii_case(model_name) || r.subject_id == "*")
            && r.license_id.eq_ignore_ascii_case(&resolved.license_id)
            && r.same_entity_cluster
    });
    if already {
        return Ok(());
    }
    if same_entity_flag {
        let _ = record_consent(
            state_dir,
            ConsentSubjectKind::LanClusterStaging,
            model_name,
            &resolved.license_id,
            method_if_flag,
            true,
        );
        return Ok(());
    }
    Err(Box::new(ConsentRequiredError {
        code: "cluster_attestation_required",
        subject_kind: ConsentSubjectKind::LanClusterStaging.as_str(),
        subject_id: model_name.to_string(),
        license_id: resolved.license_id.clone(),
        display_name: resolved.display_name.clone(),
        official_url: resolved.official_url.clone(),
        message: format!(
            "model '{}' uses {} ({}), which restricts third-party redistribution or commercial use. Confirm that both nodes belong to the same legal entity/household and comply with upstream terms via same_entity_cluster: true (or --same-entity-cluster).",
            model_name, resolved.display_name, resolved.official_url
        ),
        cli_hint: "--same-entity-cluster".to_string(),
    }))
}
