// gateway/src/tui/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Interactive keyboard-driven terminal UI (`locaility tui`, `locaility top`,
//! `llm-use tui`, `llm-use top`) with RAII raw-mode terminal restoration,
//! `ISIG` + panic-hook safety, and `--once` / non-TTY snapshot fallback.

pub mod facets_tui;
pub mod render;
#[cfg(test)]
mod tests;

use std::io::{self, IsTerminal};
#[cfg(unix)]
use std::io::{Read, Write};
use std::path::Path;
#[cfg(unix)]
use std::sync::{Mutex, OnceLock};
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
use serde_json::json;
use serde_json::Value;

use crate::cli_kit::load_config_json;
use crate::cli_top::{poll_snapshot, render_top, Snapshot};
use crate::cli_use::{admin_headers, gateway_url};
use crate::config::Config;
use crate::harness::auto_select::{resolve_auto_harness_pool, AutoHarnessIntent};
#[cfg(unix)]
use crate::harness::intel_sync::load_verified_harness_intel;
#[cfg(unix)]
use crate::harness::prereqs::{ensure_prereqs_cli, run_cmd_with_augmented_path};
use crate::harness::upgrade_advisor::evaluate_uninstalled_upgrade;
use crate::harness::{detect_all, load_catalog, wire};
#[cfg(unix)]
use crate::harness::{find_graveyard_match, save_auto_selection};
#[cfg(unix)]
use crate::http_client;
#[cfg(unix)]
use crate::kit;
use crate::profiles::model_intel::load_verified_model_intel;
use crate::secrets_store::list_vault_entries;
use crate::selector::Tier;
#[cfg(unix)]
use crate::version;

const TUI_USAGE: &str =
    "usage: locaility tui [--once] [--interval N] [--tab slots|models|harnesses]
       locaility top [--once] [--interval N] [--tab slots|models|harnesses]
       llm-use tui   [--once] [--interval N] [--tab slots|models|harnesses]
       llm-use top   [--once] [--interval N] [--tab slots|models|harnesses]

Interactive keyboard-driven terminal UI for LocAIlity slots, queues, models,
44 coding harnesses (Auto mode, wiring, and interactive installs), and blind
secret_ref names. Automatically degrades to a single plain-text snapshot when
--once is passed or stdout is not a TTY.

Options:
  --once                       print one snapshot and exit (script-safe)
  --interval N                 seconds between live refreshes (default: 2, min: 1)
  --tab <slots|models|harnesses>  initial tab to display (default: slots)
  -h, --help                   show this help";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuiTab {
    Slots,
    Models,
    Harnesses,
}

impl TuiTab {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "slots" | "overview" | "queue" => Some(Self::Slots),
            "2" | "models" | "roi" => Some(Self::Models),
            "3" | "harnesses" | "harness" | "secrets" => Some(Self::Harnesses),
            _ => None,
        }
    }

    #[cfg(any(unix, test))]
    fn next(self) -> Self {
        match self {
            Self::Slots => Self::Models,
            Self::Models => Self::Harnesses,
            Self::Harnesses => Self::Slots,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TuiHarnessRow {
    pub id: String,
    pub name: String,
    pub tier: String,
    pub installed: bool,
    pub wired: bool,
    pub installable: bool,
}

#[derive(Debug, Default)]
pub struct TuiData {
    pub top: Snapshot,
    pub default_model: String,
    pub configured_models: Vec<(String, String, f64)>,
    pub model_facets: std::collections::BTreeMap<String, String>,
    pub facet_leaders: Vec<facets_tui::TuiFacetLeader>,
    pub top_model_challenger: Option<String>,
    pub default_harness: String,
    pub auto_pool: Vec<String>,
    pub recommended_harness: Option<String>,
    pub harnesses: Vec<TuiHarnessRow>,
    pub secret_names: Vec<(String, String)>,
}

#[cfg(any(unix, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyInput {
    Char(char),
    Tab,
    Up,
    Down,
    Enter,
    Esc,
}

#[cfg(any(unix, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuiAction {
    None,
    Quit,
    Refresh,
    SetAutoModel,
    HarvestModelFacets,
    SetAutoHarness,
    WireSelectedHarness(String),
    InstallSelectedHarness(String),
    UnloadAllSlots,
}

#[derive(Debug, Clone)]
pub struct TuiState {
    pub tab: TuiTab,
    pub cursor: usize,
    pub status_msg: Option<String>,
}

impl Default for TuiState {
    fn default() -> Self {
        Self {
            tab: TuiTab::Slots,
            cursor: 0,
            status_msg: None,
        }
    }
}

#[cfg(any(unix, test))]
impl TuiState {
    fn list_len(&self, data: &TuiData) -> usize {
        match self.tab {
            TuiTab::Slots => data
                .top
                .slots
                .as_ref()
                .and_then(|v| v.get("slots"))
                .and_then(Value::as_array)
                .map_or(0, Vec::len),
            TuiTab::Models => data.configured_models.len(),
            TuiTab::Harnesses => data.harnesses.len(),
        }
    }

    pub fn handle_key(&mut self, key: KeyInput, data: &TuiData) -> TuiAction {
        match key {
            KeyInput::Char('q') | KeyInput::Char('Q') | KeyInput::Esc => TuiAction::Quit,
            KeyInput::Char('1') => {
                self.tab = TuiTab::Slots;
                self.cursor = 0;
                TuiAction::None
            }
            KeyInput::Char('2') => {
                self.tab = TuiTab::Models;
                self.cursor = 0;
                TuiAction::None
            }
            KeyInput::Char('3') => {
                self.tab = TuiTab::Harnesses;
                self.cursor = 0;
                TuiAction::None
            }
            KeyInput::Tab => {
                self.tab = self.tab.next();
                self.cursor = 0;
                TuiAction::None
            }
            KeyInput::Char('j') | KeyInput::Down => {
                let len = self.list_len(data);
                if len > 0 {
                    self.cursor = (self.cursor + 1).min(len - 1);
                }
                TuiAction::None
            }
            KeyInput::Char('k') | KeyInput::Up => {
                self.cursor = self.cursor.saturating_sub(1);
                TuiAction::None
            }
            KeyInput::Char('r') => TuiAction::Refresh,
            KeyInput::Char('d') => TuiAction::UnloadAllSlots,
            KeyInput::Char('a') => match self.tab {
                TuiTab::Models => TuiAction::SetAutoModel,
                TuiTab::Harnesses => TuiAction::SetAutoHarness,
                TuiTab::Slots => TuiAction::None,
            },
            KeyInput::Char('h') if self.tab == TuiTab::Models => TuiAction::HarvestModelFacets,
            KeyInput::Char('w') if self.tab == TuiTab::Harnesses => data
                .harnesses
                .get(self.cursor)
                .filter(|h| h.installed)
                .map_or(TuiAction::None, |h| {
                    TuiAction::WireSelectedHarness(h.id.clone())
                }),
            KeyInput::Char('i') | KeyInput::Enter if self.tab == TuiTab::Harnesses => data
                .harnesses
                .get(self.cursor)
                .filter(|h| h.installable)
                .map_or(TuiAction::None, |h| {
                    TuiAction::InstallSelectedHarness(h.id.clone())
                }),
            _ => TuiAction::None,
        }
    }
}

pub fn collect_local_tui_data(state_dir: &Path, top: Snapshot) -> TuiData {
    let raw_cfg = load_config_json(state_dir);
    let parsed_cfg = Config::from_value(&raw_cfg).unwrap_or_default();
    let default_model = parsed_cfg.default_model.clone().unwrap_or_default();
    let mut configured_models: Vec<(String, String, f64)> = parsed_cfg
        .models
        .iter()
        .map(|(n, s)| {
            (
                n.clone(),
                s.tier.clone().unwrap_or_else(|| "auto".to_string()),
                s.memory_gib,
            )
        })
        .collect();
    configured_models.sort_by(|a, b| a.0.cmp(&b.0));
    let model_facets: std::collections::BTreeMap<String, String> = parsed_cfg
        .models
        .iter()
        .map(|(n, s)| (n.clone(), facets_tui::summarize_model_facets(n, s)))
        .collect();
    let facet_leaders = facets_tui::collect_tui_facet_leaders(state_dir, &parsed_cfg);

    let top_model_challenger = load_verified_model_intel(state_dir)
        .and_then(|b| b.top_model_challenger)
        .map(|c| {
            format!(
                "{} ({}, {:.1} pts)",
                c.candidate_id, c.role, c.candidate_score
            )
        });

    let default_harness = raw_cfg
        .pointer("/harness/id")
        .and_then(Value::as_str)
        .unwrap_or("auto")
        .to_string();
    let gw_base = wire::gateway_base_url(&raw_cfg);
    let pool = resolve_auto_harness_pool(state_dir, &raw_cfg);
    let auto_pool: Vec<String> = pool.eligible.iter().map(|e| e.id.clone()).collect();
    let recommended_harness = evaluate_uninstalled_upgrade(
        state_dir,
        &raw_cfg,
        &parsed_cfg,
        &[],
        &pool.eligible,
        parsed_cfg.default_model.as_deref(),
        AutoHarnessIntent::General,
        Tier::Medium,
        None,
    )
    .map(|p| format!("{} (+{:.1} pts: {})", p.id, p.score_delta, p.rationale));

    let detected = detect_all(state_dir);
    let catalog = load_catalog(state_dir).unwrap_or_default();
    let mut harnesses: Vec<TuiHarnessRow> = catalog
        .harnesses
        .iter()
        .map(|e| {
            let installed = detected.iter().any(|d| d.id == e.id && d.installed);
            TuiHarnessRow {
                id: e.id.clone(),
                name: e.display_name().to_string(),
                tier: format!("{:?}", e.tier).to_ascii_lowercase(),
                installed,
                wired: wire::is_wired(e, &gw_base),
                installable: e.effective_install_cmd().is_some(),
            }
        })
        .collect();
    harnesses.sort_by(|a, b| b.installed.cmp(&a.installed).then(a.id.cmp(&b.id)));

    let secret_names: Vec<(String, String)> = list_vault_entries(state_dir)
        .into_iter()
        .map(|m| (m.name, m.backend.as_str().to_string()))
        .collect();

    TuiData {
        top,
        default_model,
        configured_models,
        model_facets,
        facet_leaders,
        top_model_challenger,
        default_harness,
        auto_pool,
        recommended_harness,
        harnesses,
        secret_names,
    }
}

#[cfg(unix)]
fn saved_termios_slot() -> &'static Mutex<Option<(i32, libc::termios)>> {
    static SAVED: OnceLock<Mutex<Option<(i32, libc::termios)>>> = OnceLock::new();
    static HOOK_INIT: OnceLock<()> = OnceLock::new();
    let slot = SAVED.get_or_init(|| Mutex::new(None));
    HOOK_INIT.get_or_init(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if let Ok(mut guard) = slot.lock() {
                if let Some((fd, orig)) = guard.take() {
                    let _ = io::stdout().write_all(b"\x1b[?25h\x1b[?1049l");
                    let _ = io::stdout().flush();
                    // SAFETY: restores saved terminal attributes before panic abort.
                    unsafe {
                        let _ = libc::tcsetattr(fd, libc::TCSANOW, &orig);
                    }
                }
            }
            prev(info);
        }));
    });
    slot
}

#[cfg(unix)]
struct TerminalGuard {
    fd: i32,
    orig: libc::termios,
    active: bool,
}

#[cfg(unix)]
impl TerminalGuard {
    fn enter() -> Option<Self> {
        let fd = libc::STDIN_FILENO;
        // SAFETY: zeroed termios populated by tcgetattr on STDIN_FILENO.
        let mut orig: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: reads terminal settings for STDIN_FILENO.
        if unsafe { libc::tcgetattr(fd, &mut orig) } != 0 {
            return None;
        }
        let mut raw = orig;
        // Clear ICANON, ECHO, and ISIG so Ctrl-C arrives as byte 0x03 and exits via Drop.
        raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
        raw.c_cc[libc::VMIN] = 0;
        raw.c_cc[libc::VTIME] = 1;
        // SAFETY: applies non-canonical no-echo terminal mode with 100ms VTIME timeout.
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
            return None;
        }
        if let Ok(mut slot) = saved_termios_slot().lock() {
            *slot = Some((fd, orig));
        }
        print!("\x1b[?1049h\x1b[?25l");
        let _ = io::stdout().flush();
        Some(Self {
            fd,
            orig,
            active: true,
        })
    }
}

#[cfg(unix)]
impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.active {
            if let Ok(mut slot) = saved_termios_slot().lock() {
                *slot = None;
            }
            print!("\x1b[?25h\x1b[?1049l");
            let _ = io::stdout().flush();
            // SAFETY: restores saved termios attributes on exit or panic.
            unsafe {
                let _ = libc::tcsetattr(self.fd, libc::TCSANOW, &self.orig);
            }
        }
    }
}

#[cfg(unix)]
fn terminal_cols() -> usize {
    // SAFETY: zeroed winsize populated by TIOCGWINSZ ioctl on STDOUT_FILENO.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: queries terminal dimensions without mutating terminal state.
    if unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0
    {
        ws.ws_col as usize
    } else {
        80
    }
}

#[cfg(unix)]
fn poll_key_input() -> Option<KeyInput> {
    let mut buf = [0u8; 4];
    let n = io::stdin().read(&mut buf).ok()?;
    if n == 0 {
        return None;
    }
    match buf[0] {
        0x03 => Some(KeyInput::Char('q')),
        b'\t' => Some(KeyInput::Tab),
        b'\r' | b'\n' => Some(KeyInput::Enter),
        0x1b => {
            if n >= 3 && buf[1] == b'[' {
                match buf[2] {
                    b'A' => Some(KeyInput::Up),
                    b'B' => Some(KeyInput::Down),
                    _ => None,
                }
            } else {
                Some(KeyInput::Esc)
            }
        }
        b if b.is_ascii() => Some(KeyInput::Char(b as char)),
        _ => None,
    }
}

#[cfg(unix)]
fn set_default_model_auto(state_dir: &Path) -> Result<(), String> {
    let path = state_dir.join("config.json");
    let mut cfg = load_config_json(state_dir);
    let obj = cfg
        .as_object_mut()
        .ok_or_else(|| "config.json is not an object".to_string())?;
    obj.insert("default_model".to_string(), json!("auto"));
    if path.is_file() {
        let _ = version::backup_config(state_dir);
    }
    kit::atomic_write(
        &path,
        serde_json::to_string_pretty(&cfg)
            .unwrap_or_default()
            .as_bytes(),
        None,
    )
}

#[cfg(unix)]
fn run_interactive_install_in_cooked_tty(state_dir: &Path, hid: &str) -> String {
    let Ok(catalog) = load_catalog(state_dir) else {
        return "failed loading harness catalog".to_string();
    };
    let mut all_g = catalog.graveyard;
    if let Some(hi) = load_verified_harness_intel(state_dir) {
        all_g.extend(hi.graveyard_updates);
    }
    if let Some(g) = find_graveyard_match(&all_g, hid) {
        return format!(
            "'{}' is blocked by the harness graveyard ({}): {}",
            g.id, g.status, g.reason
        );
    }
    let Some(entry) = catalog.harnesses.into_iter().find(|e| e.id == hid) else {
        return format!("unknown harness '{hid}'");
    };
    let Some(cmd) = entry.effective_install_cmd() else {
        return format!("'{hid}' has no install command");
    };
    println!(
        "== Interactive Harness Install: {} ({})",
        entry.display_name(),
        entry.id
    );
    if let Err(e) = ensure_prereqs_cli(Some(&entry.id), &entry.prereqs, false, false) {
        return format!("prerequisite step skipped/failed: {e}");
    }
    println!("Running installer: {cmd}\n");
    let status_msg = match run_cmd_with_augmented_path(cmd) {
        Ok(()) => {
            let cfg = load_config_json(state_dir);
            match wire::sync_harness_config(&entry, &cfg, false) {
                Ok(res) => format!("installed and wired '{}' ({})", entry.id, res.action),
                Err(e) => format!("installed '{}'; wire warning: {e}", entry.id),
            }
        }
        Err(e) => format!("install failed for '{}': {e}", entry.id),
    };
    print!("\n{status_msg}\nPress Enter to return to locaility tui...");
    let _ = io::stdout().flush();
    let mut dummy = String::new();
    let _ = io::stdin().read_line(&mut dummy);
    status_msg
}

pub async fn cmd_tui(argv: &[String], cfg: &Config, state_dir: &Path) -> i32 {
    if argv
        .iter()
        .any(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        println!("{TUI_USAGE}");
        return 0;
    }
    let mut once = false;
    let mut interval_s: u64 = 2;
    let mut initial_tab = TuiTab::Slots;
    let mut tab_explicit = false;
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--once" => once = true,
            "--interval" if i + 1 < argv.len() => {
                match argv[i + 1].parse::<u64>() {
                    Ok(n) if n >= 1 => interval_s = n,
                    _ => {
                        eprintln!("locaility tui: --interval must be an integer >= 1");
                        return 2;
                    }
                }
                i += 1;
            }
            "--tab" if i + 1 < argv.len() => {
                match TuiTab::parse(&argv[i + 1]) {
                    Some(t) => {
                        initial_tab = t;
                        tab_explicit = true;
                    }
                    None => {
                        eprintln!(
                            "locaility tui: invalid --tab '{}' (expected slots, models, or harnesses)",
                            argv[i + 1]
                        );
                        return 2;
                    }
                }
                i += 1;
            }
            other => {
                eprintln!("locaility tui: unknown option {other}\n{TUI_USAGE}");
                return 2;
            }
        }
        i += 1;
    }

    let base = gateway_url(cfg);
    let headers = admin_headers(cfg);
    let is_tty = io::stdout().is_terminal() && io::stdin().is_terminal();

    if once || !is_tty {
        let snap = poll_snapshot(&base, &headers).await;
        if !tab_explicit {
            print!("{}", render_top(&snap));
            return i32::from(snap.health.is_none());
        }
        let data = collect_local_tui_data(state_dir, snap);
        let st = TuiState {
            tab: initial_tab,
            ..TuiState::default()
        };
        print!("{}", render::render_frame(&st, &data, 80));
        return 0;
    }

    #[cfg(not(unix))]
    {
        let _ = interval_s;
        let snap = poll_snapshot(&base, &headers).await;
        let data = collect_local_tui_data(state_dir, snap);
        let st = TuiState {
            tab: initial_tab,
            ..TuiState::default()
        };
        print!("{}", render::render_frame(&st, &data, 80));
        0
    }

    #[cfg(unix)]
    {
        let mut guard = TerminalGuard::enter();
        if guard.is_none() {
            let snap = poll_snapshot(&base, &headers).await;
            print!("{}", render_top(&snap));
            return i32::from(snap.health.is_none());
        }
        let mut state = TuiState {
            tab: initial_tab,
            ..TuiState::default()
        };
        let mut data = collect_local_tui_data(state_dir, poll_snapshot(&base, &headers).await);
        let mut last_poll = Instant::now();

        loop {
            let frame = render::render_frame(&state, &data, terminal_cols());
            print!("\x1b[2J\x1b[H{}", frame.replace('\n', "\r\n"));
            let _ = io::stdout().flush();

            if let Some(key) = poll_key_input() {
                match state.handle_key(key, &data) {
                    TuiAction::None => {}
                    TuiAction::Quit => break,
                    TuiAction::Refresh => {
                        data =
                            collect_local_tui_data(state_dir, poll_snapshot(&base, &headers).await);
                        last_poll = Instant::now();
                    }
                    TuiAction::SetAutoModel => {
                        state.status_msg = Some(match set_default_model_auto(state_dir) {
                            Ok(()) => "Default Model set to Auto".to_string(),
                            Err(e) => format!("Failed setting Auto model: {e}"),
                        });
                        data =
                            collect_local_tui_data(state_dir, poll_snapshot(&base, &headers).await);
                    }
                    TuiAction::HarvestModelFacets => {
                        state.status_msg = Some(facets_tui::apply_local_facet_harvest(state_dir));
                        let _ = http_client::post_json(
                            &format!("{base}/admin/reload"),
                            &headers,
                            &json!({}),
                            5.0,
                        )
                        .await;
                        data =
                            collect_local_tui_data(state_dir, poll_snapshot(&base, &headers).await);
                    }
                    TuiAction::SetAutoHarness => {
                        state.status_msg =
                            Some(match save_auto_selection(state_dir, "auto", None, false) {
                                Ok(()) => "Default Harness set to Auto".to_string(),
                                Err(e) => format!("Failed setting Auto harness: {e}"),
                            });
                        data =
                            collect_local_tui_data(state_dir, poll_snapshot(&base, &headers).await);
                    }
                    TuiAction::WireSelectedHarness(hid) => {
                        if let Ok(cat) = load_catalog(state_dir) {
                            if let Some(entry) = cat.harnesses.iter().find(|e| e.id == hid) {
                                let raw = load_config_json(state_dir);
                                state.status_msg =
                                    Some(match wire::sync_harness_config(entry, &raw, false) {
                                        Ok(r) => format!("Wired '{hid}' ({})", r.action),
                                        Err(e) => format!("Wire error: {e}"),
                                    });
                            }
                        }
                        data =
                            collect_local_tui_data(state_dir, poll_snapshot(&base, &headers).await);
                    }
                    TuiAction::InstallSelectedHarness(hid) => {
                        drop(guard.take());
                        let msg = run_interactive_install_in_cooked_tty(state_dir, &hid);
                        guard = TerminalGuard::enter();
                        state.status_msg = Some(msg);
                        data =
                            collect_local_tui_data(state_dir, poll_snapshot(&base, &headers).await);
                        last_poll = Instant::now();
                    }
                    TuiAction::UnloadAllSlots => {
                        let url = format!("{base}/admin/unload");
                        let ok =
                            http_client::post_json(&url, &headers, &json!({"all": true}), 15.0)
                                .await
                                .is_ok_and(|(code, _)| (200..=299).contains(&code));
                        state.status_msg = Some(if ok {
                            "Unloaded all active slots".to_string()
                        } else {
                            "Gateway unload call failed".to_string()
                        });
                        data =
                            collect_local_tui_data(state_dir, poll_snapshot(&base, &headers).await);
                        last_poll = Instant::now();
                    }
                }
            }

            if last_poll.elapsed() >= Duration::from_secs(interval_s) {
                data = collect_local_tui_data(state_dir, poll_snapshot(&base, &headers).await);
                last_poll = Instant::now();
            }
        }
        drop(guard);
        0
    }
}

pub fn cmd_tui_sync(argv: &[String], state_dir: &Path) -> i32 {
    let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        eprintln!("locaility tui: failed to initialize async runtime");
        return 1;
    };
    rt.block_on(cmd_tui(argv, &cfg, state_dir))
}
