use std::{
    collections::VecDeque,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Instant,
};

use anyhow::{Context, Result};
use chrono::Local;
use serde::{Deserialize, Serialize};

use crate::config::LoggingConfig;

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
    pub log_enabled: bool,
    pub log_write_failures: u64,
    pub last_log_error: Option<String>,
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

#[derive(Default)]
struct LogHealth {
    write_failures: u64,
    last_error: Option<String>,
}

/// Thread-safe in-memory traffic statistics with optional JSONL persistence.
pub struct Stats {
    inner: Mutex<StatsInner>,
    log_file: Option<PathBuf>,
    log_policy: LoggingConfig,
    /// Serializes sequence assignment, rotation, append and health updates so
    /// concurrent requests cannot interleave metadata checks or archive renames.
    log_writer: Mutex<()>,
    log_health: Mutex<LogHealth>,
}

impl Stats {
    pub fn new(log_file: Option<PathBuf>) -> Self {
        Self::with_logging(log_file, LoggingConfig::default())
    }

    pub fn with_logging(log_file: Option<PathBuf>, log_policy: LoggingConfig) -> Self {
        Self {
            inner: Mutex::new(StatsInner {
                counters: Counters::default(),
                recent: VecDeque::with_capacity(MAX_RECENT_RECORDS),
                seq: 0,
                started: None,
                started_at: None,
            }),
            log_file,
            log_policy,
            log_writer: Mutex::new(()),
            log_health: Mutex::new(LogHealth::default()),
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
        let _writer = self
            .log_file
            .as_ref()
            .map(|_| self.log_writer.lock().unwrap_or_else(|e| e.into_inner()));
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

        if self.log_file.is_some() {
            self.persist_log_record(&logged);
        }
    }

    pub fn snapshot(&self) -> StatsSnapshot {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut snapshot = StatsSnapshot {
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
            log_enabled: self.log_file.is_some(),
            log_write_failures: 0,
            last_log_error: None,
        };
        drop(inner);
        let health = self.log_health.lock().unwrap_or_else(|e| e.into_inner());
        snapshot.log_write_failures = health.write_failures;
        snapshot.last_log_error = health.last_error.clone();
        snapshot
    }

    pub fn clear_recent(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.recent.clear();
    }

    /// Callers hold `log_writer`, so failures and recovery are observed in the
    /// same order as the actual append attempts.
    fn persist_log_record(&self, record: &TrafficRecord) {
        let Some(path) = self.log_file.as_deref() else {
            return;
        };
        let result = (|| -> Result<()> {
            let line = serde_json::to_string(record).context("无法序列化流量日志记录")?;
            append_bounded_line(path, line.as_bytes(), self.log_policy)
        })();
        let mut health = self.log_health.lock().unwrap_or_else(|e| e.into_inner());
        match result {
            Ok(()) => health.last_error = None,
            Err(error) => {
                health.write_failures = health.write_failures.saturating_add(1);
                health.last_error = Some(format!("流量日志写入失败：{error:#}"));
            }
        }
    }
}

fn append_bounded_line(path: &Path, line: &[u8], policy: LoggingConfig) -> Result<()> {
    let parent = path.parent().context("流量日志路径没有父目录")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("无法创建流量日志目录 {}", parent.display()))?;
    enforce_archive_limit(path, usize::from(policy.max_archived_files))?;
    let current_size = match fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => {
            return Err(error).with_context(|| format!("无法读取流量日志大小 {}", path.display()));
        }
    };
    let payload_len = line.len().saturating_add(1) as u64;
    let limit = policy.max_file_bytes.max(1);
    if current_size > 0 && current_size.saturating_add(payload_len) > limit {
        rotate_log(path, usize::from(policy.max_archived_files))?;
    }
    let mut payload = Vec::with_capacity(line.len() + 1);
    payload.extend_from_slice(line);
    payload.push(b'\n');
    let mut file = crate::state_file::open_private_append(path)?;
    file.write_all(&payload)
        .with_context(|| format!("无法追加流量日志 {}", path.display()))?;
    file.flush()
        .with_context(|| format!("无法刷新流量日志 {}", path.display()))
}

fn archive_path(path: &Path, index: usize) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}

fn enforce_archive_limit(path: &Path, max_archives: usize) -> Result<()> {
    let parent = path.parent().context("流量日志路径没有父目录")?;
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return Ok(());
    };
    let prefix = format!("{file_name}.");
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("无法检查流量日志归档目录 {}", parent.display()));
        }
    };
    for entry in entries {
        let entry = entry.with_context(|| format!("无法读取日志目录项 {}", parent.display()))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(suffix) = name.strip_prefix(&prefix) else {
            continue;
        };
        if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let keep = suffix
            .parse::<usize>()
            .map(|index| index > 0 && index <= max_archives && index.to_string() == suffix)
            .unwrap_or(false);
        if !keep {
            match fs::remove_file(entry.path()) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("无法清理流量日志归档 {}", entry.path().display())
                    });
                }
            }
        }
    }
    Ok(())
}

fn rotate_log(path: &Path, max_archives: usize) -> Result<()> {
    if max_archives == 0 {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("无法轮转清空流量日志 {}", path.display()));
            }
        }
    }
    let oldest = archive_path(path, max_archives);
    match fs::remove_file(&oldest) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("无法移除最旧流量日志归档 {}", oldest.display()));
        }
    }
    for index in (1..max_archives).rev() {
        let from = archive_path(path, index);
        let to = archive_path(path, index + 1);
        match fs::rename(&from, &to) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("无法轮转流量日志归档 {} → {}", from.display(), to.display())
                });
            }
        }
    }
    let first = archive_path(path, 1);
    match fs::rename(path, &first) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error)
            .with_context(|| format!("无法轮转流量日志 {} → {}", path.display(), first.display())),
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
        let snapshot = stats.snapshot();
        assert!(snapshot.log_enabled);
        assert_eq!(snapshot.log_write_failures, 0);
        assert!(snapshot.last_log_error.is_none());
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    fn temp_log(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir()
            .join(format!("ds-core-{label}-{}-{nonce}", std::process::id()))
            .join("traffic.jsonl")
    }

    fn seqs_in(path: &Path) -> Vec<u64> {
        let text = fs::read_to_string(path).unwrap();
        assert!(text.ends_with('\n'));
        text.lines()
            .map(|line| serde_json::from_str::<TrafficRecord>(line).unwrap().seq)
            .collect()
    }

    #[test]
    fn rotation_keeps_only_complete_newest_archives_and_active_file() {
        let path = temp_log("rotation");
        let stats = Stats::with_logging(
            Some(path.clone()),
            LoggingConfig {
                max_file_bytes: 1,
                max_archived_files: 2,
            },
        );
        for _ in 0..6 {
            stats.record(record(Outcome::Forwarded));
        }
        assert_eq!(seqs_in(&path), vec![6]);
        assert_eq!(seqs_in(&archive_path(&path, 1)), vec![5]);
        assert_eq!(seqs_in(&archive_path(&path, 2)), vec![4]);
        assert!(!archive_path(&path, 3).exists());
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 6);
        assert_eq!(snapshot.log_write_failures, 0);
        assert!(snapshot.last_log_error.is_none());
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn zero_archive_policy_keeps_one_bounded_active_file() {
        let path = temp_log("zero-archives");
        let stats = Stats::with_logging(
            Some(path.clone()),
            LoggingConfig {
                max_file_bytes: 1,
                max_archived_files: 0,
            },
        );
        for _ in 0..3 {
            stats.record(record(Outcome::Mocked));
        }
        assert_eq!(seqs_in(&path), vec![3]);
        assert!(!archive_path(&path, 1).exists());
        let entries = fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(entries, 1);
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn log_write_failure_is_visible_and_clears_after_successful_write() {
        let path = temp_log("health");
        fs::create_dir_all(&path).unwrap();
        let stats = Stats::with_logging(Some(path.clone()), LoggingConfig::default());
        stats.record(record(Outcome::Failed));
        stats.record(record(Outcome::Failed));
        let failed = stats.snapshot();
        assert_eq!(failed.total, 2);
        assert!(failed.log_write_failures >= 2);
        assert!(
            failed
                .last_log_error
                .as_deref()
                .is_some_and(|error| error.contains("流量日志写入失败"))
        );
        fs::remove_dir(&path).unwrap();
        stats.record(record(Outcome::Forwarded));
        let recovered = stats.snapshot();
        assert_eq!(recovered.total, 3);
        assert!(recovered.log_write_failures >= 2);
        assert!(recovered.last_log_error.is_none());
        assert_eq!(seqs_in(&path), vec![3]);
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn read_only_log_is_reported_and_recovers_after_permission_fix() {
        use std::os::unix::fs::PermissionsExt;

        let path = temp_log("read-only");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        let stats = Stats::with_logging(Some(path.clone()), LoggingConfig::default());
        stats.record(record(Outcome::Forwarded));
        let failed = stats.snapshot();
        assert_eq!(failed.total, 1);
        assert_eq!(failed.log_write_failures, 1);
        assert!(failed.last_log_error.is_some());
        assert_eq!(fs::read(&path).unwrap(), b"");

        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        stats.record(record(Outcome::Forwarded));
        let recovered = stats.snapshot();
        assert_eq!(recovered.total, 2);
        assert_eq!(recovered.log_write_failures, 1);
        assert!(recovered.last_log_error.is_none());
        assert_eq!(seqs_in(&path), vec![2]);
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn concurrent_records_produce_only_complete_lines_and_bounded_files() {
        let path = temp_log("concurrent");
        let stats = std::sync::Arc::new(Stats::with_logging(
            Some(path.clone()),
            LoggingConfig {
                max_file_bytes: 512,
                max_archived_files: 3,
            },
        ));
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let stats = stats.clone();
                scope.spawn(move || {
                    for _ in 0..40 {
                        stats.record(record(Outcome::Forwarded));
                    }
                });
            }
        });
        assert_eq!(stats.snapshot().total, 320);
        let mut retained = 0;
        let mut previous = 0;
        for index in [3usize, 2, 1, 0] {
            let file = if index == 0 {
                path.clone()
            } else {
                archive_path(&path, index)
            };
            if !file.exists() {
                continue;
            }
            let seqs = seqs_in(&file);
            assert!(
                seqs.windows(2).all(|pair| pair[0] < pair[1]),
                "records must retain order inside one file"
            );
            if let Some(first) = seqs.first() {
                assert!(*first > previous, "newer archives must contain newer seqs");
                previous = *seqs.last().unwrap();
            }
            retained += seqs.len();
        }
        assert!(retained > 0 && retained < 320);
        assert!(!archive_path(&path, 4).exists());
        let health = stats.snapshot();
        assert_eq!(health.log_write_failures, 0);
        assert!(health.last_log_error.is_none());
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
