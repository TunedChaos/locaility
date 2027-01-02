// crates/locaility-domain/src/facets/taxonomy.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hierarchical capability taxonomy lookup and open-ended facet resolution,
//! backed by the declarative catalog in `rules/facets.json` and optional
//! `~/.config/locaility/facets.d/*.json` drop-ins.

use super::catalog::{live_facet_catalog, FacetCatalogEntry};
use super::{sanitize_slug, FacetPath};

/// Look up an exact facet entry in an explicit catalog slice.
pub fn lookup_catalog_facet<'a>(
    path: &str,
    catalog: &'a [FacetCatalogEntry],
) -> Option<&'a FacetCatalogEntry> {
    let norm = path.trim().to_ascii_lowercase();
    catalog.iter().find(|f| f.path == norm)
}

/// Look up an exact facet entry in the live catalog (embedded + `facets.d` drop-ins).
pub fn lookup_seed_facet(path: &str) -> Option<FacetCatalogEntry> {
    let norm = path.trim().to_ascii_lowercase();
    live_facet_catalog().into_iter().find(|f| f.path == norm)
}

/// Resolve an arbitrary free-form task, role, tag, or user specialty string
/// against a provided `catalog` slice.
pub fn resolve_freeform_facet_with_catalog<'a>(
    raw: &str,
    catalog: &'a [FacetCatalogEntry],
) -> Option<(FacetPath, Option<&'a FacetCatalogEntry>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();

    // 1. Exact path match in ontology.
    if let Some(seed) = lookup_catalog_facet(&lower, catalog) {
        if let Some(fp) = FacetPath::parse(&seed.path) {
            return Some((fp, Some(seed)));
        }
    }

    // 2. Explicit hierarchical path supplied by caller (e.g. "code/lang/elixir" or "art-2d/traditional/ukiyo-e").
    if lower.contains('/') || lower.contains(':') {
        if let Some(fp) = FacetPath::parse(&lower) {
            let seed = lookup_catalog_facet(fp.as_str(), catalog);
            return Some((fp, seed));
        }
    }

    // 3. Alias or phrase match (prefer longest matching alias so specific leaves beat generic roots).
    let mut best_match: Option<(&'a FacetCatalogEntry, usize)> = None;
    for seed in catalog {
        for alias in &seed.aliases {
            if lower == *alias || contains_token_phrase(&lower, alias) {
                let weight = alias.len() * 2 + if lower == *alias { 100 } else { 0 };
                if best_match.is_none_or(|(_, b)| weight > b) {
                    best_match = Some((seed, weight));
                }
            }
        }
    }
    if let Some((seed, _)) = best_match {
        if let Some(fp) = FacetPath::parse(&seed.path) {
            return Some((fp, Some(seed)));
        }
    }

    // 4. Open-ended specialty slug: keep novel single-token/phrase specialties addressable.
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

/// Resolve an arbitrary free-form task, role, tag, or user specialty string into
/// a canonical `FacetPath` against the live catalog (`rules/facets.json` + `facets.d`).
pub fn resolve_freeform_facet(raw: &str) -> Option<(FacetPath, Option<FacetCatalogEntry>)> {
    let cat = live_facet_catalog();
    let (fp, entry_opt) = resolve_freeform_facet_with_catalog(raw, &cat)?;
    Some((fp, entry_opt.cloned()))
}

pub fn contains_token_phrase(haystack_lower: &str, needle_lower: &str) -> bool {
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
