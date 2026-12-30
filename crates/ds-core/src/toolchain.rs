//! Explicit, reversible proxy and package-source configuration for local developer tools.
//!
//! Only user-level configuration is managed: `~/.gitconfig` (through `git config
//! --file`), `~/.npmrc`, the per-user pip INI file, Yarn Classic `~/.yarnrc`, and
//! Yarn Berry `~/.yarnrc.yml`. Every apply stores a snapshot in the dev-sidecar
//! home directory so restore can put back exactly what existed before. If a
//! managed file is edited after apply, restore refuses to overwrite it.

use std::{
    env,
    fs::{self, OpenOptions},
    io::{ErrorKind, Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

const STATE_VERSION: u32 = 2;
const LEGACY_STATE_VERSION: u32 = 1;
const INTENT_VERSION: u32 = 1;
/// Bound for one `git config` helper invocation. A stuck git process (for
/// example waiting on a lock file or credential helper) must not block the
/// toolchain worker or hold the operation lock forever.
const GIT_CONFIG_TIMEOUT: Duration = Duration::from_secs(15);
const GIT_CONFIG_OUTPUT_LIMIT: u64 = 1024 * 1024;
/// Maximum size accepted for a managed user-level tool configuration file.
/// Larger files are rejected instead of being read into memory unbounded.
const MAX_TOOL_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
/// Snapshots and transaction intents contain up to two copies of the target
/// text plus JSON escaping, so they get a larger bound than the target itself
/// while still staying bounded.
const MAX_TOOL_STATE_BYTES: u64 = 64 * 1024 * 1024;
static TARGET_TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Git,
    Npm,
    Pip,
    YarnClassic,
    YarnBerry,
}

impl Tool {
    pub const ALL: [Self; 5] = [
        Self::Git,
        Self::Npm,
        Self::Pip,
        Self::YarnClassic,
        Self::YarnBerry,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Npm => "npm",
            Self::Pip => "pip",
            Self::YarnClassic => "yarn-classic",
            Self::YarnBerry => "yarn-berry",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellFlavor {
    PowerShell,
    Cmd,
    Posix,
}

impl ShellFlavor {
    pub const fn label(self) -> &'static str {
        match self {
            Self::PowerShell => "PowerShell",
            Self::Cmd => "cmd",
            Self::Posix => "POSIX",
        }
    }
}

pub type PackageSourcePreset = (&'static str, &'static str, &'static str);

pub const NPM_SOURCE_PRESETS: [PackageSourcePreset; 4] = [
    ("npm 官方源", "https://registry.npmjs.org/", "npmjs"),
    (
        "npmmirror 镜像",
        "https://registry.npmmirror.com/",
        "npmmirror",
    ),
    (
        "腾讯云 npm 镜像",
        "https://mirrors.cloud.tencent.com/npm/",
        "tencent",
    ),
    (
        "华为云 npm 镜像",
        "https://repo.huaweicloud.com/repository/npm/",
        "huawei",
    ),
];

pub const PIP_SOURCE_PRESETS: [PackageSourcePreset; 5] = [
    ("PyPI 官方源", "https://pypi.org/simple/", "pypi"),
    (
        "清华 PyPI 镜像",
        "https://pypi.tuna.tsinghua.edu.cn/simple/",
        "tuna",
    ),
    (
        "阿里云 PyPI 镜像",
        "https://mirrors.aliyun.com/pypi/simple/",
        "aliyun",
    ),
    (
        "腾讯云 PyPI 镜像",
        "https://mirrors.cloud.tencent.com/pypi/simple/",
        "tencent",
    ),
    (
        "华为云 PyPI 镜像",
        "https://repo.huaweicloud.com/repository/pypi/simple/",
        "huawei",
    ),
];

pub fn package_source_presets(tool: Tool) -> &'static [PackageSourcePreset] {
    match tool {
        Tool::Npm | Tool::YarnClassic | Tool::YarnBerry => &NPM_SOURCE_PRESETS,
        Tool::Pip => &PIP_SOURCE_PRESETS,
        Tool::Git => &[],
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
    yarnrc: PathBuf,
    yarnrc_yml: PathBuf,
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
            yarnrc: home.join(".yarnrc"),
            yarnrc_yml: home.join(".yarnrc.yml"),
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    git_no_proxy: Vec<String>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum IntentStage {
    Prepared,
    TargetWritten,
}

/// Durable intent for the two-file target/snapshot transaction. It is written
/// privately before the target changes and removed only after the snapshot is
/// consistent. `before` is the target text for this operation; `original` is
/// the first-apply baseline kept in the snapshot (they differ on reapply).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingIntent {
    version: u32,
    tool: String,
    config_path: String,
    before: Option<String>,
    original: Option<String>,
    expected_sha256: Option<String>,
    proxy_url: Option<String>,
    package_source: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    git_no_proxy: Vec<String>,
    next_snapshot: bool,
    stage: IntentStage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransactionPoint {
    IntentSaved,
    TargetWritten,
    StageSaved,
    SnapshotSaved,
}

#[cfg(test)]
thread_local! {
    static CRASH_AT: std::cell::Cell<Option<TransactionPoint>> =
        const { std::cell::Cell::new(None) };
}

#[derive(Debug, Deserialize)]
struct StateVersionProbe {
    version: u32,
}

enum SettingValue {
    Proxy(String),
    PackageSource(String),
}

/// Manages user-level proxy settings for Git, npm, pip, Yarn Classic and Yarn Berry,
/// plus npm/pip package sources.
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
            Tool::YarnClassic => &self.paths.yarnrc,
            Tool::YarnBerry => &self.paths.yarnrc_yml,
        }
    }

    fn state_path(&self, tool: Tool) -> PathBuf {
        self.state_dir.join(format!("{}.json", tool.key()))
    }

    fn intent_path(&self, tool: Tool) -> PathBuf {
        self.state_dir.join(format!("{}.intent.json", tool.key()))
    }

    fn acquire_operation_lock(&self) -> Result<OperationLock> {
        fs::create_dir_all(&self.state_dir)
            .with_context(|| format!("无法创建工具配置快照目录 {}", self.state_dir.display()))?;
        let path = self.state_dir.join(".operations.lock");
        let file = crate::state_file::open_private_lock(&path)
            .with_context(|| format!("无法打开工具配置操作锁 {}", path.display()))?;
        file.lock()
            .with_context(|| format!("无法获取工具配置操作锁 {}", path.display()))?;
        Ok(OperationLock { _file: file })
    }

    /// Recover a previously interrupted target/snapshot transaction. This is
    /// the only mutating entry point that may be called without a user action:
    /// startup uses it to finish or roll back an operation the user already
    /// requested before the process died.
    pub fn recover_pending(&self, tool: Tool) -> Result<()> {
        let _guard = lock_operations();
        let _file_guard = self.acquire_operation_lock()?;
        self.recover_pending_locked(tool)
    }

    pub fn recover_pending_all(&self) -> Vec<(Tool, Result<()>)> {
        let _guard = lock_operations();
        let _file_guard = match self.acquire_operation_lock() {
            Ok(guard) => guard,
            Err(error) => {
                let message = format!("{error:#}");
                return Tool::ALL
                    .into_iter()
                    .map(|tool| (tool, Err(anyhow!(message.clone()))))
                    .collect();
            }
        };
        Tool::ALL
            .into_iter()
            .map(|tool| (tool, self.recover_pending_locked(tool)))
            .collect()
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
        let pending = self.load_intent(tool);
        let (state, applied_proxy, applied_source) = match &pending {
            Err(error) => (
                ToolchainState::Invalid(format!("检测到未完成的工具配置事务但无法读取：{error:#}")),
                None,
                None,
            ),
            Ok(Some(_)) => (
                ToolchainState::Invalid(format!(
                    "检测到未完成的工具配置事务 {}；请重启应用或执行工具配置操作以恢复",
                    self.intent_path(tool).display()
                )),
                None,
                None,
            ),
            Ok(None) => match self.load_state(tool) {
                Err(error) => (ToolchainState::Invalid(format!("{error:#}")), None, None),
                Ok(None) => (ToolchainState::NotApplied, None, None),
                Ok(Some(saved)) => match &current {
                    Err(error) => (ToolchainState::Invalid(format!("{error:#}")), None, None),
                    Ok(current) => {
                        let current_hash =
                            current.as_deref().map(|text| sha256_hex(text.as_bytes()));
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
        self.apply_setting(tool, SettingValue::Proxy(proxy_url), &[])
    }

    /// Apply the local proxy to Git and add empty URL-specific proxy
    /// overrides for the configured host patterns. The host patterns are
    /// stored in the same snapshot transaction and stale overrides from a
    /// previous apply are removed before the new list is written.
    pub fn apply_git(&self, proxy_url: &str, no_proxy: &[String]) -> Result<()> {
        let proxy_url = normalize_proxy_url(proxy_url)?;
        self.apply_setting(
            Tool::Git,
            SettingValue::Proxy(proxy_url),
            &normalize_git_no_proxy(no_proxy)?,
        )
    }

    /// Switch npm/Yarn Classic's user `registry`, Yarn Berry's top-level
    /// `npmRegistryServer`, or pip's `[global] index-url` to an HTTPS source.
    ///
    /// This shares the original snapshot with proxy settings: applying one never removes
    /// the other, and `restore` returns the whole file to its pre-application content.
    pub fn set_package_source(&self, tool: Tool, source_url: &str) -> Result<()> {
        if tool == Tool::Git {
            bail!("Git 集成仅管理本地代理，不支持切换包源");
        }
        let source_url = normalize_package_source_url(source_url)?;
        self.apply_setting(tool, SettingValue::PackageSource(source_url), &[])
    }

    fn apply_setting(
        &self,
        tool: Tool,
        setting: SettingValue,
        git_no_proxy: &[String],
    ) -> Result<()> {
        let _guard = lock_operations();
        let _file_guard = self.acquire_operation_lock()?;
        self.recover_pending_locked(tool)?;
        let path = self.config_path(tool).to_path_buf();
        let before = read_config(&path)?;
        let existing = self.load_state(tool)?;
        let previous_git_no_proxy = existing
            .as_ref()
            .map(|saved| saved.git_no_proxy.clone())
            .unwrap_or_default();
        let git_no_proxy = if tool == Tool::Git && matches!(&setting, SettingValue::Proxy(_)) {
            normalize_git_no_proxy(git_no_proxy)?
        } else {
            Vec::new()
        };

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
        let updated = match &setting {
            SettingValue::Proxy(url) => {
                proxy_url = Some(url.clone());
                self.render_target(
                    tool,
                    &path,
                    before.as_deref(),
                    &setting,
                    &git_no_proxy,
                    &previous_git_no_proxy,
                )?
            }
            SettingValue::PackageSource(url) => {
                package_source = Some(url.clone());
                self.render_target(tool, &path, before.as_deref(), &setting, &[], &[])?
            }
        };
        let intent = PendingIntent {
            version: INTENT_VERSION,
            tool: tool.key().to_string(),
            config_path: path.to_string_lossy().into_owned(),
            before: before.clone(),
            original,
            expected_sha256: Some(sha256_hex(updated.as_bytes())),
            proxy_url,
            package_source,
            git_no_proxy,
            next_snapshot: true,
            stage: IntentStage::Prepared,
        };
        self.commit_transaction(tool, &path, Some(&updated), &intent)
    }

    /// Restore exactly what existed before the first apply. Refuses to overwrite a
    /// configuration that was changed outside this app after apply.
    pub fn restore(&self, tool: Tool) -> Result<()> {
        let _guard = lock_operations();
        let _file_guard = self.acquire_operation_lock()?;
        self.recover_pending_locked(tool)?;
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

        let intent = PendingIntent {
            version: INTENT_VERSION,
            tool: tool.key().to_string(),
            config_path: path.to_string_lossy().into_owned(),
            before: current.clone(),
            original: saved.original.clone(),
            expected_sha256: saved
                .original
                .as_deref()
                .map(|text| sha256_hex(text.as_bytes())),
            proxy_url: None,
            package_source: None,
            git_no_proxy: Vec::new(),
            next_snapshot: false,
            stage: IntentStage::Prepared,
        };
        self.commit_transaction(tool, &path, saved.original.as_deref(), &intent)
    }

    /// Remove only the local proxy keys written by this app while keeping an
    /// explicitly applied package source. Returns whether proxy keys were cleared.
    ///
    /// The original snapshot is retained when a package source must stay managed;
    /// a later [`Self::restore`] still returns the whole file to its first baseline.
    pub fn clear_proxy(&self, tool: Tool) -> Result<bool> {
        let _guard = lock_operations();
        let _file_guard = self.acquire_operation_lock()?;
        self.recover_pending_locked(tool)?;
        let Some(saved) = self.load_state(tool)? else {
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
            let setting = SettingValue::PackageSource(source.clone());
            let updated =
                self.render_target(tool, &path, saved.original.as_deref(), &setting, &[], &[])?;
            let intent = PendingIntent {
                version: INTENT_VERSION,
                tool: tool.key().to_string(),
                config_path: path.to_string_lossy().into_owned(),
                before: before.clone(),
                original: saved.original.clone(),
                expected_sha256: Some(sha256_hex(updated.as_bytes())),
                proxy_url: None,
                package_source: Some(source),
                git_no_proxy: Vec::new(),
                next_snapshot: true,
                stage: IntentStage::Prepared,
            };
            self.commit_transaction(tool, &path, Some(&updated), &intent)?;
            return Ok(true);
        }

        let intent = PendingIntent {
            version: INTENT_VERSION,
            tool: tool.key().to_string(),
            config_path: path.to_string_lossy().into_owned(),
            before: before.clone(),
            original: saved.original.clone(),
            expected_sha256: saved
                .original
                .as_deref()
                .map(|text| sha256_hex(text.as_bytes())),
            proxy_url: None,
            package_source: None,
            git_no_proxy: Vec::new(),
            next_snapshot: false,
            stage: IntentStage::Prepared,
        };
        self.commit_transaction(tool, &path, saved.original.as_deref(), &intent)?;
        Ok(true)
    }

    fn render_target(
        &self,
        tool: Tool,
        path: &Path,
        before: Option<&str>,
        setting: &SettingValue,
        git_no_proxy: &[String],
        previous_git_no_proxy: &[String],
    ) -> Result<String> {
        match tool {
            Tool::Git => match setting {
                SettingValue::Proxy(url) => {
                    render_git_target(path, before, url, git_no_proxy, previous_git_no_proxy)
                }
                SettingValue::PackageSource(_) => bail!("Git 集成不管理包源"),
            },
            Tool::Npm => Ok(match setting {
                SettingValue::Proxy(url) => set_npmrc_proxy(before.unwrap_or(""), url),
                SettingValue::PackageSource(url) => {
                    set_npmrc_values(before.unwrap_or(""), &[("registry", url)])
                }
            }),
            Tool::Pip => Ok(match setting {
                SettingValue::Proxy(url) => set_pip_proxy(before.unwrap_or(""), url),
                SettingValue::PackageSource(url) => {
                    set_pip_global_value(before.unwrap_or(""), "index-url", url)
                }
            }),
            Tool::YarnClassic => match setting {
                SettingValue::Proxy(url) => Ok(set_yarnrc_proxy(before.unwrap_or(""), url)),
                SettingValue::PackageSource(url) => Ok(set_yarnrc_values(
                    before.unwrap_or(""),
                    &[("registry", url)],
                )),
            },
            Tool::YarnBerry => match setting {
                SettingValue::Proxy(url) => Ok(set_yarn_berry_proxy(before.unwrap_or(""), url)),
                SettingValue::PackageSource(url) => Ok(set_yarn_berry_values(
                    before.unwrap_or(""),
                    &[("npmRegistryServer", url)],
                )),
            },
        }
    }

    fn commit_transaction(
        &self,
        tool: Tool,
        path: &Path,
        target: Option<&str>,
        intent: &PendingIntent,
    ) -> Result<()> {
        self.save_intent(tool, intent).with_context(|| {
            format!(
                "无法保存待完成的工具配置事务 {}",
                self.intent_path(tool).display()
            )
        })?;
        checkpoint(TransactionPoint::IntentSaved)?;
        if let Err(error) = write_target_atomic(path, target) {
            return Err(self.rollback_transaction(tool, path, intent.before.as_deref(), error));
        }
        checkpoint(TransactionPoint::TargetWritten)?;

        let mut written = intent.clone();
        written.stage = IntentStage::TargetWritten;
        if let Err(error) = self.save_intent(tool, &written) {
            return Err(self.rollback_transaction(tool, path, intent.before.as_deref(), error));
        }
        checkpoint(TransactionPoint::StageSaved)?;

        let snapshot_result = if intent.next_snapshot {
            let expected = intent
                .expected_sha256
                .clone()
                .context("待完成的工具配置事务缺少预期内容哈希")?;
            let saved = ToolState {
                version: STATE_VERSION,
                tool: tool.key().to_string(),
                config_path: intent.config_path.clone(),
                proxy_url: intent.proxy_url.clone(),
                package_source: intent.package_source.clone(),
                git_no_proxy: intent.git_no_proxy.clone(),
                original: intent.original.clone(),
                applied_sha256: expected,
            };
            self.save_state(tool, &saved)
        } else {
            self.remove_state(tool)
        };
        if let Err(error) = snapshot_result {
            return Err(self.rollback_transaction(tool, path, intent.before.as_deref(), error));
        }
        checkpoint(TransactionPoint::SnapshotSaved)?;
        self.remove_intent(tool).with_context(|| {
            format!(
                "工具配置已提交，但无法清理待完成事务记录 {}；请保留该记录并重试以完成恢复",
                self.intent_path(tool).display()
            )
        })
    }

    fn rollback_transaction(
        &self,
        tool: Tool,
        path: &Path,
        before: Option<&str>,
        cause: anyhow::Error,
    ) -> anyhow::Error {
        if let Err(rollback) = write_target_atomic(path, before) {
            return anyhow!(
                "操作失败且回滚 {} 失败：{cause:#}；回滚错误：{rollback:#}；已保留待完成事务记录 {}，下次恢复会按目标内容完成或报告冲突",
                path.display(),
                self.intent_path(tool).display()
            );
        }
        match self.remove_intent(tool) {
            Ok(()) => cause.context(format!("操作未完成，已回滚 {}", path.display())),
            Err(cleanup) => anyhow!(
                "操作未完成且已回滚 {}，但无法清理待完成事务记录：{cause:#}；清理错误：{cleanup:#}",
                path.display()
            ),
        }
    }

    /// Called while both the in-process and cross-process operation locks are
    /// held, before any read-check-write step touches the target or snapshot.
    fn recover_pending_locked(&self, tool: Tool) -> Result<()> {
        let Some(intent) = self.load_intent(tool)? else {
            return Ok(());
        };
        let path = self.config_path(tool).to_path_buf();
        let current = read_config(&path)?;
        let current_hash = current.as_deref().map(|text| sha256_hex(text.as_bytes()));
        if current_hash == intent.expected_sha256 {
            if intent.next_snapshot {
                let expected = intent
                    .expected_sha256
                    .clone()
                    .context("待完成的工具配置事务缺少预期内容哈希")?;
                let saved = ToolState {
                    version: STATE_VERSION,
                    tool: tool.key().to_string(),
                    config_path: intent.config_path.clone(),
                    proxy_url: intent.proxy_url.clone(),
                    package_source: intent.package_source.clone(),
                    git_no_proxy: intent.git_no_proxy.clone(),
                    original: intent.original.clone(),
                    applied_sha256: expected,
                };
                self.save_state(tool, &saved).with_context(|| {
                    format!(
                        "无法补齐未完成工具配置事务的快照 {}",
                        self.state_path(tool).display()
                    )
                })?;
            } else {
                self.remove_state(tool).with_context(|| {
                    format!(
                        "无法清理未完成工具配置事务的快照 {}",
                        self.state_path(tool).display()
                    )
                })?;
            }
            return self.remove_intent(tool).with_context(|| {
                format!(
                    "无法清理已恢复的工具配置事务记录 {}",
                    self.intent_path(tool).display()
                )
            });
        }
        if snapshots_equal(&current, &intent.before) {
            return self.remove_intent(tool).with_context(|| {
                format!(
                    "无法清理未执行的工具配置事务记录 {}",
                    self.intent_path(tool).display()
                )
            });
        }
        bail!(
            "检测到未完成的工具配置事务，但 {} 既不是预期的新内容也不是操作前内容；未改动目标文件或快照，已保留事务证据 {}。请检查目标文件并手工处理后重试",
            path.display(),
            self.intent_path(tool).display()
        )
    }

    fn load_intent(&self, tool: Tool) -> Result<Option<PendingIntent>> {
        let path = self.intent_path(tool);
        let Some(text) = read_bounded_text(&path, MAX_TOOL_STATE_BYTES, "工具配置事务记录")?
        else {
            return Ok(None);
        };
        let intent: PendingIntent = serde_json::from_str(&text)
            .with_context(|| format!("工具配置事务记录不是有效的 JSON: {}", path.display()))?;
        if intent.version != INTENT_VERSION {
            bail!(
                "工具配置事务记录版本不受支持: {}（支持 {}）",
                intent.version,
                INTENT_VERSION
            );
        }
        if intent.tool != tool.key() {
            bail!("工具配置事务记录类型不匹配: {}", path.display());
        }
        let expected_path = self.config_path(tool).to_string_lossy();
        if intent.config_path.as_str() != expected_path.as_ref() {
            bail!(
                "工具配置事务记录的路径与当前配置路径不一致（{}）；已保留证据 {}",
                expected_path,
                path.display()
            );
        }
        if intent.next_snapshot && intent.expected_sha256.is_none() {
            bail!("工具配置事务记录缺少预期内容哈希: {}", path.display());
        }
        validate_saved_git_no_proxy(tool, &intent.git_no_proxy)?;
        Ok(Some(intent))
    }

    fn save_intent(&self, tool: Tool, intent: &PendingIntent) -> Result<()> {
        fs::create_dir_all(&self.state_dir)
            .with_context(|| format!("无法创建工具配置快照目录 {}", self.state_dir.display()))?;
        let path = self.intent_path(tool);
        let mut text =
            serde_json::to_string_pretty(intent).context("无法序列化工具配置事务记录")?;
        text.push('\n');
        write_private_atomic(&path, text.as_bytes())
            .with_context(|| format!("无法原子写入工具配置事务记录 {}", path.display()))
    }

    fn remove_intent(&self, tool: Tool) -> Result<()> {
        let path = self.intent_path(tool);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => {
                Err(error).with_context(|| format!("无法删除工具配置事务记录 {}", path.display()))
            }
        }
    }

    fn load_state(&self, tool: Tool) -> Result<Option<ToolState>> {
        let path = self.state_path(tool);
        let Some(text) = read_bounded_text(&path, MAX_TOOL_STATE_BYTES, "工具配置快照")?
        else {
            return Ok(None);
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
                    git_no_proxy: Vec::new(),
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
        validate_saved_git_no_proxy(tool, &saved.git_no_proxy)?;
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

/// Normalize the explicit Git URL-match no-proxy host patterns. Each dot
/// separated label is either an exact ASCII DNS label/IPv4 octet or the whole
/// wildcard `*` (Git matches exactly one host component per `*`).
pub fn normalize_git_no_proxy(entries: &[String]) -> Result<Vec<String>> {
    if entries.len() > 64 {
        bail!("toolchain.git_no_proxy 最多 64 项");
    }
    let mut normalized = Vec::with_capacity(entries.len());
    for raw in entries {
        let value = raw.trim().trim_end_matches('.').to_ascii_lowercase();
        if value.is_empty() || value.len() > 253 {
            bail!("toolchain.git_no_proxy 条目不合法：{raw:?}");
        }
        if !value.is_ascii() {
            bail!("toolchain.git_no_proxy 仅接受 ASCII 主机模式：{raw:?}");
        }
        for label in value.split('.') {
            if label.is_empty() || label.len() > 63 {
                bail!("toolchain.git_no_proxy 主机标签无效：{raw:?}");
            }
            if label == "*" {
                continue;
            }
            if !label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                || label.starts_with('-')
                || label.ends_with('-')
            {
                bail!("toolchain.git_no_proxy 仅接受主机标签或以整段 * 作为通配：{raw:?}");
            }
        }
        if !normalized.contains(&value) {
            normalized.push(value);
        }
    }
    Ok(normalized)
}

fn validate_saved_git_no_proxy(tool: Tool, entries: &[String]) -> Result<()> {
    if tool != Tool::Git && !entries.is_empty() {
        bail!("非 Git 工具配置快照不能包含 git_no_proxy");
    }
    let normalized = normalize_git_no_proxy(entries)?;
    if normalized != entries {
        bail!("工具配置快照中的 git_no_proxy 主机模式未规范化");
    }
    Ok(())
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

/// Build a copy-only, process-scoped environment snippet for npm/pip/Yarn's
/// package source.
///
/// This function only formats text: it never writes files, environment variables, or the
/// registry, and it never executes a shell. The URL goes through the same HTTPS/no-credentials/
/// no-query validation as a persisted package source, then through a stricter shell-safe ASCII
/// allowlist so PowerShell, cmd or POSIX quoting cannot be escaped. POSIX values still pass
/// through single-quote escaping as defense in depth. Only the package-source variable is
/// emitted; proxy variables and persistent automation are intentionally out of scope.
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
        // Yarn Classic documents npm-compatible configuration through
        // `npm_config_*` environment variables. Keep the documented lowercase
        // key; Windows environment lookup is case-insensitive, POSIX Yarn
        // expects this spelling.
        Tool::YarnClassic => "npm_config_registry",
        // Yarn Berry maps settings to YARN_* snake-case environment variables;
        // `npmRegistryServer` therefore becomes YARN_NPM_REGISTRY_SERVER.
        Tool::YarnBerry => "YARN_NPM_REGISTRY_SERVER",
    };
    Ok(match shell {
        ShellFlavor::PowerShell => format!("$env:{variable} = '{normalized}'"),
        ShellFlavor::Cmd => format!("set \"{variable}={normalized}\""),
        ShellFlavor::Posix => format!("export {variable}={}", posix_single_quoted(&normalized)),
    })
}

fn posix_single_quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn observe_package_source(tool: Tool, current: Option<&str>) -> Option<String> {
    let text = current?;
    let raw = match tool {
        Tool::Git => return None,
        Tool::Npm => npmrc_registry(text)?,
        Tool::Pip => pip_global_index_url(text)?,
        Tool::YarnClassic => yarnrc_registry(text)?,
        Tool::YarnBerry => yarn_berry_registry(text)?,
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

fn yarnrc_registry(original: &str) -> Option<&str> {
    for line in original.lines() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let key_end = trimmed
            .find(|character: char| character.is_whitespace() || character == '=')
            .unwrap_or(trimmed.len());
        let key = &trimmed[..key_end];
        if !key.eq_ignore_ascii_case("registry") {
            continue;
        }
        let rest = trimmed[key_end..].trim_start();
        let rest = rest.strip_prefix('=').unwrap_or(rest).trim();
        let value = unquote_setting(rest);
        if !value.is_empty() {
            return Some(value);
        }
    }
    None
}

fn yarn_berry_registry(original: &str) -> Option<&str> {
    for line in original.lines() {
        let trimmed = line.trim_start();
        if trimmed.len() != line.len() || trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if yaml_top_level_key(line) != Some("npmRegistryServer") {
            continue;
        }
        if let Some(value) = yaml_top_level_value(line)
            && !value.is_empty()
        {
            return Some(value);
        }
    }
    None
}

fn yaml_top_level_value(content: &str) -> Option<&str> {
    let (_, value) = content.split_once(':')?;
    let value = value.trim();
    if let Some(stripped) = value.strip_prefix('"') {
        return stripped.split_once('"').map(|(inner, _)| inner);
    }
    if let Some(stripped) = value.strip_prefix('\'') {
        return stripped.split_once('\'').map(|(inner, _)| inner);
    }
    let value = value
        .split_once(" #")
        .map_or(value, |(before_comment, _)| before_comment)
        .trim();
    (!value.is_empty()).then_some(value)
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

/// Read a bounded UTF-8 file. A missing file returns `None`; non-regular or
/// oversized files, read errors and invalid UTF-8 are errors whose message
/// carries only a stable label and the path, never file content.
fn read_bounded_text(path: &Path, limit: u64, label: &str) -> Result<Option<String>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("无法读取{label} {}", path.display()));
        }
    };
    let metadata = file
        .metadata()
        .with_context(|| format!("无法读取{label}信息 {}", path.display()))?;
    if !metadata.is_file() {
        bail!("{label} {} 不是普通文件", path.display());
    }
    if metadata.len() > limit {
        bail!("{label} {} 超过 {limit} 字节上限", path.display());
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("无法读取{label} {}", path.display()))?;
    if bytes.len() as u64 > limit {
        bail!("{label} {} 超过 {limit} 字节上限", path.display());
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| anyhow!("{label}不是有效的 UTF-8 文本: {}", path.display()))
}

fn read_config(path: &Path) -> Result<Option<String>> {
    read_bounded_text(path, MAX_TOOL_CONFIG_BYTES, "配置文件")
}

fn snapshots_equal(left: &Option<String>, right: &Option<String>) -> bool {
    left == right
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn checkpoint(point: TransactionPoint) -> Result<()> {
    #[cfg(test)]
    {
        let crash = CRASH_AT.with(|slot| {
            if slot.get() == Some(point) {
                slot.set(None);
                true
            } else {
                false
            }
        });
        if crash {
            return Err(anyhow!("模拟工具配置事务在 {point:?} 阶段崩溃"));
        }
    }
    #[cfg(not(test))]
    let _ = point;
    Ok(())
}

fn create_target_temp(path: &Path) -> Result<(PathBuf, fs::File)> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config");
    let mut collision = None;
    for _ in 0..16 {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let sequence = TARGET_TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!(
            ".{file_name}.ds-tmp-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        // The temporary target file contains the user's existing config
        // (possibly credentials) before the final permissions are restored,
        // so create it privately on Unix instead of relying on umask.
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&temp) {
            Ok(file) => return Ok((temp, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => collision = Some(error),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("无法创建配置临时文件 {}", temp.display()));
            }
        }
    }
    Err(collision.unwrap_or_else(|| std::io::Error::other("配置临时文件名持续冲突")))
        .with_context(|| format!("无法为 {} 分配同目录临时文件", path.display()))
}

/// Replace a user config atomically from a temporary file in the same
/// directory. Existing permissions are preserved; the target remains the old
/// file until the complete new text is written and synced.
fn write_target_atomic(path: &Path, content: Option<&str>) -> Result<()> {
    let Some(content) = content else {
        return match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => {
                Err(error).with_context(|| format!("无法删除新建的配置文件 {}", path.display()))
            }
        };
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("无法创建配置目录 {}", parent.display()))?;
    }
    // Follow an existing symlink so dotfile links keep pointing at the file we
    // atomically replace instead of being replaced by a regular file.
    let destination = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let permissions = fs::metadata(&destination)
        .ok()
        .map(|metadata| metadata.permissions());
    let (temp, mut file) = create_target_temp(&destination)?;
    let write_result = (|| -> Result<()> {
        file.write_all(content.as_bytes())
            .with_context(|| format!("无法写入配置临时文件 {}", temp.display()))?;
        file.sync_all()
            .with_context(|| format!("无法同步配置临时文件 {}", temp.display()))?;
        Ok(())
    })();
    drop(file);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    if let Some(permissions) = permissions
        && let Err(error) = fs::set_permissions(&temp, permissions)
    {
        let _ = fs::remove_file(&temp);
        return Err(error).with_context(|| format!("无法保留配置文件权限 {}", path.display()));
    }
    match fs::rename(&temp, &destination) {
        Ok(()) => {
            sync_target_parent(&destination);
            Ok(())
        }
        Err(error) => {
            let _ = fs::remove_file(&temp);
            Err(error).with_context(|| format!("无法原子替换配置文件 {}", path.display()))
        }
    }
}

#[cfg(unix)]
fn sync_target_parent(path: &Path) {
    if let Some(parent) = path.parent()
        && let Ok(directory) = fs::File::open(parent)
    {
        let _ = directory.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_target_parent(_path: &Path) {}

fn render_git_target(
    path: &Path,
    before: Option<&str>,
    proxy_url: &str,
    git_no_proxy: &[String],
    previous_git_no_proxy: &[String],
) -> Result<String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("无法创建 Git 配置目录 {}", parent.display()))?;
    }
    let (temp, mut file) = create_target_temp(path)?;
    let write_result = (|| -> Result<()> {
        if let Some(before) = before {
            file.write_all(before.as_bytes())
                .with_context(|| format!("无法写入 Git 配置临时文件 {}", temp.display()))?;
        }
        file.sync_all()
            .with_context(|| format!("无法同步 Git 配置临时文件 {}", temp.display()))?;
        Ok(())
    })();
    drop(file);
    let result = if let Err(error) = write_result {
        Err(error)
    } else {
        (|| -> Result<String> {
            write_git_setting(&temp, "http.proxy", proxy_url)?;
            write_git_setting(&temp, "https.proxy", proxy_url)?;
            for pattern in previous_git_no_proxy {
                for scheme in ["http", "https"] {
                    unset_git_setting(&temp, &git_proxy_url_key(scheme, pattern))?;
                }
            }
            for pattern in git_no_proxy {
                for scheme in ["http", "https"] {
                    write_git_setting(&temp, &git_proxy_url_key(scheme, pattern), "")?;
                }
            }
            fs::read_to_string(&temp)
                .with_context(|| format!("无法读取 Git 配置临时结果 {}", temp.display()))
        })()
    };
    let _ = fs::remove_file(&temp);
    result
}

fn git_proxy_url_key(scheme: &str, host_pattern: &str) -> String {
    format!("http.{scheme}://{host_pattern}/.proxy")
}

fn unset_git_setting(path: &Path, key: &str) -> Result<()> {
    let mut command = Command::new("git");
    command
        .arg("config")
        .arg("--file")
        .arg(path)
        .arg("--unset-all")
        .arg(key)
        .stdin(Stdio::null());
    hide_console(&mut command);
    let output = run_git_config_bounded(command)?;
    if output.status.success() || output.status.code() == Some(5) {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = stderr.trim();
    bail!(
        "git config 清理 {key} 失败（退出码 {}）{}",
        output
            .status
            .code()
            .map_or_else(|| "unknown".to_string(), |code| code.to_string()),
        if detail.is_empty() {
            String::new()
        } else {
            format!("：{detail}")
        }
    )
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
    let output = run_git_config_bounded(command)?;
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

/// Run `git config` with a bounded wall-clock wait, draining stdout/stderr on
/// helper threads so a child cannot deadlock on a full pipe. Only short
/// diagnostic prefixes are retained; errors are surfaced as stable messages.
fn run_git_config_bounded(command: Command) -> Result<std::process::Output> {
    run_git_config_bounded_with_timeout(command, GIT_CONFIG_TIMEOUT)
}

fn run_git_config_bounded_with_timeout(
    mut command: Command,
    timeout: Duration,
) -> Result<std::process::Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            anyhow!("未检测到 git 命令，请先安装 Git 并加入 PATH，配置尚未修改")
        } else {
            anyhow!(error).context("无法启动 git config")
        }
    })?;
    let stdout = child.stdout.take().context("git config 标准输出管道未创建")?;
    let stderr = child.stderr.take().context("git config 标准错误管道未创建")?;
    let stdout_reader = thread::spawn(move || read_git_config_output(stdout));
    let stderr_reader = thread::spawn(move || read_git_config_output(stderr));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                bail!(
                    "git config 在 {} ms 内未完成，已终止；请检查 Git 配置锁或凭证助手",
                    timeout.as_millis()
                );
            }
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error).context("无法等待 git config 完成");
            }
        }
    };
    let stdout = stdout_reader
        .join()
        .map_err(|_| anyhow!("读取 git config 标准输出的线程异常退出"))??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| anyhow!("读取 git config 标准错误的线程异常退出"))??;
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

fn read_git_config_output(mut reader: impl std::io::Read) -> Result<Vec<u8>> {
    let mut retained = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let read = reader.read(&mut chunk).context("读取 git config 输出失败")?;
        if read == 0 {
            break;
        }
        let remaining = GIT_CONFIG_OUTPUT_LIMIT.saturating_sub(retained.len() as u64) as usize;
        retained.extend_from_slice(&chunk[..read.min(remaining)]);
    }
    Ok(retained)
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

fn set_yarnrc_proxy(original: &str, proxy_url: &str) -> String {
    set_yarnrc_values(
        original,
        &[("proxy", proxy_url), ("https-proxy", proxy_url)],
    )
}

fn set_yarnrc_values(original: &str, entries: &[(&str, &str)]) -> String {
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
        let managed = if trimmed.is_empty() || trimmed.starts_with('#') {
            None
        } else {
            let token = trimmed.split_whitespace().next().unwrap_or(trimmed);
            let key = token.split_once('=').map_or(token, |(key, _)| key);
            entries
                .iter()
                .position(|(candidate, _)| candidate.eq_ignore_ascii_case(key))
        };
        if let Some(index) = managed {
            // Yarn Classic uses `key "value"` lines. Keep one canonical entry
            // and drop later duplicates so they cannot silently override us.
            if !seen[index] {
                output.push_str(entries[index].0);
                output.push(' ');
                output.push_str(&quoted_yarn_value(entries[index].1));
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
            output.push(' ');
            output.push_str(&quoted_yarn_value(value));
            output.push_str(eol);
        }
    }
    output
}

fn set_yarn_berry_proxy(original: &str, proxy_url: &str) -> String {
    set_yarn_berry_values(
        original,
        &[("httpProxy", proxy_url), ("httpsProxy", proxy_url)],
    )
}

fn set_yarn_berry_values(original: &str, entries: &[(&str, &str)]) -> String {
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
        let managed =
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.len() != content.len() {
                None
            } else {
                yaml_top_level_key(content)
                    .and_then(|key| entries.iter().position(|(candidate, _)| *candidate == key))
            };
        if let Some(index) = managed {
            // Berry uses top-level YAML mappings. Keep one canonical entry and
            // replace only the matched top-level line, leaving nested settings
            // and all unrelated YAML/comments untouched.
            if !seen[index] {
                output.push_str(entries[index].0);
                output.push_str(": ");
                output.push_str(&quoted_yarn_value(entries[index].1));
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
            output.push_str(": ");
            output.push_str(&quoted_yarn_value(value));
            output.push_str(eol);
        }
    }
    output
}

fn yaml_top_level_key(content: &str) -> Option<&str> {
    let (key, _) = content.split_once(':')?;
    let key = key.trim();
    let key = if key.len() >= 2
        && ((key.starts_with('"') && key.ends_with('"'))
            || (key.starts_with('\'') && key.ends_with('\'')))
    {
        &key[1..key.len() - 1]
    } else {
        key
    };
    (!key.is_empty()).then_some(key)
}

fn quoted_yarn_value(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for character in value.chars() {
        if matches!(character, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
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
    crate::state_file::write_private_atomic(path, bytes).context("无法写入工具配置快照")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEMP_ROOT_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn temp_root() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = TEMP_ROOT_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = env::temp_dir().join(format!(
            "ds-core-toolchain-{}-{nonce}-{sequence}",
            std::process::id()
        ));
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
                yarnrc: root.join(".yarnrc"),
                yarnrc_yml: root.join(".yarnrc.yml"),
            },
        )
    }

    fn write_file(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn crash_at(point: TransactionPoint, action: impl FnOnce() -> Result<()>) -> Result<()> {
        CRASH_AT.with(|slot| slot.set(Some(point)));
        let result = action();
        CRASH_AT.with(|slot| slot.set(None));
        result
    }

    fn target_temp_names(path: &Path) -> Vec<String> {
        fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".ds-tmp-"))
            .collect()
    }

    #[test]
    #[cfg(unix)]
    fn git_config_bounded_runner_terminates_stuck_commands() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root();
        let script = root.join("hang.sh");
        fs::write(&script, "#!/bin/sh\nsleep 30\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let command = Command::new(&script);
        let started = Instant::now();
        let error = run_git_config_bounded_with_timeout(command, Duration::from_millis(150))
            .unwrap_err();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "bounded git config must not wait for the stuck child"
        );
        assert!(format!("{error:#}").contains("未完成，已终止"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    #[cfg(windows)]
    fn git_config_bounded_runner_terminates_stuck_commands() {
        let root = temp_root();
        let script = root.join("hang.cmd");
        fs::write(&script, "@ping -n 30 127.0.0.1 > nul\r\n").unwrap();
        let mut command = Command::new("cmd");
        command.arg("/C").arg(&script);
        let started = Instant::now();
        let error = run_git_config_bounded_with_timeout(command, Duration::from_millis(150))
            .unwrap_err();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "bounded git config must not wait for the stuck child"
        );
        assert!(format!("{error:#}").contains("未完成，已终止"));
        let _ = fs::remove_dir_all(root);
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
    fn yarn_classic_preserves_unrelated_entries_and_restores_exact_original() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::YarnClassic).to_path_buf();
        assert!(path.ends_with(".yarnrc"));
        let original = "# keep this comment\r\nregistry \"https://registry.yarnpkg.com\"\r\n--install.offline true\r\nproxy \"http://old.proxy:8080\"\r\n# proxy \"commented\"\r\nhttps-proxy=http://old.secure:8443\r\nproxy \"http://duplicate:1\"\r\n";
        write_file(&path, original);

        let proxy = "http://127.0.0.1:45690";
        manager.apply(Tool::YarnClassic, proxy).unwrap();
        let applied = fs::read_to_string(&path).unwrap();
        assert_eq!(
            applied
                .lines()
                .filter(|line| line.starts_with("proxy "))
                .count(),
            1
        );
        assert_eq!(
            applied
                .lines()
                .filter(|line| line.starts_with("https-proxy "))
                .count(),
            1
        );
        assert!(applied.contains(&format!("proxy \"{proxy}\"\r\n")));
        assert!(applied.contains(&format!("https-proxy \"{proxy}\"\r\n")));
        assert!(applied.contains("registry \"https://registry.yarnpkg.com\"\r\n"));
        assert!(applied.contains("--install.offline true\r\n"));
        assert!(applied.contains("# proxy \"commented\"\r\n"));
        assert!(!applied.contains("old.proxy"));
        assert!(!applied.contains("old.secure"));
        assert!(!applied.contains("duplicate:1"));
        assert!(matches!(
            manager.inspect(Tool::YarnClassic).state,
            ToolchainState::Applied
        ));
        assert!(
            manager
                .state_path(Tool::YarnClassic)
                .ends_with("yarn-classic.json")
        );

        manager.restore(Tool::YarnClassic).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(
            manager.inspect(Tool::YarnClassic).state,
            ToolchainState::NotApplied
        );
        assert!(!manager.state_path(Tool::YarnClassic).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn yarn_classic_observes_registry_and_rejects_external_edits() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::YarnClassic).to_path_buf();
        let original = "registry \"https://registry.yarnpkg.com\"\n--network-timeout 100000\n";
        write_file(&path, original);

        let proxy = "http://127.0.0.1:45691";
        manager.apply(Tool::YarnClassic, proxy).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{original}proxy \"{proxy}\"\nhttps-proxy \"{proxy}\"\n")
        );
        assert_eq!(
            manager
                .inspect(Tool::YarnClassic)
                .observed_source
                .as_deref(),
            Some("https://registry.yarnpkg.com/")
        );
        assert!(
            package_source_environment_snippet(
                Tool::YarnClassic,
                "https://registry.yarnpkg.com/",
                ShellFlavor::PowerShell
            )
            .unwrap()
            .contains("npm_config_registry")
        );

        let externally_modified = format!(
            "{}# manual external edit\n",
            fs::read_to_string(&path).unwrap()
        );
        write_file(&path, &externally_modified);
        let error = manager.restore(Tool::YarnClassic).unwrap_err();
        assert!(format!("{error:#}").contains("已被修改"));
        assert_eq!(fs::read_to_string(&path).unwrap(), externally_modified);
        assert!(matches!(
            manager.inspect(Tool::YarnClassic).state,
            ToolchainState::Modified
        ));
        assert!(manager.clear_proxy(Tool::YarnClassic).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), externally_modified);
        assert!(manager.state_path(Tool::YarnClassic).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn yarn_classic_shares_proxy_and_registry_snapshot() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::YarnClassic).to_path_buf();
        let original = "registry \"https://registry.yarnpkg.com\"\n--network-timeout 100000\n";
        write_file(&path, original);
        let source = "https://registry.npmmirror.com/";
        let proxy = "http://127.0.0.1:45696";

        manager
            .set_package_source(Tool::YarnClassic, source)
            .unwrap();
        let sourced = fs::read_to_string(&path).unwrap();
        assert!(sourced.contains(&format!("registry \"{source}\"\n")));
        assert!(sourced.contains("--network-timeout 100000\n"));
        assert_eq!(
            manager
                .inspect(Tool::YarnClassic)
                .observed_source
                .as_deref(),
            Some(source)
        );
        assert!(
            manager
                .set_package_source(Tool::YarnClassic, "http://insecure.example/")
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), sourced);
        assert!(
            package_source_environment_snippet(Tool::YarnClassic, source, ShellFlavor::Posix)
                .unwrap()
                .contains("npm_config_registry")
        );

        manager.apply(Tool::YarnClassic, proxy).unwrap();
        let combined = fs::read_to_string(&path).unwrap();
        assert!(combined.contains(&format!("registry \"{source}\"\n")));
        assert!(combined.contains(&format!("proxy \"{proxy}\"\n")));
        assert!(combined.contains(&format!("https-proxy \"{proxy}\"\n")));
        let status = manager.inspect(Tool::YarnClassic);
        assert!(matches!(status.state, ToolchainState::Applied));
        assert_eq!(status.applied_proxy.as_deref(), Some(proxy));
        assert_eq!(status.applied_source.as_deref(), Some(source));
        assert_eq!(status.observed_source.as_deref(), Some(source));

        assert!(manager.clear_proxy(Tool::YarnClassic).unwrap());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("registry \"{source}\"\n--network-timeout 100000\n")
        );
        let sourced_only = manager.inspect(Tool::YarnClassic);
        assert!(matches!(sourced_only.state, ToolchainState::Applied));
        assert_eq!(sourced_only.applied_proxy, None);
        assert_eq!(sourced_only.applied_source.as_deref(), Some(source));
        assert!(!manager.clear_proxy(Tool::YarnClassic).unwrap());

        manager.restore(Tool::YarnClassic).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(
            manager.inspect(Tool::YarnClassic).state,
            ToolchainState::NotApplied
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn interrupted_yarn_classic_apply_recovers_and_clear_restores_original() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::YarnClassic).to_path_buf();
        let original = "registry \"https://registry.yarnpkg.com\"\n";
        write_file(&path, original);
        let proxy = "http://127.0.0.1:45692";

        let failed = crash_at(TransactionPoint::TargetWritten, || {
            manager.apply(Tool::YarnClassic, proxy)
        });
        assert!(failed.is_err());
        assert!(matches!(
            manager.inspect(Tool::YarnClassic).state,
            ToolchainState::Invalid(_)
        ));
        manager.recover_pending(Tool::YarnClassic).unwrap();
        assert!(matches!(
            manager.inspect(Tool::YarnClassic).state,
            ToolchainState::Applied
        ));
        let applied = fs::read_to_string(&path).unwrap();
        assert!(applied.contains(&format!("proxy \"{proxy}\"\n")));
        assert!(applied.contains(&format!("https-proxy \"{proxy}\"\n")));

        assert!(manager.clear_proxy(Tool::YarnClassic).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(
            manager.inspect(Tool::YarnClassic).state,
            ToolchainState::NotApplied
        );
        assert!(!manager.state_path(Tool::YarnClassic).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn yarn_berry_preserves_yaml_nested_settings_and_restores_exact_original() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::YarnBerry).to_path_buf();
        assert!(path.ends_with(".yarnrc.yml"));
        let original = "# keep this comment\r\nnodeLinker: node-modules\r\nhttpProxy: \"http://old.proxy:8080\"\r\nnetworkSettings:\r\n  \"registry.example\":\r\n    httpProxy: \"http://nested.proxy:1\"\r\n# httpProxy: \"commented\"\r\n'httpsProxy': 'http://old.secure:8443'\r\nhttpProxy: \"http://duplicate:1\"\r\nnpmRegistryServer: \"https://registry.example\"\r\n";
        write_file(&path, original);

        let proxy = "http://127.0.0.1:45693";
        manager.apply(Tool::YarnBerry, proxy).unwrap();
        let applied = fs::read_to_string(&path).unwrap();
        assert_eq!(
            applied
                .lines()
                .filter(|line| line.starts_with("httpProxy: "))
                .count(),
            1
        );
        assert_eq!(
            applied
                .lines()
                .filter(|line| line.starts_with("httpsProxy: "))
                .count(),
            1
        );
        assert!(applied.contains(&format!("httpProxy: \"{proxy}\"\r\n")));
        assert!(applied.contains(&format!("httpsProxy: \"{proxy}\"\r\n")));
        assert!(applied.contains("    httpProxy: \"http://nested.proxy:1\"\r\n"));
        assert!(applied.contains("nodeLinker: node-modules\r\n"));
        assert!(applied.contains("npmRegistryServer: \"https://registry.example\"\r\n"));
        assert!(applied.contains("# httpProxy: \"commented\"\r\n"));
        assert!(!applied.contains("old.proxy"));
        assert!(!applied.contains("old.secure"));
        assert!(!applied.contains("duplicate:1"));
        assert!(matches!(
            manager.inspect(Tool::YarnBerry).state,
            ToolchainState::Applied
        ));
        assert!(
            manager
                .state_path(Tool::YarnBerry)
                .ends_with("yarn-berry.json")
        );

        manager.restore(Tool::YarnBerry).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(
            manager.inspect(Tool::YarnBerry).state,
            ToolchainState::NotApplied
        );
        assert!(!manager.state_path(Tool::YarnBerry).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn yarn_berry_observes_registry_and_rejects_external_edits() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::YarnBerry).to_path_buf();
        let original = "nodeLinker: pnp\nnpmRegistryServer: \"https://registry.yarnpkg.com\"\n";
        write_file(&path, original);

        let proxy = "http://127.0.0.1:45694";
        manager.apply(Tool::YarnBerry, proxy).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{original}httpProxy: \"{proxy}\"\nhttpsProxy: \"{proxy}\"\n")
        );
        assert_eq!(
            manager.inspect(Tool::YarnBerry).observed_source.as_deref(),
            Some("https://registry.yarnpkg.com/")
        );
        assert!(
            package_source_environment_snippet(
                Tool::YarnBerry,
                "https://registry.yarnpkg.com/",
                ShellFlavor::Posix
            )
            .unwrap()
            .contains("YARN_NPM_REGISTRY_SERVER")
        );

        let externally_modified = format!(
            "{}# manual external edit\n",
            fs::read_to_string(&path).unwrap()
        );
        write_file(&path, &externally_modified);
        let error = manager.restore(Tool::YarnBerry).unwrap_err();
        assert!(format!("{error:#}").contains("已被修改"));
        assert_eq!(fs::read_to_string(&path).unwrap(), externally_modified);
        assert!(matches!(
            manager.inspect(Tool::YarnBerry).state,
            ToolchainState::Modified
        ));
        assert!(manager.clear_proxy(Tool::YarnBerry).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), externally_modified);
        assert!(manager.state_path(Tool::YarnBerry).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn yarn_berry_shares_proxy_and_registry_snapshot() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::YarnBerry).to_path_buf();
        let original = "nodeLinker: pnp\nnpmRegistryServer: \"https://registry.yarnpkg.com\"\n";
        write_file(&path, original);
        let source = "https://registry.npmmirror.com/";
        let proxy = "http://127.0.0.1:45697";

        manager.set_package_source(Tool::YarnBerry, source).unwrap();
        let sourced = fs::read_to_string(&path).unwrap();
        assert!(sourced.contains(&format!("npmRegistryServer: \"{source}\"\n")));
        assert!(sourced.contains("nodeLinker: pnp\n"));
        assert_eq!(
            manager.inspect(Tool::YarnBerry).observed_source.as_deref(),
            Some(source)
        );
        assert!(
            manager
                .set_package_source(Tool::YarnBerry, "http://insecure.example/")
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), sourced);
        assert!(
            package_source_environment_snippet(Tool::YarnBerry, source, ShellFlavor::Cmd)
                .unwrap()
                .contains("YARN_NPM_REGISTRY_SERVER")
        );

        manager.apply(Tool::YarnBerry, proxy).unwrap();
        let combined = fs::read_to_string(&path).unwrap();
        assert!(combined.contains(&format!("npmRegistryServer: \"{source}\"\n")));
        assert!(combined.contains(&format!("httpProxy: \"{proxy}\"\n")));
        assert!(combined.contains(&format!("httpsProxy: \"{proxy}\"\n")));
        let status = manager.inspect(Tool::YarnBerry);
        assert!(matches!(status.state, ToolchainState::Applied));
        assert_eq!(status.applied_proxy.as_deref(), Some(proxy));
        assert_eq!(status.applied_source.as_deref(), Some(source));
        assert_eq!(status.observed_source.as_deref(), Some(source));

        assert!(manager.clear_proxy(Tool::YarnBerry).unwrap());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("nodeLinker: pnp\nnpmRegistryServer: \"{source}\"\n")
        );
        let sourced_only = manager.inspect(Tool::YarnBerry);
        assert!(matches!(sourced_only.state, ToolchainState::Applied));
        assert_eq!(sourced_only.applied_proxy, None);
        assert_eq!(sourced_only.applied_source.as_deref(), Some(source));
        assert!(!manager.clear_proxy(Tool::YarnBerry).unwrap());

        manager.restore(Tool::YarnBerry).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(
            manager.inspect(Tool::YarnBerry).state,
            ToolchainState::NotApplied
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn yarn_source_observation_sanitizes_credentials_queries_and_fragments() {
        let root = temp_root();
        let manager = manager_for(&root);
        let classic_path = manager.config_path(Tool::YarnClassic).to_path_buf();
        let classic = "registry \"https://user:SENTINEL_SECRET@mirror.example:8443/npm/path?token=QUERY_SECRET#FRAGMENT_SECRET\"\n--network-timeout 100000\n";
        write_file(&classic_path, classic);
        let classic_status = manager.inspect(Tool::YarnClassic);
        assert_eq!(classic_status.state, ToolchainState::NotApplied);
        let observed = classic_status.observed_source.unwrap();
        assert_eq!(
            observed,
            "https://mirror.example:8443/npm/path（已隐藏凭据/参数）"
        );
        assert!(!format!("{observed:?}").contains("SENTINEL"));
        assert!(!observed.contains("QUERY_SECRET"));
        assert!(!observed.contains("FRAGMENT_SECRET"));
        assert_eq!(fs::read_to_string(&classic_path).unwrap(), classic);

        let berry_path = manager.config_path(Tool::YarnBerry).to_path_buf();
        let berry = "npmRegistryServer: \"https://user:OTHER_SECRET@mirror.example:8443/npm/path?token=QUERY_SECRET#FRAGMENT_SECRET\"\nnodeLinker: pnp\n";
        write_file(&berry_path, berry);
        let berry_status = manager.inspect(Tool::YarnBerry);
        assert_eq!(berry_status.state, ToolchainState::NotApplied);
        let observed = berry_status.observed_source.unwrap();
        assert_eq!(
            observed,
            "https://mirror.example:8443/npm/path（已隐藏凭据/参数）"
        );
        assert!(!format!("{observed:?}").contains("OTHER_SECRET"));
        assert!(!observed.contains("QUERY_SECRET"));
        assert!(!observed.contains("FRAGMENT_SECRET"));
        assert_eq!(fs::read_to_string(&berry_path).unwrap(), berry);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn interrupted_yarn_berry_apply_recovers_and_clear_restores_original() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::YarnBerry).to_path_buf();
        let original = "nodeLinker: node-modules\n";
        write_file(&path, original);
        let proxy = "http://127.0.0.1:45695";

        let failed = crash_at(TransactionPoint::TargetWritten, || {
            manager.apply(Tool::YarnBerry, proxy)
        });
        assert!(failed.is_err());
        assert!(matches!(
            manager.inspect(Tool::YarnBerry).state,
            ToolchainState::Invalid(_)
        ));
        manager.recover_pending(Tool::YarnBerry).unwrap();
        assert!(matches!(
            manager.inspect(Tool::YarnBerry).state,
            ToolchainState::Applied
        ));
        let applied = fs::read_to_string(&path).unwrap();
        assert!(applied.contains(&format!("httpProxy: \"{proxy}\"\n")));
        assert!(applied.contains(&format!("httpsProxy: \"{proxy}\"\n")));

        assert!(manager.clear_proxy(Tool::YarnBerry).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(
            manager.inspect(Tool::YarnBerry).state,
            ToolchainState::NotApplied
        );
        assert!(!manager.state_path(Tool::YarnBerry).exists());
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
    fn interrupted_apply_after_target_write_recovers_snapshot_for_each_stage() {
        for point in [
            TransactionPoint::TargetWritten,
            TransactionPoint::StageSaved,
            TransactionPoint::SnapshotSaved,
        ] {
            let root = temp_root();
            let manager = manager_for(&root);
            let path = manager.config_path(Tool::Npm).to_path_buf();
            let original = "registry=https://registry.npmjs.org/\n";
            write_file(&path, original);

            let error =
                crash_at(point, || manager.apply(Tool::Npm, "http://127.0.0.1:45720")).unwrap_err();
            assert!(format!("{error:#}").contains("模拟工具配置事务"));
            assert!(manager.intent_path(Tool::Npm).exists(), "{point:?}");
            let applied = fs::read_to_string(&path).unwrap();
            assert!(applied.contains("http://127.0.0.1:45720"), "{point:?}");
            assert!(matches!(
                manager.inspect(Tool::Npm).state,
                ToolchainState::Invalid(_)
            ));

            manager.recover_pending(Tool::Npm).unwrap();
            assert!(!manager.intent_path(Tool::Npm).exists(), "{point:?}");
            assert_eq!(fs::read_to_string(&path).unwrap(), applied, "{point:?}");
            let status = manager.inspect(Tool::Npm);
            assert_eq!(status.state, ToolchainState::Applied, "{point:?}");
            assert_eq!(
                status.applied_proxy.as_deref(),
                Some("http://127.0.0.1:45720")
            );
            assert!(target_temp_names(&path).is_empty(), "{point:?}");

            manager.restore(Tool::Npm).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), original, "{point:?}");
            assert_eq!(manager.inspect(Tool::Npm).state, ToolchainState::NotApplied);
            let _ = fs::remove_dir_all(root);
        }
    }

    #[test]
    fn interrupted_before_target_keeps_previous_applied_state() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();
        manager.apply(Tool::Npm, "http://127.0.0.1:45721").unwrap();
        let before = fs::read_to_string(&path).unwrap();

        let error = crash_at(TransactionPoint::IntentSaved, || {
            manager.apply(Tool::Npm, "http://127.0.0.1:45722")
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("模拟工具配置事务"));
        assert!(manager.intent_path(Tool::Npm).exists());
        assert_eq!(fs::read_to_string(&path).unwrap(), before);

        manager.recover_pending(Tool::Npm).unwrap();
        assert!(!manager.intent_path(Tool::Npm).exists());
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        let status = manager.inspect(Tool::Npm);
        assert_eq!(status.state, ToolchainState::Applied);
        assert_eq!(
            status.applied_proxy.as_deref(),
            Some("http://127.0.0.1:45721")
        );
        manager.restore(Tool::Npm).unwrap();
        assert!(!path.exists());
        assert_eq!(manager.inspect(Tool::Npm).state, ToolchainState::NotApplied);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn interrupted_restore_finishes_original_target_and_removes_snapshot() {
        for point in [
            TransactionPoint::TargetWritten,
            TransactionPoint::SnapshotSaved,
        ] {
            let root = temp_root();
            let manager = manager_for(&root);
            let path = manager.config_path(Tool::Npm).to_path_buf();
            let original = "registry=https://registry.npmjs.org/\naudit=false\n";
            write_file(&path, original);
            manager.apply(Tool::Npm, "http://127.0.0.1:45723").unwrap();

            let error = crash_at(point, || manager.restore(Tool::Npm)).unwrap_err();
            assert!(format!("{error:#}").contains("模拟工具配置事务"));
            assert!(manager.intent_path(Tool::Npm).exists(), "{point:?}");
            assert_eq!(fs::read_to_string(&path).unwrap(), original, "{point:?}");
            assert!(matches!(
                manager.inspect(Tool::Npm).state,
                ToolchainState::Invalid(_)
            ));

            manager.recover_pending(Tool::Npm).unwrap();
            assert!(!manager.intent_path(Tool::Npm).exists(), "{point:?}");
            assert!(!manager.state_path(Tool::Npm).exists(), "{point:?}");
            assert_eq!(fs::read_to_string(&path).unwrap(), original, "{point:?}");
            assert_eq!(manager.inspect(Tool::Npm).state, ToolchainState::NotApplied);
            let _ = fs::remove_dir_all(root);
        }
    }

    #[test]
    fn interrupted_clear_recovers_original_without_snapshot() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();
        let original = "registry=https://registry.npmjs.org/\n";
        write_file(&path, original);
        manager.apply(Tool::Npm, "http://127.0.0.1:45724").unwrap();

        let error = crash_at(TransactionPoint::TargetWritten, || {
            manager.clear_proxy(Tool::Npm).map(|_| ())
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("模拟工具配置事务"));
        assert!(manager.intent_path(Tool::Npm).exists());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(manager.state_path(Tool::Npm).exists());

        manager.recover_pending(Tool::Npm).unwrap();
        assert!(!manager.intent_path(Tool::Npm).exists());
        assert!(!manager.state_path(Tool::Npm).exists());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(manager.inspect(Tool::Npm).state, ToolchainState::NotApplied);
        assert!(!manager.clear_proxy(Tool::Npm).unwrap());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn interrupted_clear_with_source_recovers_consistent_combined_snapshot() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();
        let original = "registry=https://old.example/\nfund=false\n";
        let source = "https://registry.npmmirror.com/";
        write_file(&path, original);
        manager.apply(Tool::Npm, "http://127.0.0.1:45725").unwrap();
        manager.set_package_source(Tool::Npm, source).unwrap();

        let error = crash_at(TransactionPoint::TargetWritten, || {
            manager.clear_proxy(Tool::Npm).map(|_| ())
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("模拟工具配置事务"));
        assert!(manager.intent_path(Tool::Npm).exists());
        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains(source));
        assert!(!after.contains("http://127.0.0.1:45725"));

        manager.recover_pending(Tool::Npm).unwrap();
        assert!(!manager.intent_path(Tool::Npm).exists());
        let status = manager.inspect(Tool::Npm);
        assert_eq!(status.state, ToolchainState::Applied);
        assert!(status.applied_proxy.is_none());
        assert_eq!(status.applied_source.as_deref(), Some(source));
        assert_eq!(fs::read_to_string(&path).unwrap(), after);
        let saved: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(manager.state_path(Tool::Npm)).unwrap())
                .unwrap();
        let after_hash = sha256_hex(after.as_bytes());
        assert_eq!(saved["applied_sha256"].as_str(), Some(after_hash.as_str()));
        assert!(saved["proxy_url"].is_null());
        assert_eq!(saved["package_source"].as_str(), Some(source));
        assert_eq!(saved["original"].as_str(), Some(original));

        assert!(!manager.clear_proxy(Tool::Npm).unwrap());
        manager.restore(Tool::Npm).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(manager.inspect(Tool::Npm).state, ToolchainState::NotApplied);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn pending_intent_conflict_preserves_target_snapshot_and_evidence() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();
        write_file(&path, "registry=https://registry.npmjs.org/\n");
        manager.apply(Tool::Npm, "http://127.0.0.1:45726").unwrap();
        let snapshot_before = fs::read(manager.state_path(Tool::Npm)).unwrap();

        let error = crash_at(TransactionPoint::TargetWritten, || {
            manager.apply(Tool::Npm, "http://127.0.0.1:45727")
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("模拟工具配置事务"));
        let mut external = fs::read_to_string(&path).unwrap();
        assert!(external.contains("45727"));
        external.push_str("audit=false\n");
        fs::write(&path, &external).unwrap();
        let evidence = fs::read(manager.intent_path(Tool::Npm)).unwrap();

        let error = manager.recover_pending(Tool::Npm).unwrap_err();
        assert!(format!("{error:#}").contains("既不是预期的新内容也不是操作前内容"));
        assert_eq!(fs::read_to_string(&path).unwrap(), external);
        assert_eq!(
            fs::read(manager.state_path(Tool::Npm)).unwrap(),
            snapshot_before
        );
        assert_eq!(fs::read(manager.intent_path(Tool::Npm)).unwrap(), evidence);
        assert!(matches!(
            manager.inspect(Tool::Npm).state,
            ToolchainState::Invalid(_)
        ));

        assert!(manager.apply(Tool::Npm, "http://127.0.0.1:45728").is_err());
        assert!(manager.restore(Tool::Npm).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), external);
        assert_eq!(
            fs::read(manager.state_path(Tool::Npm)).unwrap(),
            snapshot_before
        );
        assert_eq!(fs::read(manager.intent_path(Tool::Npm)).unwrap(), evidence);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn invalid_pending_intent_is_preserved_and_blocks_apply() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();
        let original = "registry=https://registry.npmjs.org/\n";
        write_file(&path, original);
        let intent = manager.intent_path(Tool::Npm);
        write_file(&intent, "{ not valid json");

        let error = manager.recover_pending(Tool::Npm).unwrap_err();
        assert!(format!("{error:#}").contains("不是有效的 JSON"));
        assert_eq!(fs::read_to_string(&intent).unwrap(), "{ not valid json");
        assert!(manager.apply(Tool::Npm, "http://127.0.0.1:45729").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(fs::read_to_string(&intent).unwrap(), "{ not valid json");
        assert!(matches!(
            manager.inspect(Tool::Npm).state,
            ToolchainState::Invalid(_)
        ));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    #[cfg(unix)]
    fn operation_lock_file_is_private_on_unix() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root();
        let manager = manager_for(&root);
        manager
            .apply(Tool::Npm, "http://127.0.0.1:45731")
            .unwrap();
        let mode = fs::metadata(
            root.join("app-home")
                .join("toolchain")
                .join(".operations.lock"),
        )
        .unwrap()
        .permissions()
        .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "工具配置操作锁文件必须仅当前用户可读写");
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn new_tool_config_file_is_private_and_existing_permissions_are_preserved() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();
        manager
            .apply(Tool::Npm, "http://127.0.0.1:45732")
            .unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "新建目标配置不应以默认宽权限落盘");

        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        manager
            .apply(Tool::Npm, "http://127.0.0.1:45733")
            .unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "已有目标配置权限必须保持不变");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn atomic_target_replacement_preserves_permissions_and_cleans_temp_files() {
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Npm).to_path_buf();
        let original = "registry=https://registry.npmjs.org/\n";
        write_file(&path, original);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        }

        manager.apply(Tool::Npm, "http://127.0.0.1:45730").unwrap();
        assert!(target_temp_names(&path).is_empty());
        assert!(!manager.intent_path(Tool::Npm).exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o640);
        }
        manager.restore(Tool::Npm).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(target_temp_names(&path).is_empty());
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
    fn git_no_proxy_overrides_are_applied_replaced_and_restored() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Git).to_path_buf();
        let original = "[user]\n\tname = Test User\n";
        write_file(&path, original);
        let proxy = "http://127.0.0.1:45735";
        let effective_proxy = |url: &str| {
            let output = Command::new("git")
                .arg("config")
                .arg("--file")
                .arg(&path)
                .arg("--get-urlmatch")
                .arg("http.proxy")
                .arg(url)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };

        assert!(
            manager
                .apply_git(proxy, &["*bad.internal.test".into()])
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(!manager.state_path(Tool::Git).exists());

        manager
            .apply_git(proxy, &["Example.COM.".into(), "*.internal.test".into()])
            .unwrap();
        let applied = fs::read_to_string(&path).unwrap();
        assert!(applied.contains("[http \"https://example.com/\"]"));
        assert!(applied.contains("[http \"http://example.com/\"]"));
        assert!(applied.contains("[http \"https://*.internal.test/\"]"));
        assert_eq!(effective_proxy("https://example.com/repo.git"), "");
        assert_eq!(effective_proxy("http://example.com/repo.git"), "");
        assert_eq!(effective_proxy("https://api.internal.test/repo.git"), "");
        assert_eq!(
            effective_proxy("https://deep.api.internal.test/repo.git"),
            proxy
        );
        assert_eq!(effective_proxy("https://other.test/repo.git"), proxy);
        let state_text = fs::read_to_string(manager.state_path(Tool::Git)).unwrap();
        assert!(state_text.contains("\"git_no_proxy\""));
        assert!(state_text.contains("example.com"));
        assert!(state_text.contains("*.internal.test"));
        assert_eq!(manager.inspect(Tool::Git).state, ToolchainState::Applied);

        manager.apply_git(proxy, &["*.other.test".into()]).unwrap();
        assert_eq!(effective_proxy("https://example.com/repo.git"), proxy);
        assert_eq!(effective_proxy("https://api.internal.test/repo.git"), proxy);
        assert_eq!(effective_proxy("https://svc.other.test/repo.git"), "");
        let reapplied = fs::read_to_string(&path).unwrap();
        assert!(!reapplied.contains("example.com"));
        assert!(!reapplied.contains("*.internal.test"));

        manager.restore(Tool::Git).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(!manager.state_path(Tool::Git).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn interrupted_git_no_proxy_apply_recovers_list_and_clear_restores_original() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Git).to_path_buf();
        let original = "[core]\n\tautocrlf = false\n";
        write_file(&path, original);
        let proxy = "http://127.0.0.1:45736";
        let pattern = "*.corp.example.test".to_string();

        let failed = crash_at(TransactionPoint::TargetWritten, || {
            manager.apply_git(proxy, std::slice::from_ref(&pattern))
        });
        assert!(failed.is_err());
        assert!(matches!(
            manager.inspect(Tool::Git).state,
            ToolchainState::Invalid(_)
        ));
        manager.recover_pending(Tool::Git).unwrap();
        assert_eq!(manager.inspect(Tool::Git).state, ToolchainState::Applied);
        let state_text = fs::read_to_string(manager.state_path(Tool::Git)).unwrap();
        assert!(state_text.contains("*.corp.example.test"));
        let output = Command::new("git")
            .arg("config")
            .arg("--file")
            .arg(&path)
            .arg("--get-urlmatch")
            .arg("http.proxy")
            .arg("https://git.corp.example.test/repo")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).trim().is_empty());

        assert!(manager.clear_proxy(Tool::Git).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(!manager.state_path(Tool::Git).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn tampered_git_no_proxy_snapshot_is_rejected_before_restore() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let root = temp_root();
        let manager = manager_for(&root);
        let path = manager.config_path(Tool::Git).to_path_buf();
        write_file(&path, "[user]\n\tname = Test User\n");
        manager
            .apply_git("http://127.0.0.1:45737", &["*.example.test".into()])
            .unwrap();
        let applied = fs::read_to_string(&path).unwrap();
        let state_path = manager.state_path(Tool::Git);
        let state_text = fs::read_to_string(&state_path)
            .unwrap()
            .replace("*.example.test", "*bad.test");
        fs::write(&state_path, state_text).unwrap();
        assert!(matches!(
            manager.inspect(Tool::Git).state,
            ToolchainState::Invalid(_)
        ));
        assert!(manager.restore(Tool::Git).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), applied);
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
        assert_eq!(
            package_source_environment_snippet(
                Tool::Npm,
                "  https://registry.npmjs.org/  ",
                ShellFlavor::Posix
            )
            .unwrap(),
            "export NPM_CONFIG_REGISTRY='https://registry.npmjs.org/'"
        );
        assert_eq!(
            package_source_environment_snippet(
                Tool::Pip,
                "https://pypi.tuna.tsinghua.edu.cn/simple/",
                ShellFlavor::Posix
            )
            .unwrap(),
            "export PIP_INDEX_URL='https://pypi.tuna.tsinghua.edu.cn/simple/'"
        );
        assert_eq!(
            package_source_environment_snippet(
                Tool::YarnClassic,
                "https://registry.npmmirror.com/",
                ShellFlavor::PowerShell
            )
            .unwrap(),
            "$env:npm_config_registry = 'https://registry.npmmirror.com/'"
        );
        assert_eq!(
            package_source_environment_snippet(
                Tool::YarnClassic,
                "https://registry.npmmirror.com/",
                ShellFlavor::Posix
            )
            .unwrap(),
            "export npm_config_registry='https://registry.npmmirror.com/'"
        );
        assert_eq!(
            package_source_environment_snippet(
                Tool::YarnBerry,
                "https://registry.npmmirror.com/",
                ShellFlavor::Cmd
            )
            .unwrap(),
            "set \"YARN_NPM_REGISTRY_SERVER=https://registry.npmmirror.com/\""
        );
        assert_eq!(
            package_source_environment_snippet(
                Tool::YarnBerry,
                "https://registry.npmmirror.com/",
                ShellFlavor::Posix
            )
            .unwrap(),
            "export YARN_NPM_REGISTRY_SERVER='https://registry.npmmirror.com/'"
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
        assert_eq!(ShellFlavor::Posix.label(), "POSIX");
    }

    #[test]
    fn package_source_preset_table_is_unique_https_and_shell_safe() {
        for (tool, presets) in [
            (Tool::Npm, package_source_presets(Tool::Npm)),
            (Tool::YarnClassic, package_source_presets(Tool::YarnClassic)),
            (Tool::YarnBerry, package_source_presets(Tool::YarnBerry)),
            (Tool::Pip, package_source_presets(Tool::Pip)),
        ] {
            assert!(presets.len() >= 2);
            let mut slugs = Vec::new();
            let mut urls = Vec::new();
            let mut labels = Vec::new();
            for preset in presets {
                let (label, url, slug) = *preset;
                assert!(!label.is_empty());
                assert!(!slug.is_empty());
                assert_eq!(normalize_package_source_url(url).unwrap(), url);
                for shell in [
                    ShellFlavor::PowerShell,
                    ShellFlavor::Cmd,
                    ShellFlavor::Posix,
                ] {
                    let snippet = package_source_environment_snippet(tool, url, shell);
                    assert!(snippet.unwrap().contains(url));
                }
                assert!(!slugs.contains(&slug));
                assert!(!urls.contains(&url));
                assert!(!labels.contains(&label));
                slugs.push(slug);
                urls.push(url);
                labels.push(label);
            }
        }
        assert_eq!(NPM_SOURCE_PRESETS.len(), 4);
        assert_eq!(PIP_SOURCE_PRESETS.len(), 5);
        assert_eq!(
            package_source_presets(Tool::Npm),
            NPM_SOURCE_PRESETS.as_slice()
        );
        assert_eq!(
            package_source_presets(Tool::Pip),
            PIP_SOURCE_PRESETS.as_slice()
        );
        assert_eq!(
            package_source_presets(Tool::YarnClassic),
            NPM_SOURCE_PRESETS.as_slice()
        );
        assert_eq!(
            package_source_presets(Tool::YarnBerry),
            NPM_SOURCE_PRESETS.as_slice()
        );
        assert!(package_source_presets(Tool::Git).is_empty());
    }

    #[test]
    fn posix_single_quoted_values_escape_quotes_and_prevent_expansion() {
        assert_eq!(
            posix_single_quoted("https://registry.example/simple"),
            "'https://registry.example/simple'"
        );
        assert_eq!(posix_single_quoted("a'b"), "'a'\\''b'");
        assert_eq!(
            posix_single_quoted("$HOME `id` $(echo x)"),
            "'$HOME `id` $(echo x)'"
        );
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
            assert!(
                package_source_environment_snippet(Tool::Npm, unsafe_url, ShellFlavor::Posix)
                    .is_err(),
                "unsafe URL unexpectedly produced a POSIX snippet: {unsafe_url:?}"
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

    #[test]
    fn toolchain_reads_are_bounded_and_require_regular_files() {
        let root = temp_root();
        let manager = manager_for(&root);
        let npmrc = manager.config_path(Tool::Npm).to_path_buf();
        assert!(read_config(&npmrc).unwrap().is_none());

        fs::create_dir_all(npmrc.parent().unwrap()).unwrap();
        fs::File::create(&npmrc)
            .unwrap()
            .set_len(MAX_TOOL_CONFIG_BYTES + 1)
            .unwrap();
        let error = format!("{:#}", read_config(&npmrc).unwrap_err());
        assert!(error.contains("字节上限"), "{error}");
        assert!(npmrc.exists());

        fs::write(&npmrc, [0xff, 0xfe]).unwrap();
        let error = format!("{:#}", read_config(&npmrc).unwrap_err());
        assert!(error.contains("UTF-8"), "{error}");

        fs::remove_file(&npmrc).unwrap();
        fs::create_dir(&npmrc).unwrap();
        assert!(read_config(&npmrc).is_err());
        fs::remove_dir(&npmrc).unwrap();

        fs::create_dir_all(manager.state_path(Tool::Npm).parent().unwrap()).unwrap();
        let state = manager.state_path(Tool::Npm);
        fs::File::create(&state)
            .unwrap()
            .set_len(MAX_TOOL_STATE_BYTES + 1)
            .unwrap();
        let error = format!("{:#}", manager.load_state(Tool::Npm).unwrap_err());
        assert!(error.contains("字节上限"), "{error}");
        assert!(state.exists());

        let intent = manager.intent_path(Tool::Npm);
        fs::File::create(&intent)
            .unwrap()
            .set_len(MAX_TOOL_STATE_BYTES + 1)
            .unwrap();
        let error = format!("{:#}", manager.load_intent(Tool::Npm).unwrap_err());
        assert!(error.contains("字节上限"), "{error}");
        assert!(intent.exists());

        fs::remove_file(&state).unwrap();
        fs::create_dir(&state).unwrap();
        assert!(manager.load_state(Tool::Npm).is_err());
        let _ = fs::remove_dir_all(root);
    }
}
