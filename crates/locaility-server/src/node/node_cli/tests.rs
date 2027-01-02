// crates/locaility-server/src/node/node_cli/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hermetic unit tests for `locaility node` (input validation, option-injection
//! defenses, mock OpenSSH provisioning/rotation/update/purge, `0600` token
//! isolation, and coordinator `nodes` + `slots[]` registration).

#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::path::Path;

#[cfg(unix)]
use super::crud::{
    add_node_exec, edit_node_exec, list_nodes_json, remove_node_exec, rotate_node_token_exec,
    update_nodes_exec, NodeAddReq, NodeEditReq,
};
use super::env_file::validate_node_name;
#[cfg(unix)]
use super::env_file::{default_token_env_for, read_remote_node_token};
use super::ssh::{quote_sh_c_for_any_shell, validate_ssh_target};
#[cfg(unix)]
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};

#[test]
fn quotes_sh_c_safely_for_posix_and_fish_shells() {
    let quoted = quote_sh_c_for_any_shell(r"printf '%s\n' '\'");
    assert_eq!(quoted, r"sh -c 'printf '\''%s'\\'n'\'' '\'''\\''\'''");

    #[cfg(unix)]
    {
        use std::process::Command;
        for (script, expected) in [
            (r#"printf "%s\n" "hello""#, "hello"),
            ("printf '%s\\n' 'hello'", "hello"),
            (r#"printf "a\\\\b\n""#, r"a\b"),
            (r"printf '%s\n' '\'", r"\"),
            (r#"x="a'b\c"; printf "<%s>\n" "$x""#, r"<a'b\c>"),
        ] {
            let remote_cmd = quote_sh_c_for_any_shell(script);
            let sh_out = Command::new("sh")
                .args(["-c", &remote_cmd])
                .output()
                .expect("sh available");
            assert!(sh_out.status.success(), "sh failed on {remote_cmd}");
            assert_eq!(String::from_utf8_lossy(&sh_out.stdout).trim(), expected);

            if let Ok(fish_out) = Command::new("fish").args(["-c", &remote_cmd]).output() {
                assert!(
                    fish_out.status.success(),
                    "fish failed on {remote_cmd}: {}",
                    String::from_utf8_lossy(&fish_out.stderr)
                );
                assert_eq!(String::from_utf8_lossy(&fish_out.stdout).trim(), expected);
            }
        }
    }
}

#[test]
fn rejects_ssh_option_injection_and_bad_node_names() {
    for bad in [
        "",
        "-oProxyCommand=evil",
        "-V",
        "user@-badhost",
        "-baduser@host",
        "user@host;id",
        "user@host name",
    ] {
        assert!(
            validate_ssh_target(bad).is_err(),
            "expected SSH target reject: {bad}"
        );
    }
    assert_eq!(
        validate_ssh_target("worker@198.51.100.20").unwrap(),
        "worker@198.51.100.20"
    );
    for bad_name in ["", "local", "LOCAL", "..", "-node", ".node", "a/b"] {
        assert!(validate_node_name(bad_name).is_err());
    }
}

#[cfg(unix)]
fn write_mock_ssh(dir: &Path, remote_ver: &str, busy_slots: u64) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("mock-ssh");
    let log = dir.join("ssh.log");
    let remote_env = dir.join("remote-worker-node.env");
    let script = format!(
        "#!/bin/sh\n\
         set -eu\n\
         printf 'ARGS:%s\\n' \"$*\" >> '{}'\n\
         last=''\n\
         for a in \"$@\"; do last=\"$a\"; done\n\
         case \"$last\" in \"sh -c '\"*\"'\") ;; *) echo \"unquoted remote cmd: $last\" >&2; exit 9 ;; esac\n\
         case \"$last\" in\n\
           *'uname -s; uname -m; '*)\n\
             printf 'Linux\\nx86_64\\nlocaility-gateway {}\\n' ;;\n\
           *'uname -s; uname -m'*)\n\
             printf 'Linux\\nx86_64\\n' ;;\n\
           *'cat > \"$HOME/.config/locaility/node.env\"'*)\n\
             cat > '{}'\n\
             chmod 0600 '{}' ;;\n\
           *'cat \"$HOME/.local/state/locaility/config.json\"'*)\n\
             printf '{{\"slots\":[{{\"name\":\"slot1\",\"role\":\"small\",\"memory_gib\":6.0,\"gpus\":[0],\"max_concurrency\":1,\"tensor_parallel_size\":1}}]}}' ;;\n\
           *'http://127.0.0.1:'*'/health'*)\n\
             printf '{{\"status\":\"ok\",\"version\":\"{}\",\"loaded_slots\":{},\"busy_slots\":{}}}' ;;\n\
           *)\n\
             cat >/dev/null || true ;;\n\
         esac\n",
        log.display(),
        remote_ver,
        remote_env.display(),
        remote_env.display(),
        remote_ver,
        busy_slots,
        busy_slots
    );
    fs::write(&bin, script).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

#[cfg(unix)]
#[test]
fn full_ssh_add_edit_rotate_update_and_remove_lifecycle() {
    use std::os::unix::fs::PermissionsExt;

    let _lock = lock_env();
    let dir = unique_temp_dir("node-cli-e2e");
    let state = dir.join("state");
    fs::create_dir_all(&state).unwrap();
    fs::write(
        state.join("config.json"),
        r#"{"slots":[{"name":"slot1","node":"local","role":"general","memory_gib":16.0}]}"#,
    )
    .unwrap();
    let mock_ssh = write_mock_ssh(&dir, crate::kit::VERSION, 0);
    let _h = EnvGuard::set("HOME", &dir);
    let _p = EnvGuard::set("USERPROFILE", &dir);
    let _s = EnvGuard::set("LOCAILITY_SSH_BIN", &mock_ssh);

    // 1. Add remote worker over mock SSH.
    let add_out = add_node_exec(
        &state,
        &NodeAddReq {
            name: "worker-a".to_string(),
            ssh_target: Some("ops@198.51.100.25".to_string()),
            ssh_port: Some(2222),
            url: None,
            token: None,
            token_env: None,
            advertise_host: None,
            port: 18770,
            service_scope: "user".to_string(),
            allow_downloads: true,
            allow_plaintext: None,
            layout: Some("1".to_string()),
            tags: vec!["lan".to_string()],
            weight: Some(1.5),
            priority: Some(2),
            from_source: false,
            batch_mode: true,
            dry_run: false,
        },
    )
    .unwrap();

    let token_env = default_token_env_for("worker-a");
    let first_tok = read_remote_node_token(&token_env).unwrap().unwrap();
    assert_eq!(first_tok.len(), 64);
    //Returned JSON and SSH argv logs must NEVER contain the secret token!
    let add_str = add_out.to_string();
    assert!(!add_str.contains(&first_tok));
    let ssh_log = fs::read_to_string(dir.join("ssh.log")).unwrap();
    assert!(!ssh_log.contains(&first_tok));

    // Coordinator remote-node.env must be mode 0600.
    let env_meta = fs::metadata(dir.join(".config/locaility/remote-node.env")).unwrap();
    assert_eq!(env_meta.permissions().mode() & 0o777, 0o600);

    // Legacy remote "slot1" is normalized to descriptive "worker-gpu" with persisted UUIDs on worker and slot.
    let listed = list_nodes_json(&state);
    assert_eq!(listed["nodes"][0]["name"], "worker-a");
    assert!(crate::slot_identity::is_valid_uuid(
        listed["nodes"][0]["uuid"].as_str().unwrap_or("")
    ));
    assert_eq!(listed["nodes"][0]["slots"][0]["name"], "worker-gpu");
    assert!(crate::slot_identity::is_valid_uuid(
        listed["nodes"][0]["slots"][0]["uuid"]
            .as_str()
            .unwrap_or("")
    ));
    assert_eq!(listed["nodes"][0]["token_present"], true);

    // 2. Edit node (drain/disable).
    let edit_out = edit_node_exec(
        &state,
        &NodeEditReq {
            name: "worker-a".to_string(),
            url: None,
            enabled: Some(false),
            tags: None,
            weight: None,
            priority: None,
            allow_plaintext: None,
            ssh_target: None,
            dry_run: false,
        },
    )
    .unwrap();
    assert_eq!(edit_out["action"], "edit");

    // 3. Zero-downtime 3-step token rotation.
    let rot_out = rotate_node_token_exec(&state, "worker-a", true, false).unwrap();
    let second_tok = read_remote_node_token(&token_env).unwrap().unwrap();
    assert_ne!(first_tok, second_tok);
    assert!(!rot_out.to_string().contains(&second_tok));
    let remote_worker_env = fs::read_to_string(dir.join("remote-worker-node.env")).unwrap();
    assert!(remote_worker_env.contains(&format!("LOCAILITY_NODE_TOKEN={second_tok}")));
    assert!(!remote_worker_env.contains(&first_tok));

    // 4. Update skips busy worker safely when busy_slots > 0.
    let busy_ssh = write_mock_ssh(&dir, "0.1.0", 1);
    let _sb = EnvGuard::set("LOCAILITY_SSH_BIN", &busy_ssh);
    let upd_busy = update_nodes_exec(&state, Some("worker-a"), false, true, false).unwrap();
    assert_eq!(upd_busy["results"][0]["status"], "skipped_busy");

    // 5. Remove cleans nodes, slots, and remote-node.env token.
    let rm_out = remove_node_exec(&state, "worker-a", true, true, false).unwrap();
    assert_eq!(rm_out["token_removed"], true);
    assert!(read_remote_node_token(&token_env).unwrap().is_none());
    let after = list_nodes_json(&state);
    assert!(after["nodes"].as_array().unwrap().is_empty());

    let _ = fs::remove_dir_all(&dir);
}
