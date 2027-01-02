// crates/locaility-cli/src/cli/cli_install_win.rs
//! Windows multi-call entry points for the gateway binary: link-name to
//! subcommand mapping, `.cmd` shim rendering, and the symlink/hardlink/shim
//! fallback chain used by `link_multicall_rust`.

// The filesystem helpers below are only needed by the Windows entry-point
// chain and its tests; gating the imports keeps non-Windows builds clean.
#[cfg(any(windows, test))]
use crate::kit;
#[cfg(any(windows, test))]
use std::fs;
#[cfg(any(windows, test))]
use std::path::Path;

/// Multi-call link name -> the gateway subcommand it dispatches to.
pub(crate) const MULTICALL_LINKS: &[(&str, &str)] = &[
    ("locaility", "kit"),
    ("locaility-node", "node"),
    ("llm-use", "use"),
    ("llm-ask", "ask"),
    ("llm-find", "find"),
    ("locaility-mcp", "mcp"),
];

#[cfg(any(windows, test))]
fn subcmd_for(name: &str) -> &'static str {
    MULTICALL_LINKS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, s)| *s)
        .unwrap_or("kit")
}

/// A `.cmd` shim that forwards every argument to the gateway subcommand.
#[cfg(any(windows, test))]
pub(crate) fn render_cmd_shim(exe_name: &str, subcmd: &str) -> String {
    format!("@echo off\r\n\"%~dp0{exe_name}\" {subcmd} %*\r\n")
}

/// Install one Windows multi-call entry point with a fallback chain:
/// 1. a symlink (needs Developer Mode or admin rights);
/// 2. an NTFS hardlink (no special rights, but same volume only);
/// 3. a `.cmd` shim next to the gateway binary (works across volumes).
///
/// `try_symlink` and `try_hardlink` receive the link path and the gateway
/// binary path and perform the real filesystem work, so the chain stays
/// unit-testable on any OS. Returns the tier that succeeded.
#[cfg(any(windows, test))]
pub(crate) fn install_windows_entry(
    bin_dir: &Path,
    gw_dest: &Path,
    name: &str,
    dry_run: bool,
    try_symlink: impl FnOnce(&Path, &Path) -> Result<(), String>,
    try_hardlink: impl FnOnce(&Path, &Path) -> Result<(), String>,
) -> Result<&'static str, String> {
    if dry_run {
        return Ok("would link");
    }
    let link = bin_dir.join(format!("{name}.exe"));
    if try_symlink(&link, gw_dest).is_ok() {
        return Ok("linked");
    }
    if try_hardlink(&link, gw_dest).is_ok() {
        return Ok("hardlinked");
    }
    let shim = bin_dir.join(format!("{name}.cmd"));
    kit::atomic_write(
        &shim,
        render_cmd_shim("locaility-gateway.exe", subcmd_for(name)).as_bytes(),
        None,
    )?;
    // A stale copy named <name>.exe from an older install would shadow the
    // shim (PATHEXT prefers .exe), so remove it.
    let _ = fs::remove_file(&link);
    Ok("shimmed")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_bin_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("locaility-cli-install-{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn maps_link_names_to_subcommands() {
        assert_eq!(subcmd_for("locaility"), "kit");
        assert_eq!(subcmd_for("llm-use"), "use");
        assert_eq!(subcmd_for("llm-ask"), "ask");
        assert_eq!(subcmd_for("llm-find"), "find");
        assert_eq!(subcmd_for("locaility-mcp"), "mcp");
    }

    #[test]
    fn renders_cmd_shim_with_crlf_and_args() {
        assert_eq!(
            render_cmd_shim("locaility-gateway.exe", "use"),
            "@echo off\r\n\"%~dp0locaility-gateway.exe\" use %*\r\n"
        );
    }

    #[test]
    fn windows_entry_prefers_symlink() {
        let dir = temp_bin_dir("symlink");
        let gw = dir.join("locaility-gateway.exe");
        let tier = install_windows_entry(
            &dir,
            &gw,
            "llm-use",
            false,
            |link, _target| fs::write(link, b"symlink stand-in").map_err(|e| e.to_string()),
            |_, _| Err("hardlink must not run".to_string()),
        );
        assert_eq!(tier.unwrap(), "linked");
        assert!(dir.join("llm-use.exe").is_file());
        assert!(!dir.join("llm-use.cmd").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_entry_falls_back_to_hardlink() {
        let dir = temp_bin_dir("hardlink");
        let gw = dir.join("locaility-gateway.exe");
        let tier = install_windows_entry(
            &dir,
            &gw,
            "llm-ask",
            false,
            |_, _| Err("no symlink rights".to_string()),
            |link, _target| fs::write(link, b"hardlink stand-in").map_err(|e| e.to_string()),
        );
        assert_eq!(tier.unwrap(), "hardlinked");
        assert!(dir.join("llm-ask.exe").is_file());
        assert!(!dir.join("llm-ask.cmd").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_entry_falls_back_to_cmd_shim() {
        let dir = temp_bin_dir("shim");
        let gw = dir.join("locaility-gateway.exe");
        // A stale .exe copy from an older install must not shadow the shim.
        fs::write(dir.join("locaility-mcp.exe"), b"stale copy").unwrap();
        let tier = install_windows_entry(
            &dir,
            &gw,
            "locaility-mcp",
            false,
            |_, _| Err("no symlink rights".to_string()),
            |_, _| Err("cross-volume link".to_string()),
        );
        assert_eq!(tier.unwrap(), "shimmed");
        assert!(!dir.join("locaility-mcp.exe").exists());
        assert_eq!(
            fs::read_to_string(dir.join("locaility-mcp.cmd")).unwrap(),
            "@echo off\r\n\"%~dp0locaility-gateway.exe\" mcp %*\r\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_entry_dry_run_writes_nothing() {
        let dir = temp_bin_dir("dry");
        let gw = dir.join("locaility-gateway.exe");
        let tier = install_windows_entry(
            &dir,
            &gw,
            "llm-find",
            true,
            |_, _| panic!("symlink must not run in dry run"),
            |_, _| panic!("hardlink must not run in dry run"),
        );
        assert_eq!(tier.unwrap(), "would link");
        assert!(!dir.join("llm-find.exe").exists());
        assert!(!dir.join("llm-find.cmd").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
