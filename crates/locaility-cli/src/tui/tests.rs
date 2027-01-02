// crates/locaility-cli/src/tui/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for `locaility tui` 80-column tab rendering, blind secret
//! hygiene, keyboard state machine, and non-TTY / `--once` fallback.

use std::fs;

use serde_json::json;

use super::render::render_frame;
use super::{
    cmd_tui_sync, collect_local_tui_data, KeyInput, TuiAction, TuiData, TuiHarnessRow, TuiState,
    TuiTab,
};
use crate::cli_top::Snapshot;
use crate::kit::test_env::unique_temp_dir;
use crate::secrets_store::{store_vault_entry_with_provider, KeyringProvider};

struct LocalVaultOnly;
impl KeyringProvider for LocalVaultOnly {
    fn tool_name(&self) -> Option<&str> {
        None
    }
    fn is_available(&self) -> bool {
        false
    }
    fn store(&self, _: &str, _: &str) -> Result<(), String> {
        Err("off".into())
    }
    fn lookup(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn delete(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
}

fn sample_data(dir: &std::path::Path) -> TuiData {
    fs::write(
        dir.join("config.json"),
        serde_json::to_vec_pretty(&json!({
            "default_model": "auto",
            "models": {
                "qwen3-coder-30b": {"tier": "large", "memory_gib": 18.5},
                "qwen2.5-coder-7b": {"tier": "small", "memory_gib": 5.2}
            },
            "harness": {"id": "auto"}
        }))
        .unwrap(),
    )
    .unwrap();
    store_vault_entry_with_provider(
        dir,
        "HF_TOKEN",
        "hf_tui_secret_never_leak_123",
        &LocalVaultOnly,
    )
    .unwrap();

    let top = Snapshot {
        health: Some(json!({"status": "ok", "version": "0.24.0", "queued": 1})),
        slots: Some(json!({"slots": [
            {"name": "gpu0", "model": "qwen3-coder-30b", "state": "ready", "in_flight": 1, "idle_for_s": 0}
        ]})),
        queue: Some(json!({"models": {}})),
        usage: Some(json!({
            "local_requests": 19,
            "skipped": 1,
            "local_ratio": 0.95,
            "avg_tok_s": 142.4,
            "warm_hit_pct": 88.0,
            "est_cloud_saved_usd": 0.4215
        })),
    };
    let mut data = collect_local_tui_data(dir, top);
    data.harnesses = vec![
        TuiHarnessRow {
            id: "opencode".to_string(),
            name: "OpenCode".to_string(),
            tier: "recommended".to_string(),
            installed: true,
            wired: true,
            installable: true,
        },
        TuiHarnessRow {
            id: "aider".to_string(),
            name: "Aider".to_string(),
            tier: "verified".to_string(),
            installed: false,
            wired: false,
            installable: true,
        },
    ];
    data
}

#[test]
fn renders_all_three_tabs_within_80_columns_without_leaking_secrets() {
    let dir = unique_temp_dir("locaility-tui-render");
    let data = sample_data(&dir);

    for (tab, expected_marker) in [
        (TuiTab::Slots, "gpu0"),
        (TuiTab::Models, "qwen3-coder-30b"),
        (TuiTab::Harnesses, "HF_TOKEN"),
    ] {
        let state = TuiState {
            tab,
            cursor: 0,
            status_msg: None,
        };
        let frame = render_frame(&state, &data, 80);
        assert!(
            frame.contains(expected_marker),
            "tab {tab:?} missing '{expected_marker}':\n{frame}"
        );
        assert!(
            !frame.contains("hf_tui_secret_never_leak_123"),
            "secret leaked in TUI frame:\n{frame}"
        );
        for line in frame.lines() {
            let width = line.chars().count();
            assert!(
                width <= 80,
                "line exceeded 80 columns ({width} chars): {line}"
            );
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn keyboard_state_machine_switches_tabs_moves_cursor_toggles_auto_and_quits() {
    let dir = unique_temp_dir("locaility-tui-keys");
    let data = sample_data(&dir);
    let mut st = TuiState::default();
    assert_eq!(st.tab, TuiTab::Slots);

    assert_eq!(st.handle_key(KeyInput::Tab, &data), TuiAction::None);
    assert_eq!(st.tab, TuiTab::Models);
    assert_eq!(
        st.handle_key(KeyInput::Char('a'), &data),
        TuiAction::SetAutoModel
    );

    assert_eq!(st.handle_key(KeyInput::Char('3'), &data), TuiAction::None);
    assert_eq!(st.tab, TuiTab::Harnesses);
    assert_eq!(st.cursor, 0);
    assert_eq!(
        st.handle_key(KeyInput::Char('w'), &data),
        TuiAction::WireSelectedHarness("opencode".to_string())
    );

    assert_eq!(st.handle_key(KeyInput::Down, &data), TuiAction::None);
    assert_eq!(st.cursor, 1);
    assert_eq!(
        st.handle_key(KeyInput::Enter, &data),
        TuiAction::InstallSelectedHarness("aider".to_string())
    );
    assert_eq!(st.handle_key(KeyInput::Up, &data), TuiAction::None);
    assert_eq!(st.cursor, 0);
    assert_eq!(st.handle_key(KeyInput::Char('j'), &data), TuiAction::None);
    assert_eq!(st.cursor, 1);
    assert_eq!(
        st.handle_key(KeyInput::Char('i'), &data),
        TuiAction::InstallSelectedHarness("aider".to_string())
    );
    assert_eq!(
        st.handle_key(KeyInput::Char('a'), &data),
        TuiAction::SetAutoHarness
    );
    assert_eq!(st.handle_key(KeyInput::Esc, &data), TuiAction::Quit);
    assert_eq!(st.handle_key(KeyInput::Char('q'), &data), TuiAction::Quit);

    // [x] on Slots tab aborts selected slot when in_flight > 0, and reports idle message when 0.
    let mut busy_data = sample_data(&dir);
    busy_data.top.slots = Some(serde_json::json!({
        "slots": [
            {"name": "worker-gpu", "state": "ready", "model": "qwen3-4b", "in_flight": 1},
            {"name": "local-gpu", "state": "ready", "model": "qwen4", "in_flight": 0}
        ]
    }));
    let mut st_slots = TuiState::default();
    assert_eq!(
        st_slots.handle_key(KeyInput::Char('x'), &busy_data),
        TuiAction::AbortSelectedSlot("worker-gpu".to_string())
    );
    assert_eq!(
        st_slots.handle_key(KeyInput::Down, &busy_data),
        TuiAction::None
    );
    assert_eq!(
        st_slots.handle_key(KeyInput::Char('x'), &busy_data),
        TuiAction::None
    );
    assert!(st_slots
        .status_msg
        .as_deref()
        .is_some_and(|m| m.contains("no active generation")));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_tui_help_and_once_mode_exit_cleanly_without_raw_tty() {
    let dir = unique_temp_dir("locaility-tui-cli");
    fs::write(
        dir.join("config.json"),
        b"{\"runtime\":\"static\",\"gateway\":{\"host\":\"127.0.0.1\",\"port\":59996}}\n",
    )
    .unwrap();

    assert_eq!(cmd_tui_sync(&["--help".into()], &dir), 0);
    // --once with --tab harnesses renders local harnesses snapshot and exits 0 even when gateway is offline.
    assert_eq!(
        cmd_tui_sync(&["--once".into(), "--tab".into(), "harnesses".into()], &dir),
        0
    );

    let _ = fs::remove_dir_all(&dir);
}
