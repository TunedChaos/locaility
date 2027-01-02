// gateway/tests/cli_and_version.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Black-box CLI tests for standalone Rust entrypoints (#41), version scripts,
//! retired `--gateway python` rejection (#61), and deterministic prebuilt
//! archive installation/upgrade/tamper rejection (#57).

mod common;

use common::TempDir;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_locaility-gateway"))
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn xtask_bin() -> &'static Path {
    static XTASK: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    XTASK.get_or_init(|| {
        let mut path = bin_path();
        path.set_file_name(format!("xtask{}", std::env::consts::EXE_SUFFIX));
        let root = repo_root();
        let out = Command::new("cargo")
            .args(["build", "--locked", "--package", "xtask", "--manifest-path"])
            .arg(root.join("Cargo.toml"))
            .current_dir(&root)
            .output()
            .expect("build xtask binary once");
        assert!(
            out.status.success(),
            "cargo build --package xtask failed: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(path.is_file(), "missing xtask binary at {}", path.display());
        path
    })
}

fn run_xtask_cmd(cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new(xtask_bin())
        .args(args)
        .env("LOCAILITY_ROOT", cwd)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .expect("run xtask")
}

fn run_git_isolated(cwd: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    for k in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
        "GIT_PREFIX",
        "GIT_QUARANTINE_PATH",
    ] {
        cmd.env_remove(k);
    }
    let out = cmd.arg("-C").arg(cwd).args(args).output().expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write_fake_hardware(dir: &Path) -> PathBuf {
    let gib: u64 = 1024 * 1024 * 1024;
    let hw = dir.join("hw.json");
    let data = json!({
        "os": "linux",
        "arch": "x86_64",
        "cpu": "Test CPU",
        "cpu_count": 16,
        "ram_total_bytes": 64 * gib,
        "ram_available_bytes": 48 * gib,
        "gpus": [{
            "vendor": "nvidia",
            "index": 0,
            "name": "Test GPU",
            "vram_total_mib": 24576,
            "vram_free_mib": 24000
        }],
        "disk_free_bytes": 500 * gib
    });
    fs::write(&hw, serde_json::to_vec(&data).unwrap()).expect("write hw.json");
    hw
}

fn run_kit(tmp: &Path, hw: &Path, args: &[&str]) -> (i32, String) {
    let state = tmp.join("state");
    let out = Command::new(bin_path())
        .arg("kit")
        .args(args)
        .env("LOCAILITY_STATE", &state)
        .env("HOME", tmp)
        .env("USERPROFILE", tmp)
        .env("XDG_STATE_HOME", &state)
        .env("LOCAILITY_HARDWARE_JSON", hw)
        .env("PATH", "")
        .stdin(Stdio::null())
        .output()
        .expect("run locaility-gateway kit");
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.code().unwrap_or(-1), text)
}

#[test]
fn standalone_binary_subcommands_work_with_empty_path() {
    let tmp = TempDir::new("cli-nopath");
    let hw = write_fake_hardware(&tmp.path);
    let expected_ver = fs::read_to_string(repo_root().join("VERSION"))
        .expect("read VERSION")
        .trim()
        .to_string();

    // Every multi-call entrypoint responds to --version with PATH="".
    for args in [
        vec!["--version"],
        vec!["kit", "--version"],
        vec!["use", "--version"],
        vec!["ask", "--version"],
        vec!["find", "--version"],
        vec!["node", "--version"],
    ] {
        let out = Command::new(bin_path())
            .args(&args)
            .env("PATH", "")
            .env("LOCAILITY_STATE", tmp.path.join("state"))
            .env("HOME", &tmp.path)
            .stdin(Stdio::null())
            .output()
            .expect("run --version");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.status.success(),
            "args {args:?} failed with empty PATH: {combined}"
        );
        assert!(
            combined.contains(&expected_ver),
            "args {args:?} output missing {expected_ver}: {combined}"
        );
    }

    // detect, plan, and version work completely standalone with empty PATH.
    let (code, out) = run_kit(&tmp.path, &hw, &["detect", "--json"]);
    assert_eq!(code, 0, "detect failed: {out}");
    let detected: Value = serde_json::from_str(&out).expect("detect json");
    assert_eq!(detected["cpu"], json!("Test CPU"));

    let (code, out) = run_kit(&tmp.path, &hw, &["plan", "--json"]);
    assert_eq!(code, 0, "plan failed: {out}");
    let planned: Value = serde_json::from_str(&out).expect("plan json");
    assert!(planned.as_array().is_some_and(|a| !a.is_empty()));

    let (code, out) = run_kit(&tmp.path, &hw, &["version", "--json"]);
    assert_eq!(code, 0, "version json failed: {out}");
    let ver_json: Value = serde_json::from_str(&out).expect("version json");
    assert_eq!(ver_json["kit"], json!(expected_ver));
}

#[test]
fn gateway_python_flag_is_retired_with_exit_2() {
    let tmp = TempDir::new("cli-retired-py");
    let hw = write_fake_hardware(&tmp.path);
    let (code, out) = run_kit(&tmp.path, &hw, &["install", "--gateway", "python", "--yes"]);
    assert_eq!(code, 2, "expected exit 2, got {code}: {out}");
    assert!(
        out.contains("removed in 0.7.2") && out.contains("v0.7.0"),
        "expected retirement message: {out}"
    );
}

#[test]
fn install_prebuilt_update_and_rules_check_work_without_python() {
    let tmp = TempDir::new("cli-install");
    let hw = write_fake_hardware(&tmp.path);
    let bin_dir = tmp.path.join("bin");
    let bin_dir_str = bin_dir.to_string_lossy().into_owned();
    let expected_ver = fs::read_to_string(repo_root().join("VERSION"))
        .expect("read VERSION")
        .trim()
        .to_string();

    // Prebuilt self-install (no cargo, no python on PATH).
    let (code, out) = run_kit(
        &tmp.path,
        &hw,
        &[
            "install",
            "--yes",
            "--no-build",
            "--no-rules",
            "--layout",
            "1",
            "--iteration-level",
            "1",
            "--bin-dir",
            &bin_dir_str,
        ],
    );
    assert_eq!(code, 0, "install failed: {out}");

    let (code, out) = run_kit(&tmp.path, &hw, &["version", "--json"]);
    assert_eq!(code, 0, "version failed: {out}");
    let v: Value = serde_json::from_str(&out).expect("version json");
    assert_eq!(v["installed"], json!(expected_ver));

    // Update preserves layout/rules and backs up config.json.
    let state = tmp.path.join("state");
    let before: Value =
        serde_json::from_str(&fs::read_to_string(state.join("config.json")).unwrap()).unwrap();
    fs::write(state.join("installed-version"), "0.0.1\n").unwrap();

    let (code, out) = run_kit(
        &tmp.path,
        &hw,
        &[
            "update",
            "--no-build",
            "--no-rules",
            "--bin-dir",
            &bin_dir_str,
        ],
    );
    assert_eq!(code, 0, "update failed: {out}");
    let after: Value =
        serde_json::from_str(&fs::read_to_string(state.join("config.json")).unwrap()).unwrap();
    assert_eq!(after["layout"]["id"], before["layout"]["id"]);
    assert_eq!(after["rules"], before["rules"]);
    let backups: Vec<_> = fs::read_dir(&state)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("config.json.locaility-bak-")
        })
        .collect();
    assert_eq!(backups.len(), 1, "expected 1 backup file");

    // Rules check: missing -> install -> ok -> drifted -> project.
    let (code, out) = run_kit(
        &tmp.path,
        &hw,
        &["rules", "check", "--platform", "agents-md"],
    );
    assert_eq!(code, 1, "expected missing exit 1: {out}");
    assert!(out.contains("missing"));

    let (code, out) = run_kit(
        &tmp.path,
        &hw,
        &["rules", "install", "--platform", "agents-md"],
    );
    assert_eq!(code, 0, "rules install failed: {out}");

    let (code, out) = run_kit(
        &tmp.path,
        &hw,
        &["rules", "check", "--platform", "agents-md"],
    );
    assert_eq!(code, 0, "rules check failed: {out}");
    assert!(out.contains("up to date"));

    let target = tmp.path.join(".config").join("locaility").join("AGENTS.md");
    let drifted = fs::read_to_string(&target)
        .unwrap()
        .replace("Local-First AI Rules", "Stale Rules");
    fs::write(&target, drifted).unwrap();

    let (code, out) = run_kit(
        &tmp.path,
        &hw,
        &["rules", "check", "--platform", "agents-md", "--json"],
    );
    assert_eq!(code, 1, "expected drifted exit 1: {out}");
    let parsed: Value = serde_json::from_str(&out).expect("rules check json");
    assert_eq!(parsed["ok"], json!(false));
    assert_eq!(parsed["stale"][0]["status"], json!("stale"));
}

#[test]
fn xtask_check_version_and_bump_version_sync_and_history() {
    let root = repo_root();
    let run_xtask = |cwd: &Path, args: &[&str]| run_xtask_cmd(cwd, args);

    // Verify repo VERSION matches Cargo.toml and Cargo.lock right now.
    let rc = run_xtask(&root, &["bump-version", "--check"]);
    assert!(
        rc.status.success(),
        "bump-version --check failed: {}{}",
        String::from_utf8_lossy(&rc.stdout),
        String::from_utf8_lossy(&rc.stderr)
    );

    // Exercise check-version against an isolated temp git repo.
    let tmp = TempDir::new("check-ver");
    let write_files = |ver: &str| {
        fs::write(tmp.path.join("VERSION"), format!("{ver}\n")).unwrap();
        fs::write(
            tmp.path.join("Cargo.toml"),
            format!("[workspace.package]\nversion = \"{ver}\"\n"),
        )
        .unwrap();
        fs::write(
            tmp.path.join("Cargo.lock"),
            format!("[[package]]\nname = \"locaility-gateway\"\nversion = \"{ver}\"\n"),
        )
        .unwrap();
    };
    let git = |args: &[&str]| run_git_isolated(&tmp.path, args);

    git(&["init"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test User"]);
    write_files("0.1.0");
    git(&["add", "."]);
    git(&["commit", "-m", "init 0.1.0"]);
    let init_sha = git(&["rev-parse", "HEAD"]);

    // Same version fails.
    let rc = run_xtask(&tmp.path, &["check-version", "HEAD"]);
    assert_eq!(rc.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&rc.stdout).contains("was not increased"));

    // Increased version passes.
    write_files("0.1.1");
    let rc = run_xtask(&tmp.path, &["check-version", "HEAD"]);
    assert!(
        rc.status.success(),
        "{}{}",
        String::from_utf8_lossy(&rc.stdout),
        String::from_utf8_lossy(&rc.stderr)
    );

    // Verify CRLF line endings in Cargo.toml / Cargo.lock pass bump-version --check.
    for name in ["VERSION", "Cargo.toml", "Cargo.lock"] {
        let p = tmp.path.join(name);
        let crlf = fs::read_to_string(&p).unwrap().replace('\n', "\r\n");
        fs::write(&p, crlf).unwrap();
    }
    let rc = run_xtask(&tmp.path, &["bump-version", "--check"]);
    assert!(
        rc.status.success(),
        "CRLF bump-version --check failed: {}{}",
        String::from_utf8_lossy(&rc.stdout),
        String::from_utf8_lossy(&rc.stderr)
    );

    // Lowering in commit history fails --each-commit.
    git(&["add", "."]);
    git(&["commit", "-m", "bump 0.1.1"]);
    write_files("0.1.0");
    git(&["add", "."]);
    git(&["commit", "-m", "lower 0.1.0"]);
    let rc = run_xtask(&tmp.path, &["check-version", "--each-commit", &init_sha]);
    assert_eq!(rc.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&rc.stdout).contains("lowered VERSION"));
}

#[test]
#[cfg(unix)]
fn install_sh_offline_install_upgrade_and_tamper_rejection() {
    let root = repo_root();
    let installer = root.join("scripts").join("install.sh");
    let ver = fs::read_to_string(root.join("VERSION"))
        .expect("VERSION")
        .trim()
        .to_string();

    let target = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        _ => return,
    };

    let tmp = TempDir::new("install-sh");
    let dist = tmp.path.join("dist");
    let stage = tmp.path.join("stage");
    let bin_dir = tmp.path.join("bin");
    fs::create_dir_all(&dist).unwrap();
    fs::create_dir_all(&stage).unwrap();
    fs::copy(bin_path(), stage.join("locaility-gateway")).unwrap();
    fs::write(stage.join("LICENSE"), "AGPL-3.0-or-later test fixture\n").unwrap();

    let script_text = fs::read_to_string(&installer).expect("read install.sh");
    assert!(
        script_text.starts_with("#!/bin/sh\n"),
        "install.sh must use strict POSIX #!/bin/sh shebang"
    );
    for (idx, line) in script_text.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            continue;
        }
        assert!(
            !trimmed.starts_with("local "),
            "install.sh line {} contains non-POSIX `local`: {line}",
            idx + 1
        );
    }
    let syntax = Command::new("/bin/sh")
        .args(["-n"])
        .arg(&installer)
        .status()
        .expect("/bin/sh -n");
    assert!(syntax.success(), "/bin/sh -n scripts/install.sh failed");

    let archive_name = format!("locaility-v{ver}-{target}.tar.gz");
    let archive_path = dist.join(&archive_name);
    let tar = Command::new("tar")
        .args(["-czf"])
        .arg(&archive_path)
        .args(["-C"])
        .arg(&stage)
        .args(["locaility-gateway", "LICENSE"])
        .output()
        .expect("tar archive");
    assert!(tar.status.success(), "tar failed");

    // Compute real SHA256SUMS using sha256sum or shasum.
    let hash_out = Command::new("sh")
        .arg("-c")
        .arg(format!(
            "cd {:?} && (sha256sum {:?} || shasum -a 256 {:?})",
            dist, archive_name, archive_name
        ))
        .output()
        .expect("sha256");
    assert!(hash_out.status.success());
    fs::write(dist.join("SHA256SUMS"), &hash_out.stdout).unwrap();

    // Fresh install succeeds and creates all symlinks.
    let run_inst = |extra: &[&str]| {
        Command::new("sh")
            .arg(&installer)
            .args(["--version", &ver, "--bin-dir"])
            .arg(&bin_dir)
            .arg("--yes")
            .args(extra)
            .env("LOCAILITY_ARCHIVE_DIR", &dist)
            .env("HOME", &tmp.path)
            .output()
            .expect("run install.sh")
    };
    let res = run_inst(&[]);
    assert!(
        res.status.success(),
        "fresh install failed: {}{}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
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
    assert_eq!(
        fs::read_to_string(tmp.path.join(".local/state/locaility/licenses/LICENSE")).unwrap(),
        "AGPL-3.0-or-later test fixture\n"
    );

    // Installed binary runs without Python on PATH.
    let v_out = Command::new(bin_dir.join("locaility"))
        .arg("--version")
        .env("PATH", "")
        .env("HOME", &tmp.path)
        .output()
        .expect("run installed locaility");
    assert!(v_out.status.success());
    assert!(String::from_utf8_lossy(&v_out.stdout).contains(&ver));

    // Re-running upgrades cleanly (idempotent).
    let res2 = run_inst(&[]);
    assert!(
        res2.status.success(),
        "upgrade failed: {}{}",
        String::from_utf8_lossy(&res2.stdout),
        String::from_utf8_lossy(&res2.stderr)
    );

    // Tampered checksum fails closed before modifying the binary.
    fs::write(
        dist.join("SHA256SUMS"),
        format!(
            "0000000000000000000000000000000000000000000000000000000000000000  {archive_name}\n"
        ),
    )
    .unwrap();
    let bad = run_inst(&[]);
    assert!(
        !bad.status.success(),
        "tampered archive must fail verification"
    );

    // Unrelated Rust repo with Cargo.toml + VERSION (no rules/local-first.md) must NOT be treated as a LocAIlity checkout.
    let unrelated = TempDir::new("unrelated-rust");
    fs::write(
        unrelated.path.join("Cargo.toml"),
        "[package]\nname = \"other\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(unrelated.path.join("VERSION"), "0.1.0\n").unwrap();
    let ext_script = tmp.path.join("standalone-install.sh");
    fs::copy(&installer, &ext_script).unwrap();
    let fake_cargo_dir = tmp.path.join("fakebin");
    fs::create_dir_all(&fake_cargo_dir).unwrap();
    for tool in ["cargo", "git"] {
        let p = fake_cargo_dir.join(tool);
        fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path_env = format!(
        "{}:{}",
        fake_cargo_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let dry = Command::new("sh")
        .arg(&ext_script)
        .args(["--from-source", "--dry-run", "--yes", "--bin-dir"])
        .arg(&bin_dir)
        .current_dir(&unrelated.path)
        .env("PATH", path_env)
        .output()
        .expect("run install.sh --from-source --dry-run");
    let dry_out = format!(
        "{}{}",
        String::from_utf8_lossy(&dry.stdout),
        String::from_utf8_lossy(&dry.stderr)
    );
    assert!(
        dry_out.contains("git clone --depth 1"),
        "unrelated Rust repo falsely matched as LocAIlity checkout: {dry_out}"
    );
}

#[test]
fn check_file_size_enforces_limit_and_ratchet_baseline() {
    let root = repo_root();
    let run_fs = |cwd: &Path, args: &[&str]| {
        let mut full_args = vec!["check-file-size"];
        full_args.extend_from_slice(args);
        run_xtask_cmd(cwd, &full_args)
    };

    let tmp = TempDir::new("file-size-ratchet");
    let git = |args: &[&str]| {
        let _ = run_git_isolated(&tmp.path, args);
    };

    git(&["init"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test User"]);
    fs::create_dir_all(tmp.path.join("src")).unwrap();
    fs::write(
        tmp.path.join("src/ok.rs"),
        "// src/ok.rs\n".to_string() + &"fn a() {}\n".repeat(4),
    )
    .unwrap();
    fs::write(
        tmp.path.join("src/big.rs"),
        "// src/big.rs\n".to_string() + &"fn b() {}\n".repeat(11),
    )
    .unwrap();
    git(&["add", "."]);

    // Exceeding limit without baseline fails.
    let fail = run_fs(&tmp.path, &["--limit", "10"]);
    assert_eq!(fail.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&fail.stdout).contains("src/big.rs"));

    // Baseline allows grandfathered file at or below its recorded max.
    let bl = tmp.path.join(".file-size-baseline");
    fs::write(&bl, "# ratchet baseline\n12 src/big.rs\n").unwrap();
    let pass = run_fs(
        &tmp.path,
        &["--limit", "10", "--baseline", bl.to_str().unwrap()],
    );
    assert!(
        pass.status.success(),
        "expected pass: {}{}",
        String::from_utf8_lossy(&pass.stdout),
        String::from_utf8_lossy(&pass.stderr)
    );

    // Growing a grandfathered file past its baseline max fails.
    fs::write(
        tmp.path.join("src/big.rs"),
        "// src/big.rs\n".to_string() + &"fn b() {}\n".repeat(12),
    )
    .unwrap();
    let bl_str = bl.to_str().unwrap();
    let grow = run_fs(&tmp.path, &["--limit", "10", "--baseline", bl_str]);
    assert_eq!(grow.status.code(), Some(1), "{grow:?}");
    assert!(String::from_utf8_lossy(&grow.stdout).contains("exceeds baseline max 12"));

    // Shrinking under limit passes normally, fails --strict-baseline until removed.
    fs::write(
        tmp.path.join("src/big.rs"),
        "// src/big.rs\n".to_string() + &"fn b() {}\n".repeat(7),
    )
    .unwrap();
    let strict = run_fs(
        &tmp.path,
        &["--limit", "10", "--baseline", bl_str, "--strict-baseline"],
    );
    assert_eq!(strict.status.code(), Some(1), "{strict:?}");
    assert!(String::from_utf8_lossy(&strict.stdout).contains("remove from baseline"));

    // Guard against macOS concurrent `cargo run --package xtask` uplift races (exit 101).
    let self_src = fs::read_to_string(root.join("gateway/tests/cli_and_version.rs")).unwrap();
    let banned = ["\"run\"", "\"--locked\"", "\"--package\"", "\"xtask\""].join(", ");
    assert!(!self_src.contains(&banned), "avoid concurrent cargo run");
    std::thread::scope(|s| {
        for _ in 0..8 {
            let p = tmp.path.as_path();
            s.spawn(move || {
                let r = run_fs(
                    p,
                    &["--limit", "10", "--baseline", bl_str, "--strict-baseline"],
                );
                assert_eq!(r.status.code(), Some(1), "{r:?}");
            });
        }
    });
}

#[test]
fn cli_use_pick_json_and_mcp_pick_parity() {
    let tmp = TempDir::new("pick-parity");
    let cfg = json!({
        "runtime": "static",
        "gateway": {"host": "127.0.0.1", "port": 1},
        "nodes": {
            "worker-a": {"url": "http://127.0.0.1:2", "tags": ["fast"], "enabled": true}
        },
        "slots": [
            {"name": "slot1", "node": "local", "memory_gib": 20.0, "max_concurrency": 1},
            {"name": "slot2", "node": "worker-a", "memory_gib": 12.0, "max_concurrency": 2}
        ],
        "models": {
            "fast-7b": {"memory_gib": 6.0, "tier": "small", "tags": ["triage"], "pin": "tag:fast"},
            "big-32b": {"memory_gib": 18.0, "tier": "large", "tags": ["code"], "pin": "node:local"}
        }
    });
    fs::write(
        tmp.path.join("config.json"),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();

    let cli = Command::new(bin_path())
        .args(["use", "pick", "triage", "--json"])
        .env("LOCAILITY_STATE", &tmp.path)
        .env("LOCAILITY_TEST_PROCESSES", "[]")
        .output()
        .expect("run use pick --json");
    assert!(
        cli.status.success(),
        "cli pick failed: {}",
        String::from_utf8_lossy(&cli.stderr)
    );
    let cli_json: Value = serde_json::from_slice(&cli.stdout).expect("parse cli pick json");
    assert_eq!(cli_json["model"], "fast-7b");
    assert_eq!(cli_json["node"], "worker-a");
    assert_eq!(cli_json["slot"], "slot2");
    assert_eq!(cli_json["in_flight"], 0);
    assert_eq!(cli_json["max_concurrency"], 2);
    assert_eq!(cli_json["busy"], false);
    assert_eq!(cli_json["parallel_ready"], true);

    // Run MCP tools/call locaility_pick over stdio and assert exact JSON parity.
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"0"}}});
    let call = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"locaility_pick","arguments":{"task":"triage"}}});
    let mut child = Command::new(bin_path())
        .arg("mcp")
        .env("LOCAILITY_STATE", &tmp.path)
        .env("LOCAILITY_TEST_PROCESSES", "[]")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mcp");
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{init}").unwrap();
        writeln!(stdin, "{call}").unwrap();
    }
    let out = child.wait_with_output().expect("wait mcp");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let call_line = stdout
        .lines()
        .find(|l| l.contains("\"id\":2"))
        .expect("mcp response line");
    let mcp_resp: Value = serde_json::from_str(call_line).unwrap();
    let mcp_json: Value =
        serde_json::from_str(mcp_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(cli_json, mcp_json);
}
