// crates/locaility-server/src/control/system_harness_pty.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Interactive PTY harness installer, recommendation dismissal, and write-only
//! blind secrets store actions for `POST /admin/control/system`.

use std::path::Path;

use serde_json::{json, Value};

use crate::harness::load_harnesses;
use crate::harness::prereqs::check_prereqs;
use crate::harness::pty_prompts::InputSource;
use crate::harness::pty_session::{global_session_manager, SendInputReq, StartSessionOpts};
use crate::harness::upgrade_advisor::dismiss_harness_recommendation;
use crate::secrets_store::{
    detect_backends, list_vault_entries, remove_vault_entry, store_vault_entry,
    validate_entry_label,
};

fn str_field(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(super) fn handle_pty_and_secrets_post(
    action: &str,
    req: &Value,
    state_dir: &Path,
    dry_run: bool,
) -> Option<Result<(Value, bool), String>> {
    match action {
        "harness_pty_start" => {
            let Some(hid) = str_field(req, "harness") else {
                return Some(Err("'harness' field is required".to_string()));
            };
            let install_prereqs = req
                .get("install_prereqs")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let auto_answer_routine = req
                .get("auto_answer_routine")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let accept_license = req
                .get("accept_license")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if dry_run {
                let res = load_harnesses(state_dir).and_then(|entries| {
                    let entry = entries
                        .iter()
                        .find(|e| e.id == hid)
                        .ok_or_else(|| format!("unknown harness '{hid}'"))?;
                    let prereq_rep = check_prereqs(Some(&entry.id), &entry.prereqs);
                    let req_consent =
                        crate::harness::licensing::harness_requires_explicit_consent(entry);
                    Ok((
                        json!({
                            "dry_run": true,
                            "harness": entry.id,
                            "missing_prereqs": prereq_rep.missing,
                            "any_requires_sudo": prereq_rep.any_requires_sudo,
                            "install_cmd": entry.effective_install_cmd(),
                            "licensing": entry.licensing,
                            "requires_explicit_consent": req_consent,
                        }),
                        false,
                    ))
                });
                return Some(res);
            }
            let res = global_session_manager()
                .start_session(
                    state_dir,
                    StartSessionOpts {
                        harness_id: hid,
                        install_prereqs,
                        auto_answer_routine,
                        accept_license,
                    },
                )
                .and_then(|snap| {
                    serde_json::to_value(snap)
                        .map(|v| (v, false))
                        .map_err(|e| format!("serialize pty snapshot: {e}"))
                });
            Some(res)
        }
        "harness_pty_status" => {
            let Some(sid) = str_field(req, "session_id") else {
                return Some(Err("'session_id' field is required".to_string()));
            };
            let since_seq = req.get("since_seq").and_then(Value::as_u64).unwrap_or(0);
            let res = global_session_manager()
                .status(&sid, since_seq)
                .and_then(|snap| {
                    serde_json::to_value(snap)
                        .map(|v| (v, false))
                        .map_err(|e| format!("serialize pty snapshot: {e}"))
                });
            Some(res)
        }
        "harness_pty_input" => {
            let Some(sid) = str_field(req, "session_id") else {
                return Some(Err("'session_id' field is required".to_string()));
            };
            let source = match req.get("input_source").and_then(Value::as_str) {
                Some("agent") => InputSource::Agent,
                _ => InputSource::HumanUi,
            };
            let text = req.get("input").and_then(Value::as_str).map(str::to_string);
            let secret_ref = str_field(req, "secret_ref");
            let ephemeral_secret = req
                .get("ephemeral_secret")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let res = global_session_manager()
                .send_input(
                    state_dir,
                    &sid,
                    SendInputReq {
                        source,
                        text,
                        secret_ref,
                        ephemeral_secret,
                    },
                )
                .and_then(|snap| {
                    serde_json::to_value(snap)
                        .map(|v| (v, false))
                        .map_err(|e| format!("serialize pty snapshot: {e}"))
                });
            Some(res)
        }
        "harness_pty_cancel" => {
            let Some(sid) = str_field(req, "session_id") else {
                return Some(Err("'session_id' field is required".to_string()));
            };
            let res = global_session_manager().cancel(&sid).and_then(|snap| {
                serde_json::to_value(snap)
                    .map(|v| (v, false))
                    .map_err(|e| format!("serialize pty snapshot: {e}"))
            });
            Some(res)
        }
        "harness_dismiss_recommendation" => {
            let hid = str_field(req, "harness");
            let reset = req.get("reset").and_then(Value::as_bool).unwrap_or(false);
            if dry_run {
                return Some(Ok((
                    json!({"dry_run": true, "harness": hid, "reset": reset}),
                    false,
                )));
            }
            Some(
                dismiss_harness_recommendation(state_dir, hid.as_deref(), reset)
                    .map(|list| (json!({"ok": true, "dismissed_recommendations": list}), true)),
            )
        }
        "secret_list" => Some(Ok((
            json!({
                "backends": detect_backends(state_dir),
                "items": list_vault_entries(state_dir),
            }),
            false,
        ))),
        "secret_set" => {
            let Some(name) = str_field(req, "name") else {
                return Some(Err("'name' field is required".to_string()));
            };
            if dry_run {
                return Some(
                    validate_entry_label(&name)
                        .map(|clean| (json!({"dry_run": true, "name": clean}), false)),
                );
            }
            let Some(val) = req.get("value").and_then(Value::as_str) else {
                return Some(Err("'value' field is required".to_string()));
            };
            Some(
                store_vault_entry(state_dir, &name, val)
                    .map(|meta| (json!({"ok": true, "secret": meta}), false)),
            )
        }
        "secret_delete" => {
            let Some(name) = str_field(req, "name") else {
                return Some(Err("'name' field is required".to_string()));
            };
            if dry_run {
                return Some(
                    validate_entry_label(&name)
                        .map(|clean| (json!({"dry_run": true, "name": clean}), false)),
                );
            }
            Some(
                remove_vault_entry(state_dir, &name)
                    .map(|deleted| (json!({"ok": true, "name": name, "deleted": deleted}), false)),
            )
        }
        _ => None,
    }
}
