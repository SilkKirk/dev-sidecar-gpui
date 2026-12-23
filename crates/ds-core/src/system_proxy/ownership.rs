//! Persistent ownership marker for the current-user system proxy.
//!
//! The marker is written before changing system settings and removed only after
//! the change is restored. It contains no credentials: just the endpoint this
//! application applied. On startup the marker alone is not trusted; it counts
//! as recoverable only while the live system state still points to that exact
//! endpoint.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

use super::{SystemProxyStatus, disable, enable, status};

const OWNERSHIP_VERSION: u32 = 1;
const OWNERSHIP_DIR: &str = "system_proxy";
const OWNERSHIP_FILE: &str = "ownership.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SystemProxyOwnership {
    pub version: u32,
    pub endpoint: String,
}

impl SystemProxyOwnership {
    fn current(endpoint: &str) -> Result<Self> {
        if !valid_endpoint(endpoint) {
            bail!("系统代理归属记录的目标地址无效");
        }
        Ok(Self {
            version: OWNERSHIP_VERSION,
            endpoint: endpoint.to_string(),
        })
    }
}

fn valid_endpoint(endpoint: &str) -> bool {
    !endpoint.is_empty()
        && endpoint.len() <= 300
        && !endpoint
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
}

pub fn ownership_path(home: &Path) -> PathBuf {
    home.join(OWNERSHIP_DIR).join(OWNERSHIP_FILE)
}

/// Read the marker. A missing file means no ownership was recorded; malformed
/// or unsupported markers are errors and are never silently overwritten here.
pub fn load_ownership(home: &Path) -> Result<Option<SystemProxyOwnership>> {
    let path = ownership_path(home);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("无法读取系统代理归属记录 {}", path.display()));
        }
    };
    let record: SystemProxyOwnership = serde_json::from_str(&text)
        .with_context(|| format!("系统代理归属记录格式无效 {}", path.display()))?;
    if record.version != OWNERSHIP_VERSION {
        bail!(
            "系统代理归属记录版本 {} 不受支持（当前 {}）",
            record.version,
            OWNERSHIP_VERSION
        );
    }
    if !valid_endpoint(&record.endpoint) {
        bail!("系统代理归属记录的目标地址无效");
    }
    Ok(Some(record))
}

fn save_record(home: &Path, record: &SystemProxyOwnership) -> Result<()> {
    let path = ownership_path(home);
    let parent = path.parent().context("系统代理归属记录路径缺少父目录")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("无法创建系统代理状态目录 {}", parent.display()))?;
    let bytes = serde_json::to_vec_pretty(record).context("无法序列化系统代理归属记录")?;
    let temp = parent.join(format!("ownership.json.tmp-{}", std::process::id()));
    fs::write(&temp, &bytes)
        .with_context(|| format!("无法写入临时系统代理归属记录 {}", temp.display()))?;
    // Windows rename cannot replace an existing file. A stale previous marker
    // is still superseded only after the new complete temp file was written.
    if path.exists() {
        fs::remove_file(&path)
            .with_context(|| format!("无法替换系统代理归属记录 {}", path.display()))?;
    }
    if let Err(error) = fs::rename(&temp, &path) {
        let _ = fs::remove_file(&temp);
        return Err(error)
            .with_context(|| format!("无法提交系统代理归属记录 {}", path.display()));
    }
    Ok(())
}

/// Whether the live system state is still the exact value this application
/// wrote. A marker pointing elsewhere is not proof of ownership and must not
/// cause automatic disabling of a user's later proxy change.
pub fn ownership_matches(status: &SystemProxyStatus, record: &SystemProxyOwnership) -> bool {
    status.supported
        && status.enabled
        && status.server.as_deref() == Some(record.endpoint.as_str())
}

/// Only return a marker when the current system state still points to the
/// recorded endpoint. `Ok(None)` covers no marker and stale/non-matching
/// markers; corrupt records surface as `Err` for an actionable UI warning.
pub fn recoverable_ownership(home: &Path) -> Result<Option<SystemProxyOwnership>> {
    let Some(record) = load_ownership(home)? else {
        return Ok(None);
    };
    let current = status();
    Ok(ownership_matches(&current, &record).then_some(record))
}

/// Record ownership before applying the system proxy. If enabling fails, the
/// marker is removed only when the live state no longer matches our endpoint;
/// a partially written exact endpoint stays recoverable.
pub fn enable_owned(home: &Path, address: &str, bypass: &[String]) -> Result<()> {
    enable_with_backend(home, address, bypass, enable, status)
}

fn enable_with_backend(
    home: &Path,
    address: &str,
    bypass: &[String],
    enable_fn: impl FnOnce(&str, &[String]) -> Result<()>,
    status_fn: impl FnOnce() -> SystemProxyStatus,
) -> Result<()> {
    let record = SystemProxyOwnership::current(address)?;
    save_record(home, &record).context("无法写入系统代理归属记录，未修改系统代理")?;
    match enable_fn(address, bypass) {
        Ok(()) => Ok(()),
        Err(error) => {
            if !ownership_matches(&status_fn(), &record) {
                let _ = clear_ownership(home);
            }
            Err(error).context("设置系统代理失败")
        }
    }
}

/// Disable the proxy and only then remove the marker. A failed disable keeps
/// the marker so startup/retry can still find the leftover setting.
pub fn disable_owned(home: &Path) -> Result<()> {
    disable().context("关闭系统代理失败")?;
    clear_ownership(home).context("系统代理已关闭，但清理归属记录失败")
}

pub fn clear_ownership(home: &Path) -> Result<()> {
    let path = ownership_path(home);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("无法删除系统代理归属记录 {}", path.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_home() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("ds-system-proxy-{}-{nonce}", std::process::id()))
    }

    #[test]
    fn ownership_record_round_trips_and_clears_idempotently() {
        let home = temp_home();
        assert_eq!(load_ownership(&home).unwrap(), None);
        save_record(&home, &SystemProxyOwnership::current("127.0.0.1:31181").unwrap()).unwrap();
        let record = load_ownership(&home).unwrap().unwrap();
        assert_eq!(record.endpoint, "127.0.0.1:31181");
        assert_eq!(record.version, OWNERSHIP_VERSION);
        clear_ownership(&home).unwrap();
        assert_eq!(load_ownership(&home).unwrap(), None);
        clear_ownership(&home).unwrap();
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn corrupt_or_unknown_ownership_records_are_rejected_without_deletion() {
        let home = temp_home();
        let path = ownership_path(&home);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{not valid json").unwrap();
        assert!(load_ownership(&home).is_err());
        assert!(path.exists());
        fs::write(
            &path,
            br#"{"version":99,"endpoint":"127.0.0.1:31181"}"#,
        )
        .unwrap();
        assert!(load_ownership(&home).is_err());
        assert!(path.exists());
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn only_an_exact_enabled_endpoint_is_recoverable_ownership() {
        let record = SystemProxyOwnership::current("127.0.0.1:31181").unwrap();
        let matching = SystemProxyStatus {
            supported: true,
            enabled: true,
            server: Some("127.0.0.1:31181".into()),
        };
        assert!(ownership_matches(&matching, &record));
        for status in [
            SystemProxyStatus {
                supported: false,
                ..matching.clone()
            },
            SystemProxyStatus {
                enabled: false,
                ..matching.clone()
            },
            SystemProxyStatus {
                server: Some("127.0.0.1:8080".into()),
                ..matching.clone()
            },
            SystemProxyStatus {
                server: None,
                ..matching.clone()
            },
        ] {
            assert!(!ownership_matches(&status, &record));
        }
    }

    #[test]
    fn ownership_is_persisted_before_apply_and_partial_failure_keeps_marker() {
        let home = temp_home();
        let observed_before = std::cell::Cell::new(false);
        enable_with_backend(
            &home,
            "127.0.0.1:31181",
            &[],
            |_, _| {
                observed_before.set(load_ownership(&home).unwrap().is_some());
                Ok(())
            },
            || panic!("status must not run on success"),
        )
        .unwrap();
        assert!(observed_before.get());
        assert!(load_ownership(&home).unwrap().is_some());

        let partial = enable_with_backend(
            &home,
            "127.0.0.1:31181",
            &[],
            |_, _| bail!("write failed after setting endpoint"),
            || SystemProxyStatus {
                supported: true,
                enabled: true,
                server: Some("127.0.0.1:31181".into()),
            },
        );
        assert!(partial.is_err());
        assert!(load_ownership(&home).unwrap().is_some());

        let no_write = enable_with_backend(
            &home,
            "127.0.0.1:31181",
            &[],
            |_, _| bail!("permission denied"),
            || SystemProxyStatus {
                supported: true,
                enabled: false,
                server: None,
            },
        );
        assert!(no_write.is_err());
        assert_eq!(load_ownership(&home).unwrap(), None);
        let _ = fs::remove_dir_all(home);
    }
}
