// crates/locaility-domain/src/bench/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared benchmark SQLite stores (`store`, `speed_store`), suite definitions,
//! deterministic output verifiers, streaming probe runners, and energy windows.

pub mod energy_window;
pub mod media_probe;
pub mod media_probe_3d_video;
pub mod report;
pub mod speed_store;
pub mod store;
pub mod stream;
pub mod suites;
pub mod task_verify;
pub mod verify;

pub mod speed_export {
    pub use locaility_core::scrub::{
        find_scrub_violations, load_extra_patterns, local_hostname, sanitize_string,
        verify_scrubbed,
    };
}
