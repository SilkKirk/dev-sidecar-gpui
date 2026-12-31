//! Current-user system proxy integration.
//!
//! Windows uses HKCU Internet Settings. macOS uses `networksetup` for enabled
//! network services; Linux uses GNOME `gsettings` manual HTTP/HTTPS proxy keys.
//! Other Unix targets and non-GNOME Linux sessions report unsupported and the
//! UI explains manual setup.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    marker::PhantomData,
    net::{Ipv4Addr, Ipv6Addr},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

mod ownership;
#[cfg(any(test, target_os = "macos", target_os = "linux"))]
mod portable;

pub use ownership::{
    SystemProxyOwnership, clear_compensation, clear_ownership, compensation_path, disable_owned,
    enable_owned, load_ownership, ownership_path, recover_compensation, recoverable_ownership,
};

/// Cooperative cancellation for one user-visible system-proxy operation.
/// Portable backends check it before every external command and Windows
/// checks it before each registry field write; an already-running command or
/// registry call is not interrupted.
#[derive(Debug, Clone, Default)]
pub struct SystemProxyOperationControl {
    cancelled: Arc<AtomicBool>,
}

impl SystemProxyOperationControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

thread_local! {
    static OPERATION_CANCEL: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Scoped binding of one cancellation control to the current worker thread.
/// Dropping restores the previously bound control.
#[must_use]
pub struct SystemProxyOperationGuard {
    previous: Option<Arc<AtomicBool>>,
    // A thread-local binding must be restored on the thread that installed it.
    _thread_bound: PhantomData<Rc<()>>,
}

impl Drop for SystemProxyOperationGuard {
    fn drop(&mut self) {
        let _ = OPERATION_CANCEL.replace(self.previous.take());
    }
}

pub fn begin_operation_control(control: &SystemProxyOperationControl) -> SystemProxyOperationGuard {
    bind_operation_control(Some(Arc::clone(&control.cancelled)))
}

fn bind_operation_control(control: Option<Arc<AtomicBool>>) -> SystemProxyOperationGuard {
    SystemProxyOperationGuard {
        previous: OPERATION_CANCEL.replace(control),
        _thread_bound: PhantomData,
    }
}

/// An actual cancellation checkpoint, not just a request racing with an I/O error.
#[derive(Debug)]
pub struct OperationCancelled;

impl std::fmt::Display for OperationCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("系统代理操作已取消，已停止执行后续步骤")
    }
}

impl std::error::Error for OperationCancelled {}

fn ensure_operation_not_cancelled() -> Result<()> {
    if OPERATION_CANCEL.with_borrow(|control| {
        control
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
    }) {
        bail!(OperationCancelled);
    }
    Ok(())
}

/// A cancelled enable must still be allowed to roll back its own writes.
fn suppress_operation_cancel() -> SystemProxyOperationGuard {
    bind_operation_control(None)
}

#[derive(Debug, Clone, Default)]
/// Known state reported by a system proxy backend.
///
/// Callers must use [`status`]'s `Result` to distinguish an unknown state from
/// a known disabled state. An unsupported platform is represented by
/// `supported = false`; it is not a read failure.
pub struct SystemProxyStatus {
    pub supported: bool,
    pub enabled: bool,
    pub server: Option<String>,
    /// Raw managed fields observed by backends that can expose a complete
    /// snapshot (Windows and GNOME). Legacy/macOS callers may receive `None`.
    pub observed: Option<ObservedSystemProxy>,
}

/// Which browser protocols the system proxy should route through this app.
///
/// `HttpAndHttps` keeps the historical behavior. `HttpsOnly` leaves HTTP
/// direct while still routing HTTPS through the local proxy. The default is
/// the historical mode so existing configurations do not change behavior.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SystemProxyProtocols {
    #[default]
    HttpAndHttps,
    HttpsOnly,
}

impl SystemProxyProtocols {
    pub fn includes_http(self) -> bool {
        matches!(self, Self::HttpAndHttps)
    }
}

/// Raw Windows proxy fields read from the current user's Internet Settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WindowsObservedProxy {
    pub proxy_enable: Option<u32>,
    pub proxy_server: Option<String>,
    pub proxy_override: Option<String>,
}

/// Backend-specific managed fields used for complete ownership comparison.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ObservedSystemProxy {
    Windows(WindowsObservedProxy),
    Gnome(GnomeOriginalProxy),
    Macos(MacOsOriginalProxy),
}

/// GNOME per-user proxy settings that the Linux backend overwrites.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GnomeOriginalProxy {
    pub mode: String,
    pub http_host: String,
    pub http_port: u16,
    pub https_host: String,
    pub https_port: u16,
    pub ignore_hosts: Vec<String>,
}

/// Complete effective proxy configuration for every enabled macOS network
/// service. Disabled services (marked with `*` by `networksetup`) are omitted
/// and never modified.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MacOsOriginalProxy {
    pub services: Vec<MacOsServiceProxy>,
}

/// Per-service HTTP/HTTPS proxy state and shared bypass domains.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MacOsServiceProxy {
    pub service: String,
    pub web: MacOsProxyEndpoint,
    pub secure: MacOsProxyEndpoint,
    pub bypass_domains: Vec<String>,
}

/// Effective state reported by `networksetup -getwebproxy` or
/// `-getsecurewebproxy`. Disabled proxies omit their inactive endpoint.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MacOsProxyEndpoint {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// Original current-user proxy values captured before this application changes
/// them. Windows uses the `proxy_*` fields (`None` means the registry value was
/// absent); Linux uses `gnome`; macOS uses `macos`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct OriginalSystemProxy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_enable: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gnome: Option<GnomeOriginalProxy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub macos: Option<MacOsOriginalProxy>,
}

/// Validate and split the configured listen endpoint into a bare host and port.
pub(crate) fn proxy_host_port(address: &str) -> Result<(String, u16)> {
    if address.is_empty() || address.len() > 300 {
        bail!("系统代理地址长度无效");
    }
    if address
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        bail!("系统代理地址不能包含空白或控制字符");
    }
    let (host, port_text, is_ipv6) = if let Some(rest) = address.strip_prefix('[') {
        let (host, port) = rest
            .split_once("]:")
            .context("IPv6 系统代理地址必须使用 [host]:port 形式")?;
        if host.parse::<Ipv6Addr>().is_err() {
            bail!("系统代理地址不是有效的 IPv6 地址");
        }
        (host, port, true)
    } else {
        let (host, port) = address
            .rsplit_once(':')
            .context("系统代理地址必须包含端口")?;
        if host.contains(':') {
            bail!("IPv6 系统代理地址必须使用方括号");
        }
        (host, port, false)
    };
    if host.is_empty() || host.len() > 253 {
        bail!("系统代理主机无效");
    }
    if !is_ipv6
        && host.parse::<Ipv4Addr>().is_err()
        && !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        bail!("系统代理主机仅允许 ASCII 主机名或 IP 地址");
    }
    if port_text.is_empty() || !port_text.bytes().all(|byte| byte.is_ascii_digit()) {
        bail!("系统代理端口必须是十进制数字");
    }
    let port = port_text.parse::<u16>().context("系统代理端口无效")?;
    if port == 0 {
        bail!("系统代理端口必须在 1..=65535 之间");
    }
    Ok((host.to_string(), port))
}

/// Normalize bypass entries the same way for every backend.
pub(crate) fn validate_bypass(bypass: &[String]) -> Result<Vec<String>> {
    if bypass.len() > 128 {
        bail!("系统代理绕过列表最多 128 项");
    }
    let mut values = Vec::new();
    for value in bypass {
        if value.len() > 1024 {
            bail!("系统代理绕过项过长");
        }
        if value.chars().any(char::is_control) {
            bail!("系统代理绕过项包含控制字符");
        }
        let value = value.trim();
        if !value.is_empty() {
            values.push(value.to_string());
        }
    }
    Ok(values)
}

/// Validate a macOS per-service snapshot before it is persisted, restored, or
/// compared with a live observation. Only enabled services from
/// `networksetup -listallnetworkservices` are represented.
pub(crate) fn validate_macos_original(original: &MacOsOriginalProxy) -> Result<()> {
    if original.services.is_empty() || original.services.len() > 64 {
        bail!("macOS 系统代理原配置必须包含 1..=64 个启用网络服务");
    }
    for (index, service) in original.services.iter().enumerate() {
        if service.service.is_empty()
            || service.service.len() > 1024
            || service.service.trim() != service.service
            || service.service.starts_with('*')
            || service
                .service
                .chars()
                .any(|character| character.is_control())
        {
            bail!("macOS 系统代理原配置中的网络服务名称无效");
        }
        if original.services[..index]
            .iter()
            .any(|previous| previous.service == service.service)
        {
            bail!("macOS 系统代理原配置包含重复的网络服务");
        }
        validate_macos_endpoint(&service.web, "HTTP")?;
        validate_macos_endpoint(&service.secure, "HTTPS")?;
        if service.bypass_domains.len() > 128 {
            bail!("macOS 系统代理原配置的绕过列表最多 128 项");
        }
        for domain in &service.bypass_domains {
            if domain.is_empty()
                || domain.len() > 1024
                || domain.trim() != domain
                || domain.chars().any(|character| character.is_control())
            {
                bail!("macOS 系统代理原配置的绕过项无效");
            }
        }
    }
    Ok(())
}

fn validate_macos_endpoint(endpoint: &MacOsProxyEndpoint, label: &str) -> Result<()> {
    if !endpoint.enabled {
        if endpoint.server.is_some() || endpoint.port.is_some() {
            bail!("macOS 已禁用 {label} 代理不能包含活动端点");
        }
        return Ok(());
    }
    let server = endpoint
        .server
        .as_deref()
        .context(format!("macOS 已启用 {label} 代理缺少服务器"))?;
    let port = endpoint
        .port
        .context(format!("macOS 已启用 {label} 代理缺少端口"))?;
    if port == 0 {
        bail!("macOS 已启用 {label} 代理的端口不能为 0");
    }
    proxy_host_port(&format_macos_endpoint(server, port))?;
    Ok(())
}

pub(crate) fn format_macos_endpoint(server: &str, port: u16) -> String {
    if server.contains(':') {
        format!("[{server}]:{port}")
    } else {
        format!("{server}:{port}")
    }
}

#[cfg(any(test, target_os = "linux"))]
fn desktop_tokens_indicate_gnome(values: &[Option<&str>]) -> bool {
    values.iter().flatten().any(|value| {
        value
            .split(|character: char| !character.is_ascii_alphanumeric())
            .any(|token| token.eq_ignore_ascii_case("gnome"))
    })
}

#[cfg(target_os = "linux")]
fn gnome_desktop_available() -> bool {
    let current = std::env::var("XDG_CURRENT_DESKTOP").ok();
    let session = std::env::var("XDG_SESSION_DESKTOP").ok();
    let desktop = std::env::var("DESKTOP_SESSION").ok();
    let gnome_session = std::env::var("GNOME_DESKTOP_SESSION_ID").ok();
    desktop_tokens_indicate_gnome(&[current.as_deref(), session.as_deref(), desktop.as_deref()])
        || gnome_session.is_some_and(|value| !value.trim().is_empty())
}

#[cfg(target_os = "linux")]
pub fn is_supported() -> bool {
    gnome_desktop_available()
}

#[cfg(not(target_os = "linux"))]
pub fn is_supported() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

#[cfg(windows)]
mod platform {
    use anyhow::{Context, Result};
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, KEY_READ},
    };

    use super::{
        ObservedSystemProxy, OriginalSystemProxy, SystemProxyStatus, WindowsObservedProxy,
        validate_bypass,
    };

    const INTERNET_SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";

    pub fn status() -> Result<SystemProxyStatus> {
        let key = match RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(INTERNET_SETTINGS, KEY_READ)
        {
            Ok(key) => key,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(SystemProxyStatus {
                    supported: true,
                    observed: Some(ObservedSystemProxy::Windows(WindowsObservedProxy {
                        proxy_enable: None,
                        proxy_server: None,
                        proxy_override: None,
                    })),
                    ..Default::default()
                });
            }
            Err(error) => {
                return Err(error).context("无法读取当前用户 Internet Settings，系统代理状态未知");
            }
        };
        let proxy_enable = match key.get_value::<u32, _>("ProxyEnable") {
            Ok(value) => Some(value),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error).context("无法读取系统代理 ProxyEnable，状态未知");
            }
        };
        let enabled = proxy_enable.unwrap_or(0) != 0;
        let raw_server = match key.get_value::<String, _>("ProxyServer") {
            Ok(value) => Some(value),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error).context("无法读取系统代理 ProxyServer，状态未知");
            }
        };
        let server = raw_server
            .as_deref()
            .and_then(super::windows_display_endpoint);
        let proxy_override = match key.get_value::<String, _>("ProxyOverride") {
            Ok(value) => Some(value),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error).context("无法读取系统代理 ProxyOverride，状态未知");
            }
        };
        Ok(SystemProxyStatus {
            supported: true,
            enabled,
            server,
            observed: Some(ObservedSystemProxy::Windows(WindowsObservedProxy {
                proxy_enable,
                proxy_server: raw_server,
                proxy_override,
            })),
        })
    }

    pub fn enable(
        address: &str,
        bypass: &[String],
        protocols: super::SystemProxyProtocols,
    ) -> Result<()> {
        let bypass = validate_bypass(bypass)?;
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(INTERNET_SETTINGS)
            .context("无法打开当前用户的 Internet Settings 注册表项")?;
        super::windows_enable_fields(
            address,
            &bypass,
            protocols,
            |name, value| {
                key.set_value(name, &value.to_string())
                    .with_context(|| format!("无法写入系统代理值 {name}"))
            },
            |name| delete_optional(&key, name),
            |value| {
                key.set_value("ProxyEnable", &value)
                    .context("无法启用系统代理")
            },
        )?;
        notify_change();
        Ok(())
    }

    pub(super) fn capture_original() -> Result<Option<OriginalSystemProxy>> {
        let key = match RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(INTERNET_SETTINGS, KEY_READ)
        {
            Ok(key) => key,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Some(OriginalSystemProxy::default()));
            }
            Err(error) => {
                return Err(error)
                    .context("无法读取当前用户 Internet Settings 以保存系统代理原配置");
            }
        };
        let proxy_enable = match key.get_value::<u32, _>("ProxyEnable") {
            Ok(value) => Some(value),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).context("无法读取系统代理原 ProxyEnable"),
        };
        let proxy_server = match key.get_value::<String, _>("ProxyServer") {
            Ok(value) => Some(value),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).context("无法读取系统代理原 ProxyServer"),
        };
        let proxy_override = match key.get_value::<String, _>("ProxyOverride") {
            Ok(value) => Some(value),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).context("无法读取系统代理原 ProxyOverride"),
        };
        Ok(Some(OriginalSystemProxy {
            proxy_enable,
            proxy_server,
            proxy_override,
            gnome: None,
            macos: None,
        }))
    }

    pub(super) fn restore_original(original: &OriginalSystemProxy) -> Result<()> {
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(INTERNET_SETTINGS)
            .context("无法打开当前用户的 Internet Settings 注册表项以恢复原配置")?;
        super::windows_restore_fields(
            original,
            |name, value| {
                key.set_value(name, &value.to_string())
                    .with_context(|| format!("无法恢复系统代理原 {name}"))
            },
            |name| delete_optional(&key, name),
            |value| {
                key.set_value("ProxyEnable", &value)
                    .context("无法恢复系统代理原 ProxyEnable")
            },
            || delete_optional(&key, "ProxyEnable"),
        )?;
        notify_change();
        Ok(())
    }

    fn delete_optional(key: &RegKey, name: &str) -> Result<()> {
        match key.delete_value(name) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).with_context(|| format!("无法删除系统代理注册表值 {name}")),
        }
    }

    pub fn disable() -> Result<()> {
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(INTERNET_SETTINGS)
            .context("无法打开当前用户的 Internet Settings 注册表项")?;
        super::ensure_operation_not_cancelled()?;
        key.set_value("ProxyEnable", &0u32)
            .context("无法关闭系统代理")?;
        notify_change();
        Ok(())
    }

    fn notify_change() {
        use windows_sys::Win32::Networking::WinInet::{
            INTERNET_OPTION_REFRESH, INTERNET_OPTION_SETTINGS_CHANGED, InternetSetOptionW,
        };
        // Null handles are documented for these per-user notification options.
        unsafe {
            InternetSetOptionW(
                std::ptr::null_mut(),
                INTERNET_OPTION_SETTINGS_CHANGED,
                std::ptr::null_mut(),
                0,
            );
            InternetSetOptionW(
                std::ptr::null_mut(),
                INTERNET_OPTION_REFRESH,
                std::ptr::null_mut(),
                0,
            );
        }
    }
}

/// Return the endpoint shown to the user from a raw Windows `ProxyServer`
/// value. Per-protocol entries use `protocol=host:port`; prefer HTTPS so the
/// HTTPS-only value normalizes to the same endpoint stored in ownership.
#[cfg(any(windows, test))]
fn windows_display_endpoint(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.contains('=') {
        return Some(trimmed.to_string());
    }
    // Windows per-protocol values use `protocol=host:port` entries separated
    // by semicolons. Prefer HTTPS because the HTTPS-only mode writes only
    // that entry; an externally configured pair still gets a stable display
    // endpoint for ownership comparison.
    for wanted in ["https", "http"] {
        for entry in trimmed.split(';') {
            let Some((protocol, value)) = entry.split_once('=') else {
                continue;
            };
            if protocol.trim().eq_ignore_ascii_case(wanted) {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

/// Write endpoint and bypass values before the activation flag. If an earlier
/// registry write fails, the old activation state still applies instead of a
/// partially updated endpoint becoming active. Deleting an absent value is a
/// write step too and must finish before ProxyEnable is changed.
#[cfg(any(windows, test))]
fn windows_enable_fields(
    address: &str,
    bypass: &[String],
    protocols: SystemProxyProtocols,
    mut set_text: impl FnMut(&str, &str) -> Result<()>,
    mut delete_text: impl FnMut(&str) -> Result<()>,
    mut set_enable: impl FnMut(u32) -> Result<()>,
) -> Result<()> {
    ensure_operation_not_cancelled()?;
    let proxy_server = match protocols {
        SystemProxyProtocols::HttpAndHttps => address.to_string(),
        SystemProxyProtocols::HttpsOnly => format!("https={address}"),
    };
    set_text("ProxyServer", &proxy_server)?;
    ensure_operation_not_cancelled()?;
    if bypass.is_empty() {
        delete_text("ProxyOverride")?;
    } else {
        set_text("ProxyOverride", &bypass.join(";"))?;
    }
    ensure_operation_not_cancelled()?;
    set_enable(1)?;
    Ok(())
}

/// Restore non-activation fields before returning to the saved
/// `ProxyEnable` value or removing that value. This is the same ordering used
/// by GNOME restore (mode last) and keeps a failed restore from activating a
/// half-restored endpoint.
#[cfg(any(windows, test))]
fn windows_restore_fields(
    original: &OriginalSystemProxy,
    mut set_text: impl FnMut(&str, &str) -> Result<()>,
    mut delete_text: impl FnMut(&str) -> Result<()>,
    mut set_enable: impl FnMut(u32) -> Result<()>,
    mut delete_enable: impl FnMut() -> Result<()>,
) -> Result<()> {
    ensure_operation_not_cancelled()?;
    match &original.proxy_server {
        Some(value) => set_text("ProxyServer", value)?,
        None => delete_text("ProxyServer")?,
    }
    ensure_operation_not_cancelled()?;
    match &original.proxy_override {
        Some(value) => set_text("ProxyOverride", value)?,
        None => delete_text("ProxyOverride")?,
    }
    ensure_operation_not_cancelled()?;
    match original.proxy_enable {
        Some(value) => set_enable(value)?,
        None => delete_enable()?,
    }
    Ok(())
}

#[cfg(not(windows))]
mod platform {
    use anyhow::Result;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    use anyhow::bail;

    use super::{OriginalSystemProxy, SystemProxyStatus};

    #[cfg(target_os = "linux")]
    pub(super) fn capture_original() -> Result<Option<OriginalSystemProxy>> {
        if !super::is_supported() {
            anyhow::bail!(
                "当前桌面环境不是 GNOME，无法读取或保存系统代理原配置；请手动检查系统代理设置"
            );
        }
        let gnome = super::portable::native_capture_original()?;
        Ok(Some(OriginalSystemProxy {
            gnome: Some(gnome),
            ..Default::default()
        }))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn capture_original() -> Result<Option<OriginalSystemProxy>> {
        let macos = super::portable::native_capture_original()?;
        Ok(Some(OriginalSystemProxy {
            macos: Some(macos),
            ..Default::default()
        }))
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub(super) fn capture_original() -> Result<Option<OriginalSystemProxy>> {
        Ok(None)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn restore_original(original: &OriginalSystemProxy) -> Result<()> {
        if !super::is_supported() {
            anyhow::bail!("当前桌面环境不是 GNOME，未写入系统代理原配置；请手动检查系统代理设置");
        }
        let Some(gnome) = &original.gnome else {
            anyhow::bail!("GNOME 原配置快照缺失或不完整，未恢复系统代理；请手动检查系统代理设置");
        };
        super::portable::native_restore_original(gnome)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn restore_original(original: &OriginalSystemProxy) -> Result<()> {
        let Some(macos) = &original.macos else {
            anyhow::bail!("macOS 原配置快照缺失或不完整，未恢复系统代理；请手动检查系统代理设置");
        };
        super::portable::native_restore_original(macos)
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub(super) fn restore_original(_original: &OriginalSystemProxy) -> Result<()> {
        anyhow::bail!("当前平台暂不支持恢复系统代理原配置，请手动检查系统代理设置")
    }

    #[cfg(target_os = "macos")]
    pub fn status() -> Result<SystemProxyStatus> {
        super::portable::native_status()
    }

    #[cfg(target_os = "linux")]
    pub fn status() -> Result<SystemProxyStatus> {
        if !super::is_supported() {
            return Ok(SystemProxyStatus::default());
        }
        super::portable::native_status()
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub fn status() -> Result<SystemProxyStatus> {
        Ok(SystemProxyStatus::default())
    }

    #[cfg(target_os = "macos")]
    pub fn enable(
        address: &str,
        bypass: &[String],
        protocols: super::SystemProxyProtocols,
    ) -> Result<()> {
        super::portable::native_enable(address, bypass, protocols)
    }

    #[cfg(target_os = "linux")]
    pub fn enable(
        address: &str,
        bypass: &[String],
        protocols: super::SystemProxyProtocols,
    ) -> Result<()> {
        if !super::is_supported() {
            anyhow::bail!(
                "当前桌面环境不是 GNOME，无法自动设置系统代理；请手动把 HTTP 与 HTTPS 代理指向本应用地址"
            );
        }
        super::portable::native_enable(address, bypass, protocols)
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub fn enable(
        _address: &str,
        _bypass: &[String],
        _protocols: super::SystemProxyProtocols,
    ) -> Result<()> {
        bail!("当前平台暂不支持自动设置系统代理，请手动把 HTTP 与 HTTPS 代理指向本应用地址")
    }

    #[cfg(target_os = "macos")]
    pub fn disable() -> Result<()> {
        super::portable::native_disable()
    }

    #[cfg(target_os = "linux")]
    pub fn disable() -> Result<()> {
        if !super::is_supported() {
            anyhow::bail!("当前桌面环境不是 GNOME，无法自动恢复系统代理；请手动检查系统代理设置");
        }
        super::portable::native_disable()
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub fn disable() -> Result<()> {
        bail!("当前平台暂不支持自动恢复系统代理")
    }
}

/// Read the current-user proxy state.
///
/// Supported backends return an error when their state cannot be read or
/// parsed. Callers must not substitute `enabled = false` for that error.
pub fn status() -> Result<SystemProxyStatus> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let _budget = portable::begin_operation_budget();
    platform::status()
}

/// Point the selected current-user browser protocols at `address` (for example
/// `127.0.0.1:31181`). The default covers HTTP and HTTPS; HTTPS-only keeps HTTP
/// direct.
pub fn enable(
    address: &str,
    bypass: &[String],
    protocols: SystemProxyProtocols,
) -> Result<()> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let _budget = portable::begin_operation_budget();
    platform::enable(address, bypass, protocols)
}

/// Restore direct access for the current user. Other proxy settings are left untouched.
pub fn disable() -> Result<()> {
    ensure_operation_not_cancelled()?;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let _budget = portable::begin_operation_budget();
    platform::disable()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn support_flag_matches_compiled_backends() {
        #[cfg(any(windows, target_os = "macos"))]
        assert!(is_supported());
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        assert!(!is_supported());
        #[cfg(target_os = "linux")]
        assert_eq!(is_supported(), gnome_desktop_available());
    }

    #[test]
    fn gnome_desktop_tokens_are_detected_conservatively() {
        assert!(desktop_tokens_indicate_gnome(&[Some("ubuntu:GNOME"), None]));
        assert!(desktop_tokens_indicate_gnome(&[
            Some("GNOME-Flashback:GNOME"),
            None
        ]));
        assert!(desktop_tokens_indicate_gnome(&[
            None,
            Some("gnome-wayland")
        ]));
        assert!(!desktop_tokens_indicate_gnome(&[None, Some("cinnamon")]));
        assert!(!desktop_tokens_indicate_gnome(&[
            Some("KDE"),
            Some("plasma")
        ]));
        assert!(!desktop_tokens_indicate_gnome(&[None, None]));
    }

    fn run_windows_enable(bypass: &[String]) -> Vec<String> {
        let log = std::cell::RefCell::new(Vec::new());
        windows_enable_fields(
            "127.0.0.1:31181",
            bypass,
            SystemProxyProtocols::HttpAndHttps,
            |name, value| {
                log.borrow_mut().push(format!("set {name}={value}"));
                Ok(())
            },
            |name| {
                log.borrow_mut().push(format!("delete {name}"));
                Ok(())
            },
            |value| {
                log.borrow_mut().push(format!("enable {value}"));
                Ok(())
            },
        )
        .unwrap();
        log.into_inner()
    }

    fn owned(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    #[test]
    fn windows_enable_writes_endpoint_and_bypass_before_the_activation_flag() {
        assert_eq!(
            run_windows_enable(&["localhost".into(), "*.local".into()]),
            owned(&[
                "set ProxyServer=127.0.0.1:31181",
                "set ProxyOverride=localhost;*.local",
                "enable 1",
            ])
        );
        assert_eq!(
            run_windows_enable(&[]),
            owned(&[
                "set ProxyServer=127.0.0.1:31181",
                "delete ProxyOverride",
                "enable 1",
            ])
        );
    }

    #[test]
    fn windows_https_only_writes_the_per_protocol_proxy_server_value() {
        let log = std::cell::RefCell::new(Vec::new());
        windows_enable_fields(
            "127.0.0.1:31181",
            &["localhost".into()],
            SystemProxyProtocols::HttpsOnly,
            |name, value| {
                log.borrow_mut().push(format!("set {name}={value}"));
                Ok(())
            },
            |name| {
                log.borrow_mut().push(format!("delete {name}"));
                Ok(())
            },
            |value| {
                log.borrow_mut().push(format!("enable {value}"));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            log.into_inner(),
            owned(&[
                "set ProxyServer=https=127.0.0.1:31181",
                "set ProxyOverride=localhost",
                "enable 1",
            ])
        );
        assert_eq!(
            windows_display_endpoint("https=127.0.0.1:31181"),
            Some("127.0.0.1:31181".into())
        );
        assert_eq!(
            windows_display_endpoint("http=127.0.0.1:31181;https=127.0.0.1:31182"),
            Some("127.0.0.1:31182".into())
        );
        assert_eq!(
            windows_display_endpoint("127.0.0.1:31181"),
            Some("127.0.0.1:31181".into())
        );
    }

    #[test]
    fn windows_enable_does_not_activate_when_a_field_write_fails() {
        let log = std::cell::RefCell::new(Vec::new());
        let result = windows_enable_fields(
            "127.0.0.1:31181",
            &["localhost".into()],
            SystemProxyProtocols::HttpAndHttps,
            |name, value| {
                log.borrow_mut().push(format!("set {name}={value}"));
                if name == "ProxyOverride" {
                    anyhow::bail!("override write denied");
                }
                Ok(())
            },
            |name| {
                log.borrow_mut().push(format!("delete {name}"));
                Ok(())
            },
            |value| {
                log.borrow_mut().push(format!("enable {value}"));
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(
            *log.borrow(),
            owned(&[
                "set ProxyServer=127.0.0.1:31181",
                "set ProxyOverride=localhost",
            ])
        );
    }

    #[test]
    fn windows_restore_writes_saved_values_before_the_activation_flag() {
        let original = OriginalSystemProxy {
            proxy_enable: Some(0),
            proxy_server: Some("proxy.corp:8080".into()),
            proxy_override: None,
            ..Default::default()
        };
        let log = std::cell::RefCell::new(Vec::new());
        windows_restore_fields(
            &original,
            |name, value| {
                log.borrow_mut().push(format!("set {name}={value}"));
                Ok(())
            },
            |name| {
                log.borrow_mut().push(format!("delete {name}"));
                Ok(())
            },
            |value| {
                log.borrow_mut().push(format!("enable {value}"));
                Ok(())
            },
            || {
                log.borrow_mut().push("delete ProxyEnable".into());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            log.into_inner(),
            owned(&[
                "set ProxyServer=proxy.corp:8080",
                "delete ProxyOverride",
                "enable 0",
            ])
        );

        let absent = OriginalSystemProxy::default();
        let log = std::cell::RefCell::new(Vec::new());
        windows_restore_fields(
            &absent,
            |_, _| Ok(()),
            |name| {
                log.borrow_mut().push(format!("delete {name}"));
                Ok(())
            },
            |_| Ok(()),
            || {
                log.borrow_mut().push("delete ProxyEnable".into());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            log.into_inner(),
            owned(&[
                "delete ProxyServer",
                "delete ProxyOverride",
                "delete ProxyEnable"
            ])
        );
    }

    #[test]
    fn windows_restore_does_not_activate_when_a_field_write_fails() {
        let original = OriginalSystemProxy {
            proxy_enable: Some(1),
            proxy_server: Some("proxy.corp:8080".into()),
            proxy_override: Some("localhost".into()),
            ..Default::default()
        };
        let log = std::cell::RefCell::new(Vec::new());
        let result = windows_restore_fields(
            &original,
            |name, _| {
                log.borrow_mut().push(format!("set {name}"));
                anyhow::bail!("write denied")
            },
            |name| {
                log.borrow_mut().push(format!("delete {name}"));
                Ok(())
            },
            |value| {
                log.borrow_mut().push(format!("enable {value}"));
                Ok(())
            },
            || {
                log.borrow_mut().push("delete ProxyEnable".into());
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(*log.borrow(), owned(&["set ProxyServer"]));
    }

    #[test]
    fn cancelled_windows_enable_stops_before_activation_and_restores_when_suppressed() {
        let control = SystemProxyOperationControl::new();
        let _scope = begin_operation_control(&control);
        let log = std::cell::RefCell::new(Vec::new());
        let result = windows_enable_fields(
            "127.0.0.1:31181",
            &["localhost".into()],
            SystemProxyProtocols::HttpAndHttps,
            |name, value| {
                log.borrow_mut().push(format!("set {name}={value}"));
                if name == "ProxyServer" {
                    control.cancel();
                }
                Ok(())
            },
            |name| {
                log.borrow_mut().push(format!("delete {name}"));
                Ok(())
            },
            |value| {
                log.borrow_mut().push(format!("enable {value}"));
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(*log.borrow(), owned(&["set ProxyServer=127.0.0.1:31181"]));

        let original = OriginalSystemProxy {
            proxy_enable: Some(0),
            proxy_server: Some("proxy.corp:8080".into()),
            proxy_override: None,
            ..Default::default()
        };
        let log = std::cell::RefCell::new(Vec::new());
        let result = {
            let _suppress = suppress_operation_cancel();
            windows_restore_fields(
                &original,
                |name, value| {
                    log.borrow_mut().push(format!("set {name}={value}"));
                    Ok(())
                },
                |name| {
                    log.borrow_mut().push(format!("delete {name}"));
                    Ok(())
                },
                |value| {
                    log.borrow_mut().push(format!("enable {value}"));
                    Ok(())
                },
                || {
                    log.borrow_mut().push("delete ProxyEnable".into());
                    Ok(())
                },
            )
        };
        assert!(result.is_ok());
        assert_eq!(
            log.into_inner(),
            owned(&[
                "set ProxyServer=proxy.corp:8080",
                "delete ProxyOverride",
                "enable 0",
            ])
        );
    }

    #[test]
    fn cancel_suppression_is_scoped_and_restored_on_drop() {
        let control = SystemProxyOperationControl::new();
        control.cancel();
        let _scope = begin_operation_control(&control);
        assert!(ensure_operation_not_cancelled().is_err());
        {
            let _suppress = suppress_operation_cancel();
            assert!(ensure_operation_not_cancelled().is_ok());
        }
        assert!(ensure_operation_not_cancelled().is_err());
    }

    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    #[test]
    fn unsupported_platform_returns_an_actionable_error() {
        let error = enable("127.0.0.1:31181", &[]).unwrap_err().to_string();
        assert!(error.contains("手动"));
    }
}
