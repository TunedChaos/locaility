// gateway/src/facets/taxonomy.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hierarchical capability taxonomy lookup and open-ended facet resolution,
//! backed by the seed catalog in `taxonomy_seeds.rs`.

use super::{sanitize_slug, FacetPath, Modality};
use crate::selector::Tier;

pub use super::taxonomy_seeds::SEED_FACETS;
pub use super::taxonomy_seeds_ext::EXTENDED_SEED_FACETS;

/// Iterator across all built-in seed facets (core + extended multi-registry definitions).
pub fn all_seed_facets() -> impl Iterator<Item = &'static SeedFacet> {
    SEED_FACETS.iter().chain(EXTENDED_SEED_FACETS.iter())
}

/// Built-in metadata for a well-known facet in the seed ontology.
#[derive(Debug, Clone, Copy)]
pub struct SeedFacet {
    pub path: &'static str,
    pub default_tier: Tier,
    pub required_modalities: &'static [Modality],
    pub hf_pipeline: &'static str,
    pub aliases: &'static [&'static str],
}

/// Look up an exact seed facet by its canonical path.
pub fn lookup_seed_facet(path: &str) -> Option<&'static SeedFacet> {
    let norm = path.trim().to_ascii_lowercase();
    all_seed_facets().find(|f| f.path == norm)
}

/// Resolve an arbitrary free-form task, role, tag, or user specialty string into
/// a canonical `FacetPath` (matching a known seed path/alias first, or preserving
/// open-ended slash paths / `specialty/<slug>` paths so new niches never hit a wall).
pub fn resolve_freeform_facet(raw: &str) -> Option<(FacetPath, Option<&'static SeedFacet>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();

    // 1. Exact path match in seed ontology.
    if let Some(seed) = lookup_seed_facet(&lower) {
        if let Some(fp) = FacetPath::parse(seed.path) {
            return Some((fp, Some(seed)));
        }
    }

    // 2. Explicit hierarchical path supplied by caller (e.g. "code/lang/elixir" or "art-2d/style/ukiyo-e").
    if lower.contains('/') || lower.contains(':') {
        if let Some(fp) = FacetPath::parse(&lower) {
            let seed =
                lookup_seed_facet(fp.as_str()).or_else(|| lookup_seed_facet(fp.root_domain()));
            return Some((fp, seed));
        }
    }

    // 3. Alias or phrase match (prefer longest matching alias so specific leaves beat generic roots).
    let mut best_match: Option<(&'static SeedFacet, usize)> = None;
    for seed in all_seed_facets() {
        for &alias in seed.aliases {
            if lower == alias || contains_token_phrase(&lower, alias) {
                let weight = alias.len() * 2 + if lower == alias { 100 } else { 0 };
                if best_match.is_none_or(|(_, b)| weight > b) {
                    best_match = Some((seed, weight));
                }
            }
        }
    }
    if let Some((seed, _)) = best_match {
        if let Some(fp) = FacetPath::parse(seed.path) {
            return Some((fp, Some(seed)));
        }
    }

    // 4. Open-ended specialty slug: keep novel single-token/phrase specialties addressable!
    let slug = sanitize_slug(&lower);
    if slug.is_empty() {
        return None;
    }
    if matches!(
        slug.as_str(),
        "small" | "medium" | "large" | "auto" | "general"
    ) {
        return FacetPath::parse("general").map(|fp| (fp, None));
    }
    FacetPath::parse(&format!("specialty/{slug}")).map(|fp| (fp, None))
}

pub(crate) fn contains_token_phrase(haystack_lower: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() || needle_lower.len() > haystack_lower.len() {
        return false;
    }
    let hb = haystack_lower.as_bytes();
    let nb = needle_lower.as_bytes();
    let mut start = 0;
    while let Some(offset) = haystack_lower[start..].find(needle_lower) {
        let idx = start + offset;
        let end = idx + nb.len();
        let left_ok = idx == 0 || !hb[idx - 1].is_ascii_alphanumeric();
        let right_ok = end == hb.len() || !hb[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
        if start >= hb.len() {
            break;
        }
    }
    false
}
