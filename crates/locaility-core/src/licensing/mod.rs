// crates/locaility-core/src/licensing/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared model and harness licensing registry, base-family license intersection
//! (preventing quantized GGUF license laundering), tiered local consent persistence
//! (`<state_dir>/license_consents.json`), and `.license.json` weight sidecars.

pub mod consent;
pub mod registry;
pub mod sidecar;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[allow(unused_imports)]
pub use consent::{
    ensure_harness_consent_subject, ensure_lan_staging_consent, ensure_model_consent, has_consent,
    load_consents, record_consent, ConsentMethod, ConsentRecord, ConsentRequiredError,
    ConsentSubjectKind, HarnessConsentSubject,
};
#[allow(unused_imports)]
pub use registry::{
    canonical_license_meta, infer_family_license_from_text, intersect_model_licenses,
    normalize_hf_license_token, CanonicalLicenseMeta, CommercialUsePosture, ModelHarnessHints,
    ModelLicensing, RedistributionPosture, ResolvedModelLicense, ALLOWED_LICENSE_IDS,
    INFORMATIONAL_DISCLAIMER,
};
#[allow(unused_imports)]
pub use sidecar::{
    decode_sidecar_header_b64, encode_sidecar_header_b64, read_weight_sidecar,
    sidecar_path_for_weight, write_weight_sidecar, WeightLicenseSidecar, MAX_SIDECAR_HEADER_BYTES,
};
