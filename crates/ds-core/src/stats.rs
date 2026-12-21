use std::{
    collections::VecDeque,
    fs::{self, OpenOptions},
    io::Write as _,
    path::PathBuf,
    sync::Mutex,
    time::Instant,
};

use chrono::Local;
use serde::{Deserialize, Serialize};

const MAX_RECENT_RECORDS: usize = 300;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Forwarded,
    Redirected,
    Blocked,
    Mocked,
    Failed,
}

impl Outcome {
    pub fn label(self) -> &'static str {
        match self {
            Self::Forwarded => "已转发",
            Self::Redirected => "已重定向",
            Self::Blocked => "已阻断",
            Self::Mocked => "已模拟",
            Self::Failed => "失败",
        }
    }
}

/// One request as shown in the traffic page and appended to `traffic.jsonl`.
/// Query strings and headers are intentionally not logged, so tokens are not persisted.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrafficRecord {
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub at: String,
    pub method: String,
    pub host: String,
    pub path: String,
    pub action: String,
    pub outcome: Outcome,
    #[serde(default)]
    pub rule_id: Option<String>,
    #[serde(default)]
    pub status: Option<u16>,
    #[serde(default)]
    pub latency_ms: u64,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct StatsSnapshot {
    pub total: u64,
    pub forwarded: u64,
    pub redirected: u64,
    pub blocked: u64,
    pub mocked: u64,
    pub failed: u64,
    pub bytes: u64,
    pub started_at: Option<String>,
    pub uptime_secs: u64,
    pub recent: Vec<TrafficRecord>,
}

#[derive(Default)]
struct Counters {
    total: u64,
    forwarded: u64,
    redirected: u64,
    blocked: u64,
    mocked: u64,
    failed: u64,
    bytes: u64,
}

struct StatsInner {
    counters: Counters,
    recent: VecDeque<TrafficRecord>,
    seq: u64,
    started: Option<Instant>,
    started_at: Option<String>,
}

/// Thread-safe in-memory traffic statistics with optional JSONL persistence.
pub struct Stats {
    inner: Mutex<StatsInner>,
    log_file: Option<PathBuf>,
}

impl Stats {
    pub fn new(log_file: Option<PathBuf>) -> Self {
        Self {
            inner: Mutex::new(StatsInner {
                counters: Counters::default(),
                recent: VecDeque::with_capacity(MAX_RECENT_RECORDS),
                seq: 0,
                started: None,
                started_at: None,
            }),
            log_file,
        }
    }

    /// Clear counters when a new proxy run starts. Historical JSONL is kept.
    pub fn reset(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.counters = Counters::default();
        inner.recent.clear();
        inner.seq = 0;
        inner.started = Some(Instant::now());
        inner.started_at = Some(Local::now().format("%Y-%m-%d %H:%M:%S").to_string());
    }

    pub fn record(&self, mut record: TrafficRecord) {
        let logged = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.seq += 1;
            record.seq = inner.seq;
            if record.at.is_empty() {
                record.at = Local::now().format("%H:%M:%S").to_string();
            }
            inner.counters.total += 1;
            inner.counters.bytes = inner.counters.bytes.saturating_add(record.bytes);
            match record.outcome {
                Outcome::Forwarded => inner.counters.forwarded += 1,
                Outcome::Redirected => inner.counters.redirected += 1,
                Outcome::Blocked => inner.counters.blocked += 1,
                Outcome::Mocked => inner.counters.mocked += 1,
                Outcome::Failed => inner.counters.failed += 1,
            }
            if inner.recent.len() == MAX_RECENT_RECORDS {
                inner.recent.pop_front();
            }
            inner.recent.push_back(record.clone());
            record
        };

        if let Some(path) = &self.log_file {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path)
                && let Ok(line) = serde_json::to_string(&logged)
            {
                let _ = writeln!(file, "{line}");
            }
        }
    }

    pub fn snapshot(&self) -> StatsSnapshot {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        StatsSnapshot {
            total: inner.counters.total,
            forwarded: inner.counters.forwarded,
            redirected: inner.counters.redirected,
            blocked: inner.counters.blocked,
            mocked: inner.counters.mocked,
            failed: inner.counters.failed,
            bytes: inner.counters.bytes,
            started_at: inner.started_at.clone(),
            uptime_secs: inner
                .started
                .map(|started| started.elapsed().as_secs())
                .unwrap_or(0),
            recent: inner.recent.iter().cloned().collect(),
        }
    }

    pub fn clear_recent(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.recent.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn record(outcome: Outcome) -> TrafficRecord {
        TrafficRecord {
            seq: 0,
            at: String::new(),
            method: "GET".into(),
            host: "example.test".into(),
            path: "/".into(),
            action: "测试".into(),
            outcome,
            rule_id: None,
            status: Some(200),
            latency_ms: 1,
            bytes: 10,
            error: None,
        }
    }

    #[test]
    fn counters_and_recent_records_are_updated() {
        let stats = Stats::new(None);
        stats.reset();
        stats.record(record(Outcome::Forwarded));
        stats.record(record(Outcome::Redirected));
        stats.record(record(Outcome::Failed));
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 3);
        assert_eq!(snapshot.forwarded, 1);
        assert_eq!(snapshot.redirected, 1);
        assert_eq!(snapshot.failed, 1);
        assert_eq!(snapshot.bytes, 30);
        assert_eq!(snapshot.recent.len(), 3);
        assert_eq!(snapshot.recent[2].seq, 3);
        assert!(!snapshot.recent[0].at.is_empty());
    }

    #[test]
    fn jsonl_log_contains_one_line_per_request() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir()
            .join(format!("ds-core-stats-{}-{nonce}", std::process::id()))
            .join("traffic.jsonl");
        let stats = Stats::new(Some(path.clone()));
        stats.record(record(Outcome::Mocked));
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains("\"outcome\":\"mocked\""));
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
