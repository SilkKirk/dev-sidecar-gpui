//! Persistent ownership marker for the current-user system proxy.
//!
//! The marker is written before changing system settings and removed only after
//! the change is restored. Besides the endpoint this application applied it
//! may contain the user's previous proxy settings, so it is written as private
//! state. On startup the marker alone is not trusted; it counts as recoverable
//! only while the live system state still points to that exact endpoint.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use super::{
    GnomeOriginalProxy, MacOsOriginalProxy, MacOsProxyEndpoint, MacOsServiceProxy,
    ObservedSystemProxy, OriginalSystemProxy, SystemProxyProtocols, SystemProxyStatus,
    WindowsObservedProxy, disable, enable, proxy_host_port, status, validate_bypass,
    validate_macos_original,
};

const OWNERSHIP_VERSION: u32 = 3;
const LEGACY_V2_OWNERSHIP_VERSION: u32 = 2;
const LEGACY_OWNERSHIP_VERSION: u32 = 1;
const OWNERSHIP_DIR: &str = "system_proxy";
const OWNERSHIP_FILE: &str = "ownership.json";
const COMPENSATION_VERSION: u32 = 1;
const COMPENSATION_FILE: &str = "compensation.json";
const MAX_SYSTEM_PROXY_STATE_BYTES: usize = 1024 * 1024;
const COMPENSATION_REASON_MAX_BYTES: usize = 64;
const COMPENSATION_FIELD_LABEL_MAX_BYTES: usize = 2048;
/// Maximum byte length accepted for a snapshotted Windows `ProxyServer`.
const WINDOWS_PROXY_SERVER_MAX_BYTES: usize = 8 * 1024;
/// `ProxyOverride` in the wild can list thousands of bypass patterns (older
/// dev-sidecar versions wrote roughly 19 KiB), so this field gets a larger
/// bound while the private ownership record stays bounded.
const WINDOWS_PROXY_OVERRIDE_MAX_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SystemProxyOwnership {
    pub version: u32,
    pub endpoint: String,
    /// Present when the backend could capture the values this application
    /// overwrote. `None` keeps legacy v1 markers on the disable-only path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<OriginalSystemProxy>,
    /// Raw managed fields expected immediately after the last apply. Present
    /// on v3 records for Windows/GNOME; legacy records fall back to endpoint
    /// matching, as do platforms without complete observation (macOS).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied: Option<ObservedSystemProxy>,
}

impl SystemProxyOwnership {
    #[cfg(test)]
    fn current(endpoint: &str) -> Result<Self> {
        Self::with_original(endpoint, None)
    }

    #[cfg(test)]
    fn with_original(endpoint: &str, original: Option<OriginalSystemProxy>) -> Result<Self> {
        Self::with_observation(endpoint, original, None)
    }

    fn with_observation(
        endpoint: &str,
        original: Option<OriginalSystemProxy>,
        applied: Option<ObservedSystemProxy>,
    ) -> Result<Self> {
        if !valid_endpoint(endpoint) {
            bail!("系统代理归属记录的目标地址无效");
        }
        if let Some(original) = &original {
            validate_original(original)?;
        }
        if let Some(applied) = &applied {
            validate_observed(applied)?;
        }
        Ok(Self {
            version: OWNERSHIP_VERSION,
            endpoint: endpoint.to_string(),
            original,
            applied,
        })
    }
}

fn validate_windows_snapshot_strings(
    proxy_server: Option<&str>,
    proxy_override: Option<&str>,
    message: &str,
) -> Result<()> {
    for (value, max_bytes) in [
        (proxy_server, WINDOWS_PROXY_SERVER_MAX_BYTES),
        (proxy_override, WINDOWS_PROXY_OVERRIDE_MAX_BYTES),
    ] {
        if let Some(value) = value
            && (value.len() > max_bytes || value.chars().any(|character| character.is_control()))
        {
            bail!("{message}");
        }
    }
    Ok(())
}

fn validate_original(original: &OriginalSystemProxy) -> Result<()> {
    validate_windows_snapshot_strings(
        original.proxy_server.as_deref(),
        original.proxy_override.as_deref(),
        "系统代理原配置快照中的字符串无效",
    )?;
    if let Some(gnome) = &original.gnome {
        if !matches!(gnome.mode.as_str(), "none" | "manual" | "auto") {
            bail!("系统代理原配置快照中的 GNOME 模式无效");
        }
        for value in [&gnome.http_host, &gnome.https_host]
            .into_iter()
            .chain(gnome.ignore_hosts.iter())
        {
            if value.len() > 4096 || value.chars().any(|character| character.is_control()) {
                bail!("系统代理原配置快照中的 GNOME 字符串无效");
            }
        }
        if gnome.ignore_hosts.len() > 512 {
            bail!("系统代理原配置快照中的 GNOME 绕过列表过长");
        }
    }
    if let Some(macos) = &original.macos {
        validate_macos_original(macos)?;
    }
    let windows_fields_present = original.proxy_enable.is_some()
        || original.proxy_server.is_some()
        || original.proxy_override.is_some();
    let platform_snapshots = usize::from(windows_fields_present)
        + usize::from(original.gnome.is_some())
        + usize::from(original.macos.is_some());
    if platform_snapshots > 1 {
        bail!("系统代理原配置快照不能同时包含多个平台字段");
    }
    Ok(())
}

fn validate_observed(observed: &ObservedSystemProxy) -> Result<()> {
    match observed {
        ObservedSystemProxy::Windows(windows) => {
            validate_windows_snapshot_strings(
                windows.proxy_server.as_deref(),
                windows.proxy_override.as_deref(),
                "系统代理应用后观察快照中的字符串无效",
            )?;
        }
        ObservedSystemProxy::Gnome(gnome) => {
            validate_original(&OriginalSystemProxy {
                gnome: Some(gnome.clone()),
                ..Default::default()
            })
            .context("系统代理应用后观察快照中的 GNOME 字段无效")?;
        }
        ObservedSystemProxy::Macos(macos) => {
            validate_macos_original(macos).context("系统代理应用后观察快照中的 macOS 字段无效")?;
        }
    }
    Ok(())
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

/// Read a private system-proxy state file without letting an oversized or
/// non-regular path consume arbitrary memory before JSON validation.
fn read_bounded_state(path: &Path, label: &str) -> Result<Option<String>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("无法读取{label} {}", path.display()));
        }
    };
    let metadata = file
        .metadata()
        .with_context(|| format!("无法读取{label}信息 {}", path.display()))?;
    if !metadata.is_file() {
        bail!("{label}不是普通文件: {}", path.display());
    }
    if metadata.len() > MAX_SYSTEM_PROXY_STATE_BYTES as u64 {
        bail!("{label}超过 1 MiB 上限: {}", path.display());
    }
    let mut bytes = Vec::new();
    file.take(MAX_SYSTEM_PROXY_STATE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("无法读取{label} {}", path.display()))?;
    if bytes.len() > MAX_SYSTEM_PROXY_STATE_BYTES {
        bail!("{label}超过 1 MiB 上限: {}", path.display());
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| anyhow::anyhow!("{label}不是有效的 UTF-8 文本: {}", path.display()))?;
    Ok(Some(text))
}

/// Read the marker. A missing file means no ownership was recorded; malformed
/// or unsupported markers are errors and are never silently overwritten here.
pub fn load_ownership(home: &Path) -> Result<Option<SystemProxyOwnership>> {
    let path = ownership_path(home);
    let Some(text) = read_bounded_state(&path, "系统代理归属记录")? else {
        return Ok(None);
    };
    let record: SystemProxyOwnership = serde_json::from_str(&text)
        .with_context(|| format!("系统代理归属记录格式无效 {}", path.display()))?;
    if record.version != OWNERSHIP_VERSION
        && record.version != LEGACY_V2_OWNERSHIP_VERSION
        && record.version != LEGACY_OWNERSHIP_VERSION
    {
        bail!(
            "系统代理归属记录版本 {} 不受支持（当前支持 {} 或旧版 {} / {}）",
            record.version,
            OWNERSHIP_VERSION,
            LEGACY_V2_OWNERSHIP_VERSION,
            LEGACY_OWNERSHIP_VERSION
        );
    }
    if !valid_endpoint(&record.endpoint) {
        bail!("系统代理归属记录的目标地址无效");
    }
    if let Some(original) = &record.original {
        validate_original(original)?;
    }
    if let Some(applied) = &record.applied {
        if record.version != OWNERSHIP_VERSION {
            bail!("旧版系统代理归属记录不能包含应用后字段快照");
        }
        validate_observed(applied)?;
    }
    Ok(Some(record))
}

fn save_record(home: &Path, record: &SystemProxyOwnership) -> Result<()> {
    let path = ownership_path(home);
    let bytes = serde_json::to_vec_pretty(record).context("无法序列化系统代理归属记录")?;
    // The old marker must survive every failed write: deleting it first would
    // turn an ordinary replace failure into a lost crash-recovery record.
    crate::state_file::write_private_atomic(&path, &bytes).context("无法提交系统代理归属记录")
}

/// Persistent progress for rolling a partially applied system-proxy change
/// back to the original snapshot. It is written before a rollback is attempted
/// and removed only after every managed field matches the original values.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SystemProxyCompensation {
    pub version: u32,
    pub endpoint: String,
    pub original: OriginalSystemProxy,
    pub applied: ObservedSystemProxy,
    /// Managed field labels currently verified equal to the original snapshot.
    #[serde(default)]
    pub restored_fields: Vec<String>,
    /// Stable category that started compensation (`enable_failed`,
    /// `restore_cancelled`, or `restore_failed`).
    pub reason: String,
}

pub fn compensation_path(home: &Path) -> PathBuf {
    home.join(OWNERSHIP_DIR).join(COMPENSATION_FILE)
}

fn load_compensation(home: &Path) -> Result<Option<SystemProxyCompensation>> {
    let path = compensation_path(home);
    let Some(text) = read_bounded_state(&path, "系统代理补偿记录")? else {
        return Ok(None);
    };
    let record: SystemProxyCompensation = serde_json::from_str(&text)
        .with_context(|| format!("系统代理补偿记录格式无效 {}", path.display()))?;
    if record.version != COMPENSATION_VERSION {
        bail!(
            "系统代理补偿记录版本 {} 不受支持（当前支持 {}）",
            record.version,
            COMPENSATION_VERSION
        );
    }
    if !valid_endpoint(&record.endpoint) {
        bail!("系统代理补偿记录的目标地址无效");
    }
    validate_original(&record.original)?;
    validate_observed(&record.applied)?;
    let original_observation = original_observation(&record.original);
    if std::mem::discriminant(&original_observation) != std::mem::discriminant(&record.applied) {
        bail!("系统代理补偿记录的原配置与应用后快照平台不一致");
    }
    if record.reason.is_empty()
        || record.reason.len() > COMPENSATION_REASON_MAX_BYTES
        || record.reason.chars().any(char::is_control)
    {
        bail!("系统代理补偿记录的原因类别无效");
    }
    if record.restored_fields.len() > 128 {
        bail!("系统代理补偿记录的进度字段过多");
    }
    for field in &record.restored_fields {
        if field.is_empty()
            || field.len() > COMPENSATION_FIELD_LABEL_MAX_BYTES
            || field.chars().any(char::is_control)
        {
            bail!("系统代理补偿记录的进度字段无效");
        }
    }
    Ok(Some(record))
}

fn save_compensation(home: &Path, record: &SystemProxyCompensation) -> Result<()> {
    let path = compensation_path(home);
    let bytes = serde_json::to_vec_pretty(record).context("无法序列化系统代理补偿记录")?;
    crate::state_file::write_private_atomic(&path, &bytes).context("无法提交系统代理补偿记录")
}

pub fn clear_compensation(home: &Path) -> Result<()> {
    let path = compensation_path(home);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("无法删除系统代理补偿记录 {}", path.display()))
        }
    }
}

/// Convert the persisted original snapshot into the same observation shape as
/// `status().observed` so every managed field can be compared individually.
fn original_observation(original: &OriginalSystemProxy) -> ObservedSystemProxy {
    if let Some(gnome) = &original.gnome {
        return ObservedSystemProxy::Gnome(gnome.clone());
    }
    if let Some(macos) = &original.macos {
        return ObservedSystemProxy::Macos(macos.clone());
    }
    ObservedSystemProxy::Windows(WindowsObservedProxy {
        proxy_enable: original.proxy_enable,
        proxy_server: original.proxy_server.clone(),
        proxy_override: original.proxy_override.clone(),
    })
}

fn observed_fields(observed: &ObservedSystemProxy) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    match observed {
        ObservedSystemProxy::Windows(windows) => {
            fields.insert(
                "windows.proxy_enable".into(),
                format!("{:?}", windows.proxy_enable),
            );
            fields.insert(
                "windows.proxy_server".into(),
                format!("{:?}", windows.proxy_server),
            );
            fields.insert(
                "windows.proxy_override".into(),
                format!("{:?}", windows.proxy_override),
            );
        }
        ObservedSystemProxy::Gnome(gnome) => {
            fields.insert("gnome.mode".into(), gnome.mode.clone());
            fields.insert("gnome.http_host".into(), gnome.http_host.clone());
            fields.insert("gnome.http_port".into(), gnome.http_port.to_string());
            fields.insert("gnome.https_host".into(), gnome.https_host.clone());
            fields.insert("gnome.https_port".into(), gnome.https_port.to_string());
            fields.insert(
                "gnome.ignore_hosts".into(),
                format!("{:?}", gnome.ignore_hosts),
            );
        }
        ObservedSystemProxy::Macos(macos) => {
            for service in &macos.services {
                let prefix = format!("macos.{}.", service.service);
                fields.insert(format!("{prefix}web"), format!("{:?}", service.web));
                fields.insert(format!("{prefix}secure"), format!("{:?}", service.secure));
                fields.insert(
                    format!("{prefix}bypass"),
                    format!("{:?}", service.bypass_domains),
                );
            }
        }
    }
    fields
}

struct CompensationProgress {
    restored: Vec<String>,
    pending: Vec<String>,
    conflicts: Vec<String>,
}

fn compensation_progress(
    observed: &ObservedSystemProxy,
    original: &ObservedSystemProxy,
    applied: &ObservedSystemProxy,
) -> CompensationProgress {
    let observed = observed_fields(observed);
    let original = observed_fields(original);
    let applied = observed_fields(applied);
    let keys: BTreeSet<&String> = original.keys().chain(applied.keys()).collect();
    let mut progress = CompensationProgress {
        restored: Vec::new(),
        pending: Vec::new(),
        conflicts: Vec::new(),
    };
    for key in keys {
        let current = observed.get(key);
        if current == original.get(key) {
            progress.restored.push(key.clone());
        } else if current == applied.get(key) {
            progress.pending.push(key.clone());
        } else {
            progress.conflicts.push(key.clone());
        }
    }
    progress
}

/// Finish a persisted system-proxy rollback left by an earlier failure.
///
/// Returns `Ok(true)` when a pending compensation record was completed (and
/// the ownership marker cleared), `Ok(false)` when no record existed. Fields
/// changed externally are never overwritten: the record is kept and an error
/// names the conflicting field labels. A restore that still leaves fields
/// pending keeps the progress record so a later retry only has to finish the
/// remaining fields.
pub fn recover_compensation(home: &Path) -> Result<bool> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let _budget = super::portable::begin_operation_budget();
    recover_compensation_with(home, super::platform::restore_original, status)
}

fn recover_compensation_with(
    home: &Path,
    restore_fn: impl FnOnce(&OriginalSystemProxy) -> Result<()>,
    status_fn: impl Fn() -> Result<SystemProxyStatus>,
) -> Result<bool> {
    let Some(mut record) = load_compensation(home)? else {
        return Ok(false);
    };
    let original_observation = original_observation(&record.original);
    let current =
        status_fn().context("无法读取系统代理状态，未覆盖或恢复原配置；补偿记录已保留")?;
    let Some(observed) = current.observed else {
        bail!("无法读取系统代理的完整受管字段，未覆盖或恢复原配置；补偿记录已保留");
    };
    let progress = compensation_progress(&observed, &original_observation, &record.applied);
    if !progress.conflicts.is_empty() {
        record.restored_fields = progress.restored;
        let _ = save_compensation(home, &record);
        bail!(
            "系统代理已被外部修改，未覆盖；补偿记录已保留，冲突字段：{}",
            progress.conflicts.join("、")
        );
    }
    if progress.pending.is_empty() {
        clear_compensation(home).context("系统代理原配置已确认，但清理补偿记录失败")?;
        clear_ownership(home).context("系统代理原配置已确认，但清理归属记录失败")?;
        return Ok(true);
    }
    let restore_result = restore_fn(&record.original);
    let after = match status_fn() {
        Ok(after) => after,
        Err(status_error) => {
            return match restore_result {
                Ok(()) => Err(status_error).context("恢复后无法读取系统代理状态；补偿记录已保留"),
                Err(error) => Err(error).context(format!(
                    "恢复系统代理原配置失败，且恢复后无法读取系统代理状态；补偿记录已保留：{status_error:#}"
                )),
            };
        }
    };
    let Some(after_observed) = after.observed else {
        return match restore_result {
            Ok(()) => bail!("恢复后无法读取系统代理的完整受管字段；补偿记录已保留"),
            Err(error) => Err(error)
                .context("恢复系统代理原配置失败，且恢复后无法读取完整受管字段；补偿记录已保留"),
        };
    };
    let progress = compensation_progress(&after_observed, &original_observation, &record.applied);
    record.restored_fields = progress.restored;
    if !progress.conflicts.is_empty() {
        save_compensation(home, &record).context("无法保存系统代理补偿进度")?;
        bail!(
            "恢复后系统代理字段被外部修改，已保留补偿记录，冲突字段：{}",
            progress.conflicts.join("、")
        );
    }
    if progress.pending.is_empty() {
        clear_compensation(home).context("系统代理已恢复，但清理补偿记录失败")?;
        clear_ownership(home).context("系统代理已恢复，但清理归属记录失败")?;
        return Ok(true);
    }
    save_compensation(home, &record).context("无法保存系统代理补偿进度")?;
    match restore_result {
        Ok(()) => bail!(
            "系统代理恢复仍不完整，已保留补偿记录，待恢复字段：{}",
            progress.pending.join("、")
        ),
        Err(error) => Err(error).context(format!(
            "恢复系统代理原配置失败；已保留补偿记录，待恢复字段：{}",
            progress.pending.join("、")
        )),
    }
}

/// Whether the live system state is still the exact value this application
/// wrote. A marker pointing elsewhere is not proof of ownership and must not
/// cause automatic disabling of a user's later proxy change.
pub fn ownership_matches(status: &SystemProxyStatus, record: &SystemProxyOwnership) -> bool {
    if !status.enabled
        || !status.supported
        || status.server.as_deref() != Some(record.endpoint.as_str())
    {
        return false;
    }
    match (&record.applied, &status.observed) {
        (Some(applied), Some(observed)) => applied == observed,
        _ => true,
    }
}

/// Only return a marker when the current system state still points to the
/// recorded endpoint. `Ok(None)` covers no marker and stale/non-matching
/// markers; corrupt records surface as `Err` for an actionable UI warning.
pub fn recoverable_ownership(home: &Path) -> Result<Option<SystemProxyOwnership>> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let _budget = super::portable::begin_operation_budget();
    recoverable_ownership_with(home, status)
}

fn recoverable_ownership_with(
    home: &Path,
    status_fn: impl FnOnce() -> Result<SystemProxyStatus>,
) -> Result<Option<SystemProxyOwnership>> {
    let Some(record) = load_ownership(home)? else {
        return Ok(None);
    };
    let current = status_fn().context("无法读取当前系统代理状态，不能判断归属记录是否仍有效")?;
    Ok(ownership_matches(&current, &record).then_some(record))
}

/// Record ownership before applying the system proxy. If enabling fails, the
/// marker is removed only when the live state no longer matches our endpoint;
/// a partially written exact endpoint stays recoverable.
pub fn enable_owned(
    home: &Path,
    address: &str,
    bypass: &[String],
    protocols: SystemProxyProtocols,
) -> Result<()> {
    super::ensure_operation_not_cancelled()?;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let _budget = super::portable::begin_operation_budget();
    recover_compensation(home).context("处理未完成的系统代理补偿记录失败，未修改系统代理")?;
    let existing = load_ownership(home).context("无法读取已有系统代理归属记录")?;
    let current = status().context("无法读取当前系统代理状态，未修改系统代理")?;
    let original = original_for_enable(existing, &current, || {
        super::platform::capture_original().context("无法读取系统代理原配置，未修改系统代理")
    })?;
    let applied = expected_applied_observation_with_protocols(
        address,
        bypass,
        protocols,
        original.as_ref(),
    )
    .context("无法计算系统代理应用后的受管字段，未修改系统代理")?;
    enable_with_applied_backend(
        home,
        address,
        bypass,
        original,
        applied,
        |address, bypass| enable(address, bypass, protocols),
        super::platform::restore_original,
        status,
    )
}

fn original_for_enable(
    existing: Option<SystemProxyOwnership>,
    current: &SystemProxyStatus,
    capture: impl FnOnce() -> Result<Option<OriginalSystemProxy>>,
) -> Result<Option<OriginalSystemProxy>> {
    match existing {
        Some(record) if ownership_matches(current, &record) => Ok(record.original),
        _ => capture(),
    }
}

#[cfg(test)]
fn expected_applied_observation(
    address: &str,
    bypass: &[String],
    original: Option<&OriginalSystemProxy>,
) -> Result<Option<ObservedSystemProxy>> {
    expected_applied_observation_with_protocols(
        address,
        bypass,
        SystemProxyProtocols::HttpAndHttps,
        original,
    )
}

fn expected_applied_observation_with_protocols(
    address: &str,
    bypass: &[String],
    protocols: SystemProxyProtocols,
    original: Option<&OriginalSystemProxy>,
) -> Result<Option<ObservedSystemProxy>> {
    let Some(original) = original else {
        return Ok(None);
    };
    if let Some(gnome) = &original.gnome {
        let (host, port) = proxy_host_port(address)?;
        let bypass = validate_bypass(bypass)?;
        let ignore_hosts = if bypass.is_empty() {
            gnome.ignore_hosts.clone()
        } else {
            bypass
        };
        let (http_host, http_port) = if protocols.includes_http() {
            (host.clone(), port)
        } else {
            (String::new(), 0)
        };
        return Ok(Some(ObservedSystemProxy::Gnome(GnomeOriginalProxy {
            mode: "manual".into(),
            http_host,
            http_port,
            https_host: host,
            https_port: port,
            ignore_hosts,
        })));
    }
    if let Some(macos) = &original.macos {
        validate_macos_original(macos)?;
        let (host, port) = proxy_host_port(address)?;
        let bypass = validate_bypass(bypass)?;
        let mut services = Vec::with_capacity(macos.services.len());
        for service in &macos.services {
            let bypass_domains = if bypass.is_empty() {
                service.bypass_domains.clone()
            } else {
                bypass.clone()
            };
            let web = if protocols.includes_http() {
                MacOsProxyEndpoint {
                    enabled: true,
                    server: Some(host.clone()),
                    port: Some(port),
                }
            } else {
                let mut web = service.web.clone();
                web.enabled = false;
                web
            };
            services.push(MacOsServiceProxy {
                service: service.service.clone(),
                web,
                secure: MacOsProxyEndpoint {
                    enabled: true,
                    server: Some(host.clone()),
                    port: Some(port),
                },
                bypass_domains,
            });
        }
        let applied = MacOsOriginalProxy { services };
        validate_macos_original(&applied)?;
        return Ok(Some(ObservedSystemProxy::Macos(applied)));
    }
    let bypass = validate_bypass(bypass)?;
    let proxy_server = match protocols {
        SystemProxyProtocols::HttpAndHttps => address.to_string(),
        SystemProxyProtocols::HttpsOnly => format!("https={address}"),
    };
    Ok(Some(ObservedSystemProxy::Windows(WindowsObservedProxy {
        proxy_enable: Some(1),
        proxy_server: Some(proxy_server),
        proxy_override: (!bypass.is_empty()).then(|| bypass.join(";")),
    })))
}

#[cfg(test)]
fn enable_with_backend(
    home: &Path,
    address: &str,
    bypass: &[String],
    enable_fn: impl FnOnce(&str, &[String]) -> Result<()>,
    status_fn: impl Fn() -> Result<SystemProxyStatus>,
) -> Result<()> {
    enable_with_snapshot_backend(
        home,
        address,
        bypass,
        None,
        enable_fn,
        |_| Ok(()),
        status_fn,
    )
}

#[cfg(test)]
fn enable_with_snapshot_backend(
    home: &Path,
    address: &str,
    bypass: &[String],
    original: Option<OriginalSystemProxy>,
    enable_fn: impl FnOnce(&str, &[String]) -> Result<()>,
    restore_fn: impl FnOnce(&OriginalSystemProxy) -> Result<()>,
    status_fn: impl Fn() -> Result<SystemProxyStatus>,
) -> Result<()> {
    enable_with_applied_backend(
        home, address, bypass, original, None, enable_fn, restore_fn, status_fn,
    )
}

#[allow(clippy::too_many_arguments)]
fn enable_with_applied_backend(
    home: &Path,
    address: &str,
    bypass: &[String],
    original: Option<OriginalSystemProxy>,
    applied: Option<ObservedSystemProxy>,
    enable_fn: impl FnOnce(&str, &[String]) -> Result<()>,
    restore_fn: impl FnOnce(&OriginalSystemProxy) -> Result<()>,
    status_fn: impl Fn() -> Result<SystemProxyStatus>,
) -> Result<()> {
    let record = SystemProxyOwnership::with_observation(address, original, applied)?;
    // Don't replace a previous marker or start rollback if cancelled during capture.
    super::ensure_operation_not_cancelled()?;
    save_record(home, &record).context("无法写入系统代理归属记录，未修改系统代理")?;
    match enable_fn(address, bypass) {
        Ok(()) => Ok(()),
        Err(error) => {
            // A cancelled enable must still be allowed to compensate what it
            // already wrote; cancellation applies to forward progress only.
            let _suppress_cancel = super::suppress_operation_cancel();
            if let Some(original) = &record.original {
                return match compensate_after_enable_failure(
                    home, &record, original, restore_fn, status_fn,
                ) {
                    Ok(()) => {
                        let _ = clear_ownership(home);
                        Err(error).context("设置系统代理失败；已恢复原配置")
                    }
                    // A failed rollback needs attention even if cancellation
                    // triggered it. Keep the rollback error as the typed cause.
                    Err(compensation_error) => Err(compensation_error)
                        .context(format!("设置系统代理失败（{error:#}），且恢复原配置未完成")),
                };
            }
            let current = match status_fn() {
                Ok(current) => current,
                Err(status_error) => {
                    return Err(error).context(format!(
                        "设置系统代理失败，且无法确认当前系统代理状态，已保留归属记录：{status_error:#}"
                    ));
                }
            };
            if !ownership_matches(&current, &record) {
                let _ = clear_ownership(home);
            }
            Err(error).context("设置系统代理失败")
        }
    }
}

/// Roll back a failed enable. Records with an `applied` observation get a
/// persistent compensation journal so a partial rollback can be retried field
/// by field (and after a crash) without overwriting external changes.
fn compensate_after_enable_failure(
    home: &Path,
    record: &SystemProxyOwnership,
    original: &OriginalSystemProxy,
    restore_fn: impl FnOnce(&OriginalSystemProxy) -> Result<()>,
    status_fn: impl Fn() -> Result<SystemProxyStatus>,
) -> Result<()> {
    let Some(applied) = &record.applied else {
        // Legacy records have no applied observation to compare fields against.
        return restore_fn(original);
    };
    let compensation = SystemProxyCompensation {
        version: COMPENSATION_VERSION,
        endpoint: record.endpoint.clone(),
        original: original.clone(),
        applied: applied.clone(),
        restored_fields: Vec::new(),
        reason: "enable_failed".into(),
    };
    match save_compensation(home, &compensation) {
        Ok(()) => recover_compensation_with(home, restore_fn, status_fn).map(|_| ()),
        Err(save_error) => {
            restore_fn(original).with_context(|| {
                format!("无法写入系统代理补偿记录（{save_error:#}），且恢复原配置失败")
            })?;
            Ok(())
        }
    }
}

/// Disable the proxy and only then remove the marker. A failed disable keeps
/// the marker so startup/retry can still find the leftover setting.
pub fn disable_owned(home: &Path) -> Result<()> {
    super::ensure_operation_not_cancelled()?;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let _budget = super::portable::begin_operation_budget();
    if recover_compensation(home).context("处理未完成的系统代理补偿记录失败")? {
        return Ok(());
    }
    disable_with_backend(home, disable, super::platform::restore_original, status)
}

fn disable_with_backend(
    home: &Path,
    disable_fn: impl FnOnce() -> Result<()>,
    restore_fn: impl FnOnce(&OriginalSystemProxy) -> Result<()>,
    status_fn: impl FnOnce() -> Result<SystemProxyStatus>,
) -> Result<()> {
    super::ensure_operation_not_cancelled()?;
    let Some(record) = load_ownership(home)? else {
        disable_fn().context("关闭系统代理失败")?;
        return clear_ownership(home).context("系统代理已关闭，但清理归属记录失败");
    };
    if let Some(original) = &record.original {
        let current =
            status_fn().context("无法读取系统代理状态，未覆盖或恢复原配置；归属记录已保留")?;
        if !ownership_matches(&current, &record) {
            bail!(
                "系统代理已被外部修改，当前不再指向本应用记录的 {}；未覆盖或恢复原配置，请手动检查系统代理设置",
                record.endpoint
            );
        }
        super::ensure_operation_not_cancelled()?;
        // Persist the per-field rollback journal before touching the live
        // settings. A crash or ordinary command error after the first restored
        // field then still leaves enough information for startup recovery.
        let journal = match (&record.applied, &current.observed) {
            (Some(applied), Some(_)) => Some(SystemProxyCompensation {
                version: COMPENSATION_VERSION,
                endpoint: record.endpoint.clone(),
                original: original.clone(),
                applied: applied.clone(),
                restored_fields: Vec::new(),
                reason: "restore_failed".into(),
            }),
            _ => None,
        };
        let journal_save_error = match &journal {
            Some(pending) => save_compensation(home, pending).err(),
            None => None,
        };
        let journal_saved = journal.is_some() && journal_save_error.is_none();
        match restore_fn(original) {
            Ok(()) => {
                if journal_saved {
                    clear_compensation(home).context(
                        "已恢复系统代理原配置，但清理补偿记录失败；归属记录已保留，请手动检查系统代理设置",
                    )?;
                }
                clear_ownership(home).context("已恢复系统代理原配置，但清理归属记录失败")
            }
            Err(error) => {
                let cancelled = error.is::<super::OperationCancelled>();
                if journal_saved {
                    if cancelled {
                        let Some(mut pending) = journal else {
                            return Err(error).context(
                                "恢复已取消，但补偿记录缺失；归属记录已保留，请手动检查系统代理设置",
                            );
                        };
                        pending.reason = "restore_cancelled".into();
                        if let Err(update_error) = save_compensation(home, &pending) {
                            return Err(error).context(format!(
                                "恢复已取消，且无法更新补偿记录（{update_error:#}）；归属记录已保留，请手动检查系统代理设置"
                            ));
                        }
                    }
                    return Err(error).context(if cancelled {
                        "恢复已取消，已保留补偿记录，重试时将逐字段核对"
                    } else {
                        "恢复系统代理原配置失败，已保留补偿记录，重试时将逐字段核对"
                    });
                }
                if let Some(save_error) = journal_save_error {
                    return Err(error).context(format!(
                        "恢复系统代理原配置失败，且无法保存补偿记录（{save_error:#}）；归属记录已保留，请手动检查系统代理设置"
                    ));
                }
                Err(error).context("恢复系统代理原配置失败")
            }
        }
    } else {
        disable_fn().context("关闭系统代理失败")?;
        clear_ownership(home).context("系统代理已关闭，但清理归属记录失败")
    }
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
    use crate::system_proxy::{
        OperationCancelled, SystemProxyOperationControl, begin_operation_control,
        ensure_operation_not_cancelled, windows_restore_fields,
    };
    use std::cell::{Cell, RefCell};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEMP_HOME_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn temp_home() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = TEMP_HOME_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "ds-system-proxy-{}-{nonce}-{sequence}",
            std::process::id()
        ))
    }

    #[test]
    fn ownership_record_round_trips_and_clears_idempotently() {
        let home = temp_home();
        assert_eq!(load_ownership(&home).unwrap(), None);
        save_record(
            &home,
            &SystemProxyOwnership::current("127.0.0.1:31181").unwrap(),
        )
        .unwrap();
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
        fs::write(&path, br#"{"version":99,"endpoint":"127.0.0.1:31181"}"#).unwrap();
        assert!(load_ownership(&home).is_err());
        assert!(path.exists());
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn oversized_or_non_utf8_ownership_and_compensation_records_are_rejected() {
        let home = temp_home();
        let directory = ownership_path(&home).parent().unwrap().to_path_buf();
        fs::create_dir_all(&directory).unwrap();
        let ownership = ownership_path(&home);
        fs::write(&ownership, vec![b' '; MAX_SYSTEM_PROXY_STATE_BYTES + 1]).unwrap();
        let error = format!("{:#}", load_ownership(&home).unwrap_err());
        assert!(error.contains("1 MiB"), "{error}");
        assert!(ownership.exists());

        let compensation = compensation_path(&home);
        fs::write(&compensation, vec![b' '; MAX_SYSTEM_PROXY_STATE_BYTES + 1]).unwrap();
        let error = format!("{:#}", load_compensation(&home).unwrap_err());
        assert!(error.contains("1 MiB"), "{error}");
        assert!(compensation.exists());

        fs::write(&ownership, [0xff, 0xfe]).unwrap();
        let error = format!("{:#}", load_ownership(&home).unwrap_err());
        assert!(error.contains("UTF-8"), "{error}");

        fs::remove_file(&ownership).unwrap();
        fs::create_dir(&ownership).unwrap();
        assert!(load_ownership(&home).is_err());
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn only_an_exact_enabled_endpoint_is_recoverable_ownership() {
        let record = SystemProxyOwnership::current("127.0.0.1:31181").unwrap();
        let matching = SystemProxyStatus {
            supported: true,
            enabled: true,
            server: Some("127.0.0.1:31181".into()),
            observed: None,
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
            || {
                Ok(SystemProxyStatus {
                    supported: true,
                    enabled: true,
                    server: Some("127.0.0.1:31181".into()),
                    observed: None,
                })
            },
        );
        assert!(partial.is_err());
        assert!(load_ownership(&home).unwrap().is_some());

        let no_write = enable_with_backend(
            &home,
            "127.0.0.1:31181",
            &[],
            |_, _| bail!("permission denied"),
            || {
                Ok(SystemProxyStatus {
                    supported: true,
                    enabled: false,
                    server: None,
                    observed: None,
                })
            },
        );
        assert!(no_write.is_err());
        assert_eq!(load_ownership(&home).unwrap(), None);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn failed_enable_keeps_marker_when_current_state_cannot_be_read() {
        let home = temp_home();
        let result = enable_with_backend(
            &home,
            "127.0.0.1:31181",
            &[],
            |_, _| bail!("write failed before endpoint activation"),
            || bail!("registry read denied"),
        );
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("无法确认当前系统代理状态"));
        assert!(error.contains("registry read denied"));
        assert!(load_ownership(&home).unwrap().is_some());
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn recovery_and_disable_never_treat_status_errors_as_disabled() {
        let home = temp_home();
        let original = OriginalSystemProxy {
            proxy_enable: Some(1),
            proxy_server: Some("10.0.0.1:8080".into()),
            ..Default::default()
        };
        save_record(
            &home,
            &SystemProxyOwnership::with_original("127.0.0.1:31181", Some(original)).unwrap(),
        )
        .unwrap();

        let error = format!(
            "{:#}",
            recoverable_ownership_with(&home, || bail!("snapshot read denied")).unwrap_err()
        );
        assert!(error.contains("无法读取当前系统代理状态"));
        assert!(error.contains("snapshot read denied"));
        assert!(load_ownership(&home).unwrap().is_some());

        let restored = Cell::new(false);
        let result = disable_with_backend(
            &home,
            || panic!("disable must not run when snapshot exists"),
            |_| {
                restored.set(true);
                Ok(())
            },
            || bail!("gsettings status denied"),
        );
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("无法读取系统代理状态"));
        assert!(error.contains("gsettings status denied"));
        assert!(!restored.get());
        assert!(load_ownership(&home).unwrap().is_some());
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn original_proxy_snapshot_round_trips_and_restores_on_disable() {
        let home = temp_home();
        let original = OriginalSystemProxy {
            proxy_enable: Some(1),
            proxy_server: Some("10.0.0.1:8080".into()),
            proxy_override: Some("localhost;*.local".into()),
            gnome: None,
            macos: None,
        };
        let restored = RefCell::new(None);
        enable_with_snapshot_backend(
            &home,
            "127.0.0.1:31181",
            &["localhost".into()],
            Some(original.clone()),
            |_, _| Ok(()),
            |_| Ok(()),
            || panic!("status must not run on success"),
        )
        .unwrap();
        let record = load_ownership(&home).unwrap().unwrap();
        assert_eq!(record.version, OWNERSHIP_VERSION);
        assert_eq!(record.original.as_ref(), Some(&original));

        disable_with_backend(
            &home,
            || panic!("disable must not run when snapshot exists"),
            |value| {
                *restored.borrow_mut() = Some(value.clone());
                Ok(())
            },
            || {
                Ok(SystemProxyStatus {
                    supported: true,
                    enabled: true,
                    server: Some("127.0.0.1:31181".into()),
                    observed: None,
                })
            },
        )
        .unwrap();
        assert_eq!(restored.borrow().as_ref(), Some(&original));
        assert_eq!(load_ownership(&home).unwrap(), None);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn gnome_original_snapshot_round_trips_and_is_forwarded_on_disable() {
        let home = temp_home();
        let gnome = crate::system_proxy::GnomeOriginalProxy {
            mode: "manual".into(),
            http_host: "proxy.corp".into(),
            http_port: 8080,
            https_host: "secure.corp".into(),
            https_port: 8443,
            ignore_hosts: vec!["localhost".into(), "*.local".into()],
        };
        let original = OriginalSystemProxy {
            gnome: Some(gnome.clone()),
            ..Default::default()
        };
        enable_with_snapshot_backend(
            &home,
            "127.0.0.1:31181",
            &[],
            Some(original.clone()),
            |_, _| Ok(()),
            |_| Ok(()),
            || panic!("status must not run on success"),
        )
        .unwrap();
        let serialized = fs::read_to_string(ownership_path(&home)).unwrap();
        assert!(serialized.contains("\"gnome\""));
        assert!(!serialized.contains("\"proxy_enable\""));
        let loaded = load_ownership(&home).unwrap().unwrap();
        assert_eq!(loaded.original.as_ref(), Some(&original));

        let restored = RefCell::new(None);
        disable_with_backend(
            &home,
            || panic!("disable must not run when GNOME snapshot exists"),
            |value| {
                restored.borrow_mut().replace(value.clone());
                Ok(())
            },
            || {
                Ok(SystemProxyStatus {
                    supported: true,
                    enabled: true,
                    server: Some("127.0.0.1:31181".into()),
                    observed: None,
                })
            },
        )
        .unwrap();
        assert_eq!(restored.borrow().as_ref(), Some(&original));
        assert_eq!(load_ownership(&home).unwrap(), None);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn macos_original_snapshot_round_trips_and_complete_fields_guard_restore() {
        let home = temp_home();
        let endpoint = "127.0.0.1:31181";
        let endpoint_state = |server: &str, port: u16| MacOsProxyEndpoint {
            enabled: true,
            server: Some(server.to_string()),
            port: Some(port),
        };
        let original = OriginalSystemProxy {
            macos: Some(MacOsOriginalProxy {
                services: vec![
                    MacOsServiceProxy {
                        service: "Wi-Fi".into(),
                        web: endpoint_state("proxy.corp", 8080),
                        secure: MacOsProxyEndpoint::default(),
                        bypass_domains: vec!["localhost".into()],
                    },
                    MacOsServiceProxy {
                        service: "USB LAN".into(),
                        web: MacOsProxyEndpoint::default(),
                        secure: endpoint_state("secure.corp", 8443),
                        bypass_domains: Vec::new(),
                    },
                ],
            }),
            ..Default::default()
        };
        let applied = expected_applied_observation(endpoint, &[], Some(&original))
            .unwrap()
            .unwrap();
        let ObservedSystemProxy::Macos(applied_snapshot) = &applied else {
            panic!("expected macOS complete applied snapshot");
        };
        assert!(applied_snapshot.services.iter().all(|service| {
            service.web == endpoint_state("127.0.0.1", 31181)
                && service.secure == endpoint_state("127.0.0.1", 31181)
        }));
        assert_eq!(applied_snapshot.services[0].bypass_domains, ["localhost"]);
        assert!(applied_snapshot.services[1].bypass_domains.is_empty());

        let replaced = expected_applied_observation(
            endpoint,
            &[" localhost ".into(), "".into(), "*.local".into()],
            Some(&original),
        )
        .unwrap()
        .unwrap();
        let ObservedSystemProxy::Macos(replaced_snapshot) = &replaced else {
            panic!("expected macOS bypass replacement snapshot");
        };
        assert!(
            replaced_snapshot
                .services
                .iter()
                .all(|service| service.bypass_domains == ["localhost", "*.local"])
        );

        enable_with_applied_backend(
            &home,
            endpoint,
            &[],
            Some(original.clone()),
            Some(applied.clone()),
            |_, _| Ok(()),
            |_| Ok(()),
            || panic!("status must not run on successful enable"),
        )
        .unwrap();
        let record = load_ownership(&home).unwrap().unwrap();
        assert_eq!(record.original.as_ref(), Some(&original));
        assert_eq!(record.applied, Some(applied.clone()));
        let matching = SystemProxyStatus {
            supported: true,
            enabled: true,
            server: Some(endpoint.into()),
            observed: Some(applied.clone()),
        };
        assert!(ownership_matches(&matching, &record));

        let ObservedSystemProxy::Macos(mut changed) = applied.clone() else {
            panic!("expected macOS snapshot");
        };
        changed.services[1].bypass_domains.push("*.external".into());
        let changed_bypass = SystemProxyStatus {
            observed: Some(ObservedSystemProxy::Macos(changed)),
            ..matching.clone()
        };
        assert!(!ownership_matches(&changed_bypass, &record));
        let ObservedSystemProxy::Macos(mut partial) = applied.clone() else {
            panic!("expected macOS snapshot");
        };
        partial.services[0].secure = MacOsProxyEndpoint::default();
        let partial_status = SystemProxyStatus {
            observed: Some(ObservedSystemProxy::Macos(partial)),
            ..matching.clone()
        };
        assert!(!ownership_matches(&partial_status, &record));

        let restored = RefCell::new(None);
        disable_with_backend(
            &home,
            || panic!("disable must not run when a macOS snapshot exists"),
            |value| {
                restored.borrow_mut().replace(value.clone());
                Ok(())
            },
            || Ok(matching.clone()),
        )
        .unwrap();
        assert_eq!(restored.borrow().as_ref(), Some(&original));
        assert_eq!(load_ownership(&home).unwrap(), None);

        let mut mixed = original.clone();
        mixed.gnome = Some(GnomeOriginalProxy {
            mode: "none".into(),
            ..Default::default()
        });
        assert!(SystemProxyOwnership::with_original(endpoint, Some(mixed)).is_err());
        let mut invalid = original;
        if let Some(macos) = invalid.macos.as_mut() {
            macos.services[0].bypass_domains = vec!["bad\nvalue".into()];
        }
        assert!(SystemProxyOwnership::with_original(endpoint, Some(invalid)).is_err());
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn gnome_original_snapshot_rejects_invalid_mode_and_oversized_list_on_load() {
        let home = temp_home();
        let invalid = OriginalSystemProxy {
            gnome: Some(crate::system_proxy::GnomeOriginalProxy {
                mode: "invalid".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(SystemProxyOwnership::with_original("127.0.0.1:31181", Some(invalid)).is_err());
        let oversized = OriginalSystemProxy {
            gnome: Some(crate::system_proxy::GnomeOriginalProxy {
                mode: "manual".into(),
                ignore_hosts: vec!["x".into(); 513],
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(SystemProxyOwnership::with_original("127.0.0.1:31181", Some(oversized)).is_err());
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn enable_failure_restores_original_and_clears_marker_only_when_restore_succeeds() {
        let home = temp_home();
        let original = OriginalSystemProxy {
            proxy_enable: Some(0),
            proxy_server: None,
            proxy_override: Some("localhost".into()),
            gnome: None,
            macos: None,
        };
        let restored = RefCell::new(None);
        let result = enable_with_snapshot_backend(
            &home,
            "127.0.0.1:31181",
            &[],
            Some(original.clone()),
            |_, _| bail!("write failed after setting endpoint"),
            |value| {
                *restored.borrow_mut() = Some(value.clone());
                Ok(())
            },
            || panic!("status must not run when snapshot restore handles failure"),
        );
        assert!(result.is_err());
        assert_eq!(restored.borrow().as_ref(), Some(&original));
        assert_eq!(load_ownership(&home).unwrap(), None);

        let result = enable_with_snapshot_backend(
            &home,
            "127.0.0.1:31181",
            &[],
            Some(original.clone()),
            |_, _| bail!("write failed"),
            |_| bail!("restore failed"),
            || panic!("status must not run when snapshot restore handles failure"),
        );
        assert!(result.is_err());
        let record = load_ownership(&home).unwrap().unwrap();
        assert_eq!(record.original.as_ref(), Some(&original));
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn disable_refuses_to_overwrite_an_externally_changed_proxy_and_keeps_snapshot() {
        let home = temp_home();
        let original = OriginalSystemProxy {
            proxy_enable: Some(1),
            proxy_server: Some("10.0.0.1:8080".into()),
            proxy_override: None,
            gnome: None,
            macos: None,
        };
        enable_with_snapshot_backend(
            &home,
            "127.0.0.1:31181",
            &[],
            Some(original.clone()),
            |_, _| Ok(()),
            |_| Ok(()),
            || panic!("status must not run on success"),
        )
        .unwrap();
        let called = Cell::new(false);
        let result = disable_with_backend(
            &home,
            || panic!("disable must not run"),
            |_| {
                called.set(true);
                Ok(())
            },
            || {
                Ok(SystemProxyStatus {
                    supported: true,
                    enabled: true,
                    server: Some("127.0.0.1:8080".into()),
                    observed: None,
                })
            },
        );
        assert!(result.is_err());
        assert!(!called.get());
        let record = load_ownership(&home).unwrap().unwrap();
        assert_eq!(record.original.as_ref(), Some(&original));
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn legacy_v1_marker_without_snapshot_still_uses_disable_fallback() {
        let home = temp_home();
        let path = ownership_path(&home);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, br#"{"version":1,"endpoint":"127.0.0.1:31181"}"#).unwrap();
        let record = load_ownership(&home).unwrap().unwrap();
        assert_eq!(record.version, LEGACY_OWNERSHIP_VERSION);
        assert_eq!(record.original, None);
        let disabled = Cell::new(false);
        let restored = Cell::new(false);
        disable_with_backend(
            &home,
            || {
                disabled.set(true);
                Ok(())
            },
            |_| {
                restored.set(true);
                Ok(())
            },
            || panic!("status must not run for legacy fallback"),
        )
        .unwrap();
        assert!(disabled.get());
        assert!(!restored.get());
        assert_eq!(load_ownership(&home).unwrap(), None);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn original_snapshot_rejects_control_characters_and_oversized_strings() {
        let invalid = OriginalSystemProxy {
            proxy_server: Some("bad\0value".into()),
            ..Default::default()
        };
        assert!(SystemProxyOwnership::with_original("127.0.0.1:31181", Some(invalid)).is_err());
        let invalid_override = OriginalSystemProxy {
            proxy_override: Some("bad\nvalue".into()),
            ..Default::default()
        };
        assert!(
            SystemProxyOwnership::with_original("127.0.0.1:31181", Some(invalid_override)).is_err()
        );
        let oversized_server = OriginalSystemProxy {
            proxy_server: Some("a".repeat(WINDOWS_PROXY_SERVER_MAX_BYTES + 1)),
            ..Default::default()
        };
        assert!(
            SystemProxyOwnership::with_original("127.0.0.1:31181", Some(oversized_server)).is_err()
        );
        let oversized_override = OriginalSystemProxy {
            proxy_override: Some("a".repeat(WINDOWS_PROXY_OVERRIDE_MAX_BYTES + 1)),
            ..Default::default()
        };
        assert!(
            SystemProxyOwnership::with_original("127.0.0.1:31181", Some(oversized_override))
                .is_err()
        );
        let large_override = OriginalSystemProxy {
            proxy_override: Some("a".repeat(8193)),
            ..Default::default()
        };
        assert!(
            SystemProxyOwnership::with_original("127.0.0.1:31181", Some(large_override)).is_ok()
        );
    }

    #[test]
    fn legacy_dev_sidecar_sized_proxy_override_snapshot_round_trips() {
        let home = temp_home();
        // 1385 entries joined with ';' mirrors the ~19 KiB override left by
        // older dev-sidecar versions (above the previous 8 KiB bound).
        let legacy_override = ["*.example.com"; 1385].join(";");
        assert!(legacy_override.len() > WINDOWS_PROXY_SERVER_MAX_BYTES);
        let original = OriginalSystemProxy {
            proxy_enable: Some(0),
            proxy_server: Some("127.0.0.1:31181".into()),
            proxy_override: Some(legacy_override),
            ..Default::default()
        };
        let applied = expected_applied_observation("127.0.0.1:31181", &[], Some(&original))
            .unwrap()
            .unwrap();
        enable_with_applied_backend(
            &home,
            "127.0.0.1:31181",
            &[],
            Some(original.clone()),
            Some(applied),
            |_, _| Ok(()),
            |_| Ok(()),
            || panic!("status must not run on successful enable"),
        )
        .unwrap();
        let record = load_ownership(&home).unwrap().unwrap();
        assert_eq!(record.original.as_ref(), Some(&original));
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn applied_windows_override_accepts_the_largest_configured_bypass_list() {
        let bypass: Vec<String> = (0..128).map(|_| "a".repeat(1024)).collect();
        let original = OriginalSystemProxy::default();
        let applied = expected_applied_observation("127.0.0.1:31181", &bypass, Some(&original))
            .unwrap()
            .unwrap();
        let ObservedSystemProxy::Windows(windows) = &applied else {
            panic!("expected Windows applied snapshot");
        };
        assert!(windows.proxy_override.as_deref().unwrap().len() > WINDOWS_PROXY_SERVER_MAX_BYTES);
        SystemProxyOwnership::with_observation("127.0.0.1:31181", Some(original), Some(applied))
            .unwrap();
    }

    #[test]
    fn existing_matching_ownership_keeps_its_snapshot_without_recapturing_our_endpoint() {
        let original = OriginalSystemProxy {
            proxy_enable: Some(0),
            proxy_server: Some("10.0.0.1:8080".into()),
            proxy_override: None,
            gnome: None,
            macos: None,
        };
        let existing =
            SystemProxyOwnership::with_original("127.0.0.1:31181", Some(original.clone())).unwrap();
        let matching = SystemProxyStatus {
            supported: true,
            enabled: true,
            server: Some("127.0.0.1:31181".into()),
            observed: None,
        };
        let kept = original_for_enable(Some(existing.clone()), &matching, || {
            panic!("must not recapture while the recorded endpoint is still active")
        })
        .unwrap();
        assert_eq!(kept, Some(original.clone()));

        let changed = SystemProxyStatus {
            server: Some("127.0.0.1:8080".into()),
            ..matching.clone()
        };
        let recaptured =
            original_for_enable(Some(existing), &changed, || Ok(Some(original.clone()))).unwrap();
        assert_eq!(recaptured, Some(original));
    }

    fn windows_observed(
        proxy_enable: Option<u32>,
        proxy_server: &str,
        proxy_override: Option<&str>,
    ) -> ObservedSystemProxy {
        ObservedSystemProxy::Windows(WindowsObservedProxy {
            proxy_enable,
            proxy_server: Some(proxy_server.into()),
            proxy_override: proxy_override.map(str::to_string),
        })
    }

    fn gnome_observed(https_port: u16, ignore_hosts: &[&str]) -> ObservedSystemProxy {
        ObservedSystemProxy::Gnome(GnomeOriginalProxy {
            mode: "manual".into(),
            http_host: "127.0.0.1".into(),
            http_port: 31181,
            https_host: "127.0.0.1".into(),
            https_port,
            ignore_hosts: ignore_hosts
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
        })
    }

    fn enabled_status_with(observed: ObservedSystemProxy) -> SystemProxyStatus {
        SystemProxyStatus {
            supported: true,
            enabled: true,
            server: Some("127.0.0.1:31181".into()),
            observed: Some(observed),
        }
    }

    #[test]
    fn complete_fields_detect_external_changes_with_legacy_endpoint_fallback() {
        let endpoint = "127.0.0.1:31181";
        let windows = windows_observed(Some(1), endpoint, Some("localhost;127.*"));
        let record =
            SystemProxyOwnership::with_observation(endpoint, None, Some(windows.clone())).unwrap();
        assert!(ownership_matches(&enabled_status_with(windows), &record));

        for changed in [
            windows_observed(Some(1), endpoint, None),
            windows_observed(Some(1), endpoint, Some("localhost;127.*;evil.test")),
            windows_observed(Some(2), endpoint, Some("localhost;127.*")),
            gnome_observed(31181, &[]),
        ] {
            assert!(
                !ownership_matches(&enabled_status_with(changed), &record),
                "external field change must break ownership"
            );
        }
        let unobserved = SystemProxyStatus {
            observed: None,
            ..enabled_status_with(windows_observed(Some(1), endpoint, None))
        };
        assert!(
            ownership_matches(&unobserved, &record),
            "unobserved status keeps legacy endpoint fallback"
        );

        let gnome = gnome_observed(31181, &["localhost"]);
        let gnome_record =
            SystemProxyOwnership::with_observation(endpoint, None, Some(gnome.clone())).unwrap();
        assert!(ownership_matches(
            &enabled_status_with(gnome),
            &gnome_record
        ));
        for changed in [
            gnome_observed(31200, &["localhost"]),
            gnome_observed(31181, &["localhost", "*.external"]),
            gnome_observed(31181, &[]),
        ] {
            assert!(!ownership_matches(
                &enabled_status_with(changed),
                &gnome_record
            ));
        }

        let home = temp_home();
        save_record(&home, &record).unwrap();
        let serialized = fs::read_to_string(ownership_path(&home)).unwrap();
        assert!(serialized.contains("\"version\": 3"));
        assert!(serialized.contains("\"applied\""));
        assert_eq!(
            load_ownership(&home).unwrap().unwrap().applied,
            record.applied
        );
        let path = ownership_path(&home);
        fs::write(&path, br#"{"version":2,"endpoint":"127.0.0.1:31181"}"#).unwrap();
        let legacy = load_ownership(&home).unwrap().unwrap();
        assert_eq!(legacy.version, LEGACY_V2_OWNERSHIP_VERSION);
        assert_eq!(legacy.applied, None);
        let changed_override = enabled_status_with(windows_observed(Some(1), endpoint, None));
        assert!(
            ownership_matches(&changed_override, &legacy),
            "v2 marker without field snapshot must retain endpoint fallback"
        );
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn expected_fields_cover_windows_bypass_and_gnome_https_and_empty_bypass() {
        let endpoint = "127.0.0.1:31181";
        let windows_original = OriginalSystemProxy::default();
        assert_eq!(
            expected_applied_observation(
                endpoint,
                &[" localhost ".into(), "".into(), "127.*".into()],
                Some(&windows_original),
            )
            .unwrap(),
            Some(windows_observed(Some(1), endpoint, Some("localhost;127.*")))
        );
        assert_eq!(
            expected_applied_observation(endpoint, &[], Some(&windows_original)).unwrap(),
            Some(windows_observed(Some(1), endpoint, None))
        );

        let gnome_original = OriginalSystemProxy {
            gnome: Some(GnomeOriginalProxy {
                mode: "auto".into(),
                http_host: "proxy.corp".into(),
                http_port: 8080,
                https_host: "secure.corp".into(),
                https_port: 8443,
                ignore_hosts: vec!["intranet.local".into()],
            }),
            ..Default::default()
        };
        let kept_bypass = expected_applied_observation(endpoint, &[], Some(&gnome_original))
            .unwrap()
            .unwrap();
        let expected_gnome = |ignore_hosts: &[&str]| {
            Some(ObservedSystemProxy::Gnome(GnomeOriginalProxy {
                mode: "manual".into(),
                http_host: "127.0.0.1".into(),
                http_port: 31181,
                https_host: "127.0.0.1".into(),
                https_port: 31181,
                ignore_hosts: ignore_hosts
                    .iter()
                    .map(|value| (*value).to_string())
                    .collect(),
            }))
        };
        assert_eq!(kept_bypass, expected_gnome(&["intranet.local"]).unwrap());
        assert_eq!(
            expected_applied_observation(
                endpoint,
                &[" localhost ".into(), "".into(), "*.local".into()],
                Some(&gnome_original),
            )
            .unwrap(),
            expected_gnome(&["localhost", "*.local"])
        );
        assert!(
            expected_applied_observation("::1:31181", &[], Some(&gnome_original)).is_err(),
            "GNOME field prediction must validate the endpoint"
        );
    }

    #[test]
    fn https_only_prediction_matches_each_backend_and_preserves_disabled_http_state() {
        let endpoint = "127.0.0.1:31181";
        let windows = expected_applied_observation_with_protocols(
            endpoint,
            &[],
            SystemProxyProtocols::HttpsOnly,
            Some(&OriginalSystemProxy::default()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            windows,
            windows_observed(Some(1), "https=127.0.0.1:31181", None)
        );
        let record =
            SystemProxyOwnership::with_observation(endpoint, None, Some(windows.clone())).unwrap();
        let status = SystemProxyStatus {
            supported: true,
            enabled: true,
            server: Some(endpoint.into()),
            observed: Some(windows),
        };
        assert!(
            ownership_matches(&status, &record),
            "normalized Windows endpoint plus exact applied fields proves ownership"
        );

        let gnome_original = OriginalSystemProxy {
            gnome: Some(GnomeOriginalProxy {
                mode: "auto".into(),
                http_host: "proxy.corp".into(),
                http_port: 8080,
                https_host: "secure.corp".into(),
                https_port: 8443,
                ignore_hosts: vec!["intranet.local".into()],
            }),
            ..Default::default()
        };
        assert_eq!(
            expected_applied_observation_with_protocols(
                endpoint,
                &[],
                SystemProxyProtocols::HttpsOnly,
                Some(&gnome_original),
            )
            .unwrap(),
            Some(ObservedSystemProxy::Gnome(GnomeOriginalProxy {
                mode: "manual".into(),
                http_host: String::new(),
                http_port: 0,
                https_host: "127.0.0.1".into(),
                https_port: 31181,
                ignore_hosts: vec!["intranet.local".into()],
            }))
        );

        let macos_original = OriginalSystemProxy {
            macos: Some(MacOsOriginalProxy {
                services: vec![MacOsServiceProxy {
                    service: "Wi-Fi".into(),
                    web: MacOsProxyEndpoint {
                        enabled: true,
                        server: Some("proxy.corp".into()),
                        port: Some(8080),
                    },
                    secure: MacOsProxyEndpoint {
                        enabled: false,
                        server: None,
                        port: None,
                    },
                    bypass_domains: vec!["intranet.local".into()],
                }],
            }),
            ..Default::default()
        };
        let applied = expected_applied_observation_with_protocols(
            endpoint,
            &[],
            SystemProxyProtocols::HttpsOnly,
            Some(&macos_original),
        )
        .unwrap()
        .unwrap();
        let ObservedSystemProxy::Macos(macos) = applied else {
            panic!("expected macOS applied snapshot");
        };
        assert!(!macos.services[0].web.enabled);
        assert_eq!(macos.services[0].web.server.as_deref(), Some("proxy.corp"));
        assert_eq!(macos.services[0].web.port, Some(8080));
        assert!(macos.services[0].secure.enabled);
        assert_eq!(
            macos.services[0].secure.server.as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(macos.services[0].secure.port, Some(31181));
        assert_eq!(macos.services[0].bypass_domains, ["intranet.local"]);
    }

    #[test]
    fn invalid_observed_snapshot_is_rejected_before_persisting() {
        let invalid = ObservedSystemProxy::Windows(WindowsObservedProxy {
            proxy_enable: Some(1),
            proxy_server: Some("127.0.0.1:31181\n".into()),
            proxy_override: None,
        });
        assert!(
            SystemProxyOwnership::with_observation("127.0.0.1:31181", None, Some(invalid)).is_err()
        );
        let oversized_server = windows_observed(
            Some(1),
            &"a".repeat(WINDOWS_PROXY_SERVER_MAX_BYTES + 1),
            None,
        );
        assert!(
            SystemProxyOwnership::with_observation("127.0.0.1:31181", None, Some(oversized_server))
                .is_err()
        );
        let oversized_override = windows_observed(
            Some(1),
            "127.0.0.1:31181",
            Some(&"a".repeat(WINDOWS_PROXY_OVERRIDE_MAX_BYTES + 1)),
        );
        assert!(
            SystemProxyOwnership::with_observation(
                "127.0.0.1:31181",
                None,
                Some(oversized_override)
            )
            .is_err()
        );
        let large_override = windows_observed(Some(1), "127.0.0.1:31181", Some(&"a".repeat(8193)));
        assert!(
            SystemProxyOwnership::with_observation("127.0.0.1:31181", None, Some(large_override))
                .is_ok()
        );
    }

    #[test]
    fn disable_refuses_changed_https_or_bypass_then_restores_when_fields_match() {
        let home = temp_home();
        let endpoint = "127.0.0.1:31181";
        let original = OriginalSystemProxy {
            gnome: Some(GnomeOriginalProxy {
                mode: "manual".into(),
                http_host: "proxy.corp".into(),
                http_port: 8080,
                https_host: "secure.corp".into(),
                https_port: 8443,
                ignore_hosts: vec!["intranet.local".into()],
            }),
            ..Default::default()
        };
        let applied = expected_applied_observation(
            endpoint,
            &["localhost".into(), "*.local".into()],
            Some(&original),
        )
        .unwrap();
        enable_with_applied_backend(
            &home,
            endpoint,
            &["localhost".into(), "*.local".into()],
            Some(original.clone()),
            applied.clone(),
            |_, _| Ok(()),
            |_| Ok(()),
            || panic!("status must not run on successful enable"),
        )
        .unwrap();
        let record = load_ownership(&home).unwrap().unwrap();
        assert_eq!(record.version, OWNERSHIP_VERSION);
        assert_eq!(record.original.as_ref(), Some(&original));
        assert_eq!(record.applied, applied);

        for changed in [
            gnome_observed(31200, &["localhost", "*.local"]),
            gnome_observed(31181, &["localhost", "*.local", "*.external"]),
        ] {
            let called = Cell::new(false);
            let result = disable_with_backend(
                &home,
                || panic!("disable must not run when observed fields changed"),
                |_| {
                    called.set(true);
                    Ok(())
                },
                || Ok(enabled_status_with(changed)),
            );
            assert!(result.is_err());
            assert!(!called.get(), "changed fields must not be overwritten");
            assert_eq!(
                load_ownership(&home).unwrap().unwrap().original,
                Some(original.clone())
            );
        }

        let restored = RefCell::new(None);
        disable_with_backend(
            &home,
            || panic!("legacy disable must not run for v3 observed record"),
            |value| {
                restored.borrow_mut().replace(value.clone());
                Ok(())
            },
            || {
                Ok(enabled_status_with(gnome_observed(
                    31181,
                    &["localhost", "*.local"],
                )))
            },
        )
        .unwrap();
        assert_eq!(restored.borrow().as_ref(), Some(&original));
        assert_eq!(load_ownership(&home).unwrap(), None);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn cancelled_before_writing_keeps_existing_ownership_and_skips_direct_disable() {
        let home = temp_home();
        let control = SystemProxyOperationControl::new();
        let _guard = begin_operation_control(&control);
        control.cancel();
        let error = disable_with_backend(
            &home,
            || panic!("must not disable an unowned proxy after cancellation"),
            |_| unreachable!(),
            || unreachable!(),
        )
        .unwrap_err();
        assert!(error.is::<OperationCancelled>());

        let existing = SystemProxyOwnership::current("127.0.0.1:8118").unwrap();
        save_record(&home, &existing).unwrap();
        let error = enable_with_backend(
            &home,
            "127.0.0.1:31181",
            &[],
            |_, _| panic!("must not enable after cancellation"),
            || unreachable!(),
        )
        .unwrap_err();
        assert!(error.is::<OperationCancelled>());
        assert_eq!(load_ownership(&home).unwrap(), Some(existing));
        assert!(!compensation_path(&home).exists());
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn cancelled_partial_restore_is_retryable_without_overwriting_external_changes() {
        let home = temp_home();
        let address = "127.0.0.1:31181";
        let original = OriginalSystemProxy {
            proxy_enable: Some(0),
            proxy_server: Some("proxy.corp:8080".into()),
            ..Default::default()
        };
        let applied = windows_observed(Some(1), address, Some("localhost"));
        let record = SystemProxyOwnership::with_observation(
            address,
            Some(original.clone()),
            Some(applied.clone()),
        )
        .unwrap();
        save_record(&home, &record).unwrap();
        let control = SystemProxyOperationControl::new();
        let guard = begin_operation_control(&control);
        let error = disable_with_backend(
            &home,
            || unreachable!(),
            |saved| {
                windows_restore_fields(
                    saved,
                    |name, value| {
                        assert_eq!((name, value), ("ProxyServer", "proxy.corp:8080"));
                        control.cancel();
                        Ok(())
                    },
                    |_| panic!("override must not be deleted after cancellation"),
                    |_| unreachable!(),
                    || unreachable!(),
                )
            },
            || Ok(enabled_status_with(applied.clone())),
        )
        .unwrap_err();
        assert!(error.is::<OperationCancelled>());
        drop(guard);
        assert_eq!(load_ownership(&home).unwrap(), Some(record));
        assert_eq!(
            load_compensation(&home).unwrap().unwrap().reason,
            "restore_cancelled"
        );
        let conflict = windows_observed(Some(1), "proxy.corp:8080", Some("external-sentinel"));
        let error = recover_compensation_with(
            &home,
            |_| panic!("external changes must not be overwritten"),
            || Ok(enabled_status_with(conflict.clone())),
        )
        .unwrap_err();
        assert!(error.to_string().contains("windows.proxy_override"));
        assert!(!error.to_string().contains("external-sentinel"));
        assert!(ownership_path(&home).exists() && compensation_path(&home).exists());

        let live = RefCell::new(windows_observed(
            Some(1),
            "proxy.corp:8080",
            Some("localhost"),
        ));
        let restored = recover_compensation_with(
            &home,
            |saved| {
                assert_eq!(saved, &original);
                live.replace(original_observation(saved));
                Ok(())
            },
            || Ok(enabled_status_with(live.borrow().clone())),
        )
        .unwrap();
        assert!(restored);
        assert!(!ownership_path(&home).exists() && !compensation_path(&home).exists());
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn non_cancel_partial_restore_failure_keeps_retryable_compensation() {
        let home = temp_home();
        let address = "127.0.0.1:31181";
        let original = OriginalSystemProxy {
            proxy_enable: Some(0),
            proxy_server: Some("proxy.corp:8080".into()),
            ..Default::default()
        };
        let applied = windows_observed(Some(1), address, Some("localhost"));
        let record = SystemProxyOwnership::with_observation(
            address,
            Some(original.clone()),
            Some(applied.clone()),
        )
        .unwrap();
        save_record(&home, &record).unwrap();
        let live = RefCell::new(applied.clone());
        let error = disable_with_backend(
            &home,
            || unreachable!(),
            |saved| {
                assert_eq!(saved, &original);
                assert!(
                    compensation_path(&home).exists(),
                    "the rollback journal must exist before the live restore starts"
                );
                // Simulate a restore that already changed ProxyServer before a
                // non-cancel command error. The ownership check can no longer
                // match, so only the compensation journal can make retry safe.
                live.replace(windows_observed(
                    Some(1),
                    "proxy.corp:8080",
                    Some("localhost"),
                ));
                bail!("模拟系统代理命令失败")
            },
            || Ok(enabled_status_with(live.borrow().clone())),
        )
        .unwrap_err();
        assert!(!error.is::<OperationCancelled>());
        assert!(format!("{error:#}").contains("模拟系统代理命令失败"));
        assert_eq!(load_ownership(&home).unwrap(), Some(record));
        let compensation = load_compensation(&home).unwrap().unwrap();
        assert_eq!(compensation.reason, "restore_failed");
        assert!(compensation.restored_fields.is_empty());

        let restored = recover_compensation_with(
            &home,
            |saved| {
                assert_eq!(saved, &original);
                live.replace(original_observation(saved));
                Ok(())
            },
            || Ok(enabled_status_with(live.borrow().clone())),
        )
        .unwrap();
        assert!(restored);
        assert!(!ownership_path(&home).exists() && !compensation_path(&home).exists());
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn successful_restore_clears_presaved_compensation() {
        let home = temp_home();
        let address = "127.0.0.1:31181";
        let original = OriginalSystemProxy {
            proxy_enable: Some(0),
            proxy_server: Some("proxy.corp:8080".into()),
            ..Default::default()
        };
        let applied = windows_observed(Some(1), address, Some("localhost"));
        let record =
            SystemProxyOwnership::with_observation(address, Some(original), Some(applied.clone()))
                .unwrap();
        save_record(&home, &record).unwrap();
        disable_with_backend(
            &home,
            || unreachable!(),
            |_| Ok(()),
            || Ok(enabled_status_with(applied.clone())),
        )
        .unwrap();
        assert!(load_ownership(&home).unwrap().is_none());
        assert!(!compensation_path(&home).exists());
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn cancelled_enable_runs_compensation_and_surfaces_rollback_failure() {
        for fail_restore in [false, true] {
            let home = temp_home();
            let control = SystemProxyOperationControl::new();
            let _scope = begin_operation_control(&control);
            let original = OriginalSystemProxy::default();
            let endpoint = "127.0.0.1:31181";
            let applied = windows_observed(Some(1), endpoint, None);
            let live = RefCell::new(windows_observed(None, endpoint, None));
            let error = enable_with_applied_backend(
                &home,
                endpoint,
                &[],
                Some(original),
                Some(applied),
                |_, _| {
                    control.cancel();
                    ensure_operation_not_cancelled()
                },
                |saved| {
                    ensure_operation_not_cancelled().unwrap();
                    if fail_restore {
                        bail!("拒绝恢复");
                    }
                    live.replace(original_observation(saved));
                    Ok(())
                },
                || Ok(enabled_status_with(live.borrow().clone())),
            )
            .unwrap_err();
            assert_eq!(error.is::<OperationCancelled>(), !fail_restore);
            assert_eq!(format!("{error:#}").contains("拒绝恢复"), fail_restore);
            assert_eq!(ownership_path(&home).exists(), fail_restore);
            assert_eq!(compensation_path(&home).exists(), fail_restore);
            assert!(ensure_operation_not_cancelled().is_err());
            let _ = fs::remove_dir_all(home);
        }
    }

    #[test]
    fn enable_failure_persists_compensation_progress_until_fields_are_restored() {
        let home = temp_home();
        let endpoint = "127.0.0.1:31181";
        let original = OriginalSystemProxy {
            proxy_enable: Some(0),
            proxy_server: None,
            proxy_override: Some("localhost".into()),
            ..Default::default()
        };
        let bypass = vec!["localhost".to_string(), "*.local".to_string()];
        let applied = expected_applied_observation(endpoint, &bypass, Some(&original))
            .unwrap()
            .unwrap();
        let live = RefCell::new(applied.clone());
        let first = enable_with_applied_backend(
            &home,
            endpoint,
            &bypass,
            Some(original.clone()),
            Some(applied.clone()),
            |_, _| bail!("registry write failed after enable"),
            |_| {
                // Only the first managed field is rolled back before the
                // simulated restore failure.
                let ObservedSystemProxy::Windows(current) = live.borrow().clone() else {
                    panic!("expected Windows observation");
                };
                live.replace(ObservedSystemProxy::Windows(WindowsObservedProxy {
                    proxy_enable: original.proxy_enable,
                    ..current
                }));
                Ok(())
            },
            || Ok(enabled_status_with(live.borrow().clone())),
        );
        let error = format!("{:#}", first.unwrap_err());
        assert!(error.contains("恢复原配置未完成"), "{error}");
        assert!(error.contains("windows.proxy_override"), "{error}");
        assert!(error.contains("windows.proxy_server"), "{error}");
        let compensation = load_compensation(&home).unwrap().unwrap();
        assert_eq!(compensation.version, COMPENSATION_VERSION);
        assert_eq!(compensation.reason, "enable_failed");
        assert_eq!(compensation.original, original);
        assert_eq!(compensation.applied, applied);
        assert_eq!(compensation.restored_fields, vec!["windows.proxy_enable"]);
        assert!(load_ownership(&home).unwrap().is_some());

        let second = recover_compensation_with(
            &home,
            |_| {
                live.replace(ObservedSystemProxy::Windows(WindowsObservedProxy {
                    proxy_enable: original.proxy_enable,
                    proxy_server: original.proxy_server.clone(),
                    proxy_override: original.proxy_override.clone(),
                }));
                Ok(())
            },
            || Ok(enabled_status_with(live.borrow().clone())),
        );
        assert!(second.unwrap());
        assert!(load_compensation(&home).unwrap().is_none());
        assert!(load_ownership(&home).unwrap().is_none());
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn pending_compensation_refuses_external_changes_and_keeps_evidence() {
        let home = temp_home();
        let endpoint = "127.0.0.1:31181";
        let original = OriginalSystemProxy {
            proxy_enable: Some(0),
            proxy_server: None,
            proxy_override: Some("localhost".into()),
            ..Default::default()
        };
        let applied =
            expected_applied_observation(endpoint, &["localhost".into()], Some(&original))
                .unwrap()
                .unwrap();
        save_compensation(
            &home,
            &SystemProxyCompensation {
                version: COMPENSATION_VERSION,
                endpoint: endpoint.into(),
                original: original.clone(),
                applied: applied.clone(),
                restored_fields: Vec::new(),
                reason: "enable_failed".into(),
            },
        )
        .unwrap();
        let called = Cell::new(false);
        let externally_changed = windows_observed(Some(1), "10.9.9.9:8080", Some("localhost"));
        let error = format!(
            "{:#}",
            recover_compensation_with(
                &home,
                |_| {
                    called.set(true);
                    Ok(())
                },
                || Ok(enabled_status_with(externally_changed.clone())),
            )
            .unwrap_err()
        );
        assert!(error.contains("外部修改"), "{error}");
        assert!(error.contains("windows.proxy_server"), "{error}");
        assert!(
            !called.get(),
            "external field changes must not be overwritten"
        );
        let kept = load_compensation(&home).unwrap().unwrap();
        assert_eq!(kept.original, original);
        assert_eq!(kept.applied, applied);
        assert_eq!(kept.restored_fields, vec!["windows.proxy_override"]);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn compensation_clears_records_when_fields_already_match_original() {
        let home = temp_home();
        let endpoint = "127.0.0.1:31181";
        let original = OriginalSystemProxy {
            proxy_enable: Some(0),
            proxy_server: None,
            proxy_override: Some("localhost".into()),
            ..Default::default()
        };
        let applied =
            expected_applied_observation(endpoint, &["localhost".into()], Some(&original))
                .unwrap()
                .unwrap();
        save_record(
            &home,
            &SystemProxyOwnership::with_observation(
                endpoint,
                Some(original.clone()),
                Some(applied.clone()),
            )
            .unwrap(),
        )
        .unwrap();
        save_compensation(
            &home,
            &SystemProxyCompensation {
                version: COMPENSATION_VERSION,
                endpoint: endpoint.into(),
                original: original.clone(),
                applied,
                restored_fields: Vec::new(),
                reason: "enable_failed".into(),
            },
        )
        .unwrap();
        let called = Cell::new(false);
        let original_observation = ObservedSystemProxy::Windows(WindowsObservedProxy {
            proxy_enable: original.proxy_enable,
            proxy_server: original.proxy_server.clone(),
            proxy_override: original.proxy_override.clone(),
        });
        let recovered = recover_compensation_with(
            &home,
            |_| {
                called.set(true);
                Ok(())
            },
            || Ok(enabled_status_with(original_observation.clone())),
        );
        assert!(recovered.unwrap());
        assert!(
            !called.get(),
            "already-restored fields need no restore call"
        );
        assert!(load_compensation(&home).unwrap().is_none());
        assert!(load_ownership(&home).unwrap().is_none());
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn compensation_records_reject_unknown_versions_platform_mismatch_and_corruption() {
        let home = temp_home();
        let endpoint = "127.0.0.1:31181";
        let original = OriginalSystemProxy {
            proxy_enable: Some(0),
            ..Default::default()
        };
        let applied = expected_applied_observation(endpoint, &[], Some(&original))
            .unwrap()
            .unwrap();
        save_compensation(
            &home,
            &SystemProxyCompensation {
                version: 99,
                endpoint: endpoint.into(),
                original: original.clone(),
                applied: applied.clone(),
                restored_fields: Vec::new(),
                reason: "enable_failed".into(),
            },
        )
        .unwrap();
        assert!(load_compensation(&home).is_err());
        assert!(
            recover_compensation_with(
                &home,
                |_| Ok(()),
                || Ok(enabled_status_with(applied.clone()))
            )
            .is_err()
        );
        assert!(compensation_path(&home).exists());

        save_compensation(
            &home,
            &SystemProxyCompensation {
                version: COMPENSATION_VERSION,
                endpoint: endpoint.into(),
                original: original.clone(),
                applied: ObservedSystemProxy::Gnome(GnomeOriginalProxy {
                    mode: "manual".into(),
                    ..Default::default()
                }),
                restored_fields: Vec::new(),
                reason: "enable_failed".into(),
            },
        )
        .unwrap();
        assert!(load_compensation(&home).is_err());

        fs::create_dir_all(compensation_path(&home).parent().unwrap()).unwrap();
        fs::write(compensation_path(&home), b"{not json").unwrap();
        assert!(load_compensation(&home).is_err());
        assert_eq!(fs::read(compensation_path(&home)).unwrap(), b"{not json");
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn gnome_compensation_tracks_each_managed_field() {
        let original = OriginalSystemProxy {
            gnome: Some(GnomeOriginalProxy {
                mode: "none".into(),
                http_host: String::new(),
                http_port: 0,
                https_host: String::new(),
                https_port: 0,
                ignore_hosts: Vec::new(),
            }),
            ..Default::default()
        };
        let applied = expected_applied_observation(
            "127.0.0.1:31181",
            &["localhost".into(), "*.local".into()],
            Some(&original),
        )
        .unwrap()
        .unwrap();
        let partially_restored = ObservedSystemProxy::Gnome(GnomeOriginalProxy {
            mode: "none".into(),
            http_host: "127.0.0.1".into(),
            http_port: 31181,
            https_host: "127.0.0.1".into(),
            https_port: 31181,
            ignore_hosts: vec!["localhost".into(), "*.local".into()],
        });
        let progress = compensation_progress(
            &partially_restored,
            &original_observation(&original),
            &applied,
        );
        assert_eq!(progress.restored, vec!["gnome.mode"]);
        assert_eq!(
            progress.pending,
            vec![
                "gnome.http_host",
                "gnome.http_port",
                "gnome.https_host",
                "gnome.https_port",
                "gnome.ignore_hosts"
            ]
        );
        assert!(progress.conflicts.is_empty());
    }
}
