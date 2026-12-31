use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::Read,
    net::IpAddr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::rules::{Rule, RuleSet};
use crate::system_proxy::SystemProxyProtocols;

pub const APP_DIR_NAME: &str = ".dev-sidecar-gpui";
pub const CONFIG_VERSION: u32 = 1;
pub const MAX_CONFIG_RULES: usize = 1024;
pub const MAX_CONFIG_FILE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_DNS_ROUTING_TARGETS: usize = 16;
pub const DEFAULT_CONFIG_SOURCE: &str = include_str!("../resources/default-config.json");

/// Root configuration persisted as JSON5 in the DevSidecar GPUI home directory.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Config {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub system_proxy: SystemProxyConfig,
    /// Explicit user-level developer-tool settings.
    #[serde(default)]
    pub toolchain: ToolchainConfig,
    /// Opt-in, process-local DNS preference and user-space upstream routing.
    #[serde(default)]
    pub dns_routing: DnsRoutingConfig,
    /// Bounded retention for the privacy-preserving traffic JSONL log.
    #[serde(default)]
    pub logs: LoggingConfig,
    /// Whether the application registers a per-user run-at-login entry.
    /// Stored so the UI reflects the intended state; the actual registry entry
    /// is written only when the user explicitly toggles it.
    #[serde(default)]
    pub autostart: bool,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

fn default_version() -> u32 {
    CONFIG_VERSION
}

impl Default for Config {
    fn default() -> Self {
        serde_json::from_str(DEFAULT_CONFIG_SOURCE)
            .expect("the embedded default config must be valid")
    }
}

/// Parse strict JSON on the fast path (this is what the UI writes). For hand-written
/// JSON5, use a dedicated large stack: the pest-based JSON5 parser is recursive and
/// can exhaust the default Windows thread stack in debug builds.
fn parse_config_text(text: &str) -> std::result::Result<Config, String> {
    if let Ok(config) = serde_json::from_str::<Config>(text) {
        return Ok(config);
    }
    let owned = text.to_owned();
    let handle = std::thread::Builder::new()
        .name("ds-config-json5".into())
        .stack_size(64 * 1024 * 1024)
        .spawn(move || json5::from_str::<Config>(&owned).map_err(|error| error.to_string()))
        .map_err(|error| format!("无法创建 JSON5 解析线程: {error}"))?;
    match handle.join() {
        Ok(result) => result,
        Err(_) => Err("JSON5 解析线程异常终止（配置可能过于复杂）".into()),
    }
}

/// Read a configuration file without letting an oversized or non-regular path
/// consume arbitrary memory before JSON5 parsing rejects or truncates it.
fn read_config_file_bounded(path: &Path) -> Result<Vec<u8>> {
    let file = File::open(path).with_context(|| format!("无法打开配置文件 {}", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("无法读取配置文件信息 {}", path.display()))?;
    if !metadata.is_file() {
        bail!("配置路径不是普通文件: {}", path.display());
    }
    if metadata.len() > MAX_CONFIG_FILE_BYTES as u64 {
        bail!("配置文件超过 8 MiB 上限: {}", path.display());
    }
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("无法读取配置文件 {}", path.display()))?;
    if bytes.len() > MAX_CONFIG_FILE_BYTES {
        bail!("配置文件超过 8 MiB 上限: {}", path.display());
    }
    Ok(bytes)
}

impl Config {
    /// Check values that would otherwise turn into obscure runtime errors.
    pub fn validate(&self) -> Result<()> {
        if self.version != CONFIG_VERSION {
            bail!(
                "配置 version {} 不受支持（当前仅支持 {}）",
                self.version,
                CONFIG_VERSION
            );
        }
        if self.server.host.trim().is_empty() {
            bail!("server.host 不能为空");
        }
        let listen_ip =
            self.server.host.parse::<IpAddr>().with_context(|| {
                format!("server.host `{}` 不是有效的 IP 地址", self.server.host)
            })?;
        if !listen_ip.is_loopback() {
            bail!(
                "server.host `{}` 不是回环地址；当前版本没有代理认证或来源白名单，拒绝监听非回环地址，请改为 127.0.0.1 或 ::1",
                self.server.host
            );
        }
        if self.server.port == 0 {
            bail!("server.port 必须在 1..=65535 之间");
        }
        if self.server.default_timeout_ms < 100 {
            bail!("server.default_timeout_ms 不能小于 100");
        }
        if self.server.default_timeout_ms > 86_400_000 {
            bail!("server.default_timeout_ms 不能大于 86400000");
        }
        if !(256..=1_048_576).contains(&self.server.max_header_bytes) {
            bail!("server.max_header_bytes 必须在 256..=1048576 之间");
        }
        if !(1..=268_435_456).contains(&self.server.max_request_body_bytes) {
            bail!("server.max_request_body_bytes 必须在 1..=268435456 之间");
        }
        if !(1..=4096).contains(&self.server.max_connections) {
            bail!("server.max_connections 必须在 1..=4096 之间");
        }
        if !(1..=512).contains(&self.server.max_concurrent_per_target) {
            bail!("server.max_concurrent_per_target 必须在 1..=512 之间");
        }
        if !(1..=64).contains(&self.server.max_concurrent_stream_uploads) {
            bail!("server.max_concurrent_stream_uploads 必须在 1..=64 之间");
        }
        if !(1..=64).contains(&self.server.max_concurrent_buffered_request_bodies) {
            bail!("server.max_concurrent_buffered_request_bodies 必须在 1..=64 之间");
        }
        if !(100..=86_400_000).contains(&self.server.transfer_total_timeout_ms) {
            bail!("server.transfer_total_timeout_ms 必须在 100..=86400000 之间");
        }
        if self.server.max_requests_per_second > 100_000 {
            bail!("server.max_requests_per_second 不能大于 100000（0 表示不启用速率限制）");
        }
        if self.server.websocket_idle_timeout_secs > 3600 {
            bail!("server.websocket_idle_timeout_secs 必须为 0（关闭）或 1..=3600");
        }
        if self.server.opaque_connect_idle_timeout_secs > 3600 {
            bail!("server.opaque_connect_idle_timeout_secs 必须为 0（关闭）或 1..=3600");
        }
        if self.server.tunnel_total_timeout_secs > 86_400 {
            bail!("server.tunnel_total_timeout_secs 必须为 0（关闭）或 1..=86400");
        }
        if self.rules.len() > MAX_CONFIG_RULES {
            bail!("规则数量不能超过 {MAX_CONFIG_RULES}");
        }
        self.dns_routing
            .validate()
            .context("dns_routing 配置校验失败")?;
        if !(1024..=1_073_741_824).contains(&self.logs.max_file_bytes) {
            bail!("logs.max_file_bytes 必须在 1024..=1073741824 之间");
        }
        if self.logs.max_archived_files > 32 {
            bail!("logs.max_archived_files 必须在 0..=32 之间");
        }
        crate::toolchain::normalize_git_no_proxy(&self.toolchain.git_no_proxy)
            .context("toolchain.git_no_proxy 配置校验失败")?;
        crate::system_proxy::validate_bypass(&self.system_proxy.bypass)
            .context("system_proxy.bypass 配置校验失败")?;

        let mut ids = std::collections::HashSet::new();
        for rule in &self.rules {
            if rule.id.trim().is_empty() {
                bail!("规则 id 不能为空");
            }
            if !ids.insert(rule.id.as_str()) {
                bail!("规则 id 重复: {}", rule.id);
            }
            if rule.name.trim().is_empty() {
                bail!("规则 `{}` 的名称不能为空", rule.id);
            }
        }
        RuleSet::compile(&self.rules).context("规则编译失败")?;
        Ok(())
    }

    /// Number of rules the user has enabled.
    pub fn enabled_rule_count(&self) -> usize {
        self.rules.iter().filter(|rule| rule.enabled).count()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub intercept: bool,
    pub verify_upstream_tls: bool,
    pub default_timeout_ms: u64,
    pub max_request_body_bytes: usize,
    pub max_header_bytes: usize,
    /// Total accepted client connections allowed at once; excess connections
    /// receive 503 before any request bytes are processed.
    pub max_connections: usize,
    /// Maximum in-flight forwarded exchanges or opaque CONNECT tunnels per
    /// destination key (protocol, host, port and effective SNI). Excess
    /// requests receive 503 before upstream I/O or a successful response.
    pub max_concurrent_per_target: usize,
    /// Maximum simultaneous forwarded streaming request bodies. A permit is
    /// held only until that body has been relayed or failed, not for the
    /// subsequent response download.
    pub max_concurrent_stream_uploads: usize,
    /// Maximum simultaneous non-streaming forwarded requests that declare a
    /// request body and therefore buffer it up to max_request_body_bytes.
    pub max_concurrent_buffered_request_bodies: usize,
    /// Total wall-clock budget for one forwarded response-body relay or one
    /// streaming request-body upload. Separate from per-I/O idle timeouts.
    pub transfer_total_timeout_ms: u64,
    /// Global token-bucket request rate; burst capacity equals the same number,
    /// 0 disables rate limiting. CONNECT counts as one request.
    pub max_requests_per_second: u32,
    /// Opt-in streaming for fixed-length forwarded request bodies. Defaults off.
    pub stream_request_body: bool,
    /// Opt-in idle timeout for confirmed WebSocket 101 tunnels. Zero disables it.
    pub websocket_idle_timeout_secs: u64,
    /// Opt-in idle timeout for opaque CONNECT tunnels. Zero disables it.
    pub opaque_connect_idle_timeout_secs: u64,
    /// Opt-in total lifetime for opaque CONNECT and confirmed WebSocket 101
    /// tunnels, measured from tunnel establishment. Zero disables it.
    pub tunnel_total_timeout_secs: u64,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 31181,
            intercept: true,
            verify_upstream_tls: true,
            default_timeout_ms: 20_000,
            max_request_body_bytes: 32 * 1024 * 1024,
            max_header_bytes: 64 * 1024,
            max_connections: 512,
            max_concurrent_per_target: 32,
            max_concurrent_stream_uploads: 4,
            max_concurrent_buffered_request_bodies: 8,
            transfer_total_timeout_ms: 300_000,
            max_requests_per_second: 1_000,
            stream_request_body: false,
            websocket_idle_timeout_secs: 0,
            opaque_connect_idle_timeout_secs: 0,
            tunnel_total_timeout_secs: 0,
        }
    }
}

impl ServerConfig {
    /// Address that local applications should use. Wildcard binds are reached over loopback.
    pub fn client_address(&self) -> String {
        let host = match self.host.as_str() {
            "0.0.0.0" => "127.0.0.1",
            "::" => "::1",
            other => other,
        };
        if host.contains(':') {
            format!("[{host}]:{}", self.port)
        } else {
            format!("{host}:{}", self.port)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SystemProxyConfig {
    pub auto_enable: bool,
    pub bypass: Vec<String>,
    /// Browser protocols routed through the local proxy. Defaults to the
    /// historical HTTP+HTTPS mode so existing configuration files are
    /// behavior-compatible.
    pub protocols: SystemProxyProtocols,
}

/// Explicit toolchain preferences that are not owned by a tool snapshot.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ToolchainConfig {
    /// Git URL-match host patterns that receive empty per-URL proxy overrides
    /// when the local Git proxy is applied. Exact labels or whole `*` labels
    /// are accepted (for example `example.com` or `*.example.com`).
    pub git_no_proxy: Vec<String>,
}

impl Default for SystemProxyConfig {
    fn default() -> Self {
        Self {
            auto_enable: true,
            bypass: vec![
                "localhost".into(),
                "127.*".into(),
                "10.*".into(),
                "172.16.*".into(),
                "192.168.*".into(),
                "<local>".into(),
            ],
            protocols: SystemProxyProtocols::HttpAndHttps,
        }
    }
}

pub const DEFAULT_LOG_MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
pub const DEFAULT_LOG_MAX_ARCHIVED_FILES: u8 = 4;

/// Rotation policy for the local traffic JSONL log.
///
/// `max_file_bytes` is the threshold for starting a new active file; a single
/// JSON line is never split, so the active file may exceed it by one record.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct LoggingConfig {
    pub max_file_bytes: u64,
    pub max_archived_files: u8,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            max_file_bytes: DEFAULT_LOG_MAX_FILE_BYTES,
            max_archived_files: DEFAULT_LOG_MAX_ARCHIVED_FILES,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct DnsRoutingConfig {
    /// Enables applying and using in-memory upstream IP routes. Defaults to off.
    pub enabled: bool,
    /// Allows periodic probes while the proxy is running. Defaults to off.
    pub auto_refresh: bool,
    /// Delay between automatic probe rounds, in seconds.
    pub refresh_interval_secs: u64,
    /// Per-step timeout for DNS, TCP and TLS work, in milliseconds.
    pub probe_timeout_ms: u64,
    /// Maximum number of whitelist targets probed at the same time.
    pub max_concurrent_targets: usize,
    /// Public DNS names that may be probed and routed. Defaults to the
    /// historical GitHub whitelist; user-configured entries are validated as
    /// public hostnames and never include IP literals or local names.
    pub targets: Vec<String>,
}

impl Default for DnsRoutingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_refresh: false,
            refresh_interval_secs: 900,
            probe_timeout_ms: 3_000,
            max_concurrent_targets: 2,
            targets: crate::dns_routing::ROUTING_TARGETS
                .iter()
                .map(|target| (*target).to_string())
                .collect(),
        }
    }
}

impl DnsRoutingConfig {
    pub fn validate(&self) -> Result<()> {
        if !(60..=86_400).contains(&self.refresh_interval_secs) {
            bail!("dns_routing.refresh_interval_secs 必须在 60..=86400 之间");
        }
        if !(500..=10_000).contains(&self.probe_timeout_ms) {
            bail!("dns_routing.probe_timeout_ms 必须在 500..=10000 之间");
        }
        if !(1..=4).contains(&self.max_concurrent_targets) {
            bail!("dns_routing.max_concurrent_targets 必须在 1..=4 之间");
        }
        self.normalized_targets()?;
        Ok(())
    }

    /// Validate and normalize the configured probe targets. IP literals,
    /// single-label names, local/reserved suffixes, duplicates and oversized
    /// lists are rejected so the whitelist cannot become a LAN scanner.
    pub fn normalized_targets(&self) -> Result<Vec<String>> {
        if self.targets.is_empty() {
            bail!("dns_routing.targets 不能为空");
        }
        if self.targets.len() > MAX_DNS_ROUTING_TARGETS {
            bail!(
                "dns_routing.targets 最多允许 {MAX_DNS_ROUTING_TARGETS} 个目标"
            );
        }
        let mut normalized = Vec::with_capacity(self.targets.len());
        let mut seen = std::collections::HashSet::new();
        for target in &self.targets {
            let target = crate::dns_routing::normalize_routing_target(target)
                .with_context(|| format!("dns_routing.targets 中的目标无效: {target}"))?;
            if !seen.insert(target.clone()) {
                bail!("dns_routing.targets 不能包含重复目标: {target}");
            }
            normalized.push(target);
        }
        Ok(normalized)
    }
}

/// The DevSidecar GPUI home directory, overridable with `DEVSIDECAR_HOME`.
///
/// The default is intentionally separate from the upstream Electron app's
/// `~/.dev-sidecar` so both applications can keep their own config, CA and
/// logs without overwriting each other.
pub fn default_home() -> PathBuf {
    home_from(
        env::var_os("DEVSIDECAR_HOME"),
        env::var_os("USERPROFILE"),
        env::var_os("HOME"),
    )
}

fn home_from(
    custom: Option<OsString>,
    user_profile: Option<OsString>,
    home: Option<OsString>,
) -> PathBuf {
    if let Some(custom) = custom {
        return PathBuf::from(custom);
    }
    user_profile
        .or(home)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_DIR_NAME)
}

#[derive(Debug, Clone)]
pub struct ConfigStore {
    home: PathBuf,
}

impl ConfigStore {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn config_path(&self) -> PathBuf {
        self.home.join("config.json5")
    }

    pub fn backup_path(&self) -> PathBuf {
        self.home.join("config.json5.bak")
    }

    pub fn ca_dir(&self) -> PathBuf {
        self.home.join("ca")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.home.join("logs")
    }

    pub fn traffic_log_path(&self) -> PathBuf {
        self.logs_dir().join("traffic.jsonl")
    }

    /// Load an existing config or materialise the embedded defaults on first run.
    /// A malformed existing file is never overwritten; the error is returned to the caller.
    pub fn load_or_init(&self) -> Result<Config> {
        let path = self.config_path();
        if path.exists() {
            let bytes = read_config_file_bounded(&path)?;
            let text = String::from_utf8(bytes).map_err(|_| {
                anyhow::anyhow!("配置文件不是有效的 UTF-8 文本: {}", path.display())
            })?;
            let config = parse_config_text(&text)
                .map_err(anyhow::Error::msg)
                .with_context(|| format!("配置文件不是有效的 JSON5: {}", path.display()))?;
            config
                .validate()
                .with_context(|| format!("配置文件校验失败: {}", path.display()))?;
            Ok(config)
        } else {
            let config = Config::default();
            config.validate()?;
            self.save(&config)?;
            Ok(config)
        }
    }

    pub fn save(&self, config: &Config) -> Result<()> {
        config.validate()?;
        fs::create_dir_all(&self.home)
            .with_context(|| format!("无法创建数据目录 {}", self.home.display()))?;
        let _save_lock = self.acquire_save_lock()?;
        let text = serde_json::to_string_pretty(config)? + "\n";
        let path = self.config_path();
        if path.exists() {
            // Keep the last complete file for manual rollback; the actual
            // replacement is a same-directory temp file + atomic rename.
            let previous = read_config_file_bounded(&path)
                .with_context(|| format!("无法读取当前配置 {}", path.display()))?;
            crate::state_file::write_private_atomic(&self.backup_path(), &previous)
                .with_context(|| format!("无法备份当前配置到 {}", self.backup_path().display()))?;
        }
        crate::state_file::write_private_atomic(&path, text.as_bytes())
            .with_context(|| format!("无法保存配置 {}", path.display()))
    }

    /// Preserve an unparseable or invalid `config.json5` as
    /// `config.invalid.json5` before the UI falls back to defaults.
    ///
    /// The source is read through the same bounded, regular-file-only path as
    /// normal loading and the backup is written with the private atomic writer,
    /// so an oversized/hostile file cannot exhaust memory or expose sensitive
    /// rule content through a default-permission copy.
    pub fn backup_invalid_config(&self) -> Result<PathBuf> {
        let source = self.config_path();
        let bytes = read_config_file_bounded(&source)?;
        let backup = self.home.join("config.invalid.json5");
        crate::state_file::write_private_atomic(&backup, &bytes)
            .with_context(|| format!("无法备份无效配置到 {}", backup.display()))?;
        Ok(backup)
    }

    fn acquire_save_lock(&self) -> Result<File> {
        let path = self.home.join(".config.json5.lock");
        // The lock file is application-owned state: create it privately
        // (Unix 0600, Windows protected DACL) before taking the OS lock.
        let file = crate::state_file::open_private_lock(&path)
            .with_context(|| format!("无法打开配置保存锁 {}", path.display()))?;
        file.lock()
            .with_context(|| format!("无法获取配置保存锁 {}", path.display()))?;
        Ok(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    static TEMP_HOME_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    #[test]
    fn embedded_default_config_is_valid() {
        let config = Config::default();
        config.validate().unwrap();
        assert_eq!(config.server.port, 31181);
        assert_eq!(config.server.host, "127.0.0.1");
        assert!(config.rules.len() >= 7);
        assert!(config.enabled_rule_count() >= 5);
    }

    #[test]
    fn default_home_is_app_specific_and_can_be_overridden() {
        assert_eq!(APP_DIR_NAME, ".dev-sidecar-gpui");

        let profile = PathBuf::from("profile-dir");
        assert_eq!(
            home_from(None, Some(profile.clone().into_os_string()), None),
            profile.join(APP_DIR_NAME)
        );
        let home = PathBuf::from("home-dir");
        assert_eq!(
            home_from(None, None, Some(home.clone().into_os_string())),
            home.join(APP_DIR_NAME)
        );
        let custom = PathBuf::from("custom-dir");
        assert_eq!(
            home_from(
                Some(custom.clone().into_os_string()),
                Some(profile.into_os_string()),
                Some(home.into_os_string()),
            ),
            custom
        );
        assert_eq!(
            home_from(None, None, None),
            PathBuf::from(".").join(APP_DIR_NAME)
        );
    }

    #[test]
    fn invalid_port_is_rejected() {
        let mut config = Config::default();
        config.server.port = 0;
        assert!(config.validate().is_err());
    }

    #[test]
    fn max_connections_is_bounded_and_legacy_compatible() {
        assert_eq!(Config::default().server.max_connections, 512);
        let legacy =
            parse_config_text(r#"{"version":1,"server":{"port":31200},"rules":[]}"#).unwrap();
        assert_eq!(legacy.server.max_connections, 512);
        for invalid in [0, 4097] {
            let config = Config {
                server: ServerConfig {
                    max_connections: invalid,
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            assert!(config.validate().is_err());
        }
        for valid in [1, 512, 4096] {
            let config = Config {
                server: ServerConfig {
                    max_connections: valid,
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            config.validate().unwrap();
        }
    }

    #[test]
    fn default_timeout_is_bounded() {
        for invalid in [0, 99, 86_400_001] {
            let config = Config {
                server: ServerConfig {
                    default_timeout_ms: invalid,
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            assert!(config.validate().is_err());
        }
        for valid in [100, 20_000, 86_400_000] {
            let config = Config {
                server: ServerConfig {
                    default_timeout_ms: valid,
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            config.validate().unwrap();
        }
    }

    #[test]
    fn header_and_body_limits_are_bounded() {
        for invalid in [255, 1_048_577] {
            let config = Config {
                server: ServerConfig {
                    max_header_bytes: invalid,
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            assert!(config.validate().is_err());
        }
        for valid in [256, 64 * 1024, 1_048_576] {
            let config = Config {
                server: ServerConfig {
                    max_header_bytes: valid,
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            config.validate().unwrap();
        }
        for invalid in [0usize, 268_435_457] {
            let config = Config {
                server: ServerConfig {
                    max_request_body_bytes: invalid,
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            assert!(config.validate().is_err());
        }
        for valid in [1, 32 * 1024 * 1024, 268_435_456] {
            let config = Config {
                server: ServerConfig {
                    max_request_body_bytes: valid,
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            config.validate().unwrap();
        }
    }

    #[test]
    fn per_target_concurrency_is_bounded_and_legacy_compatible() {
        assert_eq!(Config::default().server.max_concurrent_per_target, 32);
        let legacy =
            parse_config_text(r#"{"version":1,"server":{"port":31200},"rules":[]}"#).unwrap();
        assert_eq!(legacy.server.max_concurrent_per_target, 32);
        for invalid in [0, 513] {
            let config = Config {
                server: ServerConfig {
                    max_concurrent_per_target: invalid,
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            assert!(config.validate().is_err());
        }
        for valid in [1, 32, 512] {
            let config = Config {
                server: ServerConfig {
                    max_concurrent_per_target: valid,
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            config.validate().unwrap();
        }
    }

    #[test]
    fn concurrent_stream_upload_limit_is_bounded_and_legacy_compatible() {
        assert_eq!(Config::default().server.max_concurrent_stream_uploads, 4);
        let legacy =
            parse_config_text(r#"{"version":1,"server":{"port":31200},"rules":[]}"#).unwrap();
        assert_eq!(legacy.server.max_concurrent_stream_uploads, 4);
        for invalid in [0, 65] {
            let config = Config {
                server: ServerConfig {
                    max_concurrent_stream_uploads: invalid,
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            assert!(config.validate().is_err());
        }
        for valid in [1, 4, 64] {
            let config = Config {
                server: ServerConfig {
                    max_concurrent_stream_uploads: valid,
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            config.validate().unwrap();
        }
    }

    #[test]
    fn buffered_request_body_limit_is_bounded_and_legacy_compatible() {
        assert_eq!(
            Config::default()
                .server
                .max_concurrent_buffered_request_bodies,
            8
        );
        let legacy =
            parse_config_text(r#"{"version":1,"server":{"port":31200},"rules":[]}"#).unwrap();
        assert_eq!(legacy.server.max_concurrent_buffered_request_bodies, 8);
        for invalid in [0, 65] {
            let config = Config {
                server: ServerConfig {
                    max_concurrent_buffered_request_bodies: invalid,
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            assert!(config.validate().is_err());
        }
        for valid in [1, 8, 64] {
            let config = Config {
                server: ServerConfig {
                    max_concurrent_buffered_request_bodies: valid,
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            config.validate().unwrap();
        }
    }

    #[test]
    fn total_transfer_timeout_is_bounded_and_legacy_compatible() {
        assert_eq!(Config::default().server.transfer_total_timeout_ms, 300_000);
        let legacy =
            parse_config_text(r#"{"version":1,"server":{"port":31200},"rules":[]}"#).unwrap();
        assert_eq!(legacy.server.transfer_total_timeout_ms, 300_000);
        for invalid in [0, 99, 86_400_001] {
            let config = Config {
                server: ServerConfig {
                    transfer_total_timeout_ms: invalid,
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            assert!(config.validate().is_err());
        }
        for valid in [100, 300_000, 86_400_000] {
            let config = Config {
                server: ServerConfig {
                    transfer_total_timeout_ms: valid,
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            config.validate().unwrap();
        }
    }

    #[test]
    fn request_rate_limit_is_bounded_and_legacy_compatible() {
        assert_eq!(Config::default().server.max_requests_per_second, 1_000);
        let legacy =
            parse_config_text(r#"{"version":1,"server":{"port":31200},"rules":[]}"#).unwrap();
        assert_eq!(legacy.server.max_requests_per_second, 1_000);
        let invalid = Config {
            server: ServerConfig {
                max_requests_per_second: 100_001,
                ..ServerConfig::default()
            },
            ..Config::default()
        };
        assert!(invalid.validate().is_err());
        for valid in [0, 1, 100_000] {
            let config = Config {
                server: ServerConfig {
                    max_requests_per_second: valid,
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            config.validate().unwrap();
        }
    }

    #[test]
    fn streaming_request_body_defaults_off_and_old_configs_remain_compatible() {
        assert!(!Config::default().server.stream_request_body);
        let legacy =
            parse_config_text(r#"{"version":1,"server":{"port":31200},"rules":[]}"#).unwrap();
        assert!(!legacy.server.stream_request_body);
        assert_eq!(legacy.server.port, 31200);
    }

    #[test]
    fn websocket_idle_timeout_is_opt_in_bounded_and_legacy_compatible() {
        assert_eq!(Config::default().server.websocket_idle_timeout_secs, 0);
        let legacy =
            parse_config_text(r#"{"version":1,"server":{"port":31200},"rules":[]}"#).unwrap();
        assert_eq!(legacy.server.websocket_idle_timeout_secs, 0);
        for seconds in [0, 1, 3600] {
            let mut config = Config::default();
            config.server.websocket_idle_timeout_secs = seconds;
            config.validate().unwrap();
        }
        let mut invalid = Config::default();
        invalid.server.websocket_idle_timeout_secs = 3601;
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn opaque_connect_idle_timeout_is_opt_in_bounded_and_legacy_compatible() {
        assert_eq!(Config::default().server.opaque_connect_idle_timeout_secs, 0);
        let legacy =
            parse_config_text(r#"{"version":1,"server":{"port":31200},"rules":[]}"#).unwrap();
        assert_eq!(legacy.server.opaque_connect_idle_timeout_secs, 0);
        for seconds in [0, 1, 3600] {
            let mut config = Config::default();
            config.server.opaque_connect_idle_timeout_secs = seconds;
            config.validate().unwrap();
        }
        let mut invalid = Config::default();
        invalid.server.opaque_connect_idle_timeout_secs = 3601;
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn tunnel_total_timeout_is_opt_in_bounded_and_legacy_compatible() {
        assert_eq!(Config::default().server.tunnel_total_timeout_secs, 0);
        let legacy =
            parse_config_text(r#"{"version":1,"server":{"port":31200},"rules":[]}"#).unwrap();
        assert_eq!(legacy.server.tunnel_total_timeout_secs, 0);
        for seconds in [0, 1, 86_400] {
            let mut config = Config::default();
            config.server.tunnel_total_timeout_secs = seconds;
            config.validate().unwrap();
        }
        let mut invalid = Config::default();
        invalid.server.tunnel_total_timeout_secs = 86_401;
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn json5_comments_unquoted_keys_and_trailing_commas_are_accepted() {
        let text = r#"{
            // JSON5-only syntax
            version: 1,
            server: { host: "127.0.0.1", port: 31200, },
            rules: [],
        }"#;
        let config = parse_config_text(text).unwrap();
        assert_eq!(config.server.port, 31200);
        assert!(config.rules.is_empty());
        assert_eq!(config.server.host, "127.0.0.1");
    }

    #[test]
    fn duplicate_rule_ids_are_rejected() {
        let mut config = Config::default();
        let duplicate = config.rules[0].clone();
        config.rules.push(duplicate);
        assert!(config.validate().is_err());
    }

    #[test]
    fn wildcard_bind_uses_loopback_for_clients() {
        let server = ServerConfig {
            host: "0.0.0.0".into(),
            ..Default::default()
        };
        assert_eq!(server.client_address(), "127.0.0.1:31181");
    }

    #[test]
    fn listener_validation_rejects_non_loopback_addresses() {
        for host in ["0.0.0.0", "192.168.1.10", "::", "2001:db8::1"] {
            let config = Config {
                server: ServerConfig {
                    host: host.to_string(),
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            let error = config.validate().unwrap_err().to_string();
            assert!(error.contains("回环"), "host {host}: {error}");
        }
        for host in ["127.0.0.1", "127.0.0.2", "::1"] {
            let config = Config {
                server: ServerConfig {
                    host: host.to_string(),
                    ..ServerConfig::default()
                },
                ..Config::default()
            };
            config.validate().unwrap();
        }
    }

    #[test]
    fn dns_routing_defaults_off_and_old_configs_remain_compatible() {
        let config = Config::default();
        assert!(!config.dns_routing.enabled);
        assert!(!config.dns_routing.auto_refresh);
        assert_eq!(config.dns_routing.refresh_interval_secs, 900);
        assert_eq!(config.dns_routing.probe_timeout_ms, 3_000);
        assert_eq!(config.dns_routing.max_concurrent_targets, 2);

        let legacy = parse_config_text(r#"{"version":1,"rules":[]}"#).unwrap();
        assert_eq!(legacy.dns_routing, DnsRoutingConfig::default());
    }

    #[test]
    fn dns_routing_rejects_out_of_range_timing_and_concurrency() {
        let routing = DnsRoutingConfig {
            refresh_interval_secs: 59,
            ..DnsRoutingConfig::default()
        };
        assert!(routing.validate().is_err());
        let routing = DnsRoutingConfig {
            refresh_interval_secs: 86_401,
            ..DnsRoutingConfig::default()
        };
        assert!(routing.validate().is_err());
        let routing = DnsRoutingConfig {
            probe_timeout_ms: 499,
            ..DnsRoutingConfig::default()
        };
        assert!(routing.validate().is_err());
        let routing = DnsRoutingConfig {
            probe_timeout_ms: 10_001,
            ..DnsRoutingConfig::default()
        };
        assert!(routing.validate().is_err());
        let routing = DnsRoutingConfig {
            max_concurrent_targets: 0,
            ..DnsRoutingConfig::default()
        };
        assert!(routing.validate().is_err());
        let routing = DnsRoutingConfig {
            max_concurrent_targets: 5,
            ..DnsRoutingConfig::default()
        };
        assert!(routing.validate().is_err());
    }

    #[test]
    fn dns_routing_targets_are_public_hostnames_with_bounded_unique_list() {
        let defaults = DnsRoutingConfig::default();
        assert_eq!(defaults.targets.len(), 7);
        defaults.validate().unwrap();

        let normalized = DnsRoutingConfig {
            targets: vec![" Example.COM. ".into()],
            ..DnsRoutingConfig::default()
        }
        .normalized_targets()
        .unwrap();
        assert_eq!(normalized, vec!["example.com".to_string()]);

        for target in [
            "127.0.0.1",
            "::1",
            "localhost",
            "example",
            "example.local",
            "example.internal",
            "example.lan",
            "example.home.arpa",
            "example.test",
            "example.example",
            "-bad.example.com",
            "bad-.example.com",
            "bad..example.com",
            "bad_domain.example.com",
        ] {
            let config = DnsRoutingConfig {
                targets: vec![target.into()],
                ..DnsRoutingConfig::default()
            };
            assert!(
                config.normalized_targets().is_err(),
                "target should be rejected: {target}"
            );
        }

        let duplicate = DnsRoutingConfig {
            targets: vec!["example.com".into(), "EXAMPLE.COM.".into()],
            ..DnsRoutingConfig::default()
        };
        assert!(duplicate.normalized_targets().is_err());

        let empty = DnsRoutingConfig {
            targets: Vec::new(),
            ..DnsRoutingConfig::default()
        };
        assert!(empty.normalized_targets().is_err());

        let too_many = DnsRoutingConfig {
            targets: (0..=MAX_DNS_ROUTING_TARGETS)
                .map(|index| format!("host{index}.example.com"))
                .collect(),
            ..DnsRoutingConfig::default()
        };
        assert!(too_many.normalized_targets().is_err());
    }

    #[test]
    fn logging_policy_is_bounded_and_legacy_configs_keep_defaults() {
        let defaults = Config::default();
        assert_eq!(defaults.logs.max_file_bytes, 16 * 1024 * 1024);
        assert_eq!(defaults.logs.max_archived_files, 4);
        let legacy: Config = serde_json::from_str(r#"{"version":1,"server":{}}"#).unwrap();
        assert_eq!(legacy.logs, defaults.logs);
        legacy.validate().unwrap();

        for bytes in [1023, 1_073_741_825] {
            let mut invalid = Config::default();
            invalid.logs.max_file_bytes = bytes;
            assert!(invalid.validate().is_err());
        }
        let mut invalid = Config::default();
        invalid.logs.max_archived_files = 33;
        assert!(invalid.validate().is_err());
        let mut zero_archives = Config::default();
        zero_archives.logs.max_archived_files = 0;
        zero_archives.validate().unwrap();
    }

    fn temp_home() -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = TEMP_HOME_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "ds-config-{}-{nonce}-{sequence}",
            std::process::id()
        ))
    }

    #[test]
    fn save_replaces_config_atomically_and_keeps_previous_complete_backup() {
        let home = temp_home();
        let store = ConfigStore::new(home.clone());
        let mut config = Config::default();
        config.server.port = 31182;
        store.save(&config).unwrap();
        assert!(!store.backup_path().exists());
        config.server.port = 31183;
        store.save(&config).unwrap();

        let current = parse_config_text(&fs::read_to_string(store.config_path()).unwrap()).unwrap();
        let previous =
            parse_config_text(&fs::read_to_string(store.backup_path()).unwrap()).unwrap();
        assert_eq!(current.server.port, 31183);
        assert_eq!(previous.server.port, 31182);
        assert!(fs::read_dir(&home).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".config.json5.tmp-")
        }));
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    #[cfg(unix)]
    fn save_lock_file_is_private_on_unix() {
        use std::os::unix::fs::PermissionsExt;
        let home = temp_home();
        let store = ConfigStore::new(home.clone());
        store.save(&Config::default()).unwrap();
        let mode = fs::metadata(home.join(".config.json5.lock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "配置保存锁文件必须仅当前用户可读写");
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn failed_backup_write_leaves_the_current_config_untouched() {
        let home = temp_home();
        let store = ConfigStore::new(home.clone());
        let mut config = Config::default();
        config.server.port = 31182;
        store.save(&config).unwrap();
        let original = fs::read(store.config_path()).unwrap();
        fs::create_dir(store.backup_path()).unwrap();
        config.server.port = 31183;
        assert!(store.save(&config).is_err());
        assert_eq!(fs::read(store.config_path()).unwrap(), original);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn concurrent_saves_produce_complete_current_and_backup_files() {
        let home = temp_home();
        let store = ConfigStore::new(home.clone());
        std::thread::scope(|scope| {
            for port in 31182..31190 {
                let store = store.clone();
                scope.spawn(move || {
                    let mut config = Config::default();
                    config.server.port = port;
                    store.save(&config).unwrap();
                });
            }
        });
        let current = parse_config_text(&fs::read_to_string(store.config_path()).unwrap()).unwrap();
        let previous =
            parse_config_text(&fs::read_to_string(store.backup_path()).unwrap()).unwrap();
        assert!((31182..31190).contains(&current.server.port));
        assert!((31182..31190).contains(&previous.server.port));
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn unsupported_config_version_is_rejected_without_overwriting_existing_file() {
        let home = temp_home();
        let store = ConfigStore::new(home.clone());
        fs::create_dir_all(&home).unwrap();
        let original = br#"{"version":99,"rules":[]}"#;
        fs::write(store.config_path(), original).unwrap();
        assert!(store.load_or_init().is_err());
        let config = Config {
            version: 99,
            ..Config::default()
        };
        assert!(store.save(&config).is_err());
        assert_eq!(fs::read(store.config_path()).unwrap(), original.as_slice());
        assert!(!store.backup_path().exists());
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn config_read_is_bounded_and_requires_regular_utf8_file() {
        let home = temp_home();
        let store = ConfigStore::new(home.clone());
        fs::create_dir_all(&home).unwrap();
        let path = store.config_path();
        let oversized = vec![b' '; MAX_CONFIG_FILE_BYTES + 1];
        fs::write(&path, &oversized).unwrap();

        let error = format!("{:#}", store.load_or_init().unwrap_err());
        assert!(error.contains("8 MiB"), "{error}");
        let save_error = format!("{:#}", store.save(&Config::default()).unwrap_err());
        assert!(save_error.contains("8 MiB"), "{save_error}");
        assert_eq!(fs::read(&path).unwrap().len(), oversized.len());
        assert!(!store.backup_path().exists());

        fs::write(&path, [0xff, 0xfe]).unwrap();
        let error = format!("{:#}", store.load_or_init().unwrap_err());
        assert!(error.contains("UTF-8"), "{error}");

        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(store.load_or_init().is_err());
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn invalid_config_backup_is_private_and_bounded() {
        let home = temp_home();
        let store = ConfigStore::new(home.clone());
        fs::create_dir_all(&home).unwrap();
        let path = store.config_path();
        let original = b"{ not valid json".to_vec();
        fs::write(&path, &original).unwrap();

        let backup = store.backup_invalid_config().unwrap();
        assert_eq!(backup, home.join("config.invalid.json5"));
        assert_eq!(fs::read(&backup).unwrap(), original);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&backup).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "无效配置备份必须仅当前用户可读写");
        }

        let oversized_home = temp_home();
        let oversized_store = ConfigStore::new(oversized_home.clone());
        fs::create_dir_all(&oversized_home).unwrap();
        fs::write(
            oversized_store.config_path(),
            vec![b' '; MAX_CONFIG_FILE_BYTES + 1],
        )
        .unwrap();
        assert!(oversized_store.backup_invalid_config().is_err());
        assert!(!oversized_home.join("config.invalid.json5").exists());

        let _ = fs::remove_dir_all(home);
        let _ = fs::remove_dir_all(oversized_home);
    }

    #[test]
    fn git_no_proxy_config_defaults_validates_and_accepts_legacy_configs() {
        assert!(Config::default().toolchain.git_no_proxy.is_empty());
        let legacy =
            parse_config_text(r#"{"version":1,"server":{"port":31201},"rules":[]}"#).unwrap();
        assert!(legacy.toolchain.git_no_proxy.is_empty());
        let valid = Config {
            toolchain: ToolchainConfig {
                git_no_proxy: vec![
                    "Example.COM.".into(),
                    "*.example.org".into(),
                    "*.*.example.net".into(),
                    "127.0.0.1".into(),
                ],
            },
            ..Config::default()
        };
        assert!(valid.validate().is_ok());
        for invalid in [
            "",
            "*example.com",
            "example..com",
            "exa mple.com",
            "*.example.com/path",
            "-bad.example.com",
            "例子.example.com",
        ] {
            let config = Config {
                toolchain: ToolchainConfig {
                    git_no_proxy: vec![invalid.into()],
                },
                ..Config::default()
            };
            assert!(config.validate().is_err(), "accepted {invalid:?}");
        }
        let too_many = Config {
            toolchain: ToolchainConfig {
                git_no_proxy: vec!["example.com".into(); 65],
            },
            ..Config::default()
        };
        assert!(too_many.validate().is_err());
    }

    #[test]
    fn system_proxy_bypass_is_validated_with_the_shared_bounds() {
        let default = Config::default();
        default.validate().unwrap();
        assert_eq!(default.system_proxy.bypass.len(), 6);
        assert_eq!(
            default.system_proxy.protocols,
            SystemProxyProtocols::HttpAndHttps
        );
        let legacy =
            parse_config_text(r#"{"version":1,"server":{"port":31201},"rules":[]}"#).unwrap();
        assert_eq!(legacy.system_proxy.bypass, default.system_proxy.bypass);
        assert_eq!(
            legacy.system_proxy.protocols,
            SystemProxyProtocols::HttpAndHttps
        );
        let https_only = parse_config_text(
            r#"{"version":1,"system_proxy":{"protocols":"https_only"},"rules":[]}"#,
        )
        .unwrap();
        assert_eq!(
            https_only.system_proxy.protocols,
            SystemProxyProtocols::HttpsOnly
        );

        let too_many = Config {
            system_proxy: SystemProxyConfig {
                bypass: vec!["localhost".to_string(); 129],
                ..SystemProxyConfig::default()
            },
            ..Config::default()
        };
        assert!(too_many.validate().is_err());

        let too_long = Config {
            system_proxy: SystemProxyConfig {
                bypass: vec!["a".repeat(1025)],
                ..SystemProxyConfig::default()
            },
            ..Config::default()
        };
        assert!(too_long.validate().is_err());

        let control = Config {
            system_proxy: SystemProxyConfig {
                bypass: vec!["bad\nvalue".into()],
                ..SystemProxyConfig::default()
            },
            ..Config::default()
        };
        assert!(control.validate().is_err());

        // The largest list the configuration allows (128 items of 1024 bytes)
        // must validate so the Windows `applied` snapshot stays writable.
        let at_limit = Config {
            system_proxy: SystemProxyConfig {
                bypass: vec!["a".repeat(1024); 128],
                ..SystemProxyConfig::default()
            },
            ..Config::default()
        };
        at_limit.validate().unwrap();

        let normalized = Config {
            system_proxy: SystemProxyConfig {
                bypass: vec![" localhost ".into(), "".into(), "*.local".into()],
                ..SystemProxyConfig::default()
            },
            ..Config::default()
        };
        normalized.validate().unwrap();
    }
}
