// crates/locaility-domain/src/monitor/crash.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Crash/OOM log parsing and retention downsampling for `crate::monitor`.

use std::collections::BTreeMap;

use rusqlite::{params, Connection};

use super::Proc;

// ---------------------------------------------------------------------------
// Crash and OOM capture
// ---------------------------------------------------------------------------

/// One parsed crash/OOM event from a kernel log line.
#[derive(Debug, Clone)]
pub struct CrashEvent {
    pub ts: i64,
    pub kind: String,
    pub process: Option<String>,
    pub pid: Option<i64>,
    pub source: String,
    pub summary: String,
}

pub(super) fn iso_prefix_epoch(line: &str) -> Option<i64> {
    if line.len() < 19 {
        return None;
    }
    let year: i64 = line.get(0..4)?.parse().ok()?;
    let month: u32 = line.get(5..7)?.parse().ok()?;
    let day: u32 = line.get(8..10)?.parse().ok()?;
    let sep = line.as_bytes().get(10)?;
    if *sep != b'T' && *sep != b't' && *sep != b' ' {
        return None;
    }
    let hour: i64 = line.get(11..13)?.parse().ok()?;
    let minute: i64 = line.get(14..16)?.parse().ok()?;
    let second: i64 = line.get(17..19)?.parse().ok()?;
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second)
}

/// Days since the Unix epoch (Howard Hinnant's algorithm, same as clock.rs).
pub(super) fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m as i64 - 3 } else { m as i64 + 9 };
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Pull "(name, pid)" out of a kernel log line. Handles the two shapes the
/// kernel emits: "Killed process 1234 (name)" and "name[1234]: ...".
pub(super) fn extract_process(line: &str) -> (Option<String>, Option<i64>) {
    if let Some(idx) = line.to_lowercase().find("killed process ") {
        let rest = &line[idx + "killed process ".len()..];
        let pid_s: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(pid) = pid_s.parse::<i64>() {
            let name = rest.find('(').and_then(|o| {
                let c = o + 1;
                rest[c..].find(')').map(|e| rest[c..c + e].to_string())
            });
            return (name, Some(pid));
        }
    }
    if let Some(rb) = line.find("]:") {
        if let Some(lb) = line[..rb].rfind('[') {
            let pid_s = &line[lb + 1..rb];
            if !pid_s.is_empty() && pid_s.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(pid) = pid_s.parse::<i64>() {
                    let head = line[..lb].trim_end();
                    let name = head
                        .rsplit_once(|c: char| c.is_whitespace())
                        .map_or(head, |(_, t)| t);
                    if !name.is_empty() {
                        return (Some(name.to_string()), Some(pid));
                    }
                }
            }
        }
    }
    (None, None)
}

/// Pure parser over kernel-log text: OOM ("Out of memory", "oom-kill",
/// "Killed process"), crashes ("segfault at", "core dumped", "traps:").
/// Deterministic and platform-independent, so tests can feed it fixtures.
/// Lines with a leading "YYYY-MM-DDTHH:MM:SS" (journalctl short-iso) get that
/// timestamp; everything else gets `fallback_ts`.
pub fn parse_crash_lines(text: &str, source: &str, fallback_ts: i64) -> Vec<CrashEvent> {
    let mut out = Vec::new();
    for line in text.lines() {
        let lower = line.to_lowercase();
        let kind = if lower.contains("out of memory")
            || lower.contains("oom-kill")
            || lower.contains("killed process")
        {
            "oom"
        } else if lower.contains("segfault at")
            || lower.contains("core dumped")
            || lower.contains("general protection")
        {
            "crash"
        } else if lower.contains("traps:") {
            // Breakpoint traps (int3, often from Chromium and similar apps)
            // are routine and not crashes. Other traps, such as invalid
            // opcode or divide error, are recorded as crashes.
            if lower.contains("trap int3") || lower.contains("trap bp") {
                continue;
            }
            "crash"
        } else {
            continue;
        };
        let ts = iso_prefix_epoch(line).unwrap_or(fallback_ts);
        let (process, pid) = extract_process(line);
        let trimmed = line.trim();
        let summary: String = trimmed.chars().take(300).collect();
        out.push(CrashEvent {
            ts,
            kind: kind.to_string(),
            process,
            pid,
            source: source.to_string(),
            summary,
        });
    }
    out
}

/// Scan kernel logs without root: journalctl's kernel ring first (ISO
/// timestamps), dmesg as fallback when journalctl is missing or fails.
pub fn scan_crash_sources(now_ts: i64) -> Vec<CrashEvent> {
    if let Ok(out) = std::process::Command::new("journalctl")
        .args(["-k", "--no-pager", "-n", "400", "-o", "short-iso"])
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            return parse_crash_lines(&text, "journal", now_ts);
        }
    }
    if let Ok(out) = std::process::Command::new("dmesg").output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            return parse_crash_lines(&text, "dmesg", now_ts);
        }
    }
    Vec::new()
}

/// Insert events, ignoring duplicates (UNIQUE(ts, kind, summary)).
pub fn insert_events(conn: &Connection, events: &[CrashEvent]) -> Result<usize, String> {
    let mut n = 0;
    for e in events {
        n += conn
            .execute(
                "INSERT OR IGNORE INTO monitor_events (ts, kind, process, pid, source, summary) VALUES (?,?,?,?,?,?)",
                params![e.ts, e.kind, e.process, e.pid, e.source, e.summary],
            )
            .map_err(|err| err.to_string())?;
    }
    Ok(n)
}

/// Record an oom_kill counter increase, tagging the top memory process.
pub fn record_oom_delta(
    conn: &Connection,
    now_ts: i64,
    delta: u64,
    top: Option<&Proc>,
) -> Result<(), String> {
    let summary = format!("oom_kill counter increased by {delta}");
    conn.execute(
        "INSERT OR IGNORE INTO monitor_events (ts, kind, process, pid, source, summary) VALUES (?,?,?,?,?,?)",
        params![
            now_ts,
            "oom",
            top.map(|p| p.name.clone()),
            top.map(|p| p.pid),
            "proc",
            summary,
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Retention: prune and downsample
// ---------------------------------------------------------------------------

struct Bucket {
    sums: [f64; 10],
    counts: [u64; 10],
    peak_ram: Option<f64>,
    peak_procs: Option<String>,
}

impl Bucket {
    fn new() -> Self {
        Self {
            sums: [0.0; 10],
            counts: [0; 10],
            peak_ram: None,
            peak_procs: None,
        }
    }
}

/// Metric columns in table order (cpu, ram_total, ram_used, ram_avail,
/// swap_total, swap_used, vram_total, vram_used, gpu_util, gpu_power).
const METRICS: [&str; 10] = [
    "cpu_pct",
    "ram_total_gib",
    "ram_used_gib",
    "ram_avail_gib",
    "swap_total_gib",
    "swap_used_gib",
    "vram_total_gib",
    "vram_used_gib",
    "gpu_util_pct",
    "gpu_power_w",
];

/// Prune and downsample in one pass:
/// 1. delete samples and events older than retention_days;
/// 2. average raw samples (resolution_s < 60) older than raw_retention_hours
///    into 60-second buckets, keeping the peak-RAM top_procs_json;
/// 3. delete the raw rows that were folded into buckets.
pub fn prune_and_downsample(
    conn: &Connection,
    now_ts: i64,
    raw_retention_hours: i64,
    retention_days: i64,
) -> Result<(), String> {
    let hard_cut = now_ts - retention_days.max(1) * 86_400;
    let raw_cut = now_ts - raw_retention_hours.max(1) * 3600;

    // Scope the statement so its borrow of conn ends before the inserts.
    let buckets: BTreeMap<i64, Bucket> = {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT ts, {}, top_procs_json FROM monitor_samples WHERE ts < ?1 AND resolution_s < 60 ORDER BY ts",
                METRICS.join(", ")
            ))
            .map_err(|e| e.to_string())?;
        let mut buckets: BTreeMap<i64, Bucket> = BTreeMap::new();
        let rows = stmt
            .query_map(params![raw_cut], |r| {
                let ts: i64 = r.get(0)?;
                let mut vals: Vec<Option<f64>> = Vec::with_capacity(METRICS.len());
                for i in 0..METRICS.len() {
                    vals.push(r.get(i + 1)?);
                }
                let procs: Option<String> = r.get(METRICS.len() + 1)?;
                Ok((ts, vals, procs))
            })
            .map_err(|e| e.to_string())?;
        for row in rows {
            let (ts, vals, procs) = row.map_err(|e| e.to_string())?;
            let b = buckets.entry(ts / 60 * 60).or_insert_with(Bucket::new);
            for (i, v) in vals.iter().enumerate() {
                if let Some(v) = v {
                    b.sums[i] += v;
                    b.counts[i] += 1;
                }
            }
            let ram = vals[2];
            if ram.is_some_and(|v| b.peak_ram.is_none_or(|p| v > p)) {
                b.peak_ram = ram;
                b.peak_procs = procs;
            }
        }
        buckets
    };

    for (bucket_ts, b) in &buckets {
        let avg = |i: usize| {
            if b.counts[i] > 0 {
                Some(b.sums[i] / b.counts[i] as f64)
            } else {
                None
            }
        };
        conn.execute(
            "INSERT OR REPLACE INTO monitor_samples (ts, resolution_s, cpu_pct, ram_total_gib, ram_used_gib, ram_avail_gib, swap_total_gib, swap_used_gib, vram_total_gib, vram_used_gib, gpu_util_pct, gpu_power_w, top_procs_json) VALUES (?,60,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                bucket_ts,
                avg(0),
                avg(1),
                avg(2),
                avg(3),
                avg(4),
                avg(5),
                avg(6),
                avg(7),
                avg(8),
                avg(9),
                b.peak_procs.clone(),
            ],
        )
        .map_err(|e| e.to_string())?;
    }
    conn.execute(
        "DELETE FROM monitor_samples WHERE ts < ?1 AND resolution_s < 60",
        params![raw_cut],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM monitor_samples WHERE ts < ?1",
        params![hard_cut],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "DELETE FROM monitor_events WHERE ts < ?1",
        params![hard_cut],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}
