// crates/locaility-core/src/hardware/app_guard_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and regression tests for app_guard and app_identity (issues #22, #37).

use std::fs;
use std::path::PathBuf;

use serde_json::Value;

use crate::app_guard::{
    assess_for_test, assess_with_cache, builtin_profiles, effective_profiles, scan_processes,
    AppAssessment, AppProfile, ProcInfo,
};
use crate::app_identity::{
    identity_allows_profile, is_system_service_path, matches_process_name, parse_desktop_file,
    parse_macos_plist, IdentityCache, SoftwareIdentity,
};

fn builtin() -> Vec<AppProfile> {
    builtin_profiles()
}

fn proc<'a>(pid: u32, name: &'a str, cmdline: &'a str, rss: f64) -> (u32, &'a str, &'a str, f64) {
    (pid, name, cmdline, rss)
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "locaility-app-id-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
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
    assert_eq!(a.detected[0].ram_gib, 4.0);
    assert_eq!(a.detected[0].vram_gib, 2.0);
    assert_eq!(a.max_slots_cap, Some(1));
    assert!(!a.defer_heavy_jobs);
    assert!(a.reason.as_deref().unwrap().starts_with("blender (active"));
}

#[test]
fn active_app_never_below_observed_rss() {
    let a = assess_for_test(&builtin(), &[proc(1, "krita", "/usr/bin/krita", 5.5)], true);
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
    assert_eq!(a.detected[0].ram_gib, 15.0);
    assert_eq!(a.detected[0].vram_gib, 9.0);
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

#[test]
fn systemd_resolve_and_obsidian_do_not_false_trigger() {
    let a = assess_for_test(
        &builtin(),
        &[
            proc(
                1247,
                "systemd-resolve",
                "/usr/lib/systemd/systemd-resolved",
                0.02,
            ),
            proc(1248, "obsidian", "/usr/bin/obsidian", 0.4),
            proc(1249, "blobs-worker", "/usr/bin/blobs-worker", 0.1),
        ],
        true,
    );
    assert!(a.detected.is_empty(), "false positive: {:?}", a.detected);
    assert!(a.reason.is_none());
}

#[test]
fn token_boundary_matches_real_binaries_and_versions() {
    assert!(matches_process_name("resolve", "resolve"));
    assert!(matches_process_name("Resolve.exe", "resolve"));
    assert!(matches_process_name("blender-4.3", "blender"));
    assert!(matches_process_name("godot4", "godot"));
    assert!(matches_process_name("obs64", "obs"));
    assert!(matches_process_name("obs-studio", "obs"));
    assert!(!matches_process_name("systemd-resolve", "resolve"));
    assert!(!matches_process_name("obsidian", "obs"));
    assert!(!matches_process_name("jobs", "obs"));
    assert!(is_system_service_path("/usr/lib/systemd/systemd-resolved"));
    assert!(!is_system_service_path("/opt/resolve/bin/resolve"));
}

#[test]
fn mcp_and_lsp_stdio_wrappers_never_trigger_heavy_app_guard() {
    for (proc_name, pat) in [
        ("blender-mcp", "blender"),
        ("blender_mcp", "blender"),
        ("godot-mcp-pro", "godot"),
        ("obs-mcp", "obs"),
        ("blender-lsp", "blender"),
        ("unity_lsp_server", "unity"),
    ] {
        assert!(
            !matches_process_name(proc_name, pat),
            "MCP/LSP helper '{proc_name}' must not match heavy app '{pat}'"
        );
    }
    let a = assess_for_test(
        &builtin(),
        &[
            proc(
                877474,
                "blender-mcp",
                "/opt/blender-mcp/bin/python /opt/blender-mcp/bin/blender-mcp --transport stdio",
                0.02,
            ),
            proc(
                877475,
                "blender",
                "/usr/bin/python3 -m blender_addon_bridge --transport stdio",
                0.02,
            ),
        ],
        true,
    );
    assert!(
        a.detected.is_empty(),
        "MCP stdio helpers must never reserve heavy RAM/VRAM: {:?}",
        a.detected
    );
}

#[test]
fn desktop_lookup_and_cache_detect_version_and_reject_unrelated_apps() {
    use crate::kit::test_env::{lock_env, EnvGuard};
    let _lock = lock_env();
    let _no_pkg = EnvGuard::set("LOCAILITY_DISABLE_PKG_LOOKUP", "1");

    let root = temp_dir("desktop-cache");
    let state_dir = root.join("state");
    let desktop_dir = root.join("applications");
    let bin_dir = root.join("bin");
    fs::create_dir_all(&desktop_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();

    let resolve_bin = bin_dir.join("resolve");
    fs::write(&resolve_bin, b"fake-resolve-v19").unwrap();
    fs::write(
        desktop_dir.join("com.blackmagicdesign.resolve.desktop"),
        format!(
            "[Desktop Entry]\nName=DaVinci Resolve\nExec=env QT_SCALE_FACTOR=1 \"{}\" %u\nComment=Video Editor\nCategories=AudioVideo;Video;\nX-AppImage-Version=19.1.2\n",
            resolve_bin.display()
        ),
    )
    .unwrap();

    let parsed = parse_desktop_file(
        &desktop_dir.join("com.blackmagicdesign.resolve.desktop"),
        &resolve_bin.to_string_lossy(),
        "resolve",
    )
    .expect("should parse matching desktop file");
    assert_eq!(parsed.app_name.as_deref(), Some("DaVinci Resolve"));
    assert_eq!(parsed.version.as_deref(), Some("19.1.2"));
    assert_eq!(parsed.source, "desktop");

    let mut cache = IdentityCache::open(&state_dir);
    let first = cache
        .lookup_with_desktop_dirs(
            &resolve_bin.to_string_lossy(),
            std::slice::from_ref(&desktop_dir),
        )
        .expect("resolved via desktop");
    assert_eq!(first.version.as_deref(), Some("19.1.2"));
    assert!(state_dir.join("app-identity-cache.json").is_file());

    // Delete desktop file: second lookup must still hit persistent disk cache.
    fs::remove_file(desktop_dir.join("com.blackmagicdesign.resolve.desktop")).unwrap();
    let mut cache2 = IdentityCache::open(&state_dir);
    let cached = cache2
        .lookup_with_desktop_dirs(
            &resolve_bin.to_string_lossy(),
            std::slice::from_ref(&desktop_dir),
        )
        .expect("cached hit");
    assert_eq!(cached.version.as_deref(), Some("19.1.2"));
    assert_eq!(cached.source, "desktop");

    // Assess using cached identity: version appears in DetectedApp and reason.
    let procs = vec![ProcInfo {
        pid: 42,
        name: "resolve".to_string(),
        cmdline: resolve_bin.to_string_lossy().into_owned(),
        rss_gib: 2.0,
        exe_path: Some(resolve_bin.to_string_lossy().into_owned()),
    }];
    let a = assess_with_cache(&builtin(), &procs, true, Some(&mut cache2));
    assert_eq!(a.detected.len(), 1);
    assert_eq!(a.detected[0].version.as_deref(), Some("19.1.2"));
    assert_eq!(a.detected[0].app_name.as_deref(), Some("DaVinci Resolve"));
    assert!(a.reason.as_deref().unwrap().contains("v19.1.2"));

    // Unrelated Office app identity must be rejected for obs profile.
    let unrelated = SoftwareIdentity {
        exe_path: "/usr/bin/obs".to_string(),
        mtime_ns: 1,
        size: 10,
        app_name: Some("Obsidian Notes".to_string()),
        package: Some("obsidian".to_string()),
        version: Some("1.7.0".to_string()),
        summary: Some("Markdown knowledge base".to_string()),
        categories: vec!["office".to_string()],
        source: "desktop".to_string(),
        is_system_service: false,
    };
    assert!(!identity_allows_profile(
        &unrelated,
        "obs",
        &["obs".to_string()]
    ));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn macos_plist_parser_extracts_name_and_version() {
    let root = temp_dir("plist");
    let macos = root.join("Blender.app").join("Contents").join("MacOS");
    fs::create_dir_all(&macos).unwrap();
    let exe = macos.join("Blender");
    fs::write(&exe, b"bin").unwrap();
    fs::write(
        root.join("Blender.app").join("Contents").join("Info.plist"),
        "<plist><dict><key>CFBundleName</key><string>Blender</string><key>CFBundleIdentifier</key><string>org.blenderfoundation.blender</string><key>CFBundleShortVersionString</key><string>4.3.2</string></dict></plist>",
    )
    .unwrap();
    let id = parse_macos_plist(&exe.to_string_lossy()).expect("plist parsed");
    assert_eq!(id.app_name.as_deref(), Some("Blender"));
    assert_eq!(id.package.as_deref(), Some("org.blenderfoundation.blender"));
    assert_eq!(id.version.as_deref(), Some("4.3.2"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn windows_style_paths_are_normalized() {
    // Backslashes are normalized before marker checks so Windows-style paths
    // still match systemd service markers.
    assert!(is_system_service_path(r"C:\opt\usr\lib\systemd\helper"));
    assert!(!is_system_service_path(r"C:\Users\me\apps\obs.exe"));
}

#[test]
fn macos_plist_resolves_with_mixed_separators() {
    let root = temp_dir("plist-mixed");
    let macos = root.join("Blender.app").join("Contents").join("MacOS");
    fs::create_dir_all(&macos).unwrap();
    let exe = macos.join("Blender");
    fs::write(&exe, b"bin").unwrap();
    fs::write(
        root.join("Blender.app").join("Contents").join("Info.plist"),
        "<plist><dict><key>CFBundleName</key><string>Blender</string><key>CFBundleShortVersionString</key><string>4.3.2</string></dict></plist>",
    )
    .unwrap();
    // Windows-style tail: backslashes after `.app` must still resolve via
    // normalization, with app_dir sliced from the original path.
    let mixed = exe
        .to_string_lossy()
        .replace("/Contents", "\\Contents")
        .replace("/MacOS", "\\MacOS");
    let id = parse_macos_plist(&mixed).expect("mixed-separator plist parsed");
    assert_eq!(id.app_name.as_deref(), Some("Blender"));
    assert_eq!(id.version.as_deref(), Some("4.3.2"));
    let _ = fs::remove_dir_all(&root);
}
