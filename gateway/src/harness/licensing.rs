// gateway/src/harness/licensing.rs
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
