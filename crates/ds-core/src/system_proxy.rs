//! Current-user system proxy integration.
//!
//! Windows uses HKCU Internet Settings. macOS uses `networksetup` for enabled
//! network services; Linux uses GNOME `gsettings` manual HTTP/HTTPS proxy keys.
//! Other Unix targets report unsupported and the UI explains manual setup.

use anyhow::Result;
use serde::{Deserialize, Serialize};

mod ownership;
#[cfg(any(test, target_os = "macos", target_os = "linux"))]
mod portable;

pub use ownership::{
    SystemProxyOwnership, clear_ownership, disable_owned, enable_owned, load_ownership,
    ownership_path, recoverable_ownership,
};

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

/// Original current-user proxy values captured before this application changes
/// them. Windows uses the `proxy_*` fields (`None` means the registry value was
/// absent); Linux uses `gnome`. macOS snapshots are not captured yet.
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
}

pub fn is_supported() -> bool {
    cfg!(windows) || cfg!(target_os = "macos") || cfg!(target_os = "linux")
}

#[cfg(windows)]
mod platform {
    use anyhow::{Context, Result};
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, KEY_READ},
    };

    use super::{OriginalSystemProxy, SystemProxyStatus};

    const INTERNET_SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";

    pub fn status() -> Result<SystemProxyStatus> {
        let key = match RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(INTERNET_SETTINGS, KEY_READ)
        {
            Ok(key) => key,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(SystemProxyStatus {
                    supported: true,
                    ..Default::default()
                });
            }
            Err(error) => {
                return Err(error)
                    .context("无法读取当前用户 Internet Settings，系统代理状态未知");
            }
        };
        let enabled = match key.get_value::<u32, _>("ProxyEnable") {
            Ok(value) => value != 0,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => {
                return Err(error).context("无法读取系统代理 ProxyEnable，状态未知");
            }
        };
        let server = match key.get_value::<String, _>("ProxyServer") {
            Ok(value) => Some(value).filter(|value| !value.trim().is_empty()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error).context("无法读取系统代理 ProxyServer，状态未知");
            }
        };
        Ok(SystemProxyStatus {
            supported: true,
            enabled,
            server,
        })
    }

    pub fn enable(address: &str, bypass: &[String]) -> Result<()> {
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(INTERNET_SETTINGS)
            .context("无法打开当前用户的 Internet Settings 注册表项")?;
        key.set_value("ProxyEnable", &1u32)
            .context("无法启用系统代理")?;
        key.set_value("ProxyServer", &address.to_string())
            .context("无法写入系统代理地址")?;
        if bypass.is_empty() {
            delete_optional(&key, "ProxyOverride")?;
        } else {
            key.set_value("ProxyOverride", &bypass.join(";"))
                .context("无法写入系统代理绕过列表")?;
        }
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
        }))
    }

    pub(super) fn restore_original(original: &OriginalSystemProxy) -> Result<()> {
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(INTERNET_SETTINGS)
            .context("无法打开当前用户的 Internet Settings 注册表项以恢复原配置")?;
        match original.proxy_enable {
            Some(value) => key
                .set_value("ProxyEnable", &value)
                .context("无法恢复系统代理原 ProxyEnable")?,
            None => delete_optional(&key, "ProxyEnable")?,
        }
        match &original.proxy_server {
            Some(value) => key
                .set_value("ProxyServer", value)
                .context("无法恢复系统代理原 ProxyServer")?,
            None => delete_optional(&key, "ProxyServer")?,
        }
        match &original.proxy_override {
            Some(value) => key
                .set_value("ProxyOverride", value)
                .context("无法恢复系统代理原 ProxyOverride")?,
            None => delete_optional(&key, "ProxyOverride")?,
        }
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

#[cfg(not(windows))]
mod platform {
    use anyhow::Result;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    use anyhow::bail;

    use super::{OriginalSystemProxy, SystemProxyStatus};

    #[cfg(target_os = "linux")]
    pub(super) fn capture_original() -> Result<Option<OriginalSystemProxy>> {
        let gnome = super::portable::native_capture_original()?;
        Ok(Some(OriginalSystemProxy {
            gnome: Some(gnome),
            ..Default::default()
        }))
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn capture_original() -> Result<Option<OriginalSystemProxy>> {
        Ok(None)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn restore_original(original: &OriginalSystemProxy) -> Result<()> {
        let Some(gnome) = &original.gnome else {
            anyhow::bail!("GNOME 原配置快照缺失或不完整，未恢复系统代理；请手动检查系统代理设置");
        };
        super::portable::native_restore_original(gnome)
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn restore_original(_original: &OriginalSystemProxy) -> Result<()> {
        anyhow::bail!("当前平台暂不支持恢复系统代理原配置，请手动检查系统代理设置")
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub fn status() -> Result<SystemProxyStatus> {
        super::portable::native_status()
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub fn status() -> Result<SystemProxyStatus> {
        Ok(SystemProxyStatus::default())
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub fn enable(address: &str, bypass: &[String]) -> Result<()> {
        super::portable::native_enable(address, bypass)
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub fn enable(_address: &str, _bypass: &[String]) -> Result<()> {
        bail!("当前平台暂不支持自动设置系统代理，请手动把 HTTP 与 HTTPS 代理指向本应用地址")
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub fn disable() -> Result<()> {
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
    platform::status()
}

/// Point the current user's HTTP and HTTPS proxy at `address` (for example `127.0.0.1:31181`).
pub fn enable(address: &str, bypass: &[String]) -> Result<()> {
    platform::enable(address, bypass)
}

/// Restore direct access for the current user. Other proxy settings are left untouched.
pub fn disable() -> Result<()> {
    platform::disable()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn support_flag_matches_the_implemented_backends() {
        assert_eq!(
            is_supported(),
            cfg!(any(windows, target_os = "macos", target_os = "linux"))
        );
    }

    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    #[test]
    fn unsupported_platform_returns_an_actionable_error() {
        let error = enable("127.0.0.1:31181", &[]).unwrap_err().to_string();
        assert!(error.contains("手动"));
    }
}
