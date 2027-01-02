// crates/locaility-core/src/hardware/app_identity.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Software identity lookup, version detection, and local caching (issue #37).
//!
//! Prevents substring false positives (such as `systemd-resolve` matching
//! `davinci-resolve`, or `obsidian` matching `obs`) by matching executable
//! names on token boundaries and resolving real software metadata from OS
//! reference materials (Linux `.desktop` entries, macOS `Info.plist`, and
//! `pacman`/`dpkg`/`rpm` package databases), cached in
//! `<state_dir>/app-identity-cache.json` keyed by `(exe_path, mtime_ns, size)`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

const SYSTEM_DAEMON_PREFIXES: [&str; 9] = [
    "systemd-",
    "kworker",
    "dbus-",
    "gvfs-",
    "xdg-",
    "polkit",
    "pipewire",
    "wireplumber",
    "pulseaudio",
];
const SYSTEM_SERVICE_PATH_MARKERS: [&str; 3] = [
    "/lib/systemd/",
    "/usr/lib/systemd/",
    "/usr/libexec/systemd/",
];
const SYSTEM_PACKAGES: [&str; 5] = ["systemd", "dbus", "polkit", "networkmanager", "openssh"];
const SPEC_VERSIONS: [&str; 5] = ["1.0", "1.1", "1.2", "1.4", "1.5"];
const MEDIA_CATEGORIES: [&str; 10] = [
    "audiovideo",
    "video",
    "graphics",
    "3dgraphics",
    "game",
    "photography",
    "recorder",
    "2dgraphics",
    "vectorgraphics",
    "rastergraphics",
];
const CACHE_MAX_ENTRIES: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SoftwareIdentity {
    pub exe_path: String,
    pub mtime_ns: u64,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub categories: Vec<String>,
    pub source: String,
    pub is_system_service: bool,
}

impl SoftwareIdentity {
    fn base(exe_path: &str, mtime_ns: u64, size: u64, source: &str) -> Self {
        Self {
            exe_path: exe_path.to_owned(),
            mtime_ns,
            size,
            app_name: None,
            package: None,
            version: None,
            summary: None,
            categories: Vec::new(),
            source: source.to_owned(),
            is_system_service: is_system_service_path(exe_path),
        }
    }
}

fn base_name(path: &str) -> &str {
    match path.rsplit_once(['/', '\\']) {
        Some((_, name)) => name,
        None => path,
    }
}

fn file_signature(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::metadata(path).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    Some((mtime_ns, meta.len()))
}

pub fn is_system_daemon_name(proc_name: &str) -> bool {
    let lower = proc_name.to_lowercase();
    SYSTEM_DAEMON_PREFIXES.iter().any(|p| lower.starts_with(p))
}

pub fn is_system_service_path(exe_path: &str) -> bool {
    let lower = exe_path.replace('\\', "/").to_lowercase();
    if SYSTEM_SERVICE_PATH_MARKERS
        .iter()
        .any(|m| lower.contains(m))
    {
        return true;
    }
    if lower.starts_with("/sbin/") || lower.starts_with("/usr/sbin/") {
        return true;
    }
    base_name(&lower).starts_with("systemd-")
}

fn normalize_process_name(raw: &str) -> String {
    let lower = raw.to_lowercase();
    match lower.strip_suffix(".exe") {
        Some(stripped) => stripped.to_owned(),
        None => lower,
    }
}

/// Match a process name against a profile pattern on token boundaries so
/// `resolve` never matches `systemd-resolve`, `obs` never matches `obsidian`,
/// and lightweight AI helper daemons (`blender-mcp`, `godot-mcp-pro`,
/// `blender-lsp`) never match heavy DCC/game profiles.
pub fn matches_process_name(proc_name: &str, pattern: &str) -> bool {
    let name = normalize_process_name(proc_name);
    let pat = normalize_process_name(pattern);
    if name.is_empty() || pat.is_empty() || is_system_daemon_name(&name) {
        return false;
    }
    if name == pat {
        return true;
    }
    if !name.starts_with(&pat) {
        return false;
    }
    let rest = &name[pat.len()..];
    if !rest
        .as_bytes()
        .first()
        .is_some_and(|b| matches!(b, b'-' | b'_' | b'.' | b'0'..=b'9'))
    {
        return false;
    }
    let first_suffix_token = rest.split(['-', '_', '.']).find(|tok| !tok.is_empty());
    !matches!(first_suffix_token, Some("mcp" | "lsp"))
}

fn build_identity_haystack(id: &SoftwareIdentity) -> String {
    let mut parts: Vec<String> = Vec::new();
    for value in [&id.app_name, &id.package, &id.summary]
        .into_iter()
        .flatten()
    {
        parts.push(value.to_lowercase());
    }
    parts.join(" ")
}

fn contains_word(text: &str, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let text = text.to_lowercase();
    let token = token.to_lowercase();
    let mut cursor = 0;
    while let Some(offset) = text[cursor..].find(&token) {
        let start = cursor + offset;
        let end = start + token.len();
        let before_ok = text[..start]
            .chars()
            .next_back()
            .map(|c| !c.is_alphanumeric())
            .unwrap_or(true);
        let after_ok = text[end..]
            .chars()
            .next()
            .map(|c| !c.is_alphanumeric())
            .unwrap_or(true);
        if before_ok && after_ok {
            return true;
        }
        let step = text[start..].chars().next().map_or(1, char::len_utf8);
        cursor = start + step;
    }
    false
}

pub fn identity_allows_profile(
    id: &SoftwareIdentity,
    profile_name: &str,
    match_names: &[String],
) -> bool {
    if id.is_system_service {
        return false;
    }
    if id.source == "none" {
        return true;
    }
    let haystack = build_identity_haystack(id);
    if contains_word(&haystack, profile_name)
        || match_names
            .iter()
            .any(|name| contains_word(&haystack, name))
    {
        return true;
    }
    if id
        .categories
        .iter()
        .any(|c| MEDIA_CATEGORIES.contains(&c.as_str()))
    {
        return true;
    }
    id.app_name.is_none() && id.package.is_none()
}

fn extract_exec_command(exec_value: &str) -> String {
    for token in exec_value.split_whitespace() {
        let clean = token.trim_matches(|c| c == '"' || c == '\'');
        if clean == "env" || (clean.contains('=') && !token.starts_with(['"', '\''])) {
            continue;
        }
        return clean.to_owned();
    }
    String::new()
}

fn exec_matches(exec_cmd: &str, target_exe: &str, target_base: &str) -> bool {
    if exec_cmd.is_empty() {
        return false;
    }
    exec_cmd == target_exe || base_name(exec_cmd).eq_ignore_ascii_case(target_base)
}

pub fn parse_desktop_file(
    path: &Path,
    target_exe: &str,
    target_base: &str,
) -> Option<SoftwareIdentity> {
    let content = fs::read_to_string(path).ok()?;
    let (mtime_ns, size) = file_signature(Path::new(target_exe)).unwrap_or((0, 0));
    let mut in_entry = false;
    let mut exec_cmd = String::new();
    let mut app_name: Option<String> = None;
    let mut summary: Option<String> = None;
    let mut categories: Vec<String> = Vec::new();
    let mut version: Option<String> = None;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_entry = trimmed == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key {
            "Exec" if exec_cmd.is_empty() => exec_cmd = extract_exec_command(value),
            "Name" if app_name.is_none() => app_name = Some(value.to_owned()),
            "Comment" if summary.is_none() => summary = Some(value.to_owned()),
            "Categories" if categories.is_empty() => {
                categories = value
                    .split(';')
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                    .map(str::to_lowercase)
                    .collect();
            }
            "X-AppImage-Version" if version.is_none() => version = Some(value.to_owned()),
            "Version" if version.is_none() && !SPEC_VERSIONS.contains(&value) => {
                version = Some(value.to_owned());
            }
            _ => {}
        }
    }

    if !exec_matches(&exec_cmd, target_exe, target_base) {
        return None;
    }
    Some(SoftwareIdentity {
        app_name,
        summary,
        categories,
        version,
        ..SoftwareIdentity::base(target_exe, mtime_ns, size, "desktop")
    })
}

fn lookup_desktop(exe_path: &str, desktop_dirs: &[PathBuf]) -> Option<SoftwareIdentity> {
    let target_base = base_name(exe_path);
    for dir in desktop_dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            if let Some(id) = parse_desktop_file(&path, exe_path, target_base) {
                return Some(id);
            }
        }
    }
    None
}

fn default_desktop_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(xdg) = std::env::var("XDG_DATA_DIRS") {
        for entry in std::env::split_paths(&xdg).filter(|e| !e.as_os_str().is_empty()) {
            dirs.push(entry.join("applications"));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/applications"));
    }
    dirs.push(PathBuf::from("/usr/local/share/applications"));
    dirs.push(PathBuf::from("/usr/share/applications"));
    dirs
}

fn extract_plist_string(content: &str, key: &str) -> Option<String> {
    let key_tag = format!("<key>{key}</key>");
    let after_key = &content[content.find(&key_tag)? + key_tag.len()..];
    let after_open = &after_key[after_key.find("<string>")? + "<string>".len()..];
    let close = after_open.find("</string>")?;
    let val = after_open[..close].trim();
    if val.is_empty() {
        None
    } else {
        Some(val.to_owned())
    }
}

pub fn parse_macos_plist(exe_path: &str) -> Option<SoftwareIdentity> {
    // Normalize backslashes so Windows paths (e.g. C:\...) match the marker;
    // the replacement is 1:1, so indices stay valid for slicing exe_path.
    let norm = exe_path.replace('\\', "/");
    let marker = ".app/Contents/MacOS/";
    let idx = norm.find(marker)?;
    let app_root = &exe_path[..idx + ".app".len()];
    let plist_path = PathBuf::from(app_root).join("Contents").join("Info.plist");
    let content = fs::read_to_string(plist_path).ok()?;
    let (mtime_ns, size) = file_signature(Path::new(exe_path)).unwrap_or((0, 0));
    Some(SoftwareIdentity {
        app_name: extract_plist_string(&content, "CFBundleName"),
        package: extract_plist_string(&content, "CFBundleIdentifier"),
        version: extract_plist_string(&content, "CFBundleShortVersionString"),
        ..SoftwareIdentity::base(exe_path, mtime_ns, size, "plist")
    })
}

fn run_command(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).to_string())
}

struct PackageInfo {
    source: &'static str,
    package: String,
    version: Option<String>,
    summary: Option<String>,
    is_service: bool,
}

fn is_system_package(package: &str, summary: Option<&str>, exe_path: &str) -> bool {
    let lower_pkg = package.to_lowercase();
    if SYSTEM_PACKAGES.contains(&lower_pkg.as_str()) || lower_pkg.starts_with("systemd-") {
        return true;
    }
    if let Some(s) = summary {
        let lower_sum = s.to_lowercase();
        if lower_sum.contains("system and service manager") {
            return true;
        }
    }
    is_system_service_path(exe_path)
}

fn pkg_lookup_enabled() -> bool {
    !matches!(
        std::env::var("LOCAILITY_DISABLE_PKG_LOOKUP").as_deref(),
        Ok("1")
    )
}

fn parse_field_lines(output: &str, key: &str) -> Option<String> {
    for line in output.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        if k.trim() != key {
            continue;
        }
        let value = v.trim();
        if !value.is_empty() {
            return Some(value.to_owned());
        }
    }
    None
}

fn pacman_query(exe_path: &str) -> Option<PackageInfo> {
    let package = run_command("pacman", &["-Qoq", exe_path])?
        .trim()
        .to_owned();
    if package.is_empty() {
        return None;
    }
    let info = run_command("pacman", &["-Qi", &package]).unwrap_or_default();
    let version = parse_field_lines(&info, "Version");
    let summary = parse_field_lines(&info, "Description");
    let is_service = is_system_package(&package, summary.as_deref(), exe_path);
    Some(PackageInfo {
        source: "pacman",
        package,
        version,
        summary,
        is_service,
    })
}

fn dpkg_query(exe_path: &str) -> Option<PackageInfo> {
    let raw = run_command("dpkg", &["-S", exe_path])?;
    let line = raw.lines().next()?;
    let package = line
        .split_once(": ")?
        .0
        .split_whitespace()
        .next()?
        .to_owned();
    if package.is_empty() {
        return None;
    }
    let info = run_command(
        "dpkg-query",
        &["-W", "-f=${Version}\n${binary:Summary}\n", &package],
    )
    .unwrap_or_default();
    let mut lines = info.lines();
    let version = lines.next().filter(|v| !v.is_empty()).map(str::to_owned);
    let summary = lines.next().filter(|v| !v.is_empty()).map(str::to_owned);
    let is_service = is_system_package(&package, summary.as_deref(), exe_path);
    Some(PackageInfo {
        source: "dpkg",
        package,
        version,
        summary,
        is_service,
    })
}

fn rpm_query(exe_path: &str) -> Option<PackageInfo> {
    let raw = run_command(
        "rpm",
        &[
            "-qf",
            "--qf",
            "%{NAME}\t%{VERSION}-%{RELEASE}\t%{SUMMARY}\n",
            exe_path,
        ],
    )?;
    let mut fields = raw.lines().next()?.split('\t');
    let package = fields.next()?.trim().to_owned();
    if package.is_empty() {
        return None;
    }
    let version = fields
        .next()
        .map(str::trim)
        .filter(|v| !v.is_empty() && *v != "(none)")
        .map(str::to_owned);
    let summary = fields
        .next()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned);
    let is_service = is_system_package(&package, summary.as_deref(), exe_path);
    Some(PackageInfo {
        source: "rpm",
        package,
        version,
        summary,
        is_service,
    })
}

fn query_package_manager(exe_path: &str) -> Option<PackageInfo> {
    if !pkg_lookup_enabled() {
        return None;
    }
    pacman_query(exe_path)
        .or_else(|| dpkg_query(exe_path))
        .or_else(|| rpm_query(exe_path))
}

pub struct IdentityCache {
    cache_path: PathBuf,
    entries: HashMap<String, SoftwareIdentity>,
}

impl IdentityCache {
    pub fn open(state_dir: &Path) -> Self {
        let cache_path = state_dir.join("app-identity-cache.json");
        let entries = fs::read_to_string(&cache_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<HashMap<String, SoftwareIdentity>>(&raw).ok())
            .unwrap_or_default();
        Self {
            cache_path,
            entries,
        }
    }

    pub fn lookup(&mut self, exe_path: &str) -> Option<SoftwareIdentity> {
        self.lookup_with_desktop_dirs(exe_path, &default_desktop_dirs())
    }

    pub fn lookup_with_desktop_dirs(
        &mut self,
        exe_path: &str,
        desktop_dirs: &[PathBuf],
    ) -> Option<SoftwareIdentity> {
        if exe_path.is_empty() {
            return None;
        }
        let Some((mtime_ns, size)) = file_signature(Path::new(exe_path)) else {
            if !is_system_service_path(exe_path) {
                return None;
            }
            let mut id = SoftwareIdentity::base(exe_path, 0, 0, "path");
            id.is_system_service = true;
            id.categories.push("system".to_owned());
            return Some(id);
        };
        if let Some(hit) = self
            .entries
            .get(exe_path)
            .filter(|id| id.mtime_ns == mtime_ns && id.size == size)
        {
            return Some(hit.clone());
        }

        let mut resolved = lookup_desktop(exe_path, desktop_dirs)
            .or_else(|| parse_macos_plist(exe_path))
            .unwrap_or_else(|| {
                let source = if is_system_service_path(exe_path) {
                    "path"
                } else {
                    "none"
                };
                SoftwareIdentity::base(exe_path, mtime_ns, size, source)
            });
        resolved.mtime_ns = mtime_ns;
        resolved.size = size;
        if is_system_service_path(exe_path) {
            resolved.is_system_service = true;
            if !resolved.categories.iter().any(|c| c == "system") {
                resolved.categories.push("system".to_owned());
            }
        }
        if let Some(pkg) = query_package_manager(exe_path) {
            if resolved.source == "none" || resolved.source == "path" {
                resolved.source = pkg.source.to_owned();
            }
            if resolved.package.is_none() {
                resolved.package = Some(pkg.package);
            }
            if resolved.version.is_none() {
                resolved.version = pkg.version;
            }
            if resolved.summary.is_none() {
                resolved.summary = pkg.summary;
            }
            if pkg.is_service {
                resolved.is_system_service = true;
            }
        }

        if self.entries.len() >= CACHE_MAX_ENTRIES {
            if let Some(evict_key) = self.entries.keys().next().cloned() {
                self.entries.remove(&evict_key);
            }
        }
        self.entries.insert(exe_path.to_owned(), resolved.clone());
        self.save();
        Some(resolved)
    }

    fn save(&self) {
        let Some(parent) = self.cache_path.parent() else {
            return;
        };
        if fs::create_dir_all(parent).is_err() {
            return;
        }
        let Ok(raw) = serde_json::to_string_pretty(&self.entries) else {
            return;
        };
        let tmp = self
            .cache_path
            .with_extension(format!("json.tmp.{}", std::process::id()));
        if fs::write(&tmp, format!("{raw}\n")).is_ok() {
            let _ = fs::rename(&tmp, &self.cache_path);
        }
    }
}
