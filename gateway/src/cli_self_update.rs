// gateway/src/cli_self_update.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Standalone binary self-updater (`locaility update --self [--version X.Y.Z]`).
//!
//! Security invariants:
//! - Uses `curl` with TLS 1.2+ for remote HTTPS downloads (zero new TLS crates);
//!   plaintext HTTP is rejected for non-loopback `LOCAILITY_RELEASE_BASE_URL`.
//! - Fails closed if `SHA256SUMS` is missing, omits the target archive, or does
//!   not match the streaming SHA-256 digest computed by `node_staging::sha256_file`.
//! - Stages into a private `0700` temp dir cleaned on drop, rejects symlinks,
//!   and atomically replaces `<bin_dir>/locaility-gateway(.exe)` before refreshing
//!   all multi-call launchers.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::cli_install::link_multicall_rust;
use crate::config::is_loopback_host;
use crate::http_client;
use crate::kit;
use crate::node_staging;

const DEFAULT_REPO: &str = "TunedChaos/locaility";
static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct SelfUpdateOpts {
    pub version: Option<String>,
    pub bin_dir: PathBuf,
    pub dry_run: bool,
}

#[derive(Debug, Clone)]
pub struct SelfUpdateOutcome {
    pub version: String,
    pub dest: PathBuf,
}

struct TempWorkDir {
    path: PathBuf,
}

impl TempWorkDir {
    fn new() -> Result<Self, String> {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "locaility-self-update-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path)
            .map_err(|e| format!("cannot create staging directory {}: {e}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o700));
        }
        Ok(Self { path })
    }
}

impl Drop for TempWorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Return `(target_triple, archive_extension)` for the current platform.
pub fn current_target_triple() -> Result<(&'static str, &'static str), String> {
    target_triple_for(std::env::consts::OS, std::env::consts::ARCH)
}

pub fn target_triple_for(os: &str, arch: &str) -> Result<(&'static str, &'static str), String> {
    match (os, arch) {
        ("linux", "x86_64") => Ok(("x86_64-unknown-linux-gnu", "tar.gz")),
        ("linux", "aarch64") => Ok(("aarch64-unknown-linux-gnu", "tar.gz")),
        ("macos", "aarch64") => Ok(("aarch64-apple-darwin", "tar.gz")),
        ("windows", "x86_64") => Ok(("x86_64-pc-windows-msvc", "zip")),
        _ => Err(format!(
            "no prebuilt release binary for {os}/{arch}; build from source with `locaility update --from-source`"
        )),
    }
}

/// Strip an optional leading `v` and validate that `raw` is a clean semver tag.
pub fn normalize_version(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let v = trimmed.strip_prefix('v').unwrap_or(trimmed);
    let parts: Vec<&str> = v.split('.').collect();
    if parts.len() < 3 {
        return Err(format!("invalid version '{raw}' (expected X.Y.Z)"));
    }
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() {
            return Err(format!("invalid version '{raw}' (empty component)"));
        }
        let valid = if idx < 2 {
            part.bytes().all(|b| b.is_ascii_digit())
        } else {
            let (num, suffix) = part.split_once('-').unwrap_or((part, ""));
            !num.is_empty()
                && num.bytes().all(|b| b.is_ascii_digit())
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        };
        if !valid {
            return Err(format!("invalid version '{raw}'"));
        }
    }
    Ok(v.to_string())
}

fn validate_repo(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let Some((owner, repo)) = s.split_once('/') else {
        return Err(format!(
            "invalid LOCAILITY_REPO '{s}' (expected owner/repo)"
        ));
    };
    let ok_part = |p: &str| {
        !p.is_empty()
            && p != "."
            && p != ".."
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if !ok_part(owner) || !ok_part(repo) || repo.contains('/') {
        return Err(format!(
            "invalid LOCAILITY_REPO '{s}' (expected owner/repo)"
        ));
    }
    Ok(s.to_string())
}

/// Parse a `SHA256SUMS` document and return the lowercase 64-hex digest matching
/// `filename` verbatim (`sha256  filename` or `sha256 *filename`).
pub fn parse_sha256sums(text: &str, filename: &str) -> Option<String> {
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((digest, rest)) = line
            .split_once("  ")
            .or_else(|| line.split_once(" *"))
            .or_else(|| line.split_once('\t'))
        else {
            continue;
        };
        let digest = digest.trim();
        let name = rest.trim().trim_start_matches('*');
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if name == filename {
            return Some(digest.to_ascii_lowercase());
        }
    }
    None
}

fn validate_release_base_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim().trim_end_matches('/');
    if trimmed.starts_with("https://") {
        return Ok(trimmed.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("http://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let host = if let Some(inner) = authority.strip_prefix('[') {
            inner.split(']').next().unwrap_or_default()
        } else {
            authority.split(':').next().unwrap_or_default()
        };
        if is_loopback_host(host) {
            return Ok(trimmed.to_string());
        }
        return Err(format!(
            "refusing plaintext http:// release base URL on non-loopback host '{host}'"
        ));
    }
    Err(format!(
        "release base URL must use https:// (got '{trimmed}')"
    ))
}

fn parse_semver_tuple(ver: &str) -> Option<(u64, u64, u64)> {
    let core = ver.split('-').next()?;
    let mut it = core.split('.');
    let major = it.next()?.parse().ok()?;
    let minor = it.next()?.parse().ok()?;
    let patch = it.next()?.parse().ok()?;
    Some((major, minor, patch))
}

fn infer_version_from_archive_dir(dir: &Path, triple: &str, ext: &str) -> Result<String, String> {
    let suffix = format!("-{triple}.{ext}");
    let mut best: Option<((u64, u64, u64), String)> = None;
    let rd = fs::read_dir(dir)
        .map_err(|e| format!("cannot read LOCAILITY_ARCHIVE_DIR {}: {e}", dir.display()))?;
    for entry in rd.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Some(mid) = name
            .strip_prefix("locaility-v")
            .and_then(|s| s.strip_suffix(&suffix))
        else {
            continue;
        };
        if let Ok(norm) = normalize_version(mid) {
            if let Some(key) = parse_semver_tuple(&norm) {
                if best.as_ref().is_none_or(|(k, _)| key > *k) {
                    best = Some((key, norm));
                }
            }
        }
    }
    best.map(|(_, v)| v).ok_or_else(|| {
        format!(
            "no archive matching locaility-v*-{triple}.{ext} found in {}; pass --version X.Y.Z",
            dir.display()
        )
    })
}

fn resolve_latest_release_version(repo: &str) -> Result<String, String> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let ua = format!("locaility/{}", kit::VERSION);
    let body = http_client::get_https_json(&url, &ua, 15.0)
        .map_err(|e| format!("could not resolve latest release from {url}: {e}"))?;
    let tag = body
        .get("tag_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("GitHub release response from {url} missing tag_name"))?;
    normalize_version(tag)
}

fn curl_download_file(url: &str, dest: &Path) -> Result<(), String> {
    let mut cmd = Command::new("curl");
    cmd.arg("-fsSL")
        .arg("--max-time")
        .arg("120")
        .arg("-A")
        .arg(format!("locaility/{}", kit::VERSION));
    if url.starts_with("https://") {
        cmd.arg("--proto").arg("=https").arg("--tlsv1.2");
    }
    cmd.arg("-o").arg(dest).arg(url);
    let out = cmd
        .output()
        .map_err(|e| format!("failed to run curl for {url}: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("download failed for {url}: {}", stderr.trim()));
    }
    Ok(())
}

fn extract_gateway_binary(
    archive: &Path,
    ext: &str,
    extract_dir: &Path,
) -> Result<PathBuf, String> {
    fs::create_dir_all(extract_dir)
        .map_err(|e| format!("cannot create {}: {e}", extract_dir.display()))?;
    let out = if ext == "tar.gz" {
        Command::new("tar")
            .arg("-xzf")
            .arg(archive)
            .arg("-C")
            .arg(extract_dir)
            .output()
            .map_err(|e| format!("failed to run tar: {e}"))?
    } else {
        let tar_try = Command::new("tar")
            .arg("-xf")
            .arg(archive)
            .arg("-C")
            .arg(extract_dir)
            .output();
        match tar_try {
            Ok(res) if res.status.success() => res,
            _ => {
                #[cfg(windows)]
                {
                    Command::new("powershell")
                        .args([
                            "-NoProfile",
                            "-Command",
                            &format!(
                                "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
                                archive.display(),
                                extract_dir.display()
                            ),
                        ])
                        .output()
                        .map_err(|e| format!("failed to extract zip archive: {e}"))?
                }
                #[cfg(not(windows))]
                {
                    Command::new("unzip")
                        .arg("-q")
                        .arg("-o")
                        .arg(archive)
                        .arg("-d")
                        .arg(extract_dir)
                        .output()
                        .map_err(|e| format!("failed to run unzip: {e}"))?
                }
            }
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "failed to extract {}: {}",
            archive.display(),
            stderr.trim()
        ));
    }

    let bin_name = if cfg!(windows) {
        "locaility-gateway.exe"
    } else {
        "locaility-gateway"
    };
    let direct = extract_dir.join(bin_name);
    let candidate = if direct.exists() {
        direct
    } else {
        // Check one subdirectory level in case an archive wraps the binary in a folder.
        let mut found = None;
        if let Ok(rd) = fs::read_dir(extract_dir) {
            for entry in rd.flatten() {
                let sub = entry.path().join(bin_name);
                if sub.exists() {
                    found = Some(sub);
                    break;
                }
            }
        }
        found.ok_or_else(|| format!("archive {} did not contain {bin_name}", archive.display()))?
    };

    let meta = fs::symlink_metadata(&candidate)
        .map_err(|e| format!("cannot inspect extracted binary: {e}"))?;
    if !meta.file_type().is_file() || meta.len() == 0 {
        return Err(format!(
            "extracted {} is not a non-empty regular file",
            candidate.display()
        ));
    }
    Ok(candidate)
}

fn install_binary_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    #[cfg(windows)]
    {
        if let Err(err) = kit::atomic_write(dest, bytes, None) {
            let old = dest.with_extension("exe.old");
            let _ = fs::remove_file(&old);
            if fs::rename(dest, &old).is_ok() {
                kit::atomic_write(dest, bytes, None)?;
                return Ok(());
            }
            return Err(err);
        }
    }
    #[cfg(not(windows))]
    {
        kit::atomic_write(dest, bytes, None)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dest, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("cannot chmod {}: {e}", dest.display()))?;
    }
    Ok(())
}

/// Download (or load from `LOCAILITY_ARCHIVE_DIR`), verify `SHA256SUMS`
/// fail-closed, atomically install `locaility-gateway(.exe)`, and refresh all
/// multi-call launchers in `opts.bin_dir`.
pub fn run_self_update(
    opts: &SelfUpdateOpts,
    state_dir: &Path,
) -> Result<SelfUpdateOutcome, String> {
    let (triple, ext) = current_target_triple()?;
    let archive_dir = std::env::var("LOCAILITY_ARCHIVE_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let repo_raw = std::env::var("LOCAILITY_REPO")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_REPO.to_string());
    let repo = validate_repo(&repo_raw)?;

    let version = match opts.version.as_deref() {
        Some(v) => normalize_version(v)?,
        None => match archive_dir.as_deref() {
            Some(dir) => infer_version_from_archive_dir(dir, triple, ext)?,
            None => resolve_latest_release_version(&repo)?,
        },
    };
    let archive_name = format!("locaility-v{version}-{triple}.{ext}");
    let exe_name = if cfg!(windows) {
        "locaility-gateway.exe"
    } else {
        "locaility-gateway"
    };
    let dest = opts.bin_dir.join(exe_name);

    let source_desc = if let Some(ref dir) = archive_dir {
        format!("local archive {}", dir.join(&archive_name).display())
    } else {
        let base_raw = std::env::var("LOCAILITY_RELEASE_BASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("https://github.com/{repo}/releases/download"));
        let base = validate_release_base_url(&base_raw)?;
        format!("{base}/v{version}/{archive_name}")
    };

    println!("== Self-update: v{} -> v{version} ({triple})", kit::VERSION);
    println!("  source: {source_desc}");
    println!("  target: {}", dest.display());

    if opts.dry_run {
        println!("  dry run: would download, verify SHA256SUMS, install binary, and refresh multi-call links");
        link_multicall_rust(&opts.bin_dir, &dest, true);
        return Ok(SelfUpdateOutcome { version, dest });
    }

    let work = TempWorkDir::new()?;
    let sums_path = work.path.join("SHA256SUMS");
    let archive_path = work.path.join(&archive_name);

    if let Some(ref dir) = archive_dir {
        let local_sums = dir.join("SHA256SUMS");
        let local_arch = dir.join(&archive_name);
        if !local_sums.is_file() {
            return Err(format!(
                "missing SHA256SUMS in LOCAILITY_ARCHIVE_DIR ({}); refusing unverified install",
                local_sums.display()
            ));
        }
        if !local_arch.is_file() {
            return Err(format!(
                "missing archive {} in LOCAILITY_ARCHIVE_DIR",
                local_arch.display()
            ));
        }
        fs::copy(&local_sums, &sums_path)
            .map_err(|e| format!("cannot copy {}: {e}", local_sums.display()))?;
        fs::copy(&local_arch, &archive_path)
            .map_err(|e| format!("cannot copy {}: {e}", local_arch.display()))?;
    } else {
        let base_raw = std::env::var("LOCAILITY_RELEASE_BASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("https://github.com/{repo}/releases/download"));
        let base = validate_release_base_url(&base_raw)?;
        let sums_url = format!("{base}/v{version}/SHA256SUMS");
        let arch_url = format!("{base}/v{version}/{archive_name}");
        curl_download_file(&sums_url, &sums_path)?;
        curl_download_file(&arch_url, &archive_path)?;
    }

    let sums_text = fs::read_to_string(&sums_path)
        .map_err(|e| format!("cannot read {}: {e}", sums_path.display()))?;
    let expected = parse_sha256sums(&sums_text, &archive_name).ok_or_else(|| {
        format!("SHA256SUMS does not contain a valid SHA-256 entry for {archive_name}; aborting")
    })?;
    let (actual, size_bytes) = node_staging::sha256_file(&archive_path)?;
    if actual != expected {
        return Err(format!(
            "SHA-256 checksum mismatch for {archive_name}: expected {expected}, got {actual}; aborting without modifying {}",
            dest.display()
        ));
    }
    println!(
        "  verified SHA-256 ({} bytes): {}",
        size_bytes,
        &actual[..16]
    );

    let custom_source = archive_dir.is_some()
        || std::env::var("LOCAILITY_RELEASE_BASE_URL")
            .ok()
            .is_some_and(|s| !s.trim().is_empty())
        || repo != DEFAULT_REPO;
    let require_attest = crate::profiles::attestation::is_attestation_required(state_dir, false);
    if crate::profiles::attestation::verify_github_release_artifact(
        &archive_path,
        DEFAULT_REPO,
        ".github/workflows/release.yml",
        custom_source,
        require_attest,
    )?
    .is_verified()
    {
        println!("  verified SLSA build provenance ({DEFAULT_REPO})");
    }

    let extracted = extract_gateway_binary(&archive_path, ext, &work.path.join("extract"))?;
    let bytes =
        fs::read(&extracted).map_err(|e| format!("cannot read {}: {e}", extracted.display()))?;
    install_binary_atomic(&dest, &bytes)?;
    println!("  installed {}", dest.display());
    link_multicall_rust(&opts.bin_dir, &dest, false);
    let _ = sync_extracted_legal_docs(&extracted, state_dir);

    Ok(SelfUpdateOutcome { version, dest })
}

pub(crate) const BUNDLED_LEGAL_DOCS: [&str; 6] = [
    "LICENSE",
    "LICENSE-APACHE",
    "NOTICE",
    "ATTRIBUTIONS.md",
    "DISCLAIMER.md",
    "THIRD_PARTY_NOTICES.md",
];

pub(crate) fn sync_extracted_legal_docs(extracted_bin: &Path, state_dir: &Path) -> usize {
    const MAX_DOC_BYTES: u64 = 2 * 1024 * 1024;
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Some(parent) = extracted_bin.parent() {
        search_dirs.push(parent.to_path_buf());
        if let Some(grand) = parent.parent() {
            search_dirs.push(grand.to_path_buf());
        }
    }
    if search_dirs.is_empty() {
        return 0;
    }
    let lic_dir = state_dir.join("licenses");
    if fs::create_dir_all(&lic_dir).is_err() {
        return 0;
    }
    let mut copied = 0usize;
    for name in BUNDLED_LEGAL_DOCS {
        let Some(src) = search_dirs.iter().map(|d| d.join(name)).find(|p| {
            fs::symlink_metadata(p)
                .ok()
                .is_some_and(|m| m.file_type().is_file() && m.len() <= MAX_DOC_BYTES)
        }) else {
            continue;
        };
        if let Ok(bytes) = fs::read(&src) {
            if kit::atomic_write(&lic_dir.join(name), &bytes, None).is_ok() {
                copied += 1;
            }
        }
    }
    copied
}

/// CLI entrypoint helper for `locaility update --self [--version X.Y.Z]`.
/// After installing the verified binary, delegates the remaining update pass
/// (options, rules, version record) to the newly installed binary when a
/// `config.json` already exists in `state_dir`.
pub fn handle_self_update_cmd(
    argv: &[String],
    state_dir: &Path,
    bin_dir: &Path,
    self_version: Option<String>,
    dry_run: bool,
) -> i32 {
    let su_opts = SelfUpdateOpts {
        version: self_version,
        bin_dir: bin_dir.to_path_buf(),
        dry_run,
    };
    let outcome = match run_self_update(&su_opts, state_dir) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("locaility update --self: {e}");
            return 1;
        }
    };
    if dry_run {
        return 0;
    }
    if state_dir.join("config.json").is_file() {
        let mut fwd: Vec<String> = vec![
            "kit".into(),
            "update".into(),
            "--no-build".into(),
            "--bin-dir".into(),
            bin_dir.display().to_string(),
        ];
        let mut j = 0;
        while j < argv.len() {
            let a = argv[j].as_str();
            if a == "--self" {
                j += 1;
                continue;
            }
            if a == "--version" {
                j += 2;
                continue;
            }
            if a.starts_with("--version=") || a == "--no-build" {
                j += 1;
                continue;
            }
            if a == "--bin-dir" {
                j += 2;
                continue;
            }
            if a.starts_with("--bin-dir=") {
                j += 1;
                continue;
            }
            fwd.push(argv[j].clone());
            j += 1;
        }
        let status = Command::new(&outcome.dest)
            .args(&fwd)
            .env("LOCAILITY_STATE", state_dir)
            .status();
        return match status {
            Ok(s) => s.code().unwrap_or(1),
            Err(e) => {
                eprintln!(
                    "locaility update --self: installed {} but post-update pass failed: {e}",
                    outcome.dest.display()
                );
                1
            }
        };
    }
    let _ = crate::version::record_installed(state_dir, &outcome.version);
    crate::service::restart_after_update_if_idle(state_dir, &outcome.version, false);
    println!(
        "\n== Version: {} (binary updated; run `locaility install` to configure slots and rules)",
        outcome.version
    );
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_sha256sums_handles_text_binary_and_rejects_bad_digests() {
        let good = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let upper = "ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789";
        let body = format!(
            "# comment line\n\nshort  other.tar.gz\n{good}  locaility-v0.9.1-x86_64-unknown-linux-gnu.tar.gz\n{upper} *locaility-v0.9.1-aarch64-apple-darwin.tar.gz\n"
        );
        assert_eq!(
            parse_sha256sums(&body, "locaility-v0.9.1-x86_64-unknown-linux-gnu.tar.gz").as_deref(),
            Some(good)
        );
        assert_eq!(
            parse_sha256sums(&body, "locaility-v0.9.1-aarch64-apple-darwin.tar.gz").as_deref(),
            Some(upper.to_ascii_lowercase().as_str())
        );
        assert_eq!(parse_sha256sums(&body, "other.tar.gz"), None);
        assert_eq!(parse_sha256sums(&body, "missing.tar.gz"), None);
    }

    #[test]
    fn normalize_version_and_url_guardrails() {
        assert_eq!(normalize_version("v0.9.1").unwrap(), "0.9.1");
        assert_eq!(normalize_version("1.0.0-rc.1").unwrap(), "1.0.0-rc.1");
        assert!(normalize_version("../0.9.1").is_err());
        assert!(normalize_version("0.9").is_err());

        assert!(validate_release_base_url("https://github.com/org/repo/releases/download").is_ok());
        assert!(validate_release_base_url("http://127.0.0.1:8080/releases").is_ok());
        assert!(validate_release_base_url("http://evil.example/releases").is_err());

        assert_eq!(
            target_triple_for("linux", "x86_64").unwrap(),
            ("x86_64-unknown-linux-gnu", "tar.gz")
        );
        assert_eq!(
            target_triple_for("windows", "x86_64").unwrap(),
            ("x86_64-pc-windows-msvc", "zip")
        );
        assert!(target_triple_for("freebsd", "riscv64").is_err());
    }

    #[test]
    fn sync_extracted_legal_docs_copies_bundled_release_notices_into_state_licenses() {
        let extract_dir = crate::kit::test_env::unique_temp_dir("self-upd-extract");
        let state_dir = crate::kit::test_env::unique_temp_dir("self-upd-state");
        let fake_bin = extract_dir.join("locaility-gateway");
        fs::write(&fake_bin, b"binary").unwrap();
        for name in BUNDLED_LEGAL_DOCS {
            fs::write(extract_dir.join(name), format!("doc:{name}\n")).unwrap();
        }
        let copied = sync_extracted_legal_docs(&fake_bin, &state_dir);
        assert_eq!(copied, 6);
        let lic_dir = state_dir.join("licenses");
        for name in BUNDLED_LEGAL_DOCS {
            assert_eq!(
                fs::read_to_string(lic_dir.join(name)).unwrap(),
                format!("doc:{name}\n")
            );
        }
        let _ = fs::remove_dir_all(&extract_dir);
        let _ = fs::remove_dir_all(&state_dir);
    }
}
