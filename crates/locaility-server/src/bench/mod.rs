// crates/locaility-server/src/bench/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Live server, idle micro-probe, hardware calibration, raw/served speed
//! benchmarks, role promotion, and Pareto model trials for `locaility-server`.

pub mod auto_probe;
pub mod auto_probe_facets;
pub mod calibrate;
pub mod calibrate_fleet;
pub mod calibrate_record;
pub mod ladder;
#[cfg(test)]
mod media_probe_3d_video_tests;
pub mod promote;
pub mod speed;
pub mod speed_export;
pub mod speed_parse;
pub mod speed_raw;
pub mod speed_render;
pub mod speed_safety;
pub mod speed_served;
pub mod trial;

pub use locaility_domain::bench::{
    energy_window, media_probe, media_probe_3d_video, report, speed_store, store, stream, suites,
    task_verify, verify,
};
