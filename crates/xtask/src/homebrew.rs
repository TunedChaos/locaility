// crates/xtask/src/homebrew.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure-Rust Homebrew formula renderer and fail-closed self-test (`locaility.rb`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::git::parse_semver;

const REPO: &str = "TunedChaos/locaility";

fn usage() -> &'static str {
    "usage:
  cargo xtask render-homebrew-formula --version X.Y.Z --checksums PATH --out PATH
  cargo xtask render-homebrew-formula --check"
}

fn extract_sha(
    checksums_text: &str,
    checksums_label: &str,
    archive: &str,
) -> Result<String, String> {
    let mut matches = Vec::new();
    for raw_line in checksums_text.lines() {
        let mut cols = raw_line.split_whitespace();
        let Some(sha) = cols.next() else {
            continue;
        };
        let Some(fname_raw) = cols.next() else {
            continue;
        };
        let fname = fname_raw.strip_prefix('*').unwrap_or(fname_raw);
        let valid_hex = sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit());
        if fname == archive && valid_hex {
            matches.push(sha.to_ascii_lowercase());
        }
    }
    if matches.len() != 1 {
        return Err(format!(
            "render-homebrew-formula: ERROR: expected exactly 1 valid SHA-256 entry for {archive} in {checksums_label} (found {})",
            matches.len()
        ));
    }
    Ok(matches.remove(0))
}

fn render_formula_to_file(ver: &str, checksums_path: &Path, out_path: &Path) -> Result<(), String> {
    if parse_semver(ver).is_none() {
        return Err(format!(
            "render-homebrew-formula: ERROR: invalid semver version '{ver}'"
        ));
    }
    if !checksums_path.is_file() {
        return Err(format!(
            "render-homebrew-formula: ERROR: checksums file not found: {}",
            checksums_path.display()
        ));
    }
    let raw = fs::read_to_string(checksums_path).map_err(|e| {
        format!(
            "render-homebrew-formula: ERROR: cannot read {}: {e}",
            checksums_path.display()
        )
    })?;
    let label = checksums_path.display().to_string();

    let sha_macos_arm = extract_sha(
        &raw,
        &label,
        &format!("locaility-v{ver}-aarch64-apple-darwin.tar.gz"),
    )?;
    let sha_linux_arm = extract_sha(
        &raw,
        &label,
        &format!("locaility-v{ver}-aarch64-unknown-linux-gnu.tar.gz"),
    )?;
    let sha_linux_x64 = extract_sha(
        &raw,
        &label,
        &format!("locaility-v{ver}-x86_64-unknown-linux-gnu.tar.gz"),
    )?;

    let body = format!(
        "# locaility.rb (generated for v{ver} by cargo xtask render-homebrew-formula)
# SPDX-License-Identifier: AGPL-3.0-or-later

class Locaility < Formula
  desc \"Local-first AI gateway, scheduler, and agent workflow toolkit\"
  homepage \"https://github.com/{REPO}\"
  version \"{ver}\"
  license \"AGPL-3.0-or-later\"

  on_macos do
    on_arm do
      url \"https://github.com/{REPO}/releases/download/v#{{version}}/locaility-v#{{version}}-aarch64-apple-darwin.tar.gz\"
      sha256 \"{sha_macos_arm}\"
    end
  end

  on_linux do
    on_arm do
      url \"https://github.com/{REPO}/releases/download/v#{{version}}/locaility-v#{{version}}-aarch64-unknown-linux-gnu.tar.gz\"
      sha256 \"{sha_linux_arm}\"
    end
    on_intel do
      url \"https://github.com/{REPO}/releases/download/v#{{version}}/locaility-v#{{version}}-x86_64-unknown-linux-gnu.tar.gz\"
      sha256 \"{sha_linux_x64}\"
    end
  end

  def install
    bin.install \"locaility-gateway\"
    %w[LICENSE LICENSE-APACHE NOTICE ATTRIBUTIONS.md DISCLAIMER.md THIRD_PARTY_NOTICES.md].each do |doc|
      prefix.install doc if File.exist?(doc)
    end
    %w[
      locaility
      locaility-node
      llm-use
      llm-ask
      llm-find
      locaility-mcp
    ].each do |name|
      bin.install_symlink \"locaility-gateway\" => name
    end
  end

  test do
    assert_match \"locaility\", shell_output(\"#{{bin}}/locaility-gateway --version\")
    assert_match \"locaility\", shell_output(\"#{{bin}}/locaility --version\")
  end
end
"
    );

    if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "render-homebrew-formula: ERROR: cannot create {}: {e}",
                parent.display()
            )
        })?;
    }
    let tmp_out = out_path.with_extension(format!("rb.tmp.{}", std::process::id()));
    fs::write(&tmp_out, &body).map_err(|e| {
        format!(
            "render-homebrew-formula: ERROR: cannot write {}: {e}",
            tmp_out.display()
        )
    })?;

    if let Ok(status) = Command::new("ruby").arg("-c").arg(&tmp_out).output() {
        if !status.status.success() {
            let _ = fs::remove_file(&tmp_out);
            return Err(
                "render-homebrew-formula: ERROR: generated Ruby syntax check failed".to_string(),
            );
        }
    }

    fs::rename(&tmp_out, out_path).map_err(|e| {
        format!(
            "render-homebrew-formula: ERROR: cannot install {}: {e}",
            out_path.display()
        )
    })?;
    Ok(())
}

fn run_self_check() -> Result<(), String> {
    let tmp = std::env::temp_dir().join(format!("locaility-brew-selfcheck-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let res = (|| -> Result<(), String> {
        let ver = "0.9.99";
        let sha_mac = "1".repeat(64);
        let sha_larm = "2".repeat(64);
        let sha_lx64 = "3".repeat(64);
        let sha_win = "4".repeat(64);
        let sums = format!(
            "{sha_mac}  locaility-v{ver}-aarch64-apple-darwin.tar.gz\n\
             {sha_larm}  locaility-v{ver}-aarch64-unknown-linux-gnu.tar.gz\n\
             {sha_lx64}  locaility-v{ver}-x86_64-unknown-linux-gnu.tar.gz\n\
             {sha_win}  locaility-v{ver}-x86_64-pc-windows-msvc.zip\n"
        );
        let sums_path = tmp.join("SHA256SUMS");
        let rb_path = tmp.join("locaility.rb");
        fs::write(&sums_path, &sums).map_err(|e| e.to_string())?;
        render_formula_to_file(ver, &sums_path, &rb_path)?;

        let rendered = fs::read_to_string(&rb_path).map_err(|e| e.to_string())?;
        for needle in [
            &format!("version \"{ver}\""),
            &format!("sha256 \"{sha_mac}\""),
            &format!("sha256 \"{sha_larm}\""),
            &format!("sha256 \"{sha_lx64}\""),
            "locaility-node",
            "llm-use",
            "llm-ask",
            "llm-find",
            "locaility-mcp",
        ] {
            if !rendered.contains(needle) {
                return Err(format!("self-check missing '{needle}' in rendered formula"));
            }
        }
        if rendered.contains("REPLACE_WITH_") {
            return Err("placeholder remained in rendered formula".to_string());
        }

        let missing_sums = sums
            .lines()
            .filter(|l| !l.contains("aarch64-apple-darwin"))
            .collect::<Vec<_>>()
            .join("\n");
        let missing_path = tmp.join("SHA256SUMS.missing");
        let bad_out = tmp.join("should-not-exist.rb");
        fs::write(&missing_path, missing_sums).map_err(|e| e.to_string())?;
        if render_formula_to_file(ver, &missing_path, &bad_out).is_ok() {
            return Err("accepted SHA256SUMS missing a target digest".to_string());
        }
        if bad_out.exists() {
            return Err("wrote output file despite missing digest".to_string());
        }
        println!("render-homebrew-formula: self-check ok");
        Ok(())
    })();
    let _ = fs::remove_dir_all(&tmp);
    res
}

pub fn run_render_homebrew_formula(_root: &Path, args: &[String]) -> Result<(), (i32, String)> {
    let mut check = false;
    let mut version: Option<String> = None;
    let mut checksums: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--check" => {
                check = true;
                i += 1;
            }
            "--version" => {
                version = Some(crate::git::take_flag_val(
                    "render-homebrew-formula",
                    args,
                    i,
                    "--version",
                )?);
                i += 2;
            }
            "--checksums" => {
                checksums = Some(PathBuf::from(crate::git::take_flag_val(
                    "render-homebrew-formula",
                    args,
                    i,
                    "--checksums",
                )?));
                i += 2;
            }
            "--out" => {
                out = Some(PathBuf::from(crate::git::take_flag_val(
                    "render-homebrew-formula",
                    args,
                    i,
                    "--out",
                )?));
                i += 2;
            }
            "-h" | "--help" => {
                println!("{}", usage());
                return Ok(());
            }
            other => {
                return Err((
                    2,
                    format!(
                        "render-homebrew-formula: unknown option: {other}\n{}",
                        usage()
                    ),
                ));
            }
        }
    }

    if check {
        return run_self_check().map_err(|e| (1, e));
    }

    let (Some(ver), Some(sums), Some(out_path)) = (version, checksums, out) else {
        return Err((2, usage().to_string()));
    };
    render_formula_to_file(&ver, &sums, &out_path).map_err(|e| (1, e))?;
    println!(
        "render-homebrew-formula: wrote {} (v{ver})",
        out_path.display()
    );
    Ok(())
}
