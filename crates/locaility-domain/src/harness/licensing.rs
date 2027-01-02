// crates/locaility-domain/src/harness/licensing.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Structured upstream SPDX license, publisher attribution, user-fetched
//! redistribution boundary, and vendor Terms-of-Service metadata for cataloged
//! coding harnesses (`rules/harnesses.json`).

use serde::{Deserialize, Serialize};

fn default_redistribution_policy() -> String {
    "user_fetched_only".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct HarnessLicensing {
    pub spdx_id: String,
    pub copyright_owner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_url: Option<String>,
    #[serde(default = "default_redistribution_policy")]
    pub redistribution_policy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tos_notice: Option<String>,
}

pub fn harness_requires_explicit_consent(entry: &super::HarnessEntry) -> bool {
    entry.rubric.license_class != super::LicenseClass::OpenSource
        || entry
            .licensing
            .as_ref()
            .and_then(|l| l.tos_notice.as_deref())
            .is_some_and(|s| !s.trim().is_empty())
}

pub fn ensure_harness_consent(
    state_dir: &std::path::Path,
    entry: &super::HarnessEntry,
    accept_flag: bool,
    method_if_flag: crate::licensing::ConsentMethod,
    allow_tty_prompt: bool,
) -> Result<(), Box<crate::licensing::ConsentRequiredError>> {
    let display = entry.display_name();
    let subj = crate::licensing::HarnessConsentSubject {
        id: &entry.id,
        display_name: display,
        requires_explicit_consent: harness_requires_explicit_consent(entry),
        spdx_id: entry.licensing.as_ref().map(|l| l.spdx_id.as_str()),
        copyright_owner: entry.licensing.as_ref().map(|l| l.copyright_owner.as_str()),
        license_url: entry
            .licensing
            .as_ref()
            .and_then(|l| l.license_url.as_deref()),
        tos_notice: entry
            .licensing
            .as_ref()
            .and_then(|l| l.tos_notice.as_deref()),
    };
    crate::licensing::ensure_harness_consent_subject(
        state_dir,
        subj,
        accept_flag,
        method_if_flag,
        allow_tty_prompt,
    )
}
