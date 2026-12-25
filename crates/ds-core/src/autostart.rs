//! User-level "run at login" integration (HKCU Run key on Windows only).
//!
//! The registry access is isolated behind the [`AutostartRegistry`] trait so the
//! pure command-line/validation logic and a fake registry can be tested on any
//! platform without touching the real Windows registry. Only a per-user Run
//! value is ever written: no service, no admin/UAC, no machine-wide change.

#[cfg(any(windows, test))]
use anyhow::Context;
use anyhow::{Result, bail};

#[cfg(any(windows, test))]
fn check_delete_result(result: std::io::Result<()>) -> Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("删除当前用户开机自启值失败"),
    }
}

#[cfg(any(windows, test))]
fn check_read_result(result: std::io::Result<String>) -> Result<Option<String>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("读取当前用户开机自启值失败"),
    }
}

/// Build the command line stored in the Run value from an executable path and
/// arguments. The path is quoted and any control characters are rejected.
pub fn command_line(exe_path: &str, args: &[String]) -> Result<String> {
    let trimmed = exe_path.trim();
    if trimmed.is_empty() {
        bail!("可执行文件路径不能为空");
    }
    if trimmed.chars().any(|ch| ch.is_control()) {
        bail!("可执行文件路径包含控制字符");
    }
    #[cfg(windows)]
    {
        if !trimmed.to_ascii_lowercase().ends_with(".exe") {
            bail!("开机自启目标必须是 .exe 可执行文件");
        }
    }
    let mut out = String::new();
    out.push('"');
    out.push_str(trimmed);
    out.push('"');
    for arg in args {
        let arg = arg.trim();
        if arg.is_empty() {
            continue;
        }
        if arg.chars().any(|ch| ch.is_control()) {
            bail!("启动参数包含控制字符");
        }
        out.push(' ');
        // Quote arguments that contain spaces; reject embedded double quotes to
        // avoid breaking the stored command line.
        if arg.contains('"') {
            bail!("启动参数不能包含双引号");
        }
        if arg.contains(' ') {
            out.push('"');
            out.push_str(arg);
            out.push('"');
        } else {
            out.push_str(arg);
        }
    }
    Ok(out)
}

/// What the stored Run value currently looks like relative to the expected one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutostartState {
    /// No Run value exists.
    Disabled,
    /// The Run value exactly matches what this application would write.
    EnabledCurrent,
    /// The Run value exists but points at a different path/arguments.
    EnabledOther(String),
}

/// Determine the state from the current Run value and the desired command line.
pub fn classify(current: Option<&str>, desired: &str) -> AutostartState {
    match current {
        None => AutostartState::Disabled,
        Some(value) if value == desired => AutostartState::EnabledCurrent,
        Some(value) => AutostartState::EnabledOther(value.to_string()),
    }
}

/// The action the UI should take to reconcile the Run value with the desired
/// state, plus an optional warning about an existing mismatched entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutostartPlan {
    Nothing,
    Write,
    Delete,
    /// An existing entry points elsewhere; the user must confirm before it is
    /// overwritten (this plans the overwrite, callers must preview it).
    Overwrite {
        existing: String,
    },
}

pub fn plan(current: Option<&str>, desired: &str, want_enabled: bool) -> AutostartPlan {
    let state = classify(current, desired);
    match (want_enabled, state) {
        (true, AutostartState::Disabled) => AutostartPlan::Write,
        (true, AutostartState::EnabledCurrent) => AutostartPlan::Nothing,
        (true, AutostartState::EnabledOther(existing)) => AutostartPlan::Overwrite { existing },
        (false, AutostartState::Disabled) => AutostartPlan::Nothing,
        (false, AutostartState::EnabledCurrent) => AutostartPlan::Delete,
        (false, AutostartState::EnabledOther(_)) => AutostartPlan::Nothing,
    }
}

/// Name of the per-user Run value this application owns.
pub const VALUE_NAME: &str = "DevSidecarGPUI";

#[cfg(windows)]
mod platform {
    use anyhow::{Context, Result};
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};

    use super::{AutostartRegistry, AutostartState, VALUE_NAME, check_delete_result, classify};

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    pub struct WindowsRunRegistry;

    impl AutostartRegistry for WindowsRunRegistry {
        fn read(&self) -> Result<Option<String>> {
            let key = match RegKey::predef(HKEY_CURRENT_USER).open_subkey(RUN_KEY) {
                Ok(key) => key,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => {
                    return Err(error).context("无法打开当前用户的启动项注册表项");
                }
            };
            super::check_read_result(key.get_value::<String, _>(VALUE_NAME))
        }

        fn write(&self, value: &str) -> Result<()> {
            let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
                .create_subkey(RUN_KEY)
                .context("无法打开当前用户的启动项注册表项")?;
            key.set_value(VALUE_NAME, &value.to_string())
                .context("无法写入开机自启注册表项")
        }

        fn delete(&self) -> Result<()> {
            let key = RegKey::predef(HKEY_CURRENT_USER)
                .open_subkey_with_flags(RUN_KEY, winreg::enums::KEY_ALL_ACCESS)
                .context("无法打开当前用户的启动项注册表项")?;
            check_delete_result(key.delete_value(VALUE_NAME))
        }
    }

    pub fn registry() -> WindowsRunRegistry {
        WindowsRunRegistry
    }

    pub fn is_supported() -> bool {
        true
    }

    /// Read and classify the current Run value against `desired`.
    pub fn state(desired: &str) -> Result<AutostartState> {
        let current = <WindowsRunRegistry as AutostartRegistry>::read(&WindowsRunRegistry)?;
        Ok(classify(current.as_deref(), desired))
    }
}

#[cfg(not(windows))]
mod platform {
    use anyhow::{Result, bail};

    use super::AutostartRegistry;

    pub struct UnsupportedRegistry;

    impl AutostartRegistry for UnsupportedRegistry {
        fn read(&self) -> Result<Option<String>> {
            Ok(None)
        }
        fn write(&self, _value: &str) -> Result<()> {
            bail!("当前平台不支持开机自启（仅 Windows 用户级 Run 项）")
        }
        fn delete(&self) -> Result<()> {
            Ok(())
        }
    }

    pub fn registry() -> UnsupportedRegistry {
        UnsupportedRegistry
    }

    pub fn is_supported() -> bool {
        false
    }

    pub fn state(_desired: &str) -> Result<super::AutostartState> {
        Ok(super::AutostartState::Disabled)
    }
}

pub use platform::{is_supported, registry, state};

/// Minimal registry abstraction so tests can use an in-memory fake.
pub trait AutostartRegistry {
    fn read(&self) -> Result<Option<String>>;
    fn write(&self, value: &str) -> Result<()>;
    fn delete(&self) -> Result<()>;
}

/// Apply a plan against a registry backend.
pub fn apply(registry: &dyn AutostartRegistry, plan: &AutostartPlan, desired: &str) -> Result<()> {
    match plan {
        AutostartPlan::Nothing => Ok(()),
        AutostartPlan::Write => registry.write(desired),
        AutostartPlan::Delete => registry.delete(),
        AutostartPlan::Overwrite { .. } => registry.write(desired),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    #[test]
    fn command_line_quotes_path_and_rejects_bad_input() {
        let line = command_line(r"C:\apps\dev-sidecar-gpui.exe", &args(&["--minimized"])).unwrap();
        assert_eq!(line, r#""C:\apps\dev-sidecar-gpui.exe" --minimized"#);
        let spaced = command_line(r"C:\apps\a b.exe", &args(&["--x", "y z"])).unwrap();
        assert_eq!(spaced, r#""C:\apps\a b.exe" --x "y z""#);
        assert!(command_line("", &[]).is_err());
        assert!(command_line("bad\r\npath.exe", &[]).is_err());
        assert!(command_line("x.exe", &args(&["a\"b"])).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn non_exe_is_rejected_on_windows() {
        assert!(command_line(r"C:\apps\prog.bat", &[]).is_err());
    }

    #[test]
    fn classify_detects_disabled_current_and_other() {
        assert_eq!(classify(None, "x"), AutostartState::Disabled);
        assert_eq!(classify(Some("x"), "x"), AutostartState::EnabledCurrent);
        assert!(matches!(
            classify(Some("y"), "x"),
            AutostartState::EnabledOther(ref v) if v == "y"
        ));
    }

    #[test]
    fn plan_covers_enable_disable_and_old_path() {
        assert_eq!(plan(None, "x", true), AutostartPlan::Write);
        assert_eq!(plan(Some("x"), "x", true), AutostartPlan::Nothing);
        assert_eq!(
            plan(Some("old"), "x", true),
            AutostartPlan::Overwrite {
                existing: "old".into()
            }
        );
        assert_eq!(plan(Some("x"), "x", false), AutostartPlan::Delete);
        assert_eq!(plan(None, "x", false), AutostartPlan::Nothing);
        // Disabling must not delete an entry that points elsewhere.
        assert_eq!(plan(Some("old"), "x", false), AutostartPlan::Nothing);
    }

    struct MemoryRegistry {
        value: Mutex<Option<String>>,
    }
    impl AutostartRegistry for MemoryRegistry {
        fn read(&self) -> Result<Option<String>> {
            Ok(self.value.lock().unwrap().clone())
        }
        fn write(&self, value: &str) -> Result<()> {
            *self.value.lock().unwrap() = Some(value.to_string());
            Ok(())
        }
        fn delete(&self) -> Result<()> {
            *self.value.lock().unwrap() = None;
            Ok(())
        }
    }

    #[test]
    fn apply_is_idempotent_and_reversible() {
        let registry = MemoryRegistry {
            value: Mutex::new(None),
        };
        let desired = r#""C:\apps\app.exe""#;
        assert_eq!(
            plan(registry.read().unwrap().as_deref(), desired, true),
            AutostartPlan::Write
        );
        apply(&registry, &AutostartPlan::Write, desired).unwrap();
        assert_eq!(registry.read().unwrap().as_deref(), Some(desired));
        assert_eq!(
            plan(registry.read().unwrap().as_deref(), desired, true),
            AutostartPlan::Nothing
        );
        assert_eq!(
            plan(registry.read().unwrap().as_deref(), desired, false),
            AutostartPlan::Delete
        );
        apply(&registry, &AutostartPlan::Delete, desired).unwrap();
        assert_eq!(registry.read().unwrap(), None);
    }

    #[test]
    fn delete_ignores_only_not_found_and_propagates_permission_errors() {
        assert!(check_delete_result(Ok(())).is_ok());
        assert!(
            check_delete_result(Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "missing"
            )))
            .is_ok()
        );
        let error = check_delete_result(Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "access denied",
        )))
        .unwrap_err();
        let rendered = format!("{error:#}");
        assert!(rendered.contains("删除当前用户开机自启值失败"));
        assert!(rendered.contains("access denied"));
    }

    #[test]
    fn read_only_treats_not_found_as_absent_and_propagates_other_errors() {
        assert_eq!(
            check_read_result(Ok(r#""C:\apps\app.exe""#.into())).unwrap(),
            Some(r#""C:\apps\app.exe""#.to_string())
        );
        assert_eq!(
            check_read_result(Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "missing value",
            )))
            .unwrap(),
            None
        );
        for kind in [
            std::io::ErrorKind::PermissionDenied,
            std::io::ErrorKind::InvalidData,
        ] {
            let error = check_read_result(Err(std::io::Error::new(kind, "registry denied")))
                .unwrap_err();
            let rendered = format!("{error:#}");
            assert!(rendered.contains("读取当前用户开机自启值失败"));
            assert!(rendered.contains("registry denied"));
        }
    }
}
