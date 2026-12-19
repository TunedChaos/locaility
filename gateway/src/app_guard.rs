// gateway/src/app_guard.rs
// App-aware resource reservation (issue #22).
//
// Heavy creative and game-dev apps (Blender, Godot, Unity, Krita, Resolve,
// ...) hold RAM/VRAM that is not visible in any config: the machine can look
// "free" while the next model load would compete with an active export.
// This module scans the running processes for known app profiles, computes
// how much extra RAM/VRAM they imply, and folds that into the reserve gate
// and the model selector.
//
// Profiles come from resources.app_profiles in the state config; user entries
// merge by name over the built-in defaults. Everything is deterministic: the
// process scan reads /proc on Linux and nothing on other platforms, so tests
// inject a fixed process list through LOCAILITY_TEST_PROCESSES.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How much extra VRAM counts as "serious": at or above this a GUI export
/// defers heavy jobs (and caps slots) because loading a model would compete
/// with the render.
pub const VRAM_DEFER_GIB: f64 = 8.0;

/// One app profile: what to look for and what it costs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppProfile {
    /// Human-readable name; also the merge key for user overrides.
    pub name: String,
    /// Disabled profiles are skipped entirely (user sets this to false).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Lowercase substrings matched against the process name.
    #[serde(default)]
    pub match_names: Vec<String>,
    /// RAM held while the app is merely active (GiB).
    #[serde(default)]
    pub ram_gib: f64,
    /// VRAM held while the app is active (GiB).
    #[serde(default)]
    pub vram_gib: f64,
    /// RAM during an export (GiB).
    #[serde(default)]
    pub export_ram_gib: f64,
    /// VRAM during an export (GiB).
    #[serde(default)]
    pub export_vram_gib: f64,
    /// GUI exports hold roughly this much more than headless ones.
    #[serde(default = "default_gui_multiplier")]
    pub gui_export_multiplier: f64,
    /// cmdline tokens that mark an export/render/bake.
    #[serde(default)]
    pub export_args: Vec<String>,
    /// cmdline tokens that mark a headless/CLI run.
    #[serde(default)]
    pub cli_flags: Vec<String>,
}

fn default_true() -> bool {
    true
}

fn default_gui_multiplier() -> f64 {
    1.5
}

impl AppProfile {
    /// Match a profile against one process. Returns (matched, phase) when the
    /// process name contains one of the profile's match_names.
    fn matches(&self, proc: &ProcInfo) -> Option<(&'static str, f64, f64)> {
        if !self.enabled || self.match_names.is_empty() {
            return None;
        }
        let name = proc.name.to_lowercase();
        if !self.match_names.iter().any(|m| name.contains(m)) {
            return None;
        }
        let cmdline = proc.cmdline.to_lowercase();
        let is_export = !self.export_args.is_empty()
            && self.export_args.iter().any(|tok| cmdline.contains(tok));
        if is_export {
            let is_cli = self.cli_flags.iter().any(|tok| cmdline.contains(tok));
            if is_cli {
                // Headless: the documented export numbers, no multiplier.
                return Some(("cli_export", self.export_ram_gib, self.export_vram_gib));
            }
            let mult = self.gui_export_multiplier;
            return Some((
                "gui_export",
                self.export_ram_gib * mult,
                self.export_vram_gib * mult,
            ));
        }
        // Active: the base reservation, but never less than what it really
        // holds right now. The observed RSS is rounded up to whole GiB so
        // small fluctuations do not churn the dashboard snapshot.
        Some((
            "active",
            self.ram_gib.max(proc.rss_gib.ceil()),
            self.vram_gib,
        ))
    }
}

/// Built-in profiles for the common heavy apps. Numbers are conservative
/// single-user working-set estimates (RAM GiB / VRAM GiB).
pub fn builtin_profiles() -> Vec<AppProfile> {
    // Constructor helper: the argument count mirrors the AppProfile fields it
    // fills, so the long positional list is intentional here.
    #[allow(clippy::too_many_arguments)]
    fn profile(
        name: &str,
        match_names: &[&str],
        ram_gib: f64,
        vram_gib: f64,
        export_ram_gib: f64,
        export_vram_gib: f64,
        export_args: &[&str],
        cli_flags: &[&str],
    ) -> AppProfile {
        AppProfile {
            name: name.to_string(),
            enabled: true,
            match_names: match_names.iter().map(|s| s.to_string()).collect(),
            ram_gib,
            vram_gib,
            export_ram_gib,
            export_vram_gib,
            gui_export_multiplier: default_gui_multiplier(),
            export_args: export_args.iter().map(|s| s.to_string()).collect(),
            cli_flags: cli_flags.iter().map(|s| s.to_string()).collect(),
        }
    }
    vec![
        profile(
            "blender",
            &["blender"],
            4.0,
            2.0,
            10.0,
            6.0,
            &["--export", "--export-", "--render"],
            &["-b", "--background", "--headless", "--cli"],
        ),
        profile(
            "godot",
            &["godot"],
            2.0,
            1.0,
            6.0,
            4.0,
            &["--export", "--export-release", "--export-debug"],
            &["-b", "--background", "--headless", "--no-window"],
        ),
        profile(
            "unity",
            &["unity"],
            8.0,
            4.0,
            16.0,
            10.0,
            &["-batchmode", "cook", "buildcookrun"],
            &["-batchmode", "-nographics", "-nullrhi"],
        ),
        profile(
            "unreal",
            &["unreal", "ue4editor", "ue5editor"],
            10.0,
            6.0,
            20.0,
            12.0,
            &["cook", "buildcookrun", "--run=cook"],
            &["-nullrhi", "-unattended", "-nosound"],
        ),
        profile(
            "krita",
            &["krita"],
            3.0,
            1.0,
            6.0,
            3.0,
            &["--batch", "--script"],
            &["--batch", "--headless"],
        ),
        profile(
            "gimp",
            &["gimp"],
            1.5,
            0.5,
            4.0,
            2.0,
            &["--batch", "-i", "-b"],
            &["-i", "-no-interface", "--batch"],
        ),
        profile(
            "davinci-resolve",
            &["resolve", "davinci"],
            6.0,
            4.0,
            12.0,
            8.0,
            &["--render", "--export"],
            &["--headless", "--nogui"],
        ),
        profile(
            "houdini",
            &["houdini", "hbatch"],
            6.0,
            3.0,
            14.0,
            8.0,
            &["-render", "--render"],
            &["-command", "hbatch"],
        ),
        profile(
            "obs",
            &["obs"],
            1.5,
            1.0,
            3.0,
            2.0,
            &["--startrecord", "--startstreaming", "--collection"],
            &["--minimize-to-tray", "--startreplaybuffer"],
        ),
        profile(
            "kdenlive",
            &["kdenlive"],
            3.0,
            1.5,
            8.0,
            5.0,
            &["--render", "--export"],
            &["--background", "--nogui"],
        ),
        profile(
            "inkscape",
            &["inkscape"],
            1.5,
            0.5,
            3.0,
            1.0,
            &["--export", "--export-type"],
            &["--batch", "--no-gui"],
        ),
        profile(
            "darktable",
            &["darktable"],
            3.0,
            1.5,
            7.0,
            4.0,
            &["--export", "--batch"],
            &["--batch", "-n", "-d"],
        ),
    ]
}

/// Merge user profiles over the defaults: same name replaces, otherwise it
/// is added. `enabled: false` disables a built-in.
pub fn effective_profiles(builtin: &[AppProfile], user: Option<&Value>) -> Vec<AppProfile> {
    let mut out: Vec<AppProfile> = builtin.to_vec();
    let entries = match user.and_then(|v| v.as_array()) {
        Some(entries) => entries,
        None => return out,
    };
    for entry in entries {
        let Ok(parsed) = serde_json::from_value::<AppProfile>(entry.clone()) else {
            continue;
        };
        match out.iter_mut().find(|p| p.name == parsed.name) {
            Some(slot) => *slot = parsed,
            None => out.push(parsed),
        }
    }
    out
}

/// One running process as seen by the scanner.
#[derive(Debug, Clone)]
pub struct ProcInfo {
    /// Process id. Part of the scan and LOCAILITY_TEST_PROCESSES schema, but
    /// the reserve logic keys off name/cmdline/rss, so it is not read here.
    #[allow(dead_code)]
    pub pid: u32,
    pub name: String,
    pub cmdline: String,
    pub rss_gib: f64,
}

/// Scan running processes. Linux reads /proc; other platforms return empty
/// (the reserve gate still applies its preset reserve). Tests (and anyone
/// else who needs determinism) set LOCAILITY_TEST_PROCESSES to a JSON array
/// of {pid, name, cmdline, rss_gib} objects.
pub fn scan_processes() -> Vec<ProcInfo> {
    if let Ok(raw) = std::env::var("LOCAILITY_TEST_PROCESSES") {
        if let Ok(procs) = serde_json::from_str::<Vec<serde_json::Value>>(&raw) {
            return procs
                .iter()
                .filter_map(|p| {
                    Some(ProcInfo {
                        pid: p.get("pid")?.as_u64()? as u32,
                        name: p.get("name")?.as_str()?.to_string(),
                        cmdline: p.get("cmdline")?.as_str()?.to_string(),
                        rss_gib: p.get("rss_gib")?.as_f64().unwrap_or(0.0),
                    })
                })
                .collect();
        }
    }
    #[cfg(target_os = "linux")]
    {
        scan_proc()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

/// Linux /proc scan: comm + cmdline per pid, RSS from statm. Unreadable pids
/// (permission, raced exit) are skipped silently; no root needed.
#[cfg(target_os = "linux")]
fn scan_proc() -> Vec<ProcInfo> {
    let page_kib = {
        let info = std::fs::read_to_string("/proc/meminfo").ok();
        let mut size = 4;
        if let Some(text) = info {
            for line in text.lines() {
                if let Some(rest) = line.strip_prefix("PageSize:") {
                    if let Some(n) = rest.split_whitespace().next() {
                        if let Ok(v) = n.parse::<u64>() {
                            size = v;
                            break;
                        }
                    }
                }
            }
        }
        size as f64
    };
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return out;
    };
    let mut pids: Vec<u32> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_string_lossy().parse::<u32>().ok())
        .collect();
    pids.sort_unstable();
    for pid in pids {
        let base = format!("/proc/{pid}");
        let name = std::fs::read_to_string(format!("{base}/comm"))
            .map(|s| s.trim().to_string())
            .ok();
        let Some(name) = name else { continue };
        let cmdline = std::fs::read(format!("{base}/cmdline"))
            .map(|bytes| {
                bytes
                    .split(|b| *b == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| String::from_utf8_lossy(s).into_owned())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        // RSS: statm's second field is resident pages.
        let rss_gib = std::fs::read_to_string(format!("{base}/statm"))
            .ok()
            .and_then(|s| s.split_whitespace().nth(1)?.parse::<f64>().ok())
            .map(|pages| pages * page_kib / 1024.0 / 1024.0)
            .unwrap_or(0.0);
        out.push(ProcInfo {
            pid,
            name,
            cmdline,
            rss_gib,
        });
    }
    out
}

/// One detected app with its phase and the reservation it implies.
#[derive(Debug, Clone, Serialize)]
pub struct DetectedApp {
    pub name: String,
    /// "active" | "cli_export" | "gui_export"
    pub phase: &'static str,
    pub ram_gib: f64,
    pub vram_gib: f64,
}

/// What the app scan concluded.
#[derive(Debug, Clone, Serialize)]
pub struct AppAssessment {
    /// Whether app-aware reservation is on for this state config.
    pub app_aware: bool,
    /// The heavy apps currently running (empty when none or app_aware=false).
    pub detected: Vec<DetectedApp>,
    /// Summed extra RAM/VRAM across detected apps.
    pub extra_ram_gib: f64,
    pub extra_vram_gib: f64,
    /// When set, heavy jobs (builds, tests, large downloads) should not run
    /// while the guard says so: Some(1) for a heavy app, Some(0) when a GUI
    /// export or a big VRAM hold means "defer, do not load".
    pub max_slots_cap: Option<usize>,
    /// Whether heavy jobs should defer entirely (GUI exports, >= 8 GiB VRAM).
    pub defer_heavy_jobs: bool,
    /// Human-readable reason for the gate, e.g.
    /// "blender (gui_export: +10.0 GiB RAM, +8.5 GiB VRAM)".
    pub reason: Option<String>,
}

impl AppAssessment {
    /// The idle assessment (nothing detected).
    pub fn idle() -> Self {
        AppAssessment {
            app_aware: true,
            detected: Vec::new(),
            extra_ram_gib: 0.0,
            extra_vram_gib: 0.0,
            max_slots_cap: None,
            defer_heavy_jobs: false,
            reason: None,
        }
    }
}

/// Assess the machine against the given process list (the pure core; the
/// public entry points scan /proc first).
pub fn assess_with(profiles: &[AppProfile], procs: &[ProcInfo], app_aware: bool) -> AppAssessment {
    if !app_aware {
        // App-aware reservation is off for this state config: report it as
        // disabled with nothing detected.
        return AppAssessment {
            app_aware: false,
            ..AppAssessment::idle()
        };
    }
    if profiles.is_empty() || procs.is_empty() {
        return AppAssessment::idle();
    }
    let mut detected: Vec<DetectedApp> = Vec::new();
    // One profile match per process; the first profile that matches wins
    // (profiles are ordered, and a user override replaces its builtin).
    for proc in procs {
        for profile in profiles {
            if let Some((phase, ram, vram)) = profile.matches(proc) {
                detected.push(DetectedApp {
                    name: profile.name.clone(),
                    phase,
                    ram_gib: ram,
                    vram_gib: vram,
                });
                break;
            }
        }
    }
    if detected.is_empty() {
        return AppAssessment::idle();
    }
    let extra_ram: f64 = detected.iter().map(|d| d.ram_gib).sum();
    let extra_vram: f64 = detected.iter().map(|d| d.vram_gib).sum();
    let defer_heavy = detected
        .iter()
        .any(|d| d.phase == "gui_export" || d.vram_gib >= VRAM_DEFER_GIB);
    let reason = detected
        .iter()
        .map(|d| {
            format!(
                "{} ({}: +{:.1} GiB RAM, +{:.1} GiB VRAM)",
                d.name, d.phase, d.ram_gib, d.vram_gib
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    AppAssessment {
        app_aware: true,
        detected,
        extra_ram_gib: extra_ram,
        extra_vram_gib: extra_vram,
        max_slots_cap: Some(if defer_heavy { 0 } else { 1 }),
        defer_heavy_jobs: defer_heavy,
        reason: Some(reason),
    }
}

/// Assess against a live process scan, using the state config's profiles and
/// app_aware flag.
pub fn assess_from_state(state_dir: &Path) -> AppAssessment {
    let config: Value = std::fs::read_to_string(state_dir.join("config.json"))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(Value::Null);
    let res = config.get("resources");
    let app_aware = res
        .and_then(|r| r.get("app_aware"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let user_profiles = res.and_then(|r| r.get("app_profiles")).cloned();
    let profiles = effective_profiles(&builtin_profiles(), user_profiles.as_ref());
    let procs = scan_processes();
    assess_with(&profiles, &procs, app_aware)
}

/// The same assessment for an explicit process list (used by the tests).
#[cfg(test)]
pub fn assess_for_test(
    profiles: &[AppProfile],
    procs: &[(u32, &str, &str, f64)],
    app_aware: bool,
) -> AppAssessment {
    let infos: Vec<ProcInfo> = procs
        .iter()
        .map(|(pid, name, cmdline, rss)| ProcInfo {
            pid: *pid,
            name: (*name).to_string(),
            cmdline: (*cmdline).to_string(),
            rss_gib: *rss,
        })
        .collect();
    assess_with(profiles, &infos, app_aware)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builtin() -> Vec<AppProfile> {
        builtin_profiles()
    }

    fn proc<'a>(
        pid: u32,
        name: &'a str,
        cmdline: &'a str,
        rss: f64,
    ) -> (u32, &'a str, &'a str, f64) {
        (pid, name, cmdline, rss)
    }

    #[test]
    fn defaults_cover_common_apps() {
        let profiles = builtin();
        let names: Vec<&str> = profiles.iter().map(|p| p.name.as_str()).collect();
        for expected in [
            "blender",
            "godot",
            "unity",
            "unreal",
            "krita",
            "gimp",
            "davinci-resolve",
            "houdini",
            "obs",
            "kdenlive",
            "inkscape",
            "darktable",
        ] {
            assert!(
                names.contains(&expected),
                "missing default profile {expected}"
            );
        }
        let blender = profiles.iter().find(|p| p.name == "blender").unwrap();
        assert_eq!(blender.gui_export_multiplier, 1.5);
        assert!(blender.enabled);
    }

    #[test]
    fn idle_when_nothing_matches() {
        let a = assess_for_test(
            &builtin(),
            &[
                proc(1, "bash", "/bin/bash", 0.1),
                proc(2, "llama-server", "server", 1.0),
            ],
            true,
        );
        assert!(a.detected.is_empty());
        assert_eq!(a.extra_ram_gib, 0.0);
        assert_eq!(a.extra_vram_gib, 0.0);
        assert!(a.max_slots_cap.is_none());
        assert!(!a.defer_heavy_jobs);
        assert!(a.reason.is_none());
    }

    #[test]
    fn idle_when_process_list_empty() {
        let a = assess_for_test(&builtin(), &[], true);
        assert!(a.detected.is_empty());
        assert!(a.max_slots_cap.is_none());
    }

    #[test]
    fn active_app_uses_base_reservation() {
        let a = assess_for_test(
            &builtin(),
            &[proc(1, "blender", "/usr/bin/blender", 2.0)],
            true,
        );
        assert_eq!(a.detected.len(), 1);
        assert_eq!(a.detected[0].phase, "active");
        assert_eq!(a.detected[0].ram_gib, 4.0); // base, above the 2.0 rss
        assert_eq!(a.detected[0].vram_gib, 2.0);
        assert_eq!(a.max_slots_cap, Some(1));
        assert!(!a.defer_heavy_jobs);
        assert!(a.reason.as_deref().unwrap().starts_with("blender (active"));
    }

    #[test]
    fn active_app_never_below_observed_rss() {
        let a = assess_for_test(&builtin(), &[proc(1, "krita", "/usr/bin/krita", 5.5)], true);
        // Observed RSS rounds up to whole GiB, so it never churns the
        // dashboard snapshot with small fluctuations.
        assert_eq!(a.detected[0].ram_gib, 6.0);
    }

    #[test]
    fn cli_export_uses_export_numbers_without_multiplier() {
        let a = assess_for_test(
            &builtin(),
            &[proc(
                1,
                "blender",
                "blender -b scene.blend --render-frame 5",
                3.0,
            )],
            true,
        );
        assert_eq!(a.detected[0].phase, "cli_export");
        assert_eq!(a.detected[0].ram_gib, 10.0);
        assert_eq!(a.detected[0].vram_gib, 6.0);
    }

    #[test]
    fn gui_export_gets_the_multiplier_and_defers() {
        let a = assess_for_test(
            &builtin(),
            &[proc(1, "blender", "blender --export-film out.mp4", 6.0)],
            true,
        );
        assert_eq!(a.detected[0].phase, "gui_export");
        assert_eq!(a.detected[0].ram_gib, 15.0); // 10.0 * 1.5
        assert_eq!(a.detected[0].vram_gib, 9.0); // 6.0 * 1.5
        assert!(a.defer_heavy_jobs);
        assert_eq!(a.max_slots_cap, Some(0));
    }

    #[test]
    fn godot_export_release_and_headless() {
        let a = assess_for_test(
            &builtin(),
            &[proc(
                1,
                "godot",
                "godot --headless --export-release Web index.html",
                2.0,
            )],
            true,
        );
        assert_eq!(a.detected[0].phase, "cli_export");
        assert_eq!(a.detected[0].ram_gib, 6.0);
    }

    #[test]
    fn unity_batchmode_is_cli_export() {
        let a = assess_for_test(
            &builtin(),
            &[proc(
                1,
                "Unity",
                "Unity -batchmode -quit -executeMethod Build.Run",
                9.0,
            )],
            true,
        );
        assert_eq!(a.detected[0].phase, "cli_export");
        assert_eq!(a.detected[0].ram_gib, 16.0);
    }

    #[test]
    fn multi_app_sums_and_reason_lists_both() {
        let a = assess_for_test(
            &builtin(),
            &[
                proc(1, "blender", "blender", 3.0),
                proc(2, "krita", "krita", 4.0),
            ],
            true,
        );
        assert_eq!(a.detected.len(), 2);
        // blender 4.0 + krita max(3.0, 4.0)
        assert_eq!(a.extra_ram_gib, 8.0);
        assert_eq!(a.extra_vram_gib, 3.0);
        let reason = a.reason.as_deref().unwrap();
        assert!(reason.contains("blender"));
        assert!(reason.contains("krita"));
    }

    #[test]
    fn app_aware_false_disables_everything() {
        let a = assess_for_test(&builtin(), &[proc(1, "blender", "blender", 3.0)], false);
        assert!(!a.app_aware);
        assert!(a.detected.is_empty());
        assert!(a.max_slots_cap.is_none());
        assert!(a.reason.is_none());
    }

    #[test]
    fn user_profile_overrides_builtin_by_name() {
        let user: Value = serde_json::json!([
            {
                "name": "blender",
                "match_names": ["blender"],
                "ram_gib": 2.0,
                "vram_gib": 1.0,
                "export_ram_gib": 4.0,
                "export_vram_gib": 2.0,
                "gui_export_multiplier": 1.5,
                "export_args": ["--render"],
                "cli_flags": ["-b"]
            }
        ]);
        let profiles = effective_profiles(&builtin(), Some(&user));
        let blender = profiles.iter().find(|p| p.name == "blender").unwrap();
        assert_eq!(blender.ram_gib, 2.0);
        assert_eq!(profiles.len(), builtin().len());
    }

    #[test]
    fn user_profile_disabled_and_added() {
        let user: Value = serde_json::json!([
            { "name": "blender", "enabled": false },
            {
                "name": "my-renderer",
                "match_names": ["myrenderer"],
                "ram_gib": 1.0,
                "vram_gib": 0.5,
                "export_ram_gib": 2.0,
                "export_vram_gib": 1.0,
                "gui_export_multiplier": 1.5,
                "export_args": ["--run"],
                "cli_flags": []
            }
        ]);
        let profiles = effective_profiles(&builtin(), Some(&user));
        let blender = profiles.iter().find(|p| p.name == "blender").unwrap();
        assert!(!blender.enabled);
        let mine = profiles.iter().find(|p| p.name == "my-renderer").unwrap();
        assert!(mine.enabled);
        let a = assess_for_test(
            &profiles,
            &[
                proc(1, "blender", "blender", 3.0),
                proc(2, "myrenderer", "myrenderer --run", 2.0),
            ],
            true,
        );
        assert_eq!(a.detected.len(), 1);
        assert_eq!(a.detected[0].name, "my-renderer");
    }

    #[test]
    fn malformed_user_entry_keeps_builtin() {
        let user: Value = serde_json::json!([{ "name": 5 }]);
        let profiles = effective_profiles(&builtin(), Some(&user));
        assert_eq!(profiles.len(), builtin().len());
    }

    #[test]
    fn test_env_var_scan_is_deterministic() {
        use crate::kit::test_env::{lock_env, EnvGuard};
        let _lock = lock_env();
        let _g = EnvGuard::set(
            "LOCAILITY_TEST_PROCESSES",
            r#"[{"pid":1,"name":"blender","cmdline":"blender","rss_gib":2.0}, {"bogus": true}]"#,
        );
        let procs = scan_processes();
        assert_eq!(procs.len(), 1);
        assert_eq!(procs[0].name, "blender");
    }

    #[test]
    fn assessment_fields_drive_cap_and_budget() {
        // A headless (cli) export stays under the VRAM defer threshold, so it
        // caps heavy jobs at one slot instead of deferring them entirely.
        let a = assess_for_test(
            &builtin(),
            &[proc(1, "blender", "blender -b --render", 3.0)],
            true,
        );
        assert_eq!(a.max_slots_cap, Some(1));
        assert!(!a.defer_heavy_jobs);
        assert!(a.extra_ram_gib + a.extra_vram_gib > 0.0);
        let idle = AppAssessment::idle();
        assert!(idle.max_slots_cap.is_none());
        assert!(!idle.defer_heavy_jobs);
        assert_eq!(idle.extra_ram_gib + idle.extra_vram_gib, 0.0);
    }
}
