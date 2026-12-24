//! Explicit, reversible proxy and package-source configuration for local developer tools.
//!
//! Only user-level configuration is managed: `~/.gitconfig` (through `git config
//! --file`), `~/.npmrc`, and the per-user pip INI file. Every apply stores a snapshot
//! in the dev-sidecar home directory so restore can put back exactly what existed
//! before. If a managed file is edited after apply, restore refuses to overwrite it.

use std::{
    env,
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

const STATE_VERSION: u32 = 2;
const LEGACY_STATE_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Git,
    Npm,
    Pip,
}

impl Tool {
    pub const ALL: [Self; 3] = [Self::Git, Self::Npm, Self::Pip];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Npm => "npm",
            Self::Pip => "pip",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellFlavor {
    PowerShell,
    Cmd,
}

impl ShellFlavor {
    pub const fn label(self) -> &'static str {
        match self {
            Self::PowerShell => "PowerShell",
            Self::Cmd => "cmd",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolchainState {
    /// No backing configuration snapshot exists.
    NotApplied,
    /// The configuration still exactly matches what this app wrote.
    Applied,
    /// The file matches neither the applied content nor the original snapshot.
    Modified,
    /// The managed state or current config could not be inspected safely.
    Invalid(String),
}

#[derive(Debug, Clone)]
pub struct ToolchainStatus {
    pub tool: Tool,
    pub config_path: PathBuf,
    pub state: ToolchainState,
    pub applied_proxy: Option<String>,
    pub applied_source: Option<String>,
    /// Sanitized package source observed in the current file, even when not applied by this app.
    pub observed_source: Option<String>,
    pub config_exists: bool,
}

#[derive(Debug, Clone)]
struct ToolchainPaths {
    git_config: PathBuf,
    npmrc: PathBuf,
    pip_config: PathBuf,
}

impl ToolchainPaths {
    fn for_current_user() -> Self {
        let home = env::var_os("USERPROFILE")
            .filter(|value| !value.is_empty())
            .or_else(|| env::var_os("HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));

        #[cfg(windows)]
        let pip_config = env::var_os("APPDATA")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join("pip")
            .join("pip.ini");

        #[cfg(not(windows))]
        let pip_config = env::var_os("XDG_CONFIG_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("pip")
            .join("pip.conf");

        Self {
            git_config: home.join(".gitconfig"),
            npmrc: home.join(".npmrc"),
            pip_config,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolState {
    version: u32,
    tool: String,
    config_path: String,
    #[serde(default)]
    proxy_url: Option<String>,
    #[serde(default)]
    package_source: Option<String>,
    /// Exact text before the first apply; `None` means the file did not exist.
    original: Option<String>,
    applied_sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyToolStateV1 {
    version: u32,
    tool: String,
    config_path: String,
    proxy_url: String,
    original: Option<String>,
    applied_sha256: String,
}

#[derive(Debug, Deserialize)]
struct StateVersionProbe {
    version: u32,
}

enum SettingValue {
    Proxy(String),
    PackageSource(String),
}

/// Manages user-level proxy settings for Git, npm and pip, plus npm/pip package sources.
#[derive(Debug, Clone)]
pub struct ToolchainManager {
    state_dir: PathBuf,
    paths: ToolchainPaths,
}

/// Held for the full read-check-write transaction; dropping it releases both
/// the in-process mutex and the cross-process file lock.
struct OperationLock {
    _file: fs::File,
}

impl ToolchainManager {
    /// Create a manager whose snapshots live under `<app_home>/toolchain`.
    pub fn new(app_home: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: app_home.into().join("toolchain"),
            paths: ToolchainPaths::for_current_user(),
        }
    }

    #[cfg(test)]
    fn with_paths(app_home: PathBuf, paths: ToolchainPaths) -> Self {
        Self {
            state_dir: app_home.join("toolchain"),
            paths,
        }
    }

    pub fn config_path(&self, tool: Tool) -> &Path {
        match tool {
            Tool::Git => &self.paths.git_config,
            Tool::Npm => &self.paths.npmrc,
            Tool::Pip => &self.paths.pip_config,
        }
    }

    fn state_path(&self, tool: Tool) -> PathBuf {
        self.state_dir.join(format!("{}.json", tool.key()))
    }

    fn acquire_operation_lock(&self) -> Result<OperationLock> {
        fs::create_dir_all(&self.state_dir).with_context(|| {
            format!(
                "无法创建工具配置快照目录 {}",
                self.state_dir.display()
            )
        })?;
        let path = self.state_dir.join(".operations.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("无法打开工具配置操作锁 {}", path.display()))?;
        file.lock()
            .with_context(|| format!("无法获取工具配置操作锁 {}", path.display()))?;
        restrict_private_permissions(&path);
        Ok(OperationLock { _file: file })
    }

    pub fn inspect_all(&self) -> Vec<ToolchainStatus> {
        Tool::ALL
            .into_iter()
            .map(|tool| self.inspect(tool))
            .collect()
    }

    /// Inspect a tool without changing files. An unreadable snapshot is surfaced as
    /// `Invalid` rather than treated as an empty state.
    pub fn inspect(&self, tool: Tool) -> ToolchainStatus {
        let config_path = self.config_path(tool).to_path_buf();
        let config_exists = config_path.exists();
        let current = read_config(&config_path);
        let observed_source = current
            .as_ref()
            .ok()
            .and_then(|text| observe_package_source(tool, text.as_deref()));
        let (state, applied_proxy, applied_source) = match self.load_state(tool) {
            Err(error) => (ToolchainState::Invalid(format!("{error:#}")), None, None),
            Ok(None) => (ToolchainState::NotApplied, None, None),
            Ok(Some(saved)) => match &current {
                Err(error) => (ToolchainState::Invalid(format!("{error:#}")), None, None),
                Ok(current) => {
                    let current_hash = current.as_deref().map(|text| sha256_hex(text.as_bytes()));
                    if current_hash.as_deref() == Some(saved.applied_sha256.as_str()) {
                        (
                            ToolchainState::Applied,
                            saved.proxy_url,
                            saved.package_source,
                        )
                    } else if snapshots_equal(current, &saved.original) {
                        // The user already put the file back (or apply was a no-op).
                        (ToolchainState::NotApplied, None, None)
                    } else {
                        (
                            ToolchainState::Modified,
                            saved.proxy_url,
                            saved.package_source,
                        )
                    }
                }
            },
        };
        ToolchainStatus {
            tool,
            config_path,
            state,
            applied_proxy,
            applied_source,
            observed_source,
            config_exists,
        }
    }

    /// Write the local proxy into one tool's user-level configuration.
    ///
    /// The first successful apply records the original text. A later apply may update
    /// the proxy address (for example after changing the listening port), but only while
    /// the file still matches either the previous applied content or the original.
    pub fn apply(&self, tool: Tool, proxy_url: &str) -> Result<()> {
        let proxy_url = normalize_proxy_url(proxy_url)?;
        self.apply_setting(tool, SettingValue::Proxy(proxy_url))
    }

    /// Switch npm's user `registry` or pip's `[global] index-url` to an HTTPS source.
    ///
    /// This shares the original snapshot with proxy settings: applying one never removes
    /// the other, and `restore` returns the whole file to its pre-application content.
    pub fn set_package_source(&self, tool: Tool, source_url: &str) -> Result<()> {
        if tool == Tool::Git {
            bail!("Git 集成仅管理本地代理，不支持切换包源");
        }
        let source_url = normalize_package_source_url(source_url)?;
        self.apply_setting(tool, SettingValue::PackageSource(source_url))
    }

    fn apply_setting(&self, tool: Tool, setting: SettingValue) -> Result<()> {
        let _guard = lock_operations();
        let _file_guard = self.acquire_operation_lock()?;
        let path = self.config_path(tool).to_path_buf();
        let before = read_config(&path)?;
        let existing = self.load_state(tool)?;

        let (original, mut proxy_url, mut package_source) = match existing {
            None => (before.clone(), None, None),
            Some(saved) => {
                let current_matches_applied = before
                    .as_deref()
                    .map(|text| sha256_hex(text.as_bytes()))
                    .as_deref()
                    == Some(saved.applied_sha256.as_str());
                if current_matches_applied {
                    (saved.original, saved.proxy_url, saved.package_source)
                } else if snapshots_equal(&before, &saved.original) {
                    (before.clone(), None, None)
                } else {
                    bail!(
                        "{} 的配置在应用后已被修改，未覆盖。请先检查该文件；确认后可手动移除其中的受管代理/包源项并删除快照 {} 再重试",
                        path.display(),
                        self.state_path(tool).display()
                    );
                }
            }
        };
        let write_result = match &setting {
            SettingValue::Proxy(url) => {
                proxy_url = Some(url.clone());
                self.write_proxy(tool, &path, before.as_deref(), url)
            }
            SettingValue::PackageSource(url) => {
                package_source = Some(url.clone());
                self.write_package_source(tool, &path, before.as_deref(), url)
            }
        };
        if let Err(error) = write_result {
            return Err(rollback_error(&path, before.as_deref(), error));
        }

        let after = match read_config(&path) {
            Ok(Some(text)) => text,
            Ok(None) => {
                let error = anyhow!("{} 写入后未找到配置文件", path.display());
                return Err(rollback_error(&path, before.as_deref(), error));
            }
            Err(error) => return Err(rollback_error(&path, before.as_deref(), error)),
        };

        let saved = ToolState {
            version: STATE_VERSION,
            tool: tool.key().to_string(),
            config_path: path.to_string_lossy().into_owned(),
            proxy_url,
            package_source,
            original: original.clone(),
            applied_sha256: sha256_hex(after.as_bytes()),
        };
        if let Err(error) = self.save_state(tool, &saved) {
            return Err(rollback_error(&path, before.as_deref(), error));
        }
        Ok(())
    }

    /// Restore exactly what existed before the first apply. Refuses to overwrite a
    /// configuration that was changed outside this app after apply.
    pub fn restore(&self, tool: Tool) -> Result<()> {
        let _guard = lock_operations();
        let _file_guard = self.acquire_operation_lock()?;
        let Some(saved) = self.load_state(tool)? else {
            bail!("没有找到可恢复的工具配置快照，无需恢复");
        };
        let path = self.config_path(tool).to_path_buf();
        let current = read_config(&path)?;

        if snapshots_equal(&current, &saved.original) {
            // Already at the original content (for example after a manual cleanup).
            self.remove_state(tool)?;
            return Ok(());
        }

        let current_hash = current.as_deref().map(|text| sha256_hex(text.as_bytes()));
        if current_hash.as_deref() != Some(saved.applied_sha256.as_str()) {
            bail!(
                "{} 在应用后已被修改，未自动覆盖。请检查该文件并手动移除其中的本地代理项，再删除快照 {}",
                path.display(),
                self.state_path(tool).display()
            );
        }

        write_snapshot(&path, saved.original.as_deref())
            .with_context(|| format!("恢复 {} 失败", path.display()))?;
        self.remove_state(tool)
            .context("配置文件已恢复，但清理工具配置快照失败；请保留快照并重试")
    }

    /// Remove only the local proxy keys written by this app while keeping an
    /// explicitly applied package source. Returns whether proxy keys were cleared.
    ///
    /// The original snapshot is retained when a package source must stay managed;
    /// a later [`Self::restore`] still returns the whole file to its first baseline.
    pub fn clear_proxy(&self, tool: Tool) -> Result<bool> {
        let _guard = lock_operations();
        let _file_guard = self.acquire_operation_lock()?;
        let Some(mut saved) = self.load_state(tool)? else {
            return Ok(false);
        };
        if saved.proxy_url.is_none() {
            return Ok(false);
        }
        let path = self.config_path(tool).to_path_buf();
        let before = read_config(&path)?;

        if snapshots_equal(&before, &saved.original) {
            // The proxy keys are already gone. Drop stale bookkeeping without writing.
            self.remove_state(tool)?;
            return Ok(false);
        }
        let current_hash = before.as_deref().map(|text| sha256_hex(text.as_bytes()));
        if current_hash.as_deref() != Some(saved.applied_sha256.as_str()) {
            bail!(
                "{} 在应用后已被修改，未自动移除本地代理项。请检查该文件并手动清理，再删除快照 {}",
                path.display(),
                self.state_path(tool).display()
            );
        }

        if let Some(source) = saved.package_source.clone() {
            if let Err(error) =
                self.write_package_source(tool, &path, saved.original.as_deref(), &source)
            {
                return Err(rollback_error(&path, before.as_deref(), error));
            }
            let after = match read_config(&path) {
                Ok(Some(text)) => text,
                Ok(None) => {
                    let error = anyhow!("{} 移除代理后未找到配置文件", path.display());
                    return Err(rollback_error(&path, before.as_deref(), error));
                }
                Err(error) => return Err(rollback_error(&path, before.as_deref(), error)),
            };
            saved.proxy_url = None;
            saved.applied_sha256 = sha256_hex(after.as_bytes());
            if let Err(error) = self.save_state(tool, &saved) {
                return Err(rollback_error(&path, before.as_deref(), error));
            }
            return Ok(true);
        }

        write_snapshot(&path, saved.original.as_deref())
            .with_context(|| format!("移除 {} 的本地代理配置失败", path.display()))?;
        self.remove_state(tool)
            .context("已移除本地代理项，但清理工具配置快照失败；请保留快照并重试")?;
        Ok(true)
    }

    fn write_proxy(
        &self,
        tool: Tool,
        path: &Path,
        before: Option<&str>,
        proxy_url: &str,
    ) -> Result<()> {
        match tool {
            Tool::Git => {
                write_git_setting(path, "http.proxy", proxy_url)?;
                write_git_setting(path, "https.proxy", proxy_url)
            }
            Tool::Npm => {
                let updated = set_npmrc_proxy(before.unwrap_or(""), proxy_url);
                write_text_config(path, &updated)
            }
            Tool::Pip => {
                let updated = set_pip_proxy(before.unwrap_or(""), proxy_url);
                write_text_config(path, &updated)
            }
        }
    }

    fn write_package_source(
        &self,
        tool: Tool,
        path: &Path,
        before: Option<&str>,
        source_url: &str,
    ) -> Result<()> {
        match tool {
            Tool::Git => bail!("Git 集成不管理包源"),
            Tool::Npm => {
                let updated = set_npmrc_values(before.unwrap_or(""), &[("registry", source_url)]);
                write_text_config(path, &updated)
            }
            Tool::Pip => {
                let updated = set_pip_global_value(before.unwrap_or(""), "index-url", source_url);
                write_text_config(path, &updated)
            }
        }
    }

    fn load_state(&self, tool: Tool) -> Result<Option<ToolState>> {
        let path = self.state_path(tool);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("无法读取工具配置快照 {}", path.display()));
            }
        };
        let probe: StateVersionProbe = serde_json::from_str(&text)
            .with_context(|| format!("工具配置快照不是有效的 JSON: {}", path.display()))?;
        let saved = match probe.version {
            LEGACY_STATE_VERSION => {
                let legacy: LegacyToolStateV1 = serde_json::from_str(&text).with_context(|| {
                    format!("旧版工具配置快照不是有效的 v1 JSON: {}", path.display())
                })?;
                if legacy.version != LEGACY_STATE_VERSION {
                    bail!(
                        "旧版工具配置快照版本不一致: {}（期望 {}）",
                        legacy.version,
                        LEGACY_STATE_VERSION
                    );
                }
                ToolState {
                    version: STATE_VERSION,
                    tool: legacy.tool,
                    config_path: legacy.config_path,
                    proxy_url: Some(legacy.proxy_url),
                    package_source: None,
                    original: legacy.original,
                    applied_sha256: legacy.applied_sha256,
                }
            }
            STATE_VERSION => serde_json::from_str(&text)
                .with_context(|| format!("工具配置快照不是有效的 JSON: {}", path.display()))?,
            version => bail!(
                "工具配置快照版本不受支持: {version}（支持 {LEGACY_STATE_VERSION} 与 {STATE_VERSION}）"
            ),
        };
        if saved.tool != tool.key() {
            bail!("工具配置快照类型不匹配: {}", path.display());
        }
        let expected_path = self.config_path(tool).to_string_lossy();
        if saved.config_path.as_str() != expected_path.as_ref() {
            bail!(
                "工具配置快照记录的路径与当前配置路径不一致（{}）；为避免误改，请检查或移走 {}",
                expected_path,
                path.display()
            );
        }
        Ok(Some(saved))
    }

    fn save_state(&self, tool: Tool, saved: &ToolState) -> Result<()> {
        fs::create_dir_all(&self.state_dir)
            .with_context(|| format!("无法创建工具配置快照目录 {}", self.state_dir.display()))?;
        let path = self.state_path(tool);
        let mut text = serde_json::to_string_pretty(saved).context("无法序列化工具配置快照")?;
        text.push('\n');
        write_private_atomic(&path, text.as_bytes())
            .with_context(|| format!("无法原子写入工具配置快照 {}", path.display()))
    }

    fn remove_state(&self, tool: Tool) -> Result<()> {
        let path = self.state_path(tool);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => {
                Err(error).with_context(|| format!("无法删除工具配置快照 {}", path.display()))
            }
        }
    }
}

fn lock_operations() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn normalize_proxy_url(proxy_url: &str) -> Result<String> {
    let trimmed = proxy_url.trim();
    if trimmed.is_empty() {
        bail!("本地代理地址不能为空");
    }
    if trimmed
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        bail!("本地代理地址不能包含空白或控制字符");
    }
    let parsed = Url::parse(trimmed).context("本地代理地址不是有效的 URL")?;
    if parsed.scheme() != "http" {
        bail!("工具代理配置仅支持本地 HTTP 地址（http://主机:端口）");
    }
    if parsed.host_str().is_none() || parsed.port().is_none() {
        bail!("本地代理地址必须包含主机和端口");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("本地代理地址不接受内嵌用户名或密码");
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        bail!("本地代理地址不能包含查询串或片段");
    }
    if !parsed.path().is_empty() && parsed.path() != "/" {
        bail!("本地代理地址不能包含路径");
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

fn normalize_package_source_url(source_url: &str) -> Result<String> {
    let trimmed = source_url.trim();
    if trimmed.is_empty() {
        bail!("包源地址不能为空");
    }
    if trimmed
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        bail!("包源地址不能包含空白或控制字符");
    }
    let parsed = Url::parse(trimmed).context("包源地址不是有效的 URL")?;
    if parsed.scheme() != "https" {
        bail!("包源切换仅接受 https:// 地址");
    }
    if parsed.host_str().is_none() {
        bail!("包源地址必须包含主机名");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("包源地址不接受内嵌用户名或密码");
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        bail!("包源地址不能包含查询串或片段");
    }
    Ok(trimmed.to_string())
}

/// Build a copy-only, process-scoped environment snippet for npm/pip's package source.
///
/// This function only formats text: it never writes files, environment variables, or the
/// registry, and it never executes a shell. The URL goes through the same HTTPS/no-credentials/
/// no-query validation as a persisted package source, then through a stricter shell-safe ASCII
/// allowlist so neither PowerShell nor cmd quoting can be escaped. Only the package-source
/// variable is emitted; proxy variables and persistent automation are intentionally out of scope.
pub fn package_source_environment_snippet(
    tool: Tool,
    source_url: &str,
    shell: ShellFlavor,
) -> Result<String> {
    let normalized = normalize_package_source_url(source_url)?;
    if normalized.len() > 2048 {
        bail!("包源地址过长，无法生成临时环境片段");
    }
    if !normalized.bytes().all(|byte| {
        byte.is_ascii_alphanumeric()
            || matches!(byte, b':' | b'/' | b'.' | b'_' | b'~' | b'-' | b'+')
    }) {
        bail!("包源地址包含无法安全写入 shell 临时片段的字符");
    }
    let variable = match tool {
        Tool::Npm => "NPM_CONFIG_REGISTRY",
        Tool::Pip => "PIP_INDEX_URL",
        Tool::Git => bail!("Git 不使用包源环境变量片段"),
    };
    Ok(match shell {
        ShellFlavor::PowerShell => format!("$env:{variable} = '{normalized}'"),
        ShellFlavor::Cmd => format!("set \"{variable}={normalized}\""),
    })
}

fn observe_package_source(tool: Tool, current: Option<&str>) -> Option<String> {
    let text = current?;
    let raw = match tool {
        Tool::Git => return None,
        Tool::Npm => npmrc_registry(text)?,
        Tool::Pip => pip_global_index_url(text)?,
    };
    display_package_source(raw)
}

fn npmrc_registry(original: &str) -> Option<&str> {
    original.lines().find_map(|line| {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') || trimmed.starts_with(';') {
            return None;
        }
        let (key, value) = line.split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("registry")
            .then(|| unquote_setting(value))
            .filter(|value| !value.is_empty())
    })
}

fn pip_global_index_url(original: &str) -> Option<&str> {
    let mut section = String::new();
    for line in original.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase();
            continue;
        }
        if section != "global" || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        let content = line.trim_start();
        let Some(delimiter) = content.find(['=', ':']) else {
            continue;
        };
        let key = content[..delimiter].trim();
        if !key.eq_ignore_ascii_case("index-url") && !key.eq_ignore_ascii_case("index_url") {
            continue;
        }
        let value = unquote_setting(&content[delimiter + 1..]);
        if !value.is_empty() {
            return Some(value);
        }
    }
    None
}

fn unquote_setting(value: &str) -> &str {
    let value = value.trim();
    if value.len() >= 2 {
        let bytes = value.as_bytes();
        if (bytes[0] == b'"' && bytes[value.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[value.len() - 1] == b'\'')
        {
            return value[1..value.len() - 1].trim();
        }
    }
    value
}

fn display_package_source(raw: &str) -> Option<String> {
    let raw = unquote_setting(raw);
    if raw.is_empty()
        || raw
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return None;
    }
    let parsed = Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?;
    let mut shown = format!("{}://{host}", parsed.scheme());
    if let Some(port) = parsed.port() {
        shown.push_str(&format!(":{port}"));
    }
    shown.push_str(parsed.path());
    let hidden = !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some();
    if hidden {
        shown.push_str("（已隐藏凭据/参数）");
    }
    Some(shown)
}

fn read_config(path: &Path) -> Result<Option<String>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("无法读取配置文件 {}", path.display()));
        }
    };
    let text = String::from_utf8(bytes)
        .map_err(|_| anyhow!("配置文件不是有效的 UTF-8 文本: {}", path.display()))?;
    Ok(Some(text))
}

fn snapshots_equal(left: &Option<String>, right: &Option<String>) -> bool {
    left == right
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn write_text_config(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("无法创建配置目录 {}", parent.display()))?;
    }
    fs::write(path, content).with_context(|| format!("无法写入配置文件 {}", path.display()))
}

fn write_snapshot(path: &Path, snapshot: Option<&str>) -> Result<()> {
    match snapshot {
        Some(content) => write_text_config(path, content),
        None => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => {
                Err(error).with_context(|| format!("无法删除新建的配置文件 {}", path.display()))
            }
        },
    }
}

fn rollback_error(path: &Path, before: Option<&str>, cause: anyhow::Error) -> anyhow::Error {
    match write_snapshot(path, before) {
        Ok(()) => cause.context(format!("操作未完成，已回滚 {}", path.display())),
        Err(rollback) => anyhow!(
            "操作失败且回滚 {} 失败：{cause:#}；回滚错误：{rollback:#}",
            path.display()
        ),
    }
}

fn write_git_setting(path: &Path, key: &str, value: &str) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("无法创建 Git 配置目录 {}", parent.display()))?;
    }
    let mut command = Command::new("git");
    command
        .arg("config")
        .arg("--file")
        .arg(path)
        .arg("--replace-all")
        .arg(key)
        .arg(value)
        .stdin(Stdio::null());
    hide_console(&mut command);
    let output = command.output().map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            anyhow!("未检测到 git 命令，请先安装 Git 并加入 PATH，配置尚未修改")
        } else {
            anyhow!(error).context("无法启动 git config")
        }
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        bail!(
            "git config 写入 {key} 失败（退出码 {}）{}",
            output
                .status
                .code()
                .map_or_else(|| "unknown".to_string(), |code| code.to_string()),
            if detail.is_empty() {
                String::new()
            } else {
                format!("：{detail}")
            }
        );
    }
    Ok(())
}

fn hide_console(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: keep helper processes from flashing a console behind the GUI.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

fn split_line_ending(line: &str) -> (&str, &str) {
    if let Some(content) = line.strip_suffix("\r\n") {
        (content, "\r\n")
    } else if let Some(content) = line.strip_suffix('\n') {
        (content, "\n")
    } else {
        (line, "")
    }
}

fn set_npmrc_proxy(original: &str, proxy_url: &str) -> String {
    set_npmrc_values(
        original,
        &[("proxy", proxy_url), ("https-proxy", proxy_url)],
    )
}

fn set_npmrc_values(original: &str, entries: &[(&str, &str)]) -> String {
    let eol = if original.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut seen = vec![false; entries.len()];
    let mut output = String::with_capacity(original.len() + 128);

    for line in original.split_inclusive('\n') {
        let (content, ending) = split_line_ending(line);
        let trimmed = content.trim_start();
        let managed = if trimmed.starts_with('#') || trimmed.starts_with(';') {
            None
        } else {
            content.split_once('=').and_then(|(key, _)| {
                let key = key.trim().to_ascii_lowercase();
                entries
                    .iter()
                    .position(|(candidate, _)| candidate.eq_ignore_ascii_case(&key))
            })
        };
        if let Some(index) = managed {
            // Keep one canonical entry and drop later duplicates so a duplicate
            // cannot silently override the proxy or package source we write.
            if !seen[index] {
                output.push_str(entries[index].0);
                output.push('=');
                output.push_str(entries[index].1);
                output.push_str(ending);
                seen[index] = true;
            }
        } else {
            output.push_str(line);
        }
    }

    for (index, (key, value)) in entries.iter().enumerate() {
        if !seen[index] {
            if !output.is_empty() && !output.ends_with('\n') {
                output.push_str(eol);
            }
            output.push_str(key);
            output.push('=');
            output.push_str(value);
            output.push_str(eol);
        }
    }
    output
}

fn pip_key(content: &str) -> Option<&str> {
    let trimmed = content.trim_start();
    let delimiter = trimmed.find(['=', ':'])?;
    Some(trimmed[..delimiter].trim())
}

fn set_pip_proxy(original: &str, proxy_url: &str) -> String {
    set_pip_global_value(original, "proxy", proxy_url)
}

fn set_pip_global_value(original: &str, managed_key: &str, value: &str) -> String {
    let eol = if original.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut output = String::with_capacity(original.len() + 128);
    let mut section = String::new();
    let mut inserted = false;
    let mut saw_global = false;

    for line in original.split_inclusive('\n') {
        let (content, ending) = split_line_ending(line);
        let trimmed = content.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase();
            output.push_str(line);
            if section == "global" && !saw_global {
                saw_global = true;
                if ending.is_empty() {
                    output.push_str(eol);
                }
                output.push_str(managed_key);
                output.push_str(" = ");
                output.push_str(value);
                output.push_str(eol);
                inserted = true;
            }
            continue;
        }

        let is_comment = trimmed.starts_with('#') || trimmed.starts_with(';');
        if section == "global"
            && !is_comment
            && pip_key(content).is_some_and(|key| key.eq_ignore_ascii_case(managed_key))
        {
            if !inserted {
                output.push_str(managed_key);
                output.push_str(" = ");
                output.push_str(value);
                if ending.is_empty() {
                    output.push_str(eol);
                } else {
                    output.push_str(ending);
                }
                inserted = true;
            }
            continue;
        }
        output.push_str(line);
    }

    if !inserted {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push_str(eol);
        }
        if !output.is_empty() {
            output.push_str(eol);
        }
        output.push_str("[global]");
        output.push_str(eol);
        output.push_str(managed_key);
        output.push_str(" = ");
        output.push_str(value);
        output.push_str(eol);
    }
    output
}

fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("工具配置快照路径没有父目录")?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("snapshot");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp = parent.join(format!(
        ".{file_name}.tmp-{}-{nonce}",
        std::process::id()
    ));
    let result = (|| -> Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temp)
            .with_context(|| format!("无法创建临时快照文件 {}", temp.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("无法写入临时快照文件 {}", temp.display()))?;
        file.sync_all()
            .with_context(|| format!("无法同步临时快照文件 {}", temp.display()))?;
        restrict_private_permissions(&temp);
        fs::rename(&temp, path)
            .with_context(|| format!("无法替换工具配置快照 {}", path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(unix)]
fn restrict_private_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_private_permissions(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            env::temp_dir().join(format!("ds-core-toolchain-{}-{nonce}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn manager_for(root: &Path) -> ToolchainManager {
        ToolchainManager::with_paths(
            root.join("app-home"),
            ToolchainPaths {
                git_config: root.join(".gitconfig"),
                npmrc: root.join(".npmrc"),
                pip_config: root.join("AppData").join("pip").join("pip.ini"),
            },
        )
    }

    fn write_file(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn npmrc_preserves_unrelated_entries_and_restores_exact_original() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();
        let original = "; keep this comment\r\nregistry=https://registry.npmjs.org/\r\nproxy=http://old.proxy:8080\r\n# proxy=commented\r\naudit=false\r\nproxy=http://duplicate:1\r\n";
        write_file(&path, original);

        let proxy = "http://127.0.0.1:45678";
        manager.apply(Tool::Npm, proxy).unwrap();
        let applied = fs::read_to_string(&path).unwrap();
        assert!(applied.contains("proxy=http://127.0.0.1:45678\r\n"));
        assert!(applied.contains("https-proxy=http://127.0.0.1:45678\r\n"));
        assert!(applied.contains("registry=https://registry.npmjs.org/\r\n"));
        assert!(applied.contains("# proxy=commented\r\n"));
        assert!(!applied.contains("old.proxy"));
        assert!(!applied.contains("duplicate:1"));
        assert!(matches!(
            manager.inspect(Tool::Npm).state,
            ToolchainState::Applied
        ));

        manager.restore(Tool::Npm).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(manager.inspect(Tool::Npm).state, ToolchainState::NotApplied);
        assert!(!manager.state_path(Tool::Npm).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn pip_config_creates_missing_file_and_restore_removes_it() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Pip).to_path_buf();
        let proxy = "http://127.0.0.1:45679";

        manager.apply(Tool::Pip, proxy).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[global]\nproxy = http://127.0.0.1:45679\n"
        );
        assert!(matches!(
            manager.inspect(Tool::Pip).state,
            ToolchainState::Applied
        ));

        manager.restore(Tool::Pip).unwrap();
        assert!(!path.exists());
        assert_eq!(manager.inspect(Tool::Pip).state, ToolchainState::NotApplied);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn pip_config_only_touches_global_proxy_and_restores_exact_original() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Pip).to_path_buf();
        let original = "# pip config\r\n[global]\r\nindex-url = https://example.invalid/simple\r\nproxy = http://old.proxy:1\r\n\r\n[install]\r\nproxy = http://install-only:2\r\n";
        write_file(&path, original);

        manager.apply(Tool::Pip, "http://127.0.0.1:45680").unwrap();
        let applied = fs::read_to_string(&path).unwrap();
        assert!(applied.contains("[install]\r\nproxy = http://install-only:2\r\n"));
        assert_eq!(applied.matches("proxy = http://127.0.0.1:45680").count(), 1);
        assert!(!applied.contains("old.proxy"));
        assert!(applied.contains("index-url = https://example.invalid/simple\r\n"));

        manager.restore(Tool::Pip).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn reapply_updates_proxy_but_restore_returns_to_first_snapshot() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();

        manager.apply(Tool::Npm, "http://127.0.0.1:45681").unwrap();
        manager.apply(Tool::Npm, "http://127.0.0.1:45682").unwrap();
        let applied = fs::read_to_string(&path).unwrap();
        assert!(!applied.contains("45681"));
        assert_eq!(applied.matches("45682").count(), 2);
        let status = manager.inspect(Tool::Npm);
        assert_eq!(status.state, ToolchainState::Applied);
        assert_eq!(
            status.applied_proxy.as_deref(),
            Some("http://127.0.0.1:45682")
        );

        manager.restore(Tool::Npm).unwrap();
        assert!(!path.exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn restore_refuses_to_overwrite_a_file_modified_after_apply() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();
        write_file(&path, "registry=https://registry.npmjs.org/\n");

        manager.apply(Tool::Npm, "http://127.0.0.1:45683").unwrap();
        let mut applied = fs::read_to_string(&path).unwrap();
        applied.push_str("audit=false\n");
        fs::write(&path, &applied).unwrap();
        assert_eq!(manager.inspect(Tool::Npm).state, ToolchainState::Modified);

        let error = manager.restore(Tool::Npm).unwrap_err();
        assert!(format!("{error:#}").contains("已被修改"));
        assert_eq!(fs::read_to_string(&path).unwrap(), applied);
        assert!(manager.state_path(Tool::Npm).exists());

        let error = manager
            .apply(Tool::Npm, "http://127.0.0.1:45684")
            .unwrap_err();
        assert!(format!("{error:#}").contains("已被修改"));
        assert_eq!(fs::read_to_string(&path).unwrap(), applied);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn invalid_proxy_urls_are_rejected_without_touching_config() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();
        let original = "registry=https://registry.npmjs.org/\n";
        write_file(&path, original);

        for invalid in [
            "",
            "https://127.0.0.1:45685",
            "http://127.0.0.1",
            "http://user:secret@127.0.0.1:45685",
            "http://127.0.0.1:45685\r\nproxy=http://evil.invalid:1",
            "http://127.0.0.1:45685/path",
        ] {
            assert!(manager.apply(Tool::Npm, invalid).is_err(), "{invalid}");
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
            assert_eq!(manager.inspect(Tool::Npm).state, ToolchainState::NotApplied);
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn corrupt_state_is_reported_and_never_overwritten() {
        let root = temp_root();
        let manager = manager_for(&root);
        let state_path = manager.state_path(Tool::Pip);
        write_file(&state_path, "{ not valid json");

        assert!(matches!(
            manager.inspect(Tool::Pip).state,
            ToolchainState::Invalid(_)
        ));
        assert!(manager.apply(Tool::Pip, "http://127.0.0.1:45686").is_err());
        assert_eq!(fs::read_to_string(&state_path).unwrap(), "{ not valid json");
        assert!(!manager.config_path(Tool::Pip).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn git_config_roundtrip_uses_an_isolated_file() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Git).to_path_buf();
        let original = "[user]\n\tname = Test User\n[http]\n\tsslVerify = true\n";
        write_file(&path, original);

        let proxy = "http://127.0.0.1:45687";
        manager.apply(Tool::Git, proxy).unwrap();
        let applied = fs::read_to_string(&path).unwrap();
        assert!(applied.contains("sslVerify = true"));
        assert!(applied.contains("name = Test User"));
        assert_eq!(applied.matches(proxy).count(), 2);
        let status = manager.inspect(Tool::Git);
        assert_eq!(status.state, ToolchainState::Applied);
        assert_eq!(status.applied_proxy.as_deref(), Some(proxy));

        manager.restore(Tool::Git).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(!manager.state_path(Tool::Git).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn npm_registry_and_proxy_share_one_reversible_snapshot() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();
        let original = "registry=https://old.example/\nproxy=http://old.proxy:8080\nfund=false\n";
        write_file(&path, original);

        manager.apply(Tool::Npm, "http://127.0.0.1:45701").unwrap();
        let after_proxy = fs::read_to_string(&path).unwrap();
        assert!(after_proxy.contains("registry=https://old.example/\n"));
        assert!(after_proxy.contains("proxy=http://127.0.0.1:45701\n"));
        assert!(after_proxy.contains("https-proxy=http://127.0.0.1:45701\n"));

        manager
            .set_package_source(Tool::Npm, "https://registry.npmmirror.com/")
            .unwrap();
        let combined = fs::read_to_string(&path).unwrap();
        assert!(combined.contains("registry=https://registry.npmmirror.com/\n"));
        assert!(combined.contains("proxy=http://127.0.0.1:45701\n"));
        assert!(!combined.contains("old.proxy"));
        let status = manager.inspect(Tool::Npm);
        assert_eq!(status.state, ToolchainState::Applied);
        assert_eq!(
            status.applied_proxy.as_deref(),
            Some("http://127.0.0.1:45701")
        );
        assert_eq!(
            status.applied_source.as_deref(),
            Some("https://registry.npmmirror.com/")
        );

        manager
            .set_package_source(Tool::Npm, "https://registry.npmjs.org/")
            .unwrap();
        let switched = fs::read_to_string(&path).unwrap();
        assert!(switched.contains("registry=https://registry.npmjs.org/\n"));
        assert_eq!(switched.matches("registry=").count(), 1);
        assert!(switched.contains("proxy=http://127.0.0.1:45701\n"));

        manager.restore(Tool::Npm).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(manager.inspect(Tool::Npm).state, ToolchainState::NotApplied);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn pip_source_then_proxy_compose_and_restore_first_snapshot() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Pip).to_path_buf();
        let original = "[global]\r\nindex-url = https://old.example/simple/\r\ntrusted-host = old.example\r\nproxy = http://old.proxy:8080\r\n\r\n[install]\r\nproxy = http://install.proxy:9\r\n";
        write_file(&path, original);

        manager
            .set_package_source(Tool::Pip, "https://pypi.tuna.tsinghua.edu.cn/simple/")
            .unwrap();
        let after_source = fs::read_to_string(&path).unwrap();
        assert!(after_source.contains("index-url = https://pypi.tuna.tsinghua.edu.cn/simple/\r\n"));
        assert!(after_source.contains("proxy = http://old.proxy:8080\r\n"));
        assert!(after_source.contains("trusted-host = old.example\r\n"));
        assert!(after_source.contains("[install]\r\nproxy = http://install.proxy:9\r\n"));

        manager.apply(Tool::Pip, "http://127.0.0.1:45702").unwrap();
        let combined = fs::read_to_string(&path).unwrap();
        assert!(combined.contains("index-url = https://pypi.tuna.tsinghua.edu.cn/simple/\r\n"));
        assert!(combined.contains("proxy = http://127.0.0.1:45702\r\n"));
        assert!(!combined.contains("old.proxy"));
        let status = manager.inspect(Tool::Pip);
        assert_eq!(status.state, ToolchainState::Applied);
        assert_eq!(
            status.applied_source.as_deref(),
            Some("https://pypi.tuna.tsinghua.edu.cn/simple/")
        );
        assert_eq!(
            status.applied_proxy.as_deref(),
            Some("http://127.0.0.1:45702")
        );

        manager.restore(Tool::Pip).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(manager.inspect(Tool::Pip).state, ToolchainState::NotApplied);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn package_source_on_missing_file_and_invalid_urls_are_handled_safely() {
        let root = temp_root();
        let manager = manager_for(&root);
        let npm_path = manager.config_path(Tool::Npm).to_path_buf();
        manager
            .set_package_source(Tool::Npm, "https://registry.npmmirror.com/")
            .unwrap();
        assert_eq!(
            fs::read_to_string(&npm_path).unwrap(),
            "registry=https://registry.npmmirror.com/\n"
        );
        manager.restore(Tool::Npm).unwrap();
        assert!(!npm_path.exists());

        let original = "registry=https://registry.npmjs.org/\n";
        write_file(&npm_path, original);
        for invalid in [
            "",
            "http://registry.npmmirror.com/",
            "https://user:secret@registry.example/",
            "https://registry.example/?token=1",
            "https://registry.example/#fragment",
            "https://registry.example/\nregistry=https://evil.example/",
        ] {
            assert!(
                manager.set_package_source(Tool::Npm, invalid).is_err(),
                "{invalid}"
            );
            assert_eq!(fs::read_to_string(&npm_path).unwrap(), original);
            assert_eq!(manager.inspect(Tool::Npm).state, ToolchainState::NotApplied);
        }
        let error = manager
            .set_package_source(Tool::Git, "https://registry.example/")
            .unwrap_err();
        assert!(format!("{error:#}").contains("不支持切换包源"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn legacy_v1_proxy_snapshot_is_migrated_without_losing_restore_baseline() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();
        let original = "registry=https://registry.npmjs.org/\n";
        write_file(&path, original);
        let proxy = "http://127.0.0.1:45703";
        let applied = set_npmrc_proxy(original, proxy);
        fs::write(&path, &applied).unwrap();
        let legacy = serde_json::json!({
            "version": 1,
            "tool": "npm",
            "config_path": path.to_string_lossy(),
            "proxy_url": proxy,
            "original": original,
            "applied_sha256": sha256_hex(applied.as_bytes()),
        });
        write_file(
            &manager.state_path(Tool::Npm),
            &serde_json::to_string_pretty(&legacy).unwrap(),
        );

        let status = manager.inspect(Tool::Npm);
        assert_eq!(status.state, ToolchainState::Applied);
        assert_eq!(status.applied_proxy.as_deref(), Some(proxy));
        assert_eq!(status.applied_source, None);

        manager
            .set_package_source(Tool::Npm, "https://registry.npmmirror.com/")
            .unwrap();
        let saved: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(manager.state_path(Tool::Npm)).unwrap())
                .unwrap();
        assert_eq!(saved["version"], 2);
        assert_eq!(saved["proxy_url"], proxy);
        assert_eq!(saved["package_source"], "https://registry.npmmirror.com/");
        assert_eq!(saved["original"], original);

        manager.restore(Tool::Npm).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(!manager.state_path(Tool::Npm).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn clear_proxy_restores_original_when_no_package_source_is_managed() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();
        let original = "proxy=http://old.proxy:8080\nfund=false\n";
        write_file(&path, original);
        manager.apply(Tool::Npm, "http://127.0.0.1:45711").unwrap();
        assert!(manager.inspect(Tool::Npm).applied_proxy.is_some());

        assert!(manager.clear_proxy(Tool::Npm).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        let status = manager.inspect(Tool::Npm);
        assert_eq!(status.state, ToolchainState::NotApplied);
        assert_eq!(status.applied_proxy, None);
        assert_eq!(status.applied_source, None);
        assert!(!manager.state_path(Tool::Npm).exists());
        assert!(!manager.clear_proxy(Tool::Npm).unwrap());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn clear_proxy_keeps_explicit_package_source_until_full_restore() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();
        let original = "registry=https://old.example/\nfund=false\n";
        write_file(&path, original);
        manager.apply(Tool::Npm, "http://127.0.0.1:45712").unwrap();
        manager
            .set_package_source(Tool::Npm, "https://registry.npmmirror.com/")
            .unwrap();
        let combined = fs::read_to_string(&path).unwrap();
        assert!(combined.contains("proxy=http://127.0.0.1:45712"));
        assert!(combined.contains("https-proxy=http://127.0.0.1:45712"));

        assert!(manager.clear_proxy(Tool::Npm).unwrap());
        let source_only = fs::read_to_string(&path).unwrap();
        assert_eq!(
            source_only,
            "registry=https://registry.npmmirror.com/\nfund=false\n"
        );
        assert!(!source_only.contains("45712"));
        assert!(!source_only.to_ascii_lowercase().contains("proxy="));
        let status = manager.inspect(Tool::Npm);
        assert_eq!(status.state, ToolchainState::Applied);
        assert_eq!(status.applied_proxy, None);
        assert_eq!(
            status.applied_source.as_deref(),
            Some("https://registry.npmmirror.com/")
        );
        let saved: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(manager.state_path(Tool::Npm)).unwrap())
                .unwrap();
        assert_eq!(saved["version"], 2);
        assert_eq!(saved["proxy_url"], serde_json::Value::Null);
        assert_eq!(saved["package_source"], "https://registry.npmmirror.com/");
        assert_eq!(saved["original"], original);

        assert!(!manager.clear_proxy(Tool::Npm).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), source_only);
        manager.restore(Tool::Npm).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(manager.inspect(Tool::Npm).state, ToolchainState::NotApplied);
        assert!(!manager.state_path(Tool::Npm).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn clear_proxy_refuses_external_edits_and_is_noop_for_source_only_state() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();
        let original = "fund=false\n";
        write_file(&path, original);
        manager.apply(Tool::Npm, "http://127.0.0.1:45713").unwrap();
        let modified = format!("{}custom=true\n", fs::read_to_string(&path).unwrap());
        fs::write(&path, &modified).unwrap();
        let error = manager.clear_proxy(Tool::Npm).unwrap_err();
        assert!(format!("{error:#}").contains("已被修改"));
        assert_eq!(fs::read_to_string(&path).unwrap(), modified);
        assert_eq!(manager.inspect(Tool::Npm).state, ToolchainState::Modified);
        let _ = fs::remove_dir_all(root);

        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();
        manager
            .set_package_source(Tool::Npm, "https://registry.npmmirror.com/")
            .unwrap();
        let source_only = fs::read_to_string(&path).unwrap();
        assert!(!manager.clear_proxy(Tool::Npm).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), source_only);
        let status = manager.inspect(Tool::Npm);
        assert_eq!(status.state, ToolchainState::Applied);
        assert_eq!(status.applied_proxy, None);
        assert_eq!(
            status.applied_source.as_deref(),
            Some("https://registry.npmmirror.com/")
        );
        manager.restore(Tool::Npm).unwrap();
        assert!(!path.exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn inspect_observes_sanitized_npm_and_pip_sources_without_writing() {
        let root = temp_root();
        let manager = manager_for(&root);
        let npm_path = manager.config_path(Tool::Npm).to_path_buf();
        let npm_original =
            "registry = \"https://user:secret@registry.example/pkg?token=abc#frag\"\nfund=false\n";
        write_file(&npm_path, npm_original);
        let status = manager.inspect(Tool::Npm);
        assert_eq!(status.state, ToolchainState::NotApplied);
        let observed = status.observed_source.unwrap();
        assert_eq!(observed, "https://registry.example/pkg（已隐藏凭据/参数）");
        assert!(!observed.contains("secret"));
        assert!(!observed.contains("token"));
        assert!(!observed.contains("frag"));
        assert!(!observed.contains("user:"));
        assert_eq!(fs::read_to_string(&npm_path).unwrap(), npm_original);

        let pip_path = manager.config_path(Tool::Pip).to_path_buf();
        let pip_original = "[install]\nproxy = http://install.proxy:9\n\n[global]\nindex_url = https://mirror.example/simple/\ntimeout = 15\n";
        write_file(&pip_path, pip_original);
        let status = manager.inspect(Tool::Pip);
        assert_eq!(status.state, ToolchainState::NotApplied);
        assert_eq!(
            status.observed_source.as_deref(),
            Some("https://mirror.example/simple/")
        );
        assert_eq!(fs::read_to_string(&pip_path).unwrap(), pip_original);

        write_file(&npm_path, "registry=http://registry.example/npm/\n");
        assert_eq!(
            manager.inspect(Tool::Npm).observed_source.as_deref(),
            Some("http://registry.example/npm/")
        );
        write_file(&npm_path, "registry=${NPM_REGISTRY}\n");
        assert_eq!(manager.inspect(Tool::Npm).observed_source, None);
        let git_path = manager.config_path(Tool::Git).to_path_buf();
        write_file(&git_path, "[http]\n\tproxy = http://old.proxy:8080\n");
        assert_eq!(manager.inspect(Tool::Git).observed_source, None);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn observed_source_tracks_explicit_switch_proxy_clear_and_full_restore() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();
        let original = "registry = https://old.example/npm/\nfund=false\n";
        write_file(&path, original);
        assert_eq!(
            manager.inspect(Tool::Npm).observed_source.as_deref(),
            Some("https://old.example/npm/")
        );
        manager.apply(Tool::Npm, "http://127.0.0.1:45714").unwrap();
        manager
            .set_package_source(Tool::Npm, "https://registry.npmmirror.com/")
            .unwrap();
        let status = manager.inspect(Tool::Npm);
        assert_eq!(status.state, ToolchainState::Applied);
        assert_eq!(
            status.observed_source.as_deref(),
            status.applied_source.as_deref()
        );
        assert_eq!(
            status.observed_source.as_deref(),
            Some("https://registry.npmmirror.com/")
        );

        assert!(manager.clear_proxy(Tool::Npm).unwrap());
        let after_clear = manager.inspect(Tool::Npm);
        assert_eq!(after_clear.state, ToolchainState::Applied);
        assert_eq!(after_clear.applied_proxy, None);
        assert_eq!(
            after_clear.observed_source.as_deref(),
            Some("https://registry.npmmirror.com/")
        );
        assert_eq!(after_clear.observed_source, after_clear.applied_source);

        manager.restore(Tool::Npm).unwrap();
        let restored = manager.inspect(Tool::Npm);
        assert_eq!(restored.state, ToolchainState::NotApplied);
        assert_eq!(
            restored.observed_source.as_deref(),
            Some("https://old.example/npm/")
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn package_source_environment_snippets_are_shell_specific_and_process_scoped() {
        assert_eq!(
            package_source_environment_snippet(
                Tool::Npm,
                "https://registry.npmjs.org/",
                ShellFlavor::PowerShell
            )
            .unwrap(),
            "$env:NPM_CONFIG_REGISTRY = 'https://registry.npmjs.org/'"
        );
        assert_eq!(
            package_source_environment_snippet(
                Tool::Npm,
                "  https://registry.npmmirror.com/  ",
                ShellFlavor::Cmd
            )
            .unwrap(),
            "set \"NPM_CONFIG_REGISTRY=https://registry.npmmirror.com/\""
        );
        assert_eq!(
            package_source_environment_snippet(
                Tool::Pip,
                "https://pypi.org/simple/",
                ShellFlavor::PowerShell
            )
            .unwrap(),
            "$env:PIP_INDEX_URL = 'https://pypi.org/simple/'"
        );
        assert_eq!(
            package_source_environment_snippet(
                Tool::Pip,
                "https://pypi.tuna.tsinghua.edu.cn/simple/",
                ShellFlavor::Cmd
            )
            .unwrap(),
            "set \"PIP_INDEX_URL=https://pypi.tuna.tsinghua.edu.cn/simple/\""
        );
        assert!(
            package_source_environment_snippet(
                Tool::Git,
                "https://registry.npmjs.org/",
                ShellFlavor::PowerShell
            )
            .is_err()
        );
        assert_eq!(ShellFlavor::PowerShell.label(), "PowerShell");
        assert_eq!(ShellFlavor::Cmd.label(), "cmd");
    }

    #[test]
    fn package_source_environment_snippets_reject_unsafe_urls_and_shell_metacharacters() {
        for unsafe_url in [
            "http://registry.npmjs.org/",
            "https://user:secret@registry.example/",
            "https://registry.example/?token=abc",
            "https://registry.example/#fragment",
            "https://registry.example/package%22",
            "https://registry.example/$(echo)",
            "https://registry.example/'quoted'",
            "https://registry.example/`tick`",
            "https://registry.example/a&b",
            "https://registry.example/a|b",
            "https://registry.example/a;b",
            "https://registry.example/a\nb",
        ] {
            assert!(
                package_source_environment_snippet(Tool::Npm, unsafe_url, ShellFlavor::PowerShell)
                    .is_err(),
                "unsafe URL unexpectedly produced a snippet: {unsafe_url:?}"
            );
            assert!(
                package_source_environment_snippet(Tool::Npm, unsafe_url, ShellFlavor::Cmd)
                    .is_err(),
                "unsafe URL unexpectedly produced a cmd snippet: {unsafe_url:?}"
            );
        }
    }

    #[test]
    fn operation_lock_serializes_a_second_manager_until_release() {
        let root = temp_root();
        let home = root.join("home");
        let manager = ToolchainManager::new(home.clone());
        let guard = manager.acquire_operation_lock().unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let other_home = home.clone();
        let handle = std::thread::spawn(move || {
            let other = ToolchainManager::new(other_home);
            let _lock = other.acquire_operation_lock().unwrap();
            sender.send(()).unwrap();
        });
        assert!(
            receiver
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err()
        );
        drop(guard);
        assert!(
            receiver
                .recv_timeout(std::time::Duration::from_secs(5))
                .is_ok()
        );
        handle.join().unwrap();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn private_snapshot_write_is_atomic_and_leaves_no_temp_files() {
        let root = temp_root();
        let state_dir = root.join("toolchain");
        fs::create_dir_all(&state_dir).unwrap();
        let target = state_dir.join("npm.json");
        write_private_atomic(&target, b"first").unwrap();
        write_private_atomic(&target, b"second").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"second".as_slice());
        assert!(fs::read_dir(&state_dir).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".tmp-")
        }));
        let _ = fs::remove_dir_all(root);
    }
}
