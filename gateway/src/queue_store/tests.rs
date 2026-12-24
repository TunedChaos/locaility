// gateway/src/queue_store/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for crash-durable `QueueStore` (SQLite WAL, memory, and Valkey RESP2).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::json;

use super::*;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};

fn sample_record(id: &str, model: &str, prompt: &str) -> QueuedPromptRecord {
    QueuedPromptRecord::new(
        id.to_string(),
        model.to_string(),
        "/v1/chat/completions".to_string(),
        "test-agent".to_string(),
        Some("task-1".to_string()),
        Some(1),
        Some(3),
        prompt.chars().take(80).collect(),
        prompt.to_string(),
    )
}

#[test]
fn config_rejects_embedded_url_credentials_and_validates_bounds() {
    let bad_cred = json!({
        "queue_store": {
            "backend": "valkey",
            "url": "valkey://:secretpass@127.0.0.1:6379/0"
        }
    });
    assert!(QueueStoreConfig::from_value(&bad_cred).is_err());

    let bad_bounds = json!({
        "queue_store": {
            "max_entries": 0
        }
    });
    assert!(QueueStoreConfig::from_value(&bad_bounds).is_err());

    let good = json!({
        "gateway": { "persist_queued_prompts": false },
        "queue_store": {
            "backend": "valkey",
            "url": "valkeys://cache.example.local:6379/2",
            "auth_token_env": "LOCAILITY_VALKEY_TOKEN",
            "interrupted_ttl_s": 1200,
            "max_entries": 64,
            "max_prompt_bytes": 4096
        }
    });
    let cfg = QueueStoreConfig::from_value(&good).unwrap();
    assert!(!cfg.persist_queued_prompts);
    assert_eq!(cfg.backend, QueueBackendKind::Valkey);
    assert_eq!(cfg.max_entries, 64);
    assert_eq!(cfg.max_prompt_bytes, 4096);
}

#[test]
fn sqlite_wal_permissions_raii_cleanup_and_crash_recovery() {
    let dir = unique_temp_dir("locaility-queue-sqlite");
    let cfg = QueueStoreConfig {
        max_entries: 4,
        max_prompt_bytes: 256,
        interrupted_ttl_s: 3600,
        ..QueueStoreConfig::default()
    };

    {
        let store = Arc::new(QueueStore::open(&cfg, &dir).unwrap());
        assert_eq!(store.backend_name(), "sqlite");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(dir.join(DB_FILENAME)).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        }

        // Normal RAII drop removes the row cleanly.
        {
            let g1 = store.enqueue_guarded(sample_record("req-clean", "qwen", "hello world"));
            assert_eq!(store.list_upcoming().len(), 1);
            g1.mark_running("slot1", "local");
            assert_eq!(store.list_upcoming().len(), 0);
        }
        assert_eq!(store.list_upcoming().len(), 0);
        assert_eq!(store.list_interrupted().len(), 0);

        // Simulate crash while one request is queued and one is running.
        let long_prompt = "a".repeat(600);
        let g_queued = store.enqueue_guarded(sample_record("req-q", "qwen", &long_prompt));
        let g_running = store.enqueue_guarded(sample_record("req-r", "llama", "running prompt"));
        g_running.mark_running("slot1", "local");
        g_queued.leak_for_crash_test();
        g_running.leak_for_crash_test();
    }

    // Reopen simulates gateway restart: both leftover rows recover as interrupted.
    let reopened = QueueStore::open(&cfg, &dir).unwrap();
    assert_eq!(reopened.list_upcoming().len(), 0);
    let interrupted = reopened.list_interrupted();
    assert_eq!(interrupted.len(), 2);
    let q_rec = interrupted
        .iter()
        .find(|r| r.request_id == "req-q")
        .unwrap();
    assert_eq!(q_rec.status, PromptStatus::Interrupted);
    assert!(q_rec.prompt_full.len() <= 256);

    assert!(reopened.dismiss_interrupted("req-q").unwrap());
    assert!(!reopened.dismiss_interrupted("req-q").unwrap());
    assert_eq!(reopened.list_interrupted().len(), 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn memory_only_mode_does_not_create_queue_db() {
    let dir = unique_temp_dir("locaility-queue-mem");
    let cfg = QueueStoreConfig {
        persist_queued_prompts: false,
        ..QueueStoreConfig::default()
    };
    let store = Arc::new(QueueStore::open(&cfg, &dir).unwrap());
    assert_eq!(store.backend_name(), "memory");
    let _g = store.enqueue_guarded(sample_record("req-mem", "qwen", "ephemeral"));
    assert_eq!(store.list_upcoming().len(), 1);
    assert!(!dir.join(DB_FILENAME).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Minimal in-process mock RESP2 server for testing `ValkeyQueueStore`.
fn spawn_mock_valkey(expected_auth: Option<&str>) -> (u16, Arc<Mutex<HashMap<String, String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hashes: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let store_ref = Arc::clone(&hashes);
    let auth_req = expected_auth.map(str::to_string);

    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let store = Arc::clone(&store_ref);
            let expected = auth_req.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut writer = stream;
                let mut authed = expected.is_none();
                while let Some(args) = read_resp_cmd(&mut reader) {
                    if args.is_empty() {
                        break;
                    }
                    let cmd = args[0].to_ascii_uppercase();
                    if cmd == "AUTH" {
                        if expected.as_deref() == args.get(1).map(String::as_str) {
                            authed = true;
                            let _ = writer.write_all(b"+OK\r\n");
                        } else {
                            let _ = writer.write_all(b"-ERR invalid password\r\n");
                        }
                        continue;
                    }
                    if !authed {
                        let _ = writer.write_all(b"-NOAUTH Authentication required\r\n");
                        continue;
                    }
                    match cmd.as_str() {
                        "SELECT" => {
                            let _ = writer.write_all(b"+OK\r\n");
                        }
                        "HSET" if args.len() >= 4 => {
                            let mut map = store.lock().unwrap();
                            map.insert(args[2].clone(), args[3].clone());
                            let _ = writer.write_all(b":1\r\n");
                        }
                        "HGET" if args.len() >= 3 => {
                            let map = store.lock().unwrap();
                            match map.get(&args[2]) {
                                Some(v) => {
                                    let _ = write!(writer, "${}\r\n{}\r\n", v.len(), v);
                                }
                                None => {
                                    let _ = writer.write_all(b"$-1\r\n");
                                }
                            }
                        }
                        "HDEL" if args.len() >= 3 => {
                            let mut map = store.lock().unwrap();
                            let mut removed = 0;
                            for k in &args[2..] {
                                if map.remove(k).is_some() {
                                    removed += 1;
                                }
                            }
                            let _ = write!(writer, ":{removed}\r\n");
                        }
                        "HGETALL" => {
                            let map = store.lock().unwrap();
                            let _ = write!(writer, "*{}\r\n", map.len() * 2);
                            for (k, v) in map.iter() {
                                let _ = write!(writer, "${}\r\n{}\r\n", k.len(), k);
                                let _ = write!(writer, "${}\r\n{}\r\n", v.len(), v);
                            }
                        }
                        _ => {
                            let _ = writer.write_all(b"-ERR unknown command\r\n");
                        }
                    }
                }
            });
        }
    });
    (port, hashes)
}

fn read_resp_cmd(r: &mut BufReader<std::net::TcpStream>) -> Option<Vec<String>> {
    let mut line = String::new();
    if r.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let count: usize = line.trim().strip_prefix('*')?.parse().ok()?;
    let mut args = Vec::with_capacity(count);
    for _ in 0..count {
        let mut len_line = String::new();
        r.read_line(&mut len_line).ok()?;
        let n: usize = len_line.trim().strip_prefix('$')?.parse().ok()?;
        let mut buf = vec![0u8; n];
        r.read_exact(&mut buf).ok()?;
        let mut crlf = [0u8; 2];
        r.read_exact(&mut crlf).ok()?;
        args.push(String::from_utf8_lossy(&buf).into_owned());
    }
    Some(args)
}

#[test]
fn valkey_backend_auth_lifecycle_and_recovery() {
    let _lock = lock_env();
    let (port, _raw) = spawn_mock_valkey(Some("test-valkey-secret"));
    let _env = EnvGuard::set("LOCAILITY_TEST_VALKEY_TOKEN", "test-valkey-secret");

    let cfg = QueueStoreConfig {
        persist_queued_prompts: true,
        backend: QueueBackendKind::Valkey,
        url: Some(format!("valkey://127.0.0.1:{port}/1")),
        auth_token_env: Some("LOCAILITY_TEST_VALKEY_TOKEN".to_string()),
        max_entries: 16,
        max_prompt_bytes: 512,
        ..QueueStoreConfig::default()
    };
    let dir = unique_temp_dir("locaility-queue-valkey");
    let store = Arc::new(QueueStore::open(&cfg, &dir).unwrap());
    assert_eq!(store.backend_name(), "valkey");

    let g1 = store.enqueue_guarded(sample_record("vk-1", "qwen", "queued on valkey"));
    assert_eq!(store.list_upcoming().len(), 1);
    g1.mark_running("slot1", "local");
    assert_eq!(store.list_upcoming().len(), 0);
    g1.leak_for_crash_test();

    // Restart recovers running Valkey row as interrupted.
    let reopened = QueueStore::open(&cfg, &dir).unwrap();
    let interrupted = reopened.list_interrupted();
    assert_eq!(interrupted.len(), 1);
    assert_eq!(interrupted[0].request_id, "vk-1");
    assert!(reopened.dismiss_interrupted("vk-1").unwrap());
    assert!(reopened.list_interrupted().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}
