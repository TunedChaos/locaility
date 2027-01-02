// crates/locaility-dashboard/src/lib.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Embedded SvelteKit + Tailwind v4 + DaisyUI v5 dashboard SPA bundle.
//!
//! Isolating `build.rs` inside this zero-dependency crate ensures Rust code
//! edits across `locaility-core`, `locaility-domain`, `locaility-server`,
//! `locaility-cli`, and `xtask` never re-run the Vite/SvelteKit build unless
//! files under `dashboard/` or `VERSION` change.

include!(concat!(env!("OUT_DIR"), "/dashboard_bundle.rs"));

/// Binary-search the sorted static asset table by clean POSIX relative path
/// (without a leading `/`), returning `(content_type, is_immutable, bytes)`.
pub fn lookup_asset(clean_path: &str) -> Option<(&'static str, bool, &'static [u8])> {
    let idx = ASSETS
        .binary_search_by_key(&clean_path, |(rel, _, _, _)| *rel)
        .ok()?;
    let (_, content_type, is_immutable, bytes) = ASSETS[idx];
    Some((content_type, is_immutable, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_html_and_sorted_asset_lookup_are_present() {
        assert!(!FALLBACK_HTML.is_empty());
        assert!(!ASSETS.is_empty());
        for pair in ASSETS.windows(2) {
            assert!(
                pair[0].0 < pair[1].0,
                "ASSETS must be strictly sorted: {} vs {}",
                pair[0].0,
                pair[1].0
            );
        }
        let (first_path, expected_mime, expected_imm, expected_bytes) = ASSETS[0];
        let (mime, imm, bytes) = lookup_asset(first_path).expect("first asset resolves");
        assert_eq!(mime, expected_mime);
        assert_eq!(imm, expected_imm);
        assert_eq!(bytes.len(), expected_bytes.len());
    }
}
