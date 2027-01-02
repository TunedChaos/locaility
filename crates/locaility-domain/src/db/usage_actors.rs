// crates/locaility-domain/src/db/usage_actors.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Parent vs. subagent usage attribution for `GET /admin/usage`, `llm-ask usage`,
//! and the dashboard `Usage ROI & Net Savings` card.

use rusqlite::Connection;
use serde_json::{json, Value};

use crate::usage::{is_benchmark_traffic, UsageRecord, BENCHMARK_SQL};

const SUBAGENT_TOKENS: &[&str] = &[
    "subagent",
    "sub-agent",
    "locaility-worker",
    "locaility-researcher",
];

/// True when `agent` or `tag` identifies a spawned subagent or native LocAIlity
/// subagent profile (`<host>-subagent`, `locaility-worker`, `locaility-researcher`).
pub fn is_subagent_actor(agent: Option<&str>, tag: Option<&str>) -> bool {
    for raw in [agent, tag].into_iter().flatten() {
        let lower = raw.trim().to_ascii_lowercase();
        if SUBAGENT_TOKENS.iter().any(|tok| lower.contains(tok)) {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActorUsageSlice {
    pub local_requests: i64,
    pub skipped: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
}

impl ActorUsageSlice {
    pub fn local_ratio(&self) -> f64 {
        let total = self.local_requests + self.skipped;
        if total > 0 {
            self.local_requests as f64 / total as f64
        } else {
            0.0
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "local_requests": self.local_requests,
            "skipped": self.skipped,
            "local_ratio": self.local_ratio(),
            "prompt_tokens": self.prompt_tokens,
            "completion_tokens": self.completion_tokens,
        })
    }
}

pub fn empty_actor_breakdown() -> Value {
    json!({
        "parent": ActorUsageSlice::default().to_json(),
        "subagent": ActorUsageSlice::default().to_json(),
    })
}

pub fn summarize_records_actors(rows: &[UsageRecord]) -> (ActorUsageSlice, ActorUsageSlice) {
    let mut parent = ActorUsageSlice::default();
    let mut subagent = ActorUsageSlice::default();
    for r in rows {
        if is_benchmark_traffic(r.agent.as_deref(), r.task_id.as_deref()) {
            continue;
        }
        let target = if is_subagent_actor(r.agent.as_deref(), r.tag.as_deref()) {
            &mut subagent
        } else {
            &mut parent
        };
        if r.kind == "local" {
            if !matches!(r.outcome.as_deref(), None | Some("ok")) {
                continue;
            }
            target.local_requests += 1;
            target.prompt_tokens += r.prompt_tokens.unwrap_or(0);
            target.completion_tokens += r.completion_tokens.unwrap_or(0);
        } else if r.kind == "skip" {
            target.skipped += 1;
        }
    }
    (parent, subagent)
}

pub fn query_actor_breakdown(conn: &Connection, since: Option<&str>) -> Value {
    let (where_sql, args): (&str, Vec<String>) = match since {
        Some(s) => (" AND ts >= ?", vec![s.to_string()]),
        None => ("", vec![]),
    };
    let sql = format!(
        "SELECT kind, agent, tag, COALESCE(prompt_tokens, 0), COALESCE(completion_tokens, 0) \
         FROM usage \
         WHERE ((kind = 'local' AND (outcome IS NULL OR outcome = 'ok') AND NOT {b}) \
             OR (kind = 'skip' AND NOT {b})){where_sql}",
        b = BENCHMARK_SQL,
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return empty_actor_breakdown();
    };
    let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(args.iter()), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, i64>(4)?,
        ))
    }) else {
        return empty_actor_breakdown();
    };

    let mut parent = ActorUsageSlice::default();
    let mut subagent = ActorUsageSlice::default();
    for (kind, agent, tag, pt, ct) in rows.filter_map(Result::ok) {
        let target = if is_subagent_actor(agent.as_deref(), tag.as_deref()) {
            &mut subagent
        } else {
            &mut parent
        };
        if kind == "local" {
            target.local_requests += 1;
            target.prompt_tokens += pt;
            target.completion_tokens += ct;
        } else if kind == "skip" {
            target.skipped += 1;
        }
    }
    json!({
        "parent": parent.to_json(),
        "subagent": subagent.to_json(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::test_env::unique_temp_dir;
    use crate::usage::UsageDb;

    #[test]
    fn actor_breakdown_separates_parent_subagent_and_excludes_benchmarks() {
        assert!(is_subagent_actor(Some("antigravity-subagent"), None));
        assert!(is_subagent_actor(Some("locaility-worker"), None));
        assert!(is_subagent_actor(Some("llm-ask"), Some("claude-sub-agent")));
        assert!(!is_subagent_actor(Some("antigravity"), Some("code")));

        let dir = unique_temp_dir("locaility-actor-usage");
        let db = UsageDb::new(&dir).unwrap();
        for rec in [
            UsageRecord {
                ts: Some("2027-01-01T12:00:00Z".into()),
                kind: "local".into(),
                agent: Some("antigravity".into()),
                model: Some("qwen4".into()),
                outcome: Some("ok".into()),
                prompt_tokens: Some(100),
                completion_tokens: Some(40),
                ..Default::default()
            },
            UsageRecord {
                ts: Some("2027-01-01T12:01:00Z".into()),
                kind: "local".into(),
                agent: Some("antigravity-subagent".into()),
                model: Some("qwen3-4b".into()),
                outcome: Some("ok".into()),
                prompt_tokens: Some(60),
                completion_tokens: Some(20),
                ..Default::default()
            },
            UsageRecord {
                ts: Some("2027-01-01T12:02:00Z".into()),
                kind: "skip".into(),
                agent: Some("claude-subagent".into()),
                reason: Some("trivial".into()),
                ..Default::default()
            },
            UsageRecord {
                ts: Some("2027-01-01T12:03:00Z".into()),
                kind: "local".into(),
                agent: Some("locaility-bench".into()),
                task_id: Some("bench-1".into()),
                outcome: Some("ok".into()),
                prompt_tokens: Some(500),
                completion_tokens: Some(500),
                ..Default::default()
            },
        ] {
            assert!(db.append_sync(&rec));
        }

        let rt = tokio::runtime::Runtime::new().unwrap();
        let rep = rt.block_on(db.report(None, "model"));
        assert_eq!(rep["actor_breakdown"]["parent"]["local_requests"], 1);
        assert_eq!(rep["actor_breakdown"]["parent"]["skipped"], 0);
        assert_eq!(rep["actor_breakdown"]["parent"]["prompt_tokens"], 100);
        assert_eq!(rep["actor_breakdown"]["subagent"]["local_requests"], 1);
        assert_eq!(rep["actor_breakdown"]["subagent"]["skipped"], 1);
        assert_eq!(rep["actor_breakdown"]["subagent"]["local_ratio"], 0.5);
        assert_eq!(rep["actor_breakdown"]["subagent"]["prompt_tokens"], 60);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
