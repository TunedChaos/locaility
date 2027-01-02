// crates/locaility-cli/tests/self_update_completions.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Black-box CLI integration tests for `locaility completions <shell>` and
//! offline fail-closed `locaility update --self` (v0.9.1).

#[cfg(unix)]
mod common;

#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[cfg(unix)]
use common::TempDir;

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_locaility-gateway"))
}

#[cfg(unix)]
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("repo root")
        .to_path_buf()
}

#[test]
fn completions_emits_valid_scripts_and_rejects_unknown_shell() {
    for shell in ["bash", "zsh", "fish", "powershell"] {
        let out = Command::new(bin_path())
            .args(["kit", "completions", shell])
            .stdin(Stdio::null())
            .output()
            .expect("run completions");
        assert!(
            out.status.success(),
            "completions {shell} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        for bin in [
            "locaility",
            "llm-use",
            "llm-ask",
            "llm-find",
            "locaility-gateway",
            "locaility-node",
            "locaility-mcp",
        ] {
            assert!(stdout.contains(bin), "{shell} completion missing {bin}");
        }
        #[cfg(unix)]
        if shell == "bash" {
            let check = Command::new("bash")
                .arg("-n")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn();
            if let Ok(mut child) = check {
                use std::io::Write;
                let _ = child.stdin.as_mut().unwrap().write_all(stdout.as_bytes());
                let res = child.wait_with_output().unwrap();
                assert!(
                    res.status.success(),
                    "bash -n rejected bash completions: {}",
                    String::from_utf8_lossy(&res.stderr)
                );
            }
        }
    }

    let bad = Command::new(bin_path())
        .args(["kit", "completions", "not-a-shell"])
        .stdin(Stdio::null())
        .output()
        .expect("run completions bad shell");
    assert_eq!(bad.status.code(), Some(2));
}

#[test]
#[cfg(unix)]
fn self_update_offline_verifies_sha256_and_fails_closed_on_tamper() {
    let target = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        _ => return,
    };
    let ver = fs::read_to_string(repo_root().join("VERSION"))
        .expect("VERSION")
        .trim()
        .to_string();

    let tmp = TempDir::new("self-update");
    let dist = tmp.path.join("dist");
    let stage = tmp.path.join("stage");
    let bin_dir = tmp.path.join("bin");
    let state_dir = tmp.path.join("state");
    fs::create_dir_all(&dist).unwrap();
    fs::create_dir_all(&stage).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&state_dir).unwrap();

    fs::copy(bin_path(), stage.join("locaility-gateway")).unwrap();
    let archive_name = format!("locaility-v{ver}-{target}.tar.gz");
    let archive_path = dist.join(&archive_name);
    let tar = Command::new("tar")
        .args(["-czf"])
        .arg(&archive_path)
        .args(["-C"])
        .arg(&stage)
        .arg("locaility-gateway")
        .output()
        .expect("create tar.gz");
    assert!(tar.status.success(), "tar failed");

    let hash_out = Command::new("sh")
        .arg("-c")
        .arg(format!(
            "cd {:?} && (sha256sum {:?} || shasum -a 256 {:?})",
            dist, archive_name, archive_name
        ))
        .output()
        .expect("compute sha256");
    assert!(hash_out.status.success());
    fs::write(dist.join("SHA256SUMS"), &hash_out.stdout).unwrap();

    // 1. Dry-run succeeds and writes nothing into bin_dir.
    let dry = Command::new(bin_path())
        .args([
            "kit",
            "update",
            "--self",
            "--version",
            &ver,
            "--bin-dir",
            bin_dir.to_str().unwrap(),
            "--dry-run",
        ])
        .env("LOCAILITY_ARCHIVE_DIR", &dist)
        .env("LOCAILITY_STATE", &state_dir)
        .env("HOME", &tmp.path)
        .output()
        .expect("run update --self --dry-run");
    assert!(
        dry.status.success(),
        "dry-run failed: {}{}",
        String::from_utf8_lossy(&dry.stdout),
        String::from_utf8_lossy(&dry.stderr)
    );
    assert!(!bin_dir.join("locaility-gateway").exists());

    // 2. Real offline self-update verifies SHA256SUMS, installs binary, and links all launchers.
    let ok = Command::new(bin_path())
        .args([
            "kit",
            "update",
            "--self",
            "--version",
            &ver,
            "--bin-dir",
            bin_dir.to_str().unwrap(),
        ])
        .env("LOCAILITY_ARCHIVE_DIR", &dist)
        .env("LOCAILITY_STATE", &state_dir)
        .env("HOME", &tmp.path)
        .output()
        .expect("run update --self");
    assert!(
        ok.status.success(),
        "self-update failed: {}{}",
        String::from_utf8_lossy(&ok.stdout),
        String::from_utf8_lossy(&ok.stderr)
    );
    for link in [
        "locaility-gateway",
        "locaility",
        "locaility-node",
        "llm-use",
        "llm-ask",
        "llm-find",
        "locaility-mcp",
    ] {
        assert!(bin_dir.join(link).exists(), "missing launcher {link}");
    }
    let installed_bytes = fs::read(bin_dir.join("locaility-gateway")).unwrap();
    assert!(!installed_bytes.is_empty());

    // 3. Tampered SHA256SUMS fails closed and leaves existing binary untouched.
    fs::write(
        dist.join("SHA256SUMS"),
        format!(
            "0000000000000000000000000000000000000000000000000000000000000000  {archive_name}\n"
        ),
    )
    .unwrap();
    let bad = Command::new(bin_path())
        .args([
            "kit",
            "update",
            "--self",
            "--version",
            &ver,
            "--bin-dir",
            bin_dir.to_str().unwrap(),
        ])
        .env("LOCAILITY_ARCHIVE_DIR", &dist)
        .env("LOCAILITY_STATE", &state_dir)
        .env("HOME", &tmp.path)
        .output()
        .expect("run tampered update --self");
    assert!(!bad.status.success(), "tampered checksum must fail closed");
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(
        stderr.contains("SHA-256 checksum mismatch"),
        "expected mismatch error: {stderr}"
    );
    assert_eq!(
        fs::read(bin_dir.join("locaility-gateway")).unwrap(),
        installed_bytes
    );
}
