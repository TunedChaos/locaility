// gateway/src/runtime/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::proc::parse_tasklist_csv_alive;

#[test]
fn matching_row_is_alive() {
    let out = "\"llama-server.exe\",\"1234\",\"Console\",\"1\",\"100,000 K\"\r\n";
    assert!(parse_tasklist_csv_alive(out, 1234));
    assert!(!parse_tasklist_csv_alive(out, 9999));
}

#[test]
fn info_no_tasks_is_not_alive() {
    let out = "INFO: No tasks are running which match the specified criteria.\r\n";
    assert!(!parse_tasklist_csv_alive(out, 1234));
}

#[test]
fn blank_output_is_not_alive() {
    assert!(!parse_tasklist_csv_alive("", 1234));
    assert!(!parse_tasklist_csv_alive("\r\n", 1234));
}

/// A tracked child must be reaped when stopped: without tracking, the
/// zombie keeps answering kill(pid, 0) and stop_pid() waits out its full
/// 60s+10s timeout before giving up.
#[cfg(unix)]
#[test]
fn stop_pid_reaps_tracked_child_quickly() {
    use super::{pid_alive, stop_pid, track_child};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let child = Command::new("sleep")
        .arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn sleep 30");
    let pid = child.id() as i64;
    track_child(child);
    let start = Instant::now();
    stop_pid(pid);
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "stop_pid took {elapsed:?}; zombie child was not reaped"
    );
    assert!(!pid_alive(pid), "child still reported alive after stop_pid");
}

/// Issue #60: effective_load_memory_gib prefers memory_gib over size_gib and
/// returns None (a 0 GiB need) when neither is a positive finite number.
#[test]
fn effective_load_memory_prefers_memory_gib() {
    use crate::config::ModelSpec;
    let model = ModelSpec {
        memory_gib: 12.0,
        size_gib: Some(7.5),
        ..Default::default()
    };
    assert_eq!(super::effective_load_memory_gib("m", &model), Some(12.0));
}

#[test]
fn effective_load_memory_falls_back_to_size_gib() {
    use crate::config::ModelSpec;
    let model = ModelSpec {
        memory_gib: 0.0,
        size_gib: Some(7.5),
        ..Default::default()
    };
    assert_eq!(super::effective_load_memory_gib("m", &model), Some(7.5));
}

#[test]
fn effective_load_memory_returns_none_when_unset() {
    use crate::config::ModelSpec;
    let model = ModelSpec {
        memory_gib: 0.0,
        size_gib: None,
        ..Default::default()
    };
    assert_eq!(super::effective_load_memory_gib("m", &model), None);
}

#[test]
fn disk_offload_preset_enables_mmap_and_strips_conflicting_flags() {
    use std::collections::BTreeMap;

    use serde_json::json;

    use crate::config::{Config, ModelSpec};

    let mut cfg = Config::default();
    cfg.models.insert(
        "huge-moe".into(),
        ModelSpec {
            source: Some("org/Huge-MoE-GGUF:Q4_K_M".into()),
            allow_disk_offload: true,
            preset: BTreeMap::from([
                ("no-mmap".into(), json!(true)),
                ("mlock".into(), json!(true)),
                ("mmap".into(), json!(false)),
                ("n-gpu-layers".into(), json!(24)),
            ]),
            ..Default::default()
        },
    );
    cfg.models.insert(
        "ollama-ext".into(),
        ModelSpec {
            url: Some("http://127.0.0.1:11434".into()),
            api_model: Some("qwen2.5-coder:32b".into()),
            ..Default::default()
        },
    );
    let ini = super::render_models_ini(&cfg);
    assert!(ini.contains("[huge-moe]"), "missing offload section: {ini}");
    assert!(ini.contains("mmap = true"), "mmap must be forced on: {ini}");
    assert!(!ini.contains("no-mmap"), "no-mmap must be stripped: {ini}");
    assert!(!ini.contains("mlock"), "mlock must be stripped: {ini}");
    assert!(
        !ini.contains("[ollama-ext]"),
        "external URL models must be omitted from models.ini: {ini}"
    );
    assert!(
        super::is_downloaded(cfg.models.get("ollama-ext").unwrap()),
        "external URL models should report ready without local weight download"
    );
    let cpu_ini = super::render_slot_models_ini(&cfg, "huge-moe");
    assert!(cpu_ini.contains("mmap = true"));
    assert!(!cpu_ini.contains("no-mmap"));
    assert!(super::render_slot_models_ini(&cfg, "ollama-ext").is_empty());
}
