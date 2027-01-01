use std::{
    io::Read,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use ds_core::{
    Action, AutostartPlan, CertificateAuthority, CheckStatus, Config, ConfigBackupPreview,
    ConfigStore, DIAGNOSTIC_PORT, DIAGNOSTIC_TARGET, DiagnosticReport, DiagnosticStage,
    DiagnosticStageKind, DiagnosticsOptions, DnsRouter, ExitDecision, ExitGuardState,
    ImportFindingKind, ImportOutcome, MAX_IMPORT_BYTES, Outcome, OwnedResource,
    PAC_IMPORT_MAX_BYTES, PacDomainImport, RecoveryOutcome, RepairPlan, Rule, RuleAuditKind,
    RuleBundleMode, RuleBundlePreview, RuleSet, RunningProxy, ShellFlavor, Stats, StatsSnapshot,
    TargetProbeReport, Tool, ToolchainManager, ToolchainState, ToolchainStatus, apply_autostart,
    apply_decision, apply_plan, autostart_registry, autostart_supported, block_after_failure,
    blocked_message, command_line, convert_rule_text, default_home, evaluate_recovery,
    export_config_backup, export_rule_bundle, generate_pac_preview_with_extra_patterns,
    package_source_environment_snippet, package_source_presets, parse_config_backup,
    parse_pac_domain_import, parse_rule_bundle, plan_autostart, plan_from_finding,
    plan_rule_bundle_apply, preview_config_backup, preview_rule_bundle, rule_templates,
    run_github_diagnostics_blocking, run_routing_probes_blocking, system_proxy, undo_plan,
};
#[cfg(windows)]
use ds_core::{
    SystemCertutilRunner, install_certutil_root, prepare_certutil_removal, remove_certutil_root,
};
use gpui::{
    AnyElement, Context, FontWeight, IntoElement, ParentElement, PathPromptOptions, Render,
    SharedString, Styled, Window, div, prelude::*, px, rgb,
};

use crate::theme::*;

/// Whether a blocked recovery arose from an explicit stop or from a window exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuardContext {
    Stop,
    Exit,
}

/// Which user action asked for a background restore of owned proxy state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestoreTrigger {
    Stop,
    Exit,
    Retry,
}

/// What the UI should do after a background restore finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestoreCompletion {
    Idle,
    Quit,
    Block(GuardContext),
}

/// Result of restoring owned system-proxy/toolchain state on a worker thread.
#[derive(Debug)]
struct RestoreReport {
    outcome: RecoveryOutcome,
    toolchain_statuses: Vec<ToolchainStatus>,
    /// `false` only when the owned system proxy was successfully restored.
    system_proxy_owned: bool,
}

type RestoreSlot = Arc<Mutex<Option<(RestoreTrigger, RestoreReport)>>>;

/// Outcome of starting the local proxy on a worker thread.
type ProxyStartSlot = Arc<Mutex<Option<std::result::Result<RunningProxy, String>>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigOrigin {
    ExistingFile,
    GeneratedDefault,
    FallbackDefault,
}

impl ConfigOrigin {
    fn label(self) -> &'static str {
        match self {
            Self::ExistingFile => "现有配置文件",
            Self::GeneratedDefault => "首次启动生成的默认配置",
            Self::FallbackDefault => "加载或初始化失败，使用内置回退默认",
        }
    }

    fn detail(self) -> &'static str {
        match self {
            Self::ExistingFile => "启动时已成功读取并校验磁盘配置。",
            Self::GeneratedDefault => "启动时配置文件不存在，已写入并加载内置默认配置。",
            Self::FallbackDefault => {
                "未能从磁盘加载或首次生成配置，当前只在内存使用内置默认；原文件未被此回退覆盖，详见页面提示。"
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Overview,
    Rules,
    Traffic,
    Certificate,
    System,
    Toolchain,
    Diagnostics,
    About,
}

impl Page {
    fn code(self) -> &'static str {
        match self {
            Self::Overview => "01",
            Self::Rules => "02",
            Self::Traffic => "03",
            Self::Certificate => "04",
            Self::System => "05",
            Self::Toolchain => "06",
            Self::Diagnostics => "07",
            Self::About => "08",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Overview => "总览",
            Self::Rules => "代理规则",
            Self::Traffic => "流量日志",
            Self::Certificate => "证书中心",
            Self::System => "系统与设置",
            Self::Toolchain => "开发工具",
            Self::Diagnostics => "网络诊断",
            Self::About => "关于与迁移",
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            Self::Overview => "本地边车状态与核心指标",
            Self::Rules => "规则匹配、拦截动作与热更新",
            Self::Traffic => "最近请求、处理结果与延迟",
            Self::Certificate => "本地根证书、叶证书与信任说明",
            Self::System => "系统代理、监听端口与代理选项",
            Self::Toolchain => "Git、npm、pip 的用户级本地代理配置",
            Self::Diagnostics => "GitHub 分层探测与显式 opt-in 的 DNS 优选路由",
            Self::About => "项目来源、实现范围与构建方式",
        }
    }
}

struct Notice {
    text: String,
    kind: NoticeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoticeKind {
    Ok,
    Info,
    Warning,
    Error,
}

type DnsProbeSlot = Arc<Mutex<Option<Result<Vec<TargetProbeReport>, String>>>>;
type CertInstallSlot = Arc<Mutex<Option<Result<bool, String>>>>;
#[derive(Debug, Clone)]
enum CertRemovalOutcome {
    Preview { sha1: String, present: bool },
    Removed { verified_absent: bool },
}
type CertRemovalSlot = Arc<Mutex<Option<Result<CertRemovalOutcome, String>>>>;

/// Outcome of background CA material work polled by the UI tick.
#[derive(Debug, Clone)]
#[cfg(not(windows))]
struct CaInstallGuide {
    fingerprint: String,
    cert_path: PathBuf,
}

#[derive(Debug, Clone)]
enum CaCompletion {
    Startup {
        result: Result<String, String>,
    },
    Reset {
        id: u64,
        result: Result<String, String>,
    },
    Fingerprint {
        fingerprint: String,
    },
    /// Non-Windows install path: `ensure` runs in the background and the UI
    /// then shows the manual platform guide instead of blocking the caller.
    #[cfg(not(windows))]
    InstallGuide {
        result: Result<CaInstallGuide, String>,
    },
}

type CaSlot = Arc<Mutex<Vec<CaCompletion>>>;

/// Report a successfully prepared CA fingerprint from a certificate worker so
/// the UI tick can refresh the displayed material without blocking on ensure.
fn publish_ca_fingerprint(slot: &CaSlot, fingerprint: String) {
    slot.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(CaCompletion::Fingerprint { fingerprint });
}

/// Pure bookkeeping for background CA regeneration: at most one action may be
/// in flight, and results for unknown or finished ids are stale.
#[derive(Debug, Default)]
struct CaResetUi {
    next_action_id: u64,
    active_action: Option<u64>,
}

impl CaResetUi {
    fn is_action_running(&self) -> bool {
        self.active_action.is_some()
    }

    fn try_start_action(&mut self) -> Option<u64> {
        if self.active_action.is_some() {
            return None;
        }
        self.next_action_id = self.next_action_id.wrapping_add(1);
        self.active_action = Some(self.next_action_id);
        Some(self.next_action_id)
    }

    fn abort_action(&mut self, id: u64) {
        if self.active_action == Some(id) {
            self.active_action = None;
        }
    }

    fn finish_action(&mut self, id: u64) -> bool {
        if self.active_action == Some(id) {
            self.active_action = None;
            true
        } else {
            false
        }
    }
}

/// Outcome of a background system-proxy action. Each completion carries the
/// operation id that started it so a stale result can be discarded.
#[derive(Debug, Clone)]
enum SystemProxyActionOutcome {
    Enable {
        address: String,
        launched_by_start: bool,
        result: std::result::Result<(), String>,
        ownership_present: bool,
        cancelled: bool,
    },
    Disable {
        result: std::result::Result<(), String>,
        cancelled: bool,
    },
}

/// Result of startup reconciliation (compensation recovery, status read and
/// legacy-ownership detection) produced on a worker thread.
#[derive(Debug, Clone)]
struct SystemProxyStartupReport {
    compensation: std::result::Result<bool, String>,
    status: std::result::Result<system_proxy::SystemProxyStatus, String>,
    recoverable: std::result::Result<Option<String>, String>,
}

#[derive(Debug, Clone)]
enum SystemProxyCompletion {
    Action {
        id: u64,
        outcome: SystemProxyActionOutcome,
    },
    Status {
        seq: u64,
        result: std::result::Result<system_proxy::SystemProxyStatus, String>,
    },
    Startup {
        report: SystemProxyStartupReport,
    },
}

/// Queue of completed background system-proxy work polled by the UI tick.
type SystemProxySlot = Arc<Mutex<Vec<SystemProxyCompletion>>>;

/// Outcome of a finished background dev-toolchain configuration action.
#[derive(Debug, Clone)]
enum ToolchainCompletion {
    Startup {
        recovery_errors: Vec<String>,
        statuses: Vec<ToolchainStatus>,
    },
    Proxy {
        id: u64,
        tool: Tool,
        proxy_url: String,
        git_no_proxy_count: usize,
        result: std::result::Result<(), String>,
        statuses: Vec<ToolchainStatus>,
    },
    PackageSource {
        id: u64,
        tool: Tool,
        source_url: &'static str,
        label: &'static str,
        result: std::result::Result<(), String>,
        statuses: Vec<ToolchainStatus>,
    },
    Restore {
        id: u64,
        tool: Tool,
        result: std::result::Result<(), String>,
        statuses: Vec<ToolchainStatus>,
    },
}

type ToolchainSlot = Arc<Mutex<Vec<ToolchainCompletion>>>;

/// Pure bookkeeping for background toolchain actions: at most one may be in
/// flight, and results for unknown or finished ids are stale.
#[derive(Debug, Default)]
struct ToolchainUi {
    next_action_id: u64,
    active_action: Option<u64>,
}

impl ToolchainUi {
    fn is_action_running(&self) -> bool {
        self.active_action.is_some()
    }

    fn try_start_action(&mut self) -> Option<u64> {
        if self.active_action.is_some() {
            return None;
        }
        self.next_action_id = self.next_action_id.wrapping_add(1);
        self.active_action = Some(self.next_action_id);
        Some(self.next_action_id)
    }

    fn abort_action(&mut self, id: u64) {
        if self.active_action == Some(id) {
            self.active_action = None;
        }
    }

    fn finish_action(&mut self, id: u64) -> bool {
        if self.active_action == Some(id) {
            self.active_action = None;
            true
        } else {
            false
        }
    }
}

/// Pure bookkeeping for background system-proxy operations: at most one
/// enable/disable action runs at a time, and only the result of the most
/// recently issued status refresh may be applied.
#[derive(Debug, Default)]
struct SystemProxyUi {
    next_action_id: u64,
    active_action: Option<(u64, system_proxy::SystemProxyOperationControl)>,
    latest_status_seq: u64,
}

impl SystemProxyUi {
    fn is_action_running(&self) -> bool {
        self.active_action.is_some()
    }

    fn try_start_action(&mut self) -> Option<(u64, system_proxy::SystemProxyOperationControl)> {
        if self.active_action.is_some() {
            return None;
        }
        self.next_action_id = self.next_action_id.wrapping_add(1);
        let control = system_proxy::SystemProxyOperationControl::new();
        self.active_action = Some((self.next_action_id, control.clone()));
        Some((self.next_action_id, control))
    }

    fn abort_action(&mut self, id: u64) {
        self.finish_action(id);
    }

    /// Returns `true` only for the currently active action; results for an
    /// unknown or already-finished id are stale and must be ignored.
    fn finish_action(&mut self, id: u64) -> bool {
        self.active_action
            .take_if(|(active, _)| *active == id)
            .is_some()
    }

    /// Ask the active action's worker to stop before its next command or
    /// registry field write. Returns false when no action is running.
    fn request_cancel(&self) -> bool {
        match &self.active_action {
            Some((_, control)) => {
                control.cancel();
                true
            }
            None => false,
        }
    }

    fn issue_status_request(&mut self) -> u64 {
        self.latest_status_seq = self.latest_status_seq.saturating_add(1);
        self.latest_status_seq
    }

    /// Only the newest status refresh is accepted; older in-flight reads that
    /// finish later are stale.
    fn accept_status(&self, seq: u64) -> bool {
        seq != 0 && seq == self.latest_status_seq
    }
}

/// Background work that can still change or reveal owned system-proxy or
/// toolchain state. A window close must wait for all of it before deciding
/// whether restoration is needed; the decision then uses cached statuses
/// instead of reading tool configuration files on the UI thread.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ExitBackground {
    system_proxy_loading: bool,
    toolchain_loading: bool,
    proxy_starting: bool,
    restore_running: bool,
    system_proxy_action_running: bool,
    toolchain_action_running: bool,
}

impl ExitBackground {
    fn must_wait(self) -> bool {
        self.system_proxy_loading
            || self.toolchain_loading
            || self.proxy_starting
            || self.restore_running
            || self.system_proxy_action_running
            || self.toolchain_action_running
    }
}

impl Notice {
    fn ok(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind: NoticeKind::Ok,
        }
    }

    fn info(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind: NoticeKind::Info,
        }
    }

    fn warning(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind: NoticeKind::Warning,
        }
    }

    fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind: NoticeKind::Error,
        }
    }
}

pub struct DevSidecarApp {
    home: PathBuf,
    store: ConfigStore,
    config: Config,
    config_origin: ConfigOrigin,
    page: Page,
    running: Option<RunningProxy>,
    proxy_start_slot: ProxyStartSlot,
    /// The local proxy is being started on a worker thread.
    proxy_starting: bool,
    stats: Arc<Stats>,
    snapshot: StatsSnapshot,
    notice: Option<Notice>,
    ca_fingerprint: Option<String>,
    ca_error: Option<String>,
    ca_slot: CaSlot,
    ca_loading: bool,
    ca_reset_ui: CaResetUi,
    system_status: std::result::Result<system_proxy::SystemProxyStatus, String>,
    system_proxy_owned: Arc<AtomicBool>,
    system_proxy_slot: SystemProxySlot,
    system_proxy_ui: SystemProxyUi,
    /// Startup reconciliation is still running on its worker thread.
    system_proxy_loading: bool,
    toolchain_slot: ToolchainSlot,
    toolchain_ui: ToolchainUi,
    /// Startup toolchain recovery/status check is still running on its worker thread.
    toolchain_loading: bool,
    toolchain: ToolchainManager,
    toolchain_statuses: Vec<ToolchainStatus>,
    diagnostics_slot: Arc<Mutex<Option<DiagnosticReport>>>,
    diagnostics_running: bool,
    diagnostics_report: Option<DiagnosticReport>,
    dns_router: Arc<DnsRouter>,
    dns_probe_slot: DnsProbeSlot,
    dns_probe_running: bool,
    cert_install_slot: CertInstallSlot,
    cert_install_running: bool,
    cert_removal_slot: CertRemovalSlot,
    cert_removal_running: bool,
    pending_cert_removal: Option<String>,
    import_report: Option<ImportOutcome>,
    import_error: Option<String>,
    bundle_report: Option<RuleBundlePreview>,
    bundle_error: Option<String>,
    /// Parsed local PAC domain-source patterns kept only in memory for preview.
    pac_import: Option<PacDomainImport>,
    pac_import_error: Option<String>,
    /// Parsed package rules captured at preview time; apply only after explicit
    /// confirmation and never reads clipboard again.
    bundle_candidate: Option<Vec<Rule>>,
    pending_bundle_apply: Option<RuleBundleMode>,
    config_backup_preview: Option<ConfigBackupPreview>,
    config_backup_candidate: Option<String>,
    config_backup_error: Option<String>,
    pending_config_restore: bool,
    /// Repair awaiting explicit user confirmation. Nothing is written before
    /// the user clicks the confirm button.
    pending_repair: Option<RepairPlan>,
    /// Exit/stop recovery guard: when recovery fails, the window must not
    /// close until the user explicitly retries, cancels or force-quits.
    exit_guard: ExitGuardState,
    guard_context: GuardContext,
    restore_slot: RestoreSlot,
    restore_in_progress: Option<RestoreTrigger>,
    /// A window close was requested while a background restore was running.
    exit_requested: bool,
    /// The user cancelled a blocked exit while its retry was still running.
    restore_cancelled: bool,
}

impl DevSidecarApp {
    pub fn new(system_proxy_owned: Arc<AtomicBool>, cx: &mut Context<Self>) -> Self {
        let home = default_home();
        let store = ConfigStore::new(home.clone());
        let config_path_existed = store.config_path().exists();
        let (config, mut notice, config_origin) = match store.load_or_init() {
            Ok(config) => (config, None, config_origin_for(config_path_existed, true)),
            Err(error) => {
                let backup_note = match store.backup_invalid_config() {
                    Ok(backup) => format!("，原文件已备份为 {}", backup.display()),
                    Err(_) => String::new(),
                };
                (
                    Config::default(),
                    Some(Notice::error(format!(
                        "配置加载失败，已临时使用内置默认配置：{error:#}{backup_note}"
                    ))),
                    config_origin_for(config_path_existed, false),
                )
            }
        };
        config.validate().unwrap_or_else(|error| {
            notice = Some(Notice::error(format!("配置校验失败：{error:#}")));
        });

        let stats = Arc::new(Stats::with_logging(
            Some(store.traffic_log_path()),
            config.logs,
        ));
        let snapshot = stats.snapshot();
        let proxy_start_slot: ProxyStartSlot = Arc::new(Mutex::new(None));
        // CA material preparation (intent recovery, lock wait, read or
        // generation and private writes) runs on a worker thread so window
        // creation does not wait for disk/crypto work.
        let ca_slot: CaSlot = Arc::new(Mutex::new(Vec::new()));
        let (ca_fingerprint, ca_error, ca_loading) = {
            let slot = ca_slot.clone();
            let ca_home = home.clone();
            let spawned = std::thread::Builder::new()
                .name("ds-ca-init".to_string())
                .spawn(move || {
                    let result = CertificateAuthority::ensure(&ca_home)
                        .map(|ca| ca.fingerprint())
                        .map_err(|error| format!("{error:#}"));
                    let mut queue = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    queue.push(CaCompletion::Startup { result });
                });
            match spawned {
                Ok(_) => (None, None, true),
                Err(_) => match CertificateAuthority::ensure(&home) {
                    Ok(ca) => (Some(ca.fingerprint()), None, false),
                    Err(error) => (None, Some(format!("{error:#}")), false),
                },
            }
        };
        // Startup reconciliation (compensation recovery, status read and
        // legacy-ownership detection) runs on a worker thread so Unix system
        // commands never delay window creation.
        let system_proxy_slot: SystemProxySlot = Arc::new(Mutex::new(Vec::new()));
        let startup_slot = system_proxy_slot.clone();
        let startup_home = home.clone();
        let startup_spawned = std::thread::Builder::new()
            .name("ds-system-proxy-startup".to_string())
            .spawn(move || {
                let report = perform_system_proxy_startup(&startup_home);
                let mut queue = startup_slot
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                queue.push(SystemProxyCompletion::Startup { report });
            });
        let (system_status, system_proxy_loading) = match startup_spawned {
            Ok(_) => (Err("正在后台读取系统代理状态…".to_string()), true),
            Err(_) => {
                // Fallback so compensation recovery and ownership detection
                // still run when the worker thread cannot be started.
                let report = perform_system_proxy_startup(&home);
                let (owned, updated_notice) = system_proxy_startup_result(&report, notice.take());
                if owned {
                    system_proxy_owned.store(true, Ordering::SeqCst);
                }
                notice = updated_notice;
                (report.status, false)
            }
        };
        let toolchain = ToolchainManager::new(home.clone());
        let toolchain_slot: ToolchainSlot = Arc::new(Mutex::new(Vec::new()));
        // Startup toolchain recovery (unfinished transaction roll-forward or
        // rollback under the cross-process lock) and status inspection read
        // user config files and snapshots, so they run on a worker thread
        // instead of blocking window creation.
        let (toolchain_statuses, toolchain_loading, toolchain_recovery_errors) = {
            let slot = toolchain_slot.clone();
            let startup_home = home.clone();
            let spawned = std::thread::Builder::new()
                .name("ds-toolchain-startup".to_string())
                .spawn(move || {
                    let manager = ToolchainManager::new(startup_home);
                    let recovery_errors = collect_toolchain_recovery_errors(&manager);
                    let statuses = manager.inspect_all();
                    let mut queue = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    queue.push(ToolchainCompletion::Startup {
                        recovery_errors,
                        statuses,
                    });
                });
            match spawned {
                Ok(_) => (Vec::new(), true, Vec::new()),
                Err(_) => {
                    // Fallback so pending transactions are still recovered when
                    // the worker thread cannot be started.
                    let recovery_errors = collect_toolchain_recovery_errors(&toolchain);
                    let statuses = toolchain.inspect_all();
                    (statuses, false, recovery_errors)
                }
            }
        };
        if !toolchain_recovery_errors.is_empty() {
            notice = Some(toolchain_recovery_notice(
                notice,
                &toolchain_recovery_errors,
            ));
        }
        let diagnostics_slot: Arc<Mutex<Option<DiagnosticReport>>> = Arc::new(Mutex::new(None));
        let dns_probe_slot: DnsProbeSlot = Arc::new(Mutex::new(None));
        let cert_install_slot: CertInstallSlot = Arc::new(Mutex::new(None));
        let cert_removal_slot: CertRemovalSlot = Arc::new(Mutex::new(None));
        let restore_slot: RestoreSlot = Arc::new(Mutex::new(None));
        let dns_router = Arc::new(DnsRouter::new());
        dns_router.configure(&config.dns_routing);

        let stats_for_tick = stats.clone();
        let diagnostics_for_tick = diagnostics_slot.clone();
        let dns_probe_for_tick = dns_probe_slot.clone();
        let cert_install_for_tick = cert_install_slot.clone();
        let cert_removal_for_tick = cert_removal_slot.clone();
        let ca_for_tick = ca_slot.clone();
        let system_proxy_for_tick = system_proxy_slot.clone();
        let restore_for_tick = restore_slot.clone();
        let toolchain_for_tick = toolchain_slot.clone();
        let proxy_start_for_tick = proxy_start_slot.clone();
        let dns_router_for_tick = dns_router.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(800))
                    .await;
                let snapshot = stats_for_tick.snapshot();
                let finished_diagnostics = diagnostics_for_tick
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                let finished_dns_probe = dns_probe_for_tick
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                let finished_cert_install = cert_install_for_tick
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                let finished_cert_removal = cert_removal_for_tick
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                let finished_ca = ca_for_tick
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .drain(..)
                    .collect::<Vec<_>>();
                let fallback_events = dns_router_for_tick.drain_fallback_events();
                let finished_system_proxy = system_proxy_for_tick
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .drain(..)
                    .collect::<Vec<_>>();
                let finished_restore = restore_for_tick
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                let finished_toolchain = toolchain_for_tick
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .drain(..)
                    .collect::<Vec<_>>();
                let finished_proxy_start = proxy_start_for_tick
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                if this
                    .update(cx, |this, cx| {
                        this.snapshot = snapshot;
                        if let Some(report) = finished_diagnostics {
                            this.diagnostics_running = false;
                            this.notice = Some(if report.is_reachable() {
                                Notice::ok("网络诊断完成：GitHub 分层连通性检查通过")
                            } else {
                                Notice::error("网络诊断完成：发现不可达环节，请查看分层结果")
                            });
                            this.diagnostics_report = Some(report);
                        }
                        if let Some(result) = finished_dns_probe {
                            this.dns_probe_running = false;
                            this.notice = Some(match result {
                                Ok(reports) => {
                                    let count = reports.len();
                                    match this.dns_router.record_reports(reports) {
                                        Ok(()) => Notice::ok(format!(
                                            "DNS 测速完成：已更新 {count} 个白名单目标；点击“应用最快 IP”后才会生效"
                                        )),
                                        Err(error) => Notice::error(format!(
                                            "保存 DNS 测速结果失败：{error:#}"
                                        )),
                                    }
                                }
                                Err(error) => Notice::error(format!("DNS 测速失败：{error}")),
                            });
                        }
                        if let Some(result) = finished_cert_install {
                            this.cert_install_running = false;
                            this.notice = Some(match result {
                                Ok(true) => Notice::ok(
                                    "certutil 已正常退出，且已通过 SHA-1 指纹在当前用户 Root 证书存储列表中核验到该根证书。请重启浏览器后使用；如系统策略仍不信任，请在系统证书管理器中复查。",
                                ),
                                Ok(false) => Notice::warning(
                                    "certutil 已退出，但未在当前用户 Root 证书存储列表中核验到该证书指纹，安装可能未生效。请在系统证书管理器中检查或手动导入证书。",
                                ),
                                Err(error) => Notice::error(format!(
                                    "证书安装流程或 store 核验失败：{error}。请在系统证书管理器中检查或手动导入证书"
                                )),
                            });
                        }
                        if let Some(result) = finished_cert_removal {
                            this.cert_removal_running = false;
                            match result {
                                Ok(CertRemovalOutcome::Preview { sha1, present: true }) => {
                                    this.pending_cert_removal = Some(sha1.clone());
                                    this.notice = Some(Notice::warning(format!(
                                        "当前用户 Root 存储包含当前根证书指纹 {sha1}。确认移除前不会执行删除；该操作只移除当前用户信任，不删除本地证书文件。"
                                    )));
                                }
                                Ok(CertRemovalOutcome::Preview { sha1, present: false }) => {
                                    this.pending_cert_removal = None;
                                    this.notice = Some(Notice::info(format!(
                                        "未在当前用户 Root 存储中核验到当前根证书指纹 {sha1}，无需移除；未执行任何删除。"
                                    )));
                                }
                                Ok(CertRemovalOutcome::Removed {
                                    verified_absent: true,
                                }) => {
                                    this.pending_cert_removal = None;
                                    this.notice = Some(Notice::ok(
                                        "certutil 已退出，且当前用户 Root 存储列表已不再包含该 SHA-1 指纹。浏览器可能仍需重启或手动清除会话缓存；本地证书文件未删除。",
                                    ));
                                }
                                Ok(CertRemovalOutcome::Removed {
                                    verified_absent: false,
                                }) => {
                                    this.pending_cert_removal = None;
                                    this.notice = Some(Notice::warning(
                                        "certutil 已退出，但当前用户 Root 存储列表仍包含该指纹，移除可能未生效。请在系统证书管理器中检查或手动删除；本地证书文件未删除。",
                                    ));
                                }
                                Err(error) => {
                                    this.pending_cert_removal = None;
                                    this.notice = Some(Notice::error(format!(
                                        "根证书移除或核验失败：{error}。请在系统证书管理器中检查当前用户受信任根；本地证书文件未删除。"
                                    )));
                                }
                            }
                        }
                        if let Some(last) = fallback_events.last() {
                            this.notice = Some(Notice::error(format!(
                                "优选路由已回退系统 DNS（{} → {}）：{}",
                                last.target, last.ip, last.reason
                            )));
                        }
                        for completion in finished_system_proxy {
                            this.handle_system_proxy_completion(completion, cx);
                        }
                        if let Some((trigger, report)) = finished_restore {
                            this.handle_restore_completion(trigger, report, cx);
                        }
                        if let Some(outcome) = finished_proxy_start {
                            this.handle_proxy_start_completion(outcome, cx);
                        }
                        for completion in finished_toolchain {
                            this.handle_toolchain_completion(completion, cx);
                        }
                        for completion in finished_ca {
                            this.handle_ca_completion(completion);
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        Self {
            home,
            store,
            config,
            config_origin,
            page: Page::Overview,
            running: None,
            proxy_start_slot,
            proxy_starting: false,
            stats,
            snapshot,
            notice,
            ca_fingerprint,
            ca_error,
            ca_slot,
            ca_loading,
            ca_reset_ui: CaResetUi::default(),
            system_status,
            system_proxy_owned,
            system_proxy_slot,
            system_proxy_ui: SystemProxyUi::default(),
            system_proxy_loading,
            toolchain_slot,
            toolchain_ui: ToolchainUi::default(),
            toolchain_loading,
            toolchain,
            toolchain_statuses,
            diagnostics_slot,
            diagnostics_running: false,
            diagnostics_report: None,
            dns_router,
            dns_probe_slot,
            dns_probe_running: false,
            cert_install_slot,
            cert_install_running: false,
            cert_removal_slot,
            cert_removal_running: false,
            pending_cert_removal: None,
            import_report: None,
            import_error: None,
            bundle_report: None,
            bundle_error: None,
            pac_import: None,
            pac_import_error: None,
            bundle_candidate: None,
            pending_bundle_apply: None,
            config_backup_preview: None,
            config_backup_candidate: None,
            config_backup_error: None,
            pending_config_restore: false,
            pending_repair: None,
            exit_guard: ExitGuardState::Idle,
            guard_context: GuardContext::Stop,
            restore_slot,
            restore_in_progress: None,
            exit_requested: false,
            restore_cancelled: false,
        }
    }

    /// Run owned-state restoration (toolchain proxy keys and the system proxy)
    /// on a worker thread so stop/exit/retry never block the GPUI main thread.
    /// At most one restore may be in flight; the UI tick applies its report.
    fn start_restore(&mut self, trigger: RestoreTrigger, cx: &mut Context<Self>) {
        if self.restore_in_progress.is_some() {
            self.notice = Some(Notice::info("正在恢复系统代理/工具链配置，请稍候查看结果"));
            cx.notify();
            return;
        }
        let system_owned = self.system_proxy_owned.load(Ordering::SeqCst);
        let home = self.home.clone();
        let slot = self.restore_slot.clone();
        let spawned = std::thread::Builder::new()
            .name("ds-restore-owned".to_string())
            .spawn(move || {
                let report = perform_restore(&home, system_owned);
                let mut guard = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                *guard = Some((trigger, report));
            });
        match spawned {
            Ok(_) => {
                self.restore_in_progress = Some(trigger);
                self.notice = Some(Notice::info(match trigger {
                    RestoreTrigger::Stop => "代理正在停止，正在后台恢复系统代理/工具链配置…",
                    RestoreTrigger::Exit => "正在后台恢复系统代理/工具链配置，完成后将退出…",
                    RestoreTrigger::Retry => "正在后台重试恢复系统代理/工具链配置…",
                }));
            }
            Err(error) => {
                let reason = format!("无法启动恢复后台任务：{error}");
                if trigger == RestoreTrigger::Stop {
                    self.guard_context = GuardContext::Stop;
                    self.exit_guard = block_after_failure(vec![reason.clone()]);
                    self.notice = Some(Notice::error(blocked_message(&[reason])));
                } else {
                    if trigger == RestoreTrigger::Exit {
                        self.guard_context = GuardContext::Exit;
                    }
                    let attempts = match &self.exit_guard {
                        ExitGuardState::Blocked { attempts, .. } => *attempts,
                        _ => 0,
                    };
                    self.exit_guard = ExitGuardState::Blocked {
                        reasons: vec![reason.clone()],
                        attempts,
                    };
                    self.notice = Some(Notice::error(blocked_message(&[reason])));
                }
            }
        }
        cx.notify();
    }

    fn handle_restore_completion(
        &mut self,
        trigger: RestoreTrigger,
        report: RestoreReport,
        cx: &mut Context<Self>,
    ) {
        self.restore_in_progress = None;
        let exit_requested = self.exit_requested;
        self.exit_requested = false;
        let cancelled = self.restore_cancelled;
        self.restore_cancelled = false;
        self.toolchain_statuses = report.toolchain_statuses;
        self.system_proxy_owned
            .store(report.system_proxy_owned, Ordering::SeqCst);
        self.request_system_status_refresh();
        if cancelled {
            self.exit_guard = ExitGuardState::Idle;
            self.notice = Some(Notice::info(
                "已取消退出；后台恢复操作已完成，请到系统与设置 / 开发工具页确认当前状态",
            ));
            cx.notify();
            return;
        }
        let decision =
            restore_completion(trigger, &report.outcome, self.guard_context, exit_requested);
        match decision {
            RestoreCompletion::Idle => {
                self.exit_guard = ExitGuardState::Idle;
                self.notice = Some(Notice::ok(match trigger {
                    RestoreTrigger::Stop => "代理已停止，相关系统代理/工具链配置已恢复",
                    _ => "恢复成功，可安全退出",
                }));
            }
            RestoreCompletion::Quit => {
                self.exit_guard = ExitGuardState::Idle;
                self.notice = Some(Notice::ok(match trigger {
                    RestoreTrigger::Stop => "代理已停止，相关系统代理/工具链配置已恢复",
                    _ => "恢复成功，可安全退出",
                }));
                cx.quit();
                return;
            }
            RestoreCompletion::Block(context) => {
                let reasons = match report.outcome {
                    RecoveryOutcome::Failed(reasons) => reasons,
                    _ => Vec::new(),
                };
                self.guard_context = context;
                let attempts = match trigger {
                    RestoreTrigger::Retry => match &self.exit_guard {
                        ExitGuardState::Blocked { attempts, .. } => *attempts,
                        _ => 0,
                    },
                    _ => 0,
                };
                self.notice = Some(Notice::error(blocked_message(&reasons)));
                self.exit_guard = ExitGuardState::Blocked { reasons, attempts };
            }
        }
        cx.notify();
    }

    /// Whether an exit is currently blocked by an unresolved recovery failure.
    pub(crate) fn is_exit_blocked(&self) -> bool {
        matches!(self.exit_guard, ExitGuardState::Blocked { .. })
    }

    /// Begin a guarded exit. With no owned state the window may close right
    /// away; otherwise restoration runs on a worker thread and the window is
    /// kept open until it succeeds (then the app quits) or the blocking panel
    /// is shown on failure. Returning `false` therefore never fakes success.
    pub(crate) fn begin_guarded_exit(&mut self, cx: &mut Context<Self>) -> bool {
        if self.exit_background().must_wait() {
            // Startup checks, an in-flight proxy start or an action can still
            // change owned state; their completion handlers continue this
            // request once no background blocker remains.
            self.exit_requested = true;
            self.guard_context = GuardContext::Exit;
            cx.notify();
            return false;
        }
        let system_owned = self.system_proxy_owned.load(Ordering::SeqCst);
        let toolchain_owned = toolchain_owns_proxy(&self.toolchain_statuses);
        if !system_owned && !toolchain_owned {
            self.exit_guard = ExitGuardState::Idle;
            return true;
        }
        self.guard_context = GuardContext::Exit;
        self.exit_requested = false;
        self.start_restore(RestoreTrigger::Exit, cx);
        false
    }

    fn exit_background(&self) -> ExitBackground {
        ExitBackground {
            system_proxy_loading: self.system_proxy_loading,
            toolchain_loading: self.toolchain_loading,
            proxy_starting: self.proxy_starting,
            restore_running: self.restore_in_progress.is_some(),
            system_proxy_action_running: self.system_proxy_ui.is_action_running(),
            toolchain_action_running: self.toolchain_ui.is_action_running(),
        }
    }

    /// Continue a deferred window close once all background checks/actions
    /// have finished. Restoration still re-inspects the real toolchain state
    /// on its worker thread; this only decides whether to start it.
    fn continue_deferred_exit(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.exit_requested || self.exit_background().must_wait() {
            return false;
        }
        self.exit_requested = false;
        self.guard_context = GuardContext::Exit;
        if self.system_proxy_owned.load(Ordering::SeqCst)
            || toolchain_owns_proxy(&self.toolchain_statuses)
        {
            self.start_restore(RestoreTrigger::Exit, cx);
        } else {
            cx.quit();
        }
        true
    }

    fn handle_guard_decision(&mut self, decision: ExitDecision, cx: &mut Context<Self>) {
        let (next, should_exit) = apply_decision(&self.exit_guard, decision);
        match decision {
            ExitDecision::Retry => {
                if self.restore_in_progress.is_some() {
                    self.notice = Some(Notice::info("恢复操作仍在进行中，请稍候查看结果"));
                    cx.notify();
                    return;
                }
                self.exit_guard = next;
                self.start_restore(RestoreTrigger::Retry, cx);
                return;
            }
            ExitDecision::Cancel => {
                if self.restore_in_progress.is_some() {
                    self.restore_cancelled = true;
                }
                self.exit_requested = false;
                self.notice = Some(Notice::ok("已取消退出，代理与配置保持不变"));
            }
            ExitDecision::ForceQuit => {
                self.restore_cancelled = true;
                self.notice = Some(Notice::error(
                    "已强制退出：本机代理/工具链配置可能未恢复，请按提示手工检查",
                ));
            }
        }
        self.exit_guard = next;
        if should_exit {
            cx.quit();
        } else {
            cx.notify();
        }
    }

    fn toggle_proxy(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            self.stop_proxy(cx);
        } else {
            self.start_proxy(cx);
        }
    }

    fn start_proxy(&mut self, cx: &mut Context<Self>) {
        if self.system_proxy_loading {
            self.notice = Some(Notice::info("正在后台读取系统代理状态，请稍候再启动代理"));
            cx.notify();
            return;
        }
        if self.restore_in_progress.is_some() {
            self.notice = Some(Notice::info(
                "正在恢复系统代理/工具链配置，请稍候再启动代理",
            ));
            cx.notify();
            return;
        }
        if self.proxy_starting {
            self.notice = Some(Notice::info("正在后台启动代理，请稍候查看结果"));
            cx.notify();
            return;
        }
        if self.running.is_some() {
            return;
        }
        // Binding the listener, loading or creating the CA (which may wait on
        // the CA operation lock) and creating the Tokio runtime run on a
        // worker thread; the UI tick applies the outcome.
        *self
            .proxy_start_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        let config = self.config.clone();
        let home = self.home.clone();
        let stats = self.stats.clone();
        let dns_router = self.dns_router.clone();
        let slot = self.proxy_start_slot.clone();
        let spawned = std::thread::Builder::new()
            .name("ds-proxy-start".to_string())
            .spawn(move || {
                let result = RunningProxy::start_with_router(&config, &home, stats, dns_router)
                    .map_err(|error| format!("{error:#}"));
                let mut slot = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                *slot = Some(result);
            });
        match spawned {
            Ok(_) => {
                self.proxy_starting = true;
                self.notice = Some(Notice::info("正在后台启动本地代理…"));
            }
            Err(error) => {
                self.notice = Some(Notice::error(format!("无法启动代理后台任务：{error}")));
            }
        }
        cx.notify();
    }

    fn handle_proxy_start_completion(
        &mut self,
        outcome: std::result::Result<RunningProxy, String>,
        cx: &mut Context<Self>,
    ) {
        self.proxy_starting = false;
        let exit_requested = self.exit_requested;
        match outcome {
            Ok(proxy) => {
                let addr = proxy.local_addr();
                let addr_text = addr.to_string();
                self.running = Some(proxy);
                if !exit_requested {
                    self.notice = Some(proxy_start_notice(Ok(addr_text.as_str())));
                    if self.config.system_proxy.auto_enable {
                        self.spawn_system_proxy_enable(cx, true);
                    }
                    self.request_system_status_refresh();
                    self.snapshot = self.stats.snapshot();
                    cx.notify();
                    return;
                }
                self.notice = Some(Notice::info(format!(
                    "代理已启动（{addr_text}），正在继续退出流程"
                )));
            }
            Err(error) => {
                self.notice = Some(proxy_start_notice(Err(error.as_str())));
                if !exit_requested {
                    cx.notify();
                    return;
                }
            }
        }
        // A window close was requested while the proxy was starting; continue
        // it once other background checks/actions are also finished.
        self.continue_deferred_exit(cx);
        cx.notify();
    }

    fn stop_proxy(&mut self, cx: &mut Context<Self>) {
        if self.system_proxy_loading {
            self.notice = Some(Notice::info("正在后台读取系统代理状态，请稍候再停止代理"));
            cx.notify();
            return;
        }
        if self.proxy_starting {
            self.notice = Some(Notice::info("正在后台启动代理，请稍候再停止代理"));
            cx.notify();
            return;
        }
        // The proxy listener always stops, even if restoring owned state fails.
        if let Some(proxy) = self.running.take() {
            proxy.stop();
        }
        self.snapshot = self.stats.snapshot();
        // Restore system-proxy/toolchain state on a worker thread; the UI tick
        // applies the outcome (idle notice or blocking recovery panel).
        self.start_restore(RestoreTrigger::Stop, cx);
    }

    /// Reserve the single background toolchain action slot. Refuses while a
    /// restore or another toolchain action is in progress.
    fn begin_toolchain_action(&mut self, cx: &mut Context<Self>) -> Option<u64> {
        if self.toolchain_loading {
            self.notice = Some(Notice::info("正在后台检查开发工具配置，请稍候再操作"));
            cx.notify();
            return None;
        }
        if self.restore_in_progress.is_some() {
            self.notice = Some(Notice::info(
                "正在恢复系统代理/工具链配置，请稍候再操作开发工具配置",
            ));
            cx.notify();
            return None;
        }
        let Some(id) = self.toolchain_ui.try_start_action() else {
            self.notice = Some(Notice::info("开发工具配置操作仍在进行中，请稍候"));
            cx.notify();
            return None;
        };
        Some(id)
    }

    fn apply_toolchain(&mut self, tool: Tool, cx: &mut Context<Self>) {
        if self.running.is_none() {
            self.notice = Some(Notice::error(format!(
                "请先启动本地代理，再应用{}代理配置",
                tool_display_name(tool)
            )));
            cx.notify();
            return;
        }
        let Some(id) = self.begin_toolchain_action(cx) else {
            return;
        };
        let proxy_url = format!("http://{}", self.config.server.client_address());
        let git_no_proxy = self.config.toolchain.git_no_proxy.clone();
        let git_no_proxy_count = git_no_proxy.len();
        let home = self.home.clone();
        let slot = self.toolchain_slot.clone();
        let spawned = std::thread::Builder::new()
            .name("ds-toolchain".to_string())
            .spawn(move || {
                let manager = ToolchainManager::new(home);
                let result = if tool == Tool::Git {
                    manager.apply_git(&proxy_url, &git_no_proxy)
                } else {
                    manager.apply(tool, &proxy_url)
                }
                .map_err(|error| format!("{error:#}"));
                let statuses = manager.inspect_all();
                let mut queue = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                queue.push(ToolchainCompletion::Proxy {
                    id,
                    tool,
                    proxy_url,
                    git_no_proxy_count,
                    result,
                    statuses,
                });
            });
        match spawned {
            Ok(_) => {
                self.notice = Some(Notice::info(format!(
                    "正在后台应用{}代理配置…",
                    tool_display_name(tool)
                )));
            }
            Err(error) => {
                self.toolchain_ui.abort_action(id);
                self.notice = Some(Notice::error(format!("无法启动开发工具后台任务：{error}")));
            }
        }
        cx.notify();
    }

    fn apply_package_source(
        &mut self,
        tool: Tool,
        source_url: &'static str,
        label: &'static str,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.begin_toolchain_action(cx) else {
            return;
        };
        let home = self.home.clone();
        let slot = self.toolchain_slot.clone();
        let spawned = std::thread::Builder::new()
            .name("ds-toolchain".to_string())
            .spawn(move || {
                let manager = ToolchainManager::new(home);
                let result = manager
                    .set_package_source(tool, source_url)
                    .map_err(|error| format!("{error:#}"));
                let statuses = manager.inspect_all();
                let mut queue = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                queue.push(ToolchainCompletion::PackageSource {
                    id,
                    tool,
                    source_url,
                    label,
                    result,
                    statuses,
                });
            });
        match spawned {
            Ok(_) => {
                self.notice = Some(Notice::info(format!(
                    "正在后台切换{}包源…",
                    tool_display_name(tool)
                )));
            }
            Err(error) => {
                self.toolchain_ui.abort_action(id);
                self.notice = Some(Notice::error(format!("无法启动开发工具后台任务：{error}")));
            }
        }
        cx.notify();
    }

    fn copy_package_source_environment_snippet(
        &mut self,
        tool: Tool,
        shell: ShellFlavor,
        source_url: String,
        cx: &mut Context<Self>,
    ) {
        self.notice = Some(
            match package_source_environment_snippet(tool, &source_url, shell) {
                Ok(snippet) => {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(snippet));
                    Notice::ok(format!(
                        "已复制 {} 的 {} 临时包源环境片段；仅设置当前 shell，不会写入配置或系统环境",
                        tool_display_name(tool),
                        shell.label()
                    ))
                }
                Err(error) => Notice::error(format!("生成临时环境片段失败：{error:#}")),
            },
        );
        cx.notify();
    }

    fn copy_pac_preview(&mut self, cx: &mut Context<Self>) {
        let imported = self
            .pac_import
            .as_ref()
            .map(|import| import.host_patterns.as_slice())
            .unwrap_or(&[]);
        self.notice = Some(
            match generate_pac_preview_with_extra_patterns(
                &self.config.rules,
                imported,
                &self.config.server.client_address(),
            ) {
                Ok(preview) => {
                    let summary = if preview.fallback_all_proxy {
                        format!(
                            "存在 {} 条无法按 host 转换的启用规则，全部 URL 走代理",
                            preview.unsupported_rule_ids.len()
                        )
                    } else {
                        format!("按 {} 个 host 模式匹配", preview.host_patterns.len())
                    };
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(preview.script));
                    Notice::ok(format!(
                        "已复制 PAC 预览（{summary}）；仅复制文本，未写入系统代理设置"
                    ))
                }
                Err(error) => Notice::error(format!("生成 PAC 预览失败：{error:#}")),
            },
        );
        cx.notify();
    }

    fn apply_pac_domain_import_result(
        &mut self,
        result: std::result::Result<PacDomainImport, String>,
        origin: &str,
        cx: &mut Context<Self>,
    ) {
        self.notice = Some(match result {
            Ok(import) => {
                let summary = pac_import_summary(&import);
                self.pac_import = Some(import);
                self.pac_import_error = None;
                Notice::ok(format!(
                    "PAC 域名源已从{origin}导入内存：{summary}。仅合并到 PAC 预览，不修改规则、配置或系统代理"
                ))
            }
            Err(error) => {
                self.pac_import_error = Some(error.clone());
                Notice::error(format!(
                    "PAC 域名导入失败（{origin}）：{error}；当前导入保持不变"
                ))
            }
        });
        cx.notify();
    }

    fn import_pac_domains(&mut self, cx: &mut Context<Self>) {
        let result = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .ok_or_else(|| "剪贴板为空或不含可读文本".to_string())
            .and_then(|text| parse_pac_domain_import(&text).map_err(|error| format!("{error:#}")));
        self.apply_pac_domain_import_result(result, "剪贴板", cx);
    }

    fn import_pac_domains_from_file(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择本地 PAC 域名源文件（≤ 1 MiB）".into()),
        });
        cx.spawn(async move |this, cx| match receiver.await {
            Ok(Ok(Some(paths))) => {
                let result = paths
                    .first()
                    .ok_or_else(|| "未选择文件".to_string())
                    .and_then(|path| {
                        let text = read_pac_import_file(path)?;
                        parse_pac_domain_import(&text).map_err(|error| format!("{error:#}"))
                    });
                this.update(cx, |this, cx| {
                    this.apply_pac_domain_import_result(result, "本地文件", cx)
                })
                .ok();
            }
            Ok(Ok(None)) => {}
            Ok(Err(error)) => {
                let error = format!("选择文件失败：{error}");
                this.update(cx, |this, cx| {
                    this.pac_import_error = Some(error.clone());
                    this.notice = Some(Notice::error(format!(
                        "PAC 域名导入失败（本地文件）：{error}；当前导入保持不变"
                    )));
                    cx.notify();
                })
                .ok();
            }
            Err(error) => {
                let error = format!("文件选择通道关闭：{error}");
                this.update(cx, |this, cx| {
                    this.pac_import_error = Some(error.clone());
                    this.notice = Some(Notice::error(format!(
                        "PAC 域名导入失败（本地文件）：{error}；当前导入保持不变"
                    )));
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn clear_pac_domains(&mut self, cx: &mut Context<Self>) {
        let had_import = self.pac_import.take().is_some();
        self.pac_import_error = None;
        self.notice = Some(Notice::info(if had_import {
            "已清除内存中的 PAC 导入域名，预览只使用当前启用规则"
        } else {
            "当前没有 PAC 导入域名"
        }));
        cx.notify();
    }

    fn restore_toolchain(&mut self, tool: Tool, cx: &mut Context<Self>) {
        let Some(id) = self.begin_toolchain_action(cx) else {
            return;
        };
        let home = self.home.clone();
        let slot = self.toolchain_slot.clone();
        let spawned = std::thread::Builder::new()
            .name("ds-toolchain".to_string())
            .spawn(move || {
                let manager = ToolchainManager::new(home);
                let result = manager.restore(tool).map_err(|error| format!("{error:#}"));
                let statuses = manager.inspect_all();
                let mut queue = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                queue.push(ToolchainCompletion::Restore {
                    id,
                    tool,
                    result,
                    statuses,
                });
            });
        match spawned {
            Ok(_) => {
                self.notice = Some(Notice::info(format!(
                    "正在后台恢复{}配置…",
                    tool_display_name(tool)
                )));
            }
            Err(error) => {
                self.toolchain_ui.abort_action(id);
                self.notice = Some(Notice::error(format!("无法启动开发工具后台任务：{error}")));
            }
        }
        cx.notify();
    }

    fn handle_toolchain_completion(
        &mut self,
        completion: ToolchainCompletion,
        cx: &mut Context<Self>,
    ) {
        match completion {
            ToolchainCompletion::Startup {
                recovery_errors,
                statuses,
            } => {
                self.toolchain_loading = false;
                self.toolchain_statuses = statuses;
                if !recovery_errors.is_empty() {
                    self.notice = Some(toolchain_recovery_notice(
                        self.notice.take(),
                        &recovery_errors,
                    ));
                }
            }
            ToolchainCompletion::Proxy {
                id,
                tool,
                proxy_url,
                git_no_proxy_count,
                result,
                statuses,
            } => {
                if !self.toolchain_ui.finish_action(id) {
                    return;
                }
                self.toolchain_statuses = statuses;
                self.notice = Some(match result {
                    Ok(()) => Notice::ok(format!(
                        "{}已使用本地代理 {proxy_url}{}，停止代理或退出应用时会尝试恢复",
                        tool_display_name(tool),
                        if tool == Tool::Git && git_no_proxy_count > 0 {
                            format!("（按配置添加 {git_no_proxy_count} 个 no-proxy 主机模式）")
                        } else {
                            String::new()
                        }
                    )),
                    Err(error) => Notice::error(format!(
                        "应用{}代理配置失败：{error}",
                        tool_display_name(tool)
                    )),
                });
            }
            ToolchainCompletion::PackageSource {
                id,
                tool,
                source_url,
                label,
                result,
                statuses,
            } => {
                if !self.toolchain_ui.finish_action(id) {
                    return;
                }
                self.toolchain_statuses = statuses;
                self.notice = Some(match result {
                    Ok(()) => Notice::ok(format!(
                        "{} 包源已切换为 {label}（{source_url}）；配置原文快照保留，可点击恢复",
                        tool_display_name(tool)
                    )),
                    Err(error) => {
                        Notice::error(format!("切换{}包源失败：{error}", tool_display_name(tool)))
                    }
                });
            }
            ToolchainCompletion::Restore {
                id,
                tool,
                result,
                statuses,
            } => {
                if !self.toolchain_ui.finish_action(id) {
                    return;
                }
                self.toolchain_statuses = statuses;
                self.notice = Some(match result {
                    Ok(()) => {
                        Notice::ok(format!("{}已恢复为应用前的配置", tool_display_name(tool)))
                    }
                    Err(error) => {
                        Notice::error(format!("恢复{}配置失败：{error}", tool_display_name(tool)))
                    }
                });
            }
        }
        self.continue_deferred_exit(cx);
    }

    fn run_diagnostics(&mut self, cx: &mut Context<Self>) {
        if self.diagnostics_running {
            self.notice = Some(Notice::error("网络诊断正在进行，请等待本次结果"));
            cx.notify();
            return;
        }
        *self
            .diagnostics_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.diagnostics_running = true;
        self.diagnostics_report = None;
        let slot = self.diagnostics_slot.clone();
        let spawned = std::thread::Builder::new()
            .name("ds-diagnostics".to_string())
            .spawn(move || {
                let report = run_github_diagnostics_blocking(&DiagnosticsOptions::default());
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some(report);
                }
            });
        self.notice = Some(match spawned {
            Ok(_) => Notice::ok("正在诊断 GitHub 连通性，请稍候…"),
            Err(error) => {
                self.diagnostics_running = false;
                Notice::error(format!("无法启动网络诊断线程：{error}"))
            }
        });
        cx.notify();
    }

    fn run_dns_probe(&mut self, cx: &mut Context<Self>) {
        if self.dns_probe_running {
            self.notice = Some(Notice::error("DNS 测速正在进行，请等待本次结果"));
            cx.notify();
            return;
        }
        *self
            .dns_probe_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.dns_probe_running = true;
        let slot = self.dns_probe_slot.clone();
        let timeout = Duration::from_millis(self.config.dns_routing.probe_timeout_ms);
        let concurrency = self.config.dns_routing.max_concurrent_targets;
        let targets = self.config.dns_routing.targets.clone();
        let spawned = std::thread::Builder::new()
            .name("ds-dns-probe".to_string())
            .spawn(move || {
                let result = run_routing_probes_blocking(&targets, timeout, concurrency)
                    .map_err(|error| format!("{error:#}"));
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some(result);
                }
            });
        self.notice = Some(match spawned {
            Ok(_) => Notice::ok("正在测速已配置的 DNS 路由目标，请稍候…"),
            Err(error) => {
                self.dns_probe_running = false;
                Notice::error(format!("无法启动 DNS 测速线程：{error}"))
            }
        });
        cx.notify();
    }

    fn apply_dns_fastest(&mut self, cx: &mut Context<Self>) {
        let running = self.running.is_some();
        let outcome = match self.dns_router.apply_fastest(Instant::now()) {
            Ok(outcome) => outcome,
            Err(error) => {
                self.notice = Some(Notice::error(format!("{error:#}")));
                cx.notify();
                return;
            }
        };
        if outcome.applied.is_empty() {
            let reasons = outcome
                .skipped
                .iter()
                .take(3)
                .map(|skipped| format!("{}：{}", skipped.target, skipped.reason))
                .collect::<Vec<_>>()
                .join("；");
            self.notice = Some(Notice::error(format!(
                "没有可应用的 TLS 与 HTTP 响应校验通过结果，请先测速。{}{}",
                if reasons.is_empty() { "" } else { " " },
                reasons
            )));
            cx.notify();
            return;
        }
        let routes = outcome
            .applied
            .iter()
            .take(3)
            .map(|route| format!("{} → {}", route.target, route.ip))
            .collect::<Vec<_>>()
            .join("；");
        let suffix = if running {
            ""
        } else {
            "（代理未运行，将在启动后生效）"
        };
        let skipped = outcome.skipped.len();
        self.notice = Some(Notice::ok(format!(
            "已应用 {} 条优选路由：{}{}{}",
            outcome.applied.len(),
            routes,
            if skipped > 0 {
                format!("；{skipped} 个目标未应用")
            } else {
                String::new()
            },
            suffix
        )));
        cx.notify();
    }

    fn restore_system_dns_route(&mut self, cx: &mut Context<Self>) {
        let cleared = self.dns_router.clear_routes();
        self.notice = Some(if cleared > 0 {
            Notice::ok(format!(
                "已清除 {cleared} 条优选路由；后续上游连接使用系统 DNS（未修改系统 DNS 设置）"
            ))
        } else {
            Notice::ok("当前没有已应用的优选路由，后续上游连接使用系统 DNS")
        });
        cx.notify();
    }

    fn toggle_dns_routing(&mut self, cx: &mut Context<Self>) {
        let previous = self.config.dns_routing.enabled;
        self.config.dns_routing.enabled = !previous;
        let enabled = self.config.dns_routing.enabled;
        let save_result = self.store.save(&self.config);
        match rollback_on_save_error(&mut self.config.dns_routing.enabled, previous, save_result) {
            Ok(()) => {
                self.dns_router.configure(&self.config.dns_routing);
                self.notice = Some(Notice::ok(if enabled {
                    "DNS 优选路由已开启；请先测速并点击“应用最快 IP”"
                } else {
                    "DNS 优选路由已关闭；内存路由已清空，恢复系统 DNS"
                }));
            }
            Err(error) => {
                self.notice = Some(Notice::error(format!("保存 DNS 路由设置失败：{error:#}")));
            }
        }
        cx.notify();
    }

    fn toggle_dns_auto_refresh(&mut self, cx: &mut Context<Self>) {
        let previous = self.config.dns_routing.auto_refresh;
        self.config.dns_routing.auto_refresh = !previous;
        let enabled = self.config.dns_routing.auto_refresh;
        let interval = self.config.dns_routing.refresh_interval_secs;
        let save_result = self.store.save(&self.config);
        match rollback_on_save_error(
            &mut self.config.dns_routing.auto_refresh,
            previous,
            save_result,
        ) {
            Ok(()) => {
                self.dns_router.configure(&self.config.dns_routing);
                let active = enabled && self.config.dns_routing.enabled && self.running.is_some();
                self.notice = Some(Notice::ok(if !enabled {
                    "自动刷新已关闭；等待中的刷新已取消".to_string()
                } else if active {
                    format!(
                        "自动刷新已开启：将立即测速，并每 {interval} 秒刷新；已应用目标被淘汰或撤下后，找到通过校验的候选会自动恢复"
                    )
                } else {
                    format!("自动刷新已开启；仅在启用 DNS 路由且代理运行时每 {interval} 秒执行")
                }));
            }
            Err(error) => {
                self.notice = Some(Notice::error(format!("保存自动刷新设置失败：{error:#}")));
            }
        }
        cx.notify();
    }

    fn handle_system_proxy_startup(
        &mut self,
        report: SystemProxyStartupReport,
        cx: &mut Context<Self>,
    ) {
        self.system_proxy_loading = false;
        let (owned, updated_notice) = system_proxy_startup_result(&report, self.notice.take());
        if owned {
            self.system_proxy_owned.store(true, Ordering::SeqCst);
        }
        self.system_status = report.status;
        self.notice = updated_notice;
        if self.exit_requested {
            // A window close was requested while startup reconciliation ran;
            // continue it once other startup checks/actions are also finished.
            self.continue_deferred_exit(cx);
        }
    }

    fn enable_system_proxy(&mut self, cx: &mut Context<Self>) {
        if self.restore_in_progress.is_some() {
            self.notice = Some(Notice::info("正在恢复系统代理/工具链配置，请稍候再操作"));
            cx.notify();
            return;
        }
        if self.running.is_none() {
            self.notice = Some(Notice::error("请先启动本地代理，再设置系统代理"));
            cx.notify();
            return;
        }
        self.spawn_system_proxy_enable(cx, false);
    }

    fn disable_system_proxy(&mut self, cx: &mut Context<Self>) {
        if self.restore_in_progress.is_some() {
            self.notice = Some(Notice::info("正在恢复系统代理/工具链配置，请稍候再操作"));
            cx.notify();
            return;
        }
        self.spawn_system_proxy_disable(cx);
    }

    fn cancel_system_proxy_action(&mut self, cx: &mut Context<Self>) {
        if self.system_proxy_ui.request_cancel() {
            self.notice = Some(Notice::info(
                "已请求取消。当前步骤不会被打断，若操作已完成则以实际结果为准。请等待状态刷新。",
            ));
        } else {
            self.notice = Some(Notice::info("当前没有正在进行的系统代理操作"));
        }
        cx.notify();
    }

    /// Run `system_proxy::enable_owned` on a worker thread so Unix system
    /// commands never block the GPUI main thread. At most one action may be in
    /// flight; its result is applied by the UI tick through `system_proxy_slot`.
    fn spawn_system_proxy_enable(&mut self, cx: &mut Context<Self>, launched_by_start: bool) {
        if self.system_proxy_loading {
            self.notice = Some(Notice::info(
                "正在后台读取系统代理状态，请稍候再操作系统代理",
            ));
            cx.notify();
            return;
        }
        let Some((id, control)) = self.system_proxy_ui.try_start_action() else {
            self.notice = Some(Notice::info(if launched_by_start {
                "代理已启动；系统代理操作仍在进行中，请稍候查看结果"
            } else {
                "系统代理操作仍在进行中，请等待其完成后再试"
            }));
            cx.notify();
            return;
        };
        let address = self.config.server.client_address();
        let bypass = self.config.system_proxy.bypass.clone();
        let protocols = self.config.system_proxy.protocols;
        let home = self.home.clone();
        let slot = self.system_proxy_slot.clone();
        let spawned = std::thread::Builder::new()
            .name("ds-system-proxy".to_string())
            .spawn(move || {
                let result = {
                    let _cancel_scope = system_proxy::begin_operation_control(&control);
                    system_proxy::enable_owned(&home, &address, &bypass, protocols)
                };
                let cancelled = result
                    .as_ref()
                    .is_err_and(|e| e.is::<system_proxy::OperationCancelled>());
                let result = result.map_err(|error| format!("{error:#}"));
                let ownership_present = !matches!(system_proxy::load_ownership(&home), Ok(None))
                    || system_proxy::compensation_path(&home)
                        .try_exists()
                        .unwrap_or(true);
                let mut queue = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                queue.push(SystemProxyCompletion::Action {
                    id,
                    outcome: SystemProxyActionOutcome::Enable {
                        address,
                        launched_by_start,
                        result,
                        ownership_present,
                        cancelled,
                    },
                });
            });
        match spawned {
            Ok(_) => {
                self.notice = Some(Notice::info(if launched_by_start {
                    "代理已启动，正在后台设置当前用户系统代理…"
                } else {
                    "正在后台设置系统代理…"
                }));
                self.request_system_status_refresh();
            }
            Err(error) => {
                self.system_proxy_ui.abort_action(id);
                self.notice = Some(Notice::error(format!(
                    "无法启动系统代理后台任务：{error}。系统代理未确认修改"
                )));
            }
        }
        cx.notify();
    }

    fn spawn_system_proxy_disable(&mut self, cx: &mut Context<Self>) {
        if self.system_proxy_loading {
            self.notice = Some(Notice::info(
                "正在后台读取系统代理状态，请稍候再操作系统代理",
            ));
            cx.notify();
            return;
        }
        let Some((id, control)) = self.system_proxy_ui.try_start_action() else {
            self.notice = Some(Notice::info("系统代理操作仍在进行中，请等待其完成后再试"));
            cx.notify();
            return;
        };
        let home = self.home.clone();
        let slot = self.system_proxy_slot.clone();
        let spawned = std::thread::Builder::new()
            .name("ds-system-proxy".to_string())
            .spawn(move || {
                let result = {
                    let _cancel_scope = system_proxy::begin_operation_control(&control);
                    system_proxy::disable_owned(&home)
                };
                let cancelled = result
                    .as_ref()
                    .is_err_and(|e| e.is::<system_proxy::OperationCancelled>());
                let result = result.map_err(|error| format!("{error:#}"));
                let mut queue = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                queue.push(SystemProxyCompletion::Action {
                    id,
                    outcome: SystemProxyActionOutcome::Disable { result, cancelled },
                });
            });
        match spawned {
            Ok(_) => {
                self.notice = Some(Notice::info("正在后台恢复系统代理直连…"));
                self.request_system_status_refresh();
            }
            Err(error) => {
                self.system_proxy_ui.abort_action(id);
                self.notice = Some(Notice::error(format!(
                    "无法启动系统代理后台任务：{error}。系统代理未确认修改"
                )));
            }
        }
        cx.notify();
    }

    /// Read the current system-proxy state on a worker thread. Only the most
    /// recent request id is applied, so an older read finishing late cannot
    /// overwrite a newer status.
    fn request_system_status_refresh(&mut self) {
        let seq = self.system_proxy_ui.issue_status_request();
        let slot = self.system_proxy_slot.clone();
        let spawned = std::thread::Builder::new()
            .name("ds-system-proxy-status".to_string())
            .spawn(move || {
                let result = system_proxy::status().map_err(|error| format!("{error:#}"));
                let mut queue = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                queue.push(SystemProxyCompletion::Status { seq, result });
            });
        if let Err(error) = spawned {
            self.system_status = Err(format!("无法启动系统代理状态读取线程：{error}"));
        }
    }

    fn handle_system_proxy_completion(
        &mut self,
        completion: SystemProxyCompletion,
        cx: &mut Context<Self>,
    ) {
        match completion {
            SystemProxyCompletion::Status { seq, result } => {
                if self.system_proxy_ui.accept_status(seq) {
                    self.system_status = result;
                }
            }
            SystemProxyCompletion::Startup { report } => {
                self.handle_system_proxy_startup(report, cx);
            }
            SystemProxyCompletion::Action { id, outcome } => {
                if !self.system_proxy_ui.finish_action(id) {
                    // Stale result for an operation that is no longer active.
                    return;
                }
                match outcome {
                    SystemProxyActionOutcome::Enable {
                        address,
                        launched_by_start,
                        result,
                        ownership_present,
                        cancelled,
                    } => {
                        // Re-applying may have rolled back an earlier enable.
                        // Do not disable the user's restored proxy again at exit.
                        self.system_proxy_owned
                            .store(result.is_ok() || ownership_present, Ordering::SeqCst);
                        self.notice = Some(system_proxy_enable_notice(
                            &address,
                            launched_by_start,
                            &result,
                            cancelled,
                        ));
                        self.request_system_status_refresh();
                    }
                    SystemProxyActionOutcome::Disable { result, cancelled } => {
                        if result.is_ok() {
                            self.system_proxy_owned.store(false, Ordering::SeqCst);
                        }
                        self.notice = Some(system_proxy_disable_notice(&result, cancelled));
                        self.request_system_status_refresh();
                    }
                }
                // A close requested while this action was running can now
                // continue once no other background blocker remains.
                self.continue_deferred_exit(cx);
            }
        }
    }

    fn toggle_rule(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(index) = self.config.rules.iter().position(|rule| rule.id == id) else {
            return;
        };
        self.config.rules[index].enabled = !self.config.rules[index].enabled;
        let enabled = self.config.rules[index].enabled;
        if let Err(error) = RuleSet::compile(&self.config.rules) {
            self.config.rules[index].enabled = !enabled;
            self.notice = Some(Notice::error(format!("规则编译失败：{error:#}")));
            cx.notify();
            return;
        }
        if let Some(proxy) = &self.running
            && let Err(error) = proxy.reload_rules(&self.config)
        {
            self.config.rules[index].enabled = !enabled;
            let reload_error = proxy
                .reload_rules(&self.config)
                .err()
                .map(|error| format!("{error:#}"));
            self.notice = Some(Notice::error(rule_rollback_notice(
                "规则切换热更新",
                &format!("{error:#}"),
                reload_error.as_deref(),
            )));
            cx.notify();
            return;
        }
        let label = self.config.rules[index].name.clone();
        if let Err(error) = self.store.save(&self.config) {
            self.config.rules[index].enabled = !enabled;
            let reload_error = self
                .running
                .as_ref()
                .and_then(|proxy| proxy.reload_rules(&self.config).err())
                .map(|error| format!("{error:#}"));
            self.notice = Some(Notice::error(rule_rollback_notice(
                "规则切换保存",
                &format!("{error:#}"),
                reload_error.as_deref(),
            )));
        } else {
            self.notice = Some(Notice::ok(format!(
                "规则「{label}」已{}，{}",
                if enabled { "启用" } else { "停用" },
                if self.running.is_some() {
                    "并即时生效"
                } else {
                    "写入配置"
                }
            )));
        }
        cx.notify();
    }

    /// Prepare a repair from a read-only audit finding. Only builds a plan and
    /// shows a preview; no configuration is modified until `confirm_repair`.
    fn request_repair(&mut self, finding: &ds_core::RuleAuditFinding, cx: &mut Context<Self>) {
        let Some(plan) = plan_from_finding(finding, &self.config.rules) else {
            self.notice = Some(Notice::error("该提示没有可执行的修复动作，或规则已处理"));
            cx.notify();
            return;
        };
        self.pending_repair = Some(plan.clone());
        self.notice = Some(Notice::ok(format!(
            "修复预览：{}「{}」。请确认后再执行；执行后可随时重新启用。",
            plan.kind.label(),
            plan.rule_name
        )));
        cx.notify();
    }

    /// Copy the audit suggestion (rule id + message) to the clipboard for the
    /// user to act on manually. Never modifies configuration.
    fn copy_audit_suggestion(
        &mut self,
        finding: &ds_core::RuleAuditFinding,
        cx: &mut Context<Self>,
    ) {
        let text = format!("规则 `{}`：{}", finding.rule_id, finding.message);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        self.notice = Some(Notice::ok("建议已复制到剪贴板"));
        cx.notify();
    }

    /// Apply the confirmed repair plan using the same compile / hot-reload /
    /// save rollback path as the ordinary rule toggle.
    fn confirm_repair(&mut self, cx: &mut Context<Self>) {
        let Some(plan) = self.pending_repair.clone() else {
            self.notice = Some(Notice::error("没有待确认的修复动作"));
            cx.notify();
            return;
        };
        let rule_id = plan.rule_id.clone();
        let rule_name = plan.rule_name.clone();
        if !apply_plan(&plan, &mut self.config.rules) {
            self.pending_repair = None;
            self.notice = Some(Notice::error("规则状态已变化，修复未执行"));
            cx.notify();
            return;
        }
        if let Err(error) = RuleSet::compile(&self.config.rules) {
            undo_plan(&plan, &mut self.config.rules);
            self.notice = Some(Notice::error(format!(
                "修复后规则编译失败，已回滚：{error:#}"
            )));
            cx.notify();
            return;
        }
        if let Some(proxy) = &self.running
            && let Err(error) = proxy.reload_rules(&self.config)
        {
            undo_plan(&plan, &mut self.config.rules);
            let reload_error = proxy
                .reload_rules(&self.config)
                .err()
                .map(|error| format!("{error:#}"));
            self.notice = Some(Notice::error(rule_rollback_notice(
                "修复热更新",
                &format!("{error:#}"),
                reload_error.as_deref(),
            )));
            cx.notify();
            return;
        }
        if let Err(error) = self.store.save(&self.config) {
            undo_plan(&plan, &mut self.config.rules);
            let reload_error = self
                .running
                .as_ref()
                .and_then(|proxy| proxy.reload_rules(&self.config).err())
                .map(|error| format!("{error:#}"));
            self.notice = Some(Notice::error(rule_rollback_notice(
                "修复保存",
                &format!("{error:#}"),
                reload_error.as_deref(),
            )));
            cx.notify();
            return;
        }
        self.pending_repair = None;
        self.notice = Some(Notice::ok(format!(
            "已停用规则「{rule_name}」（id: {rule_id}）；可在规则列表中随时重新启用"
        )));
        cx.notify();
    }

    fn cancel_repair(&mut self, cx: &mut Context<Self>) {
        self.pending_repair = None;
        self.notice = Some(Notice::ok("已取消修复动作，配置未修改"));
        cx.notify();
    }

    /// Add a built-in static template as a disabled rule for explicit review.
    /// Any compile, hot-reload or save failure rolls the in-memory rule list back.
    fn add_rule_template(&mut self, template_key: &str, cx: &mut Context<Self>) {
        let Some(template) = rule_templates()
            .into_iter()
            .find(|template| template.key == template_key)
        else {
            self.notice = Some(Notice::error(format!("未找到规则模板：{template_key}")));
            cx.notify();
            return;
        };
        let template_name = template.rule.name.clone();
        if let Some(existing) = template.existing_rule(&self.config.rules) {
            let existing_id = existing.id.clone();
            self.notice = Some(Notice::error(format!(
                "模板「{template_name}」已有相同规则（id: {existing_id}），未重复添加"
            )));
            cx.notify();
            return;
        }

        let new_rule = template.instantiate(&self.config.rules);
        let new_id = new_rule.id.clone();
        self.config.rules.push(new_rule);
        if let Err(error) = RuleSet::compile(&self.config.rules) {
            self.config.rules.pop();
            self.notice = Some(Notice::error(format!("添加模板规则失败：{error:#}")));
            cx.notify();
            return;
        }
        if let Some(proxy) = &self.running
            && let Err(error) = proxy.reload_rules(&self.config)
        {
            self.config.rules.pop();
            let reload_error = proxy
                .reload_rules(&self.config)
                .err()
                .map(|error| format!("{error:#}"));
            self.notice = Some(Notice::error(rule_rollback_notice(
                "模板规则热更新",
                &format!("{error:#}"),
                reload_error.as_deref(),
            )));
            cx.notify();
            return;
        }
        if let Err(error) = self.store.save(&self.config) {
            self.config.rules.pop();
            let reload_error = self
                .running
                .as_ref()
                .and_then(|proxy| proxy.reload_rules(&self.config).err())
                .map(|error| format!("{error:#}"));
            self.notice = Some(Notice::error(rule_rollback_notice(
                "模板规则保存",
                &format!("{error:#}"),
                reload_error.as_deref(),
            )));
            cx.notify();
            return;
        }
        self.notice = Some(Notice::ok(format!(
            "模板「{template_name}」已添加为停用规则（id: {new_id}）；确认说明后可在列表中启用{}",
            if self.running.is_some() {
                "并即时生效"
            } else {
                ""
            }
        )));
        cx.notify();
    }

    /// Convert pasted/clipboard JSON5 text into a read-only preview. Nothing is
    /// written to config until the user explicitly confirms.
    fn preview_import_text(&mut self, text: String, cx: &mut Context<Self>) {
        if text.is_empty() {
            self.import_report = None;
            self.import_error = Some("剪贴板为空或没有可读文本".to_string());
            cx.notify();
            return;
        }
        match convert_rule_text(&text, &self.config.rules) {
            Ok(outcome) => {
                self.import_error = None;
                self.import_report = Some(outcome);
                let accepted = self
                    .import_report
                    .as_ref()
                    .map(|outcome| outcome.accepted_count())
                    .unwrap_or(0);
                self.notice = Some(Notice::ok(format!(
                    "导入预览已生成：{accepted} 条规则可添加（均为停用）。请检查后再点击应用"
                )));
            }
            Err(error) => {
                self.import_report = None;
                self.import_error = Some(format!("{error:#}"));
                self.notice = Some(Notice::error(format!("导入预览失败：{error:#}")));
            }
        }
        cx.notify();
    }

    fn import_from_clipboard(&mut self, cx: &mut Context<Self>) {
        let text = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        self.preview_import_text(text, cx);
    }

    fn import_from_file(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择本地 JSON5 规则文件".into()),
        });
        cx.spawn(async move |this, cx| match receiver.await {
            Ok(Ok(Some(paths))) => {
                let result = paths
                    .first()
                    .ok_or_else(|| "未选择文件".to_string())
                    .and_then(|path| read_rule_import_file(path));
                match result {
                    Ok(text) => {
                        this.update(cx, |this, cx| this.preview_import_text(text, cx))
                            .ok();
                    }
                    Err(error) => {
                        this.update(cx, |this, cx| {
                            this.import_error = Some(error.clone());
                            this.notice = Some(Notice::error(format!(
                                "无法读取所选 JSON5 规则文件：{error}"
                            )));
                            cx.notify();
                        })
                        .ok();
                    }
                }
            }
            Ok(Ok(None)) => {}
            Ok(Err(error)) => {
                this.update(cx, |this, cx| {
                    this.import_error = Some(format!("选择文件失败: {error}"));
                    this.notice = Some(Notice::error(format!("选择文件失败: {error}")));
                    cx.notify();
                })
                .ok();
            }
            Err(error) => {
                this.update(cx, |this, cx| {
                    this.import_error = Some(format!("文件选择通道关闭: {error}"));
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Apply the reviewed import preview. All rules are disabled; compile,
    /// hot-reload and save failures roll back the in-memory config.
    fn apply_import(&mut self, cx: &mut Context<Self>) {
        let Some(outcome) = self.import_report.clone() else {
            self.notice = Some(Notice::error("请先生成导入预览"));
            cx.notify();
            return;
        };
        if outcome.rules.is_empty() {
            self.notice = Some(Notice::error("预览中没有可添加的规则"));
            cx.notify();
            return;
        }
        let added = outcome.rules.len();
        let previous_len = self.config.rules.len();
        self.config.rules.extend(outcome.rules);

        if let Err(error) = RuleSet::compile(&self.config.rules) {
            self.config.rules.truncate(previous_len);
            self.notice = Some(Notice::error(format!(
                "导入规则编译失败，已回滚：{error:#}"
            )));
            cx.notify();
            return;
        }
        if let Some(proxy) = &self.running
            && let Err(error) = proxy.reload_rules(&self.config)
        {
            self.config.rules.truncate(previous_len);
            let reload_error = proxy
                .reload_rules(&self.config)
                .err()
                .map(|error| format!("{error:#}"));
            self.notice = Some(Notice::error(rule_rollback_notice(
                "导入规则热更新",
                &format!("{error:#}"),
                reload_error.as_deref(),
            )));
            cx.notify();
            return;
        }
        if let Err(error) = self.store.save(&self.config) {
            self.config.rules.truncate(previous_len);
            let reload_error = self
                .running
                .as_ref()
                .and_then(|proxy| proxy.reload_rules(&self.config).err())
                .map(|error| format!("{error:#}"));
            self.notice = Some(Notice::error(rule_rollback_notice(
                "导入规则保存",
                &format!("{error:#}"),
                reload_error.as_deref(),
            )));
            cx.notify();
            return;
        }
        self.import_report = None;
        self.import_error = None;
        self.notice = Some(Notice::ok(format!(
            "已添加 {added} 条导入规则（均默认停用）；请逐条审查后再启用"
        )));
        cx.notify();
    }

    fn clear_import(&mut self, cx: &mut Context<Self>) {
        self.import_report = None;
        self.import_error = None;
        cx.notify();
    }

    /// Copy complete static rules as a strict local package. No redaction is
    /// possible without changing semantics, so the notice warns about content.
    fn copy_rule_bundle(&mut self, cx: &mut Context<Self>) {
        match export_rule_bundle(&self.config.rules) {
            Ok(text) => {
                let count = self.config.rules.len();
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                self.notice = Some(Notice::ok(format!(
                    "已复制本地规则包（{count} 条完整静态规则；可能含敏感头或 URL，请勿公开分享）。未修改配置"
                )));
            }
            Err(error) => {
                self.notice = Some(Notice::error(format!("无法导出本地规则包：{error:#}")));
            }
        }
        cx.notify();
    }

    /// Validate clipboard text as our strict package and compare against the
    /// current rules. This is read-only: it never adds, changes or applies rules.
    fn inspect_rule_bundle(&mut self, cx: &mut Context<Self>) {
        let text = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        if text.is_empty() {
            self.bundle_report = None;
            self.bundle_candidate = None;
            self.pending_bundle_apply = None;
            self.bundle_error = Some("剪贴板为空或没有可读文本".to_string());
            self.notice = Some(Notice::error("剪贴板为空或没有可读文本"));
            cx.notify();
            return;
        }
        match preview_rule_bundle(&self.config.rules, &text) {
            Ok(preview) => {
                self.bundle_error = None;
                self.notice = Some(Notice::ok(format!(
                    "规则包校验通过：{} 条；当前相同 {}，同 ID 不同 {}，新 ID {}{}",
                    preview.rule_count,
                    preview.identical_ids.len(),
                    preview.changed_ids.len(),
                    preview.added_ids.len(),
                    if preview.same_semantics_ids.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "（其中 {} 条与已有规则同语义）",
                            preview.same_semantics_ids.len()
                        )
                    }
                )));
                self.bundle_report = Some(preview);
                match parse_rule_bundle(&text) {
                    Ok(rules) => {
                        self.bundle_candidate = Some(rules);
                        self.pending_bundle_apply = None;
                    }
                    Err(error) => {
                        self.bundle_report = None;
                        self.bundle_candidate = None;
                        self.bundle_error = Some(format!("{error:#}"));
                        self.notice = Some(Notice::error(format!("规则包校验失败：{error:#}")));
                    }
                }
            }
            Err(error) => {
                self.bundle_report = None;
                self.bundle_candidate = None;
                self.pending_bundle_apply = None;
                self.bundle_error = Some(format!("{error:#}"));
                self.notice = Some(Notice::error(format!("规则包校验失败：{error:#}")));
            }
        }
        cx.notify();
    }

    /// Build a pending apply preview from the already validated clipboard
    /// candidate. Nothing is written until the user confirms.
    fn request_bundle_apply(&mut self, mode: RuleBundleMode, cx: &mut Context<Self>) {
        let (Some(report), Some(_)) = (&self.bundle_report, &self.bundle_candidate) else {
            self.notice = Some(Notice::error("请先校验剪贴板规则包并查看差异预览"));
            cx.notify();
            return;
        };
        self.pending_bundle_apply = Some(mode);
        self.notice = Some(Notice::warning(format!(
            "待确认：将按“{}”方式应用规则包（包内 {} 条）。新增规则 ID 会强制停用；替换模式会移除包中不存在的当前规则（{} 条）。点击“确认应用”前不会修改配置。",
            mode.label(),
            report.rule_count,
            report.removed_ids.len()
        )));
        cx.notify();
    }

    fn cancel_bundle_apply(&mut self, cx: &mut Context<Self>) {
        self.pending_bundle_apply = None;
        self.notice = Some(Notice::ok("已取消应用规则包，配置未修改"));
        cx.notify();
    }

    /// Apply the confirmed merge/replace candidate transactionally: compile,
    /// hot-reload when running, then atomically save. Any failure restores the
    /// previous in-memory and live rule set.
    fn confirm_bundle_apply(&mut self, cx: &mut Context<Self>) {
        let Some(mode) = self.pending_bundle_apply else {
            self.notice = Some(Notice::error("没有待确认的规则包应用"));
            cx.notify();
            return;
        };
        let Some(incoming) = self.bundle_candidate.clone() else {
            self.pending_bundle_apply = None;
            self.notice = Some(Notice::error("规则包候选已失效，请重新校验"));
            cx.notify();
            return;
        };
        let previous_rules = self.config.rules.clone();
        let planned = match plan_rule_bundle_apply(&previous_rules, &incoming, mode) {
            Ok(planned) => planned,
            Err(error) => {
                self.pending_bundle_apply = None;
                self.notice = Some(Notice::error(format!(
                    "无法应用规则包，未修改配置：{error:#}"
                )));
                cx.notify();
                return;
            }
        };
        let added = planned
            .iter()
            .filter(|rule| !previous_rules.iter().any(|old| old.id == rule.id))
            .count();
        let removed = previous_rules
            .iter()
            .filter(|old| !planned.iter().any(|rule| rule.id == old.id))
            .count();
        self.config.rules = planned;
        if let Err(error) = RuleSet::compile(&self.config.rules) {
            self.config.rules = previous_rules;
            self.notice = Some(Notice::error(format!(
                "规则包应用后编译失败，已回滚：{error:#}"
            )));
            cx.notify();
            return;
        }
        if let Some(proxy) = &self.running
            && let Err(error) = proxy.reload_rules(&self.config)
        {
            self.config.rules = previous_rules;
            let reload_error = proxy
                .reload_rules(&self.config)
                .err()
                .map(|error| format!("{error:#}"));
            self.notice = Some(Notice::error(rule_rollback_notice(
                "规则包热更新",
                &format!("{error:#}"),
                reload_error.as_deref(),
            )));
            cx.notify();
            return;
        }
        if let Err(error) = self.store.save(&self.config) {
            self.config.rules = previous_rules;
            let reload_error = self
                .running
                .as_ref()
                .and_then(|proxy| proxy.reload_rules(&self.config).err())
                .map(|error| format!("{error:#}"));
            self.notice = Some(Notice::error(rule_rollback_notice(
                "规则包保存",
                &format!("{error:#}"),
                reload_error.as_deref(),
            )));
            cx.notify();
            return;
        }
        self.pending_bundle_apply = None;
        self.bundle_report = None;
        self.bundle_candidate = None;
        self.bundle_error = None;
        self.notice = Some(Notice::ok(format!(
            "已按“{}”方式应用规则包：新增 {added} 条（均停用），移除 {removed} 条；应用前配置已备份为 config.json5.bak{}",
            mode.label(),
            if self.running.is_some() {
                "，运行中规则已热更新"
            } else {
                ""
            }
        )));
        cx.notify();
    }

    /// Export the full validated config to the clipboard as checksummed JSON.
    /// No file is written; CA keys, toolchain snapshots and ownership markers
    /// are never included because they are not part of Config.
    fn copy_config_backup(&mut self, cx: &mut Context<Self>) {
        let created_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        match export_config_backup(&self.config, created_unix) {
            Ok(text) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                self.notice = Some(Notice::warning(
                    "完整配置备份已复制到剪贴板（含规则静态头/镜像 URL，可能敏感，请勿公开分享）。不包含 CA 私钥、工具链快照或系统代理归属记录。",
                ));
            }
            Err(error) => {
                self.notice = Some(Notice::error(format!("无法导出完整配置备份：{error:#}")));
            }
        }
        cx.notify();
    }

    fn inspect_config_backup(&mut self, cx: &mut Context<Self>) {
        let text = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        if text.is_empty() {
            self.config_backup_preview = None;
            self.config_backup_candidate = None;
            self.pending_config_restore = false;
            self.config_backup_error = Some("剪贴板为空或没有可读文本".to_string());
            self.notice = Some(Notice::error("剪贴板为空或没有可读文本"));
            cx.notify();
            return;
        }
        match preview_config_backup(&self.config, &text) {
            Ok(preview) => {
                self.config_backup_error = None;
                self.pending_config_restore = false;
                self.notice = Some(Notice::ok(if preview.identical_to_current {
                    "配置备份校验通过，内容与当前规则/设置一致；尚未修改配置"
                } else {
                    "配置备份校验通过；请查看预览后点击“恢复配置…”再确认，当前尚未修改"
                }));
                self.config_backup_candidate = Some(text);
                self.config_backup_preview = Some(preview);
            }
            Err(error) => {
                self.config_backup_preview = None;
                self.config_backup_candidate = None;
                self.pending_config_restore = false;
                self.config_backup_error = Some(format!("{error:#}"));
                self.notice = Some(Notice::error(format!("配置备份校验失败：{error:#}")));
            }
        }
        cx.notify();
    }

    fn request_config_restore(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            self.notice = Some(Notice::error("请先停止代理，再恢复完整配置备份"));
            cx.notify();
            return;
        }
        let Some(preview) = &self.config_backup_preview else {
            self.notice = Some(Notice::error("请先校验剪贴板中的完整配置备份"));
            cx.notify();
            return;
        };
        self.pending_config_restore = true;
        let autostart_note = if preview.autostart_differs {
            "备份中的开机自启值与当前系统注册表状态不同，恢复时会保留当前值，不写注册表。"
        } else {
            ""
        };
        self.notice = Some(Notice::warning(format!(
            "待确认恢复完整配置：将覆盖当前全部规则与 server/system_proxy/dns_routing 等设置（备份含 {} 条规则）。点击“确认恢复”前不会修改配置。只写配置，不会修改系统代理、DNS、工具链或 CA；{autostart_note}",
            preview.rule_count
        )));
        cx.notify();
    }

    fn cancel_config_restore(&mut self, cx: &mut Context<Self>) {
        self.pending_config_restore = false;
        self.notice = Some(Notice::ok("已取消恢复完整配置，配置未修改"));
        cx.notify();
    }

    fn confirm_config_restore(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            self.pending_config_restore = false;
            self.notice = Some(Notice::error("代理正在运行，已取消恢复；请先停止代理"));
            cx.notify();
            return;
        }
        let Some(text) = self.config_backup_candidate.clone() else {
            self.pending_config_restore = false;
            self.notice = Some(Notice::error("配置备份候选已失效，请重新校验"));
            cx.notify();
            return;
        };
        let backup = match parse_config_backup(&text) {
            Ok(backup) => backup,
            Err(error) => {
                self.pending_config_restore = false;
                self.notice = Some(Notice::error(format!(
                    "无法恢复配置备份，未修改配置：{error:#}"
                )));
                cx.notify();
                return;
            }
        };
        let previous = self.config.clone();
        // autostart mirrors the real OS Run value; this restore never writes
        // the registry, so keep the current value rather than introducing a
        // config/registry mismatch.
        let mut restored = backup.config;
        restored.autostart = previous.autostart;
        self.config = restored;
        let save_result = self.store.save(&self.config);
        if let Err(error) = rollback_on_save_error(&mut self.config, previous, save_result) {
            self.notice = Some(Notice::error(format!(
                "保存恢复的配置失败，已回滚内存配置：{error:#}"
            )));
            cx.notify();
            return;
        }
        self.dns_router.configure(&self.config.dns_routing);
        self.pending_config_restore = false;
        self.config_backup_preview = None;
        self.config_backup_candidate = None;
        self.config_backup_error = None;
        self.bundle_report = None;
        self.bundle_candidate = None;
        self.pending_bundle_apply = None;
        self.bundle_error = None;
        self.notice = Some(Notice::ok(format!(
            "完整配置备份已恢复（{} 条规则）；覆盖前配置已备份为 config.json5.bak。仅配置文件生效：系统代理/DNS/工具链/CA/开机自启均未改写；监听等设置下次启动生效。",
            self.config.rules.len()
        )));
        cx.notify();
    }

    fn adjust_port(&mut self, delta: i32, cx: &mut Context<Self>) {
        if self.running.is_some() {
            self.notice = Some(Notice::error("请先停止代理，再修改监听端口"));
            cx.notify();
            return;
        }
        let next = i32::from(self.config.server.port) + delta;
        if !(1024..=65535).contains(&next) {
            self.notice = Some(Notice::error("监听端口必须在 1024..=65535 之间"));
            cx.notify();
            return;
        }
        let previous = self.config.server.port;
        self.config.server.port = next as u16;
        let save_result = self.store.save(&self.config);
        self.notice = Some(
            match rollback_on_save_error(&mut self.config.server.port, previous, save_result) {
                Ok(()) => Notice::ok(format!("监听端口已设为 {}，下次启动生效", next)),
                Err(error) => Notice::error(format!("保存端口失败，已回滚内存端口：{error:#}")),
            },
        );
        cx.notify();
    }

    fn toggle_intercept(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            self.notice = Some(Notice::error("请先停止代理，再切换 HTTPS 解密拦截"));
            cx.notify();
            return;
        }
        let previous = self.config.server.intercept;
        self.config.server.intercept = !previous;
        let enabled = self.config.server.intercept;
        let save_result = self.store.save(&self.config);
        self.notice = Some(
            match rollback_on_save_error(&mut self.config.server.intercept, previous, save_result) {
                Ok(()) => Notice::ok(format!(
                    "HTTPS 解密拦截已{}，下次启动生效",
                    if enabled { "开启" } else { "关闭" }
                )),
                Err(error) => Notice::error(format!("保存设置失败，已回滚内存开关：{error:#}")),
            },
        );
        cx.notify();
    }

    fn toggle_verify_upstream(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            self.notice = Some(Notice::error("请先停止代理，再修改上游证书校验"));
            cx.notify();
            return;
        }
        let previous = self.config.server.verify_upstream_tls;
        self.config.server.verify_upstream_tls = !previous;
        let enabled = self.config.server.verify_upstream_tls;
        let save_result = self.store.save(&self.config);
        self.notice = Some(
            match rollback_on_save_error(
                &mut self.config.server.verify_upstream_tls,
                previous,
                save_result,
            ) {
                Ok(()) => Notice::ok(format!(
                    "上游 TLS 证书校验已{}，下次启动生效",
                    if enabled { "开启" } else { "关闭" }
                )),
                Err(error) => Notice::error(format!("保存设置失败，已回滚内存开关：{error:#}")),
            },
        );
        cx.notify();
    }

    fn toggle_stream_request_body(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            self.notice = Some(Notice::error("请先停止代理，再切换请求体流式转发"));
            cx.notify();
            return;
        }
        let previous = self.config.server.stream_request_body;
        self.config.server.stream_request_body = !previous;
        let enabled = self.config.server.stream_request_body;
        let save_result = self.store.save(&self.config);
        self.notice = Some(
            match rollback_on_save_error(
                &mut self.config.server.stream_request_body,
                previous,
                save_result,
            ) {
                Ok(()) => Notice::ok(format!(
                    "请求体有界流式转发已{}，下次启动生效；固定长度与 chunked 均按有界流式处理",
                    if enabled { "开启" } else { "关闭" }
                )),
                Err(error) => Notice::error(format!("保存设置失败，已回滚内存开关：{error:#}")),
            },
        );
        cx.notify();
    }

    fn toggle_auto_system_proxy(&mut self, cx: &mut Context<Self>) {
        let previous = self.config.system_proxy.auto_enable;
        self.config.system_proxy.auto_enable = !previous;
        let enabled = self.config.system_proxy.auto_enable;
        let save_result = self.store.save(&self.config);
        self.notice = Some(
            match rollback_on_save_error(
                &mut self.config.system_proxy.auto_enable,
                previous,
                save_result,
            ) {
                Ok(()) => Notice::ok(format!(
                    "启动后自动设置系统代理已{}，下次启动生效",
                    if enabled { "开启" } else { "关闭" }
                )),
                Err(error) => Notice::error(format!("保存设置失败，已回滚内存开关：{error:#}")),
            },
        );
        cx.notify();
    }

    fn toggle_system_proxy_https_only(&mut self, cx: &mut Context<Self>) {
        let previous = self.config.system_proxy.protocols;
        self.config.system_proxy.protocols = match previous {
            system_proxy::SystemProxyProtocols::HttpAndHttps => {
                system_proxy::SystemProxyProtocols::HttpsOnly
            }
            system_proxy::SystemProxyProtocols::HttpsOnly => {
                system_proxy::SystemProxyProtocols::HttpAndHttps
            }
        };
        let next = self.config.system_proxy.protocols;
        let save_result = self.store.save(&self.config);
        self.notice = Some(
            match rollback_on_save_error(
                &mut self.config.system_proxy.protocols,
                previous,
                save_result,
            ) {
                Ok(()) => Notice::ok(format!(
                    "系统代理协议已切换为“{}”，下次设为系统代理或自动设置时生效；已写入的代理需重新应用",
                    match next {
                        system_proxy::SystemProxyProtocols::HttpAndHttps => "HTTP + HTTPS",
                        system_proxy::SystemProxyProtocols::HttpsOnly => "仅 HTTPS",
                    }
                )),
                Err(error) => Notice::error(format!("保存设置失败，已回滚内存开关：{error:#}")),
            },
        );
        cx.notify();
    }

    /// Toggle the per-user run-at-login entry. The registry write is explicit
    /// and only made after computing the desired command line; a mismatched
    /// existing entry is reported rather than silently overwritten.
    fn toggle_autostart(&mut self, cx: &mut Context<Self>) {
        if !autostart_supported() {
            self.notice = Some(Notice::error(
                "当前平台不支持开机自启（仅 Windows 用户级 Run 项）",
            ));
            cx.notify();
            return;
        }
        let exe = match std::env::current_exe() {
            Ok(path) => path,
            Err(error) => {
                self.notice = Some(Notice::error(format!(
                    "无法获取当前可执行文件路径：{error}"
                )));
                cx.notify();
                return;
            }
        };
        let exe_display = exe.to_string_lossy().to_string();
        let desired = match command_line(&exe_display, &[]) {
            Ok(line) => line,
            Err(error) => {
                self.notice = Some(Notice::error(format!("无法构造自启命令：{error:#}")));
                cx.notify();
                return;
            }
        };
        let registry = autostart_registry();
        let current = match ds_core::AutostartRegistry::read(&registry) {
            Ok(value) => value,
            Err(error) => {
                self.notice = Some(Notice::error(format!("读取自启项失败：{error:#}")));
                cx.notify();
                return;
            }
        };
        let want_enabled = !self.config.autostart;
        let plan = plan_autostart(current.as_deref(), &desired, want_enabled);
        if let AutostartPlan::Overwrite { existing } = &plan {
            self.notice = Some(Notice::error(format!(
                "已存在指向其他路径的自启项（当前：{existing}），为避免覆盖，未自动修改；请先在系统设置中移除旧项"
            )));
            cx.notify();
            return;
        }
        match apply_autostart(&registry, &plan, &desired) {
            Ok(()) => {
                let previous_enabled = self.config.autostart;
                self.config.autostart = want_enabled;
                self.notice = Some(match self.store.save(&self.config) {
                    Ok(()) => Notice::ok(format!(
                        "开机自启已{}",
                        if want_enabled { "开启" } else { "关闭" }
                    )),
                    Err(error) => {
                        let rollback = match current.as_deref() {
                            Some(previous) => {
                                ds_core::AutostartRegistry::write(&registry, previous)
                            }
                            None => ds_core::AutostartRegistry::delete(&registry),
                        };
                        match rollback {
                            Ok(()) => {
                                self.config.autostart = previous_enabled;
                                Notice::error(format!(
                                    "保存配置失败，已回滚开机自启设置：{error:#}"
                                ))
                            }
                            Err(rollback_error) => Notice::error(format!(
                                "保存配置失败：{error:#}；恢复原开机自启项也失败：{rollback_error:#}。请到系统设置中检查 Run 项"
                            )),
                        }
                    }
                });
            }
            Err(error) => {
                self.notice = Some(Notice::error(format!("修改开机自启失败：{error:#}")));
            }
        }
        cx.notify();
    }

    fn regenerate_ca(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            self.notice = Some(Notice::error("请先停止代理，再重新生成根证书"));
            cx.notify();
            return;
        }
        if self.proxy_starting {
            self.notice = Some(Notice::info("正在后台启动代理，请稍候再重新生成根证书"));
            cx.notify();
            return;
        }
        if self.cert_install_running
            || self.cert_removal_running
            || self.pending_cert_removal.is_some()
        {
            self.notice = Some(Notice::error(
                "证书安装、移除预览或移除确认尚未结束；请先完成或取消，再重新生成根证书",
            ));
            cx.notify();
            return;
        }
        if self.ca_loading {
            self.notice = Some(Notice::info("正在后台准备根证书，请稍候再重新生成"));
            cx.notify();
            return;
        }
        let Some(id) = self.ca_reset_ui.try_start_action() else {
            self.notice = Some(Notice::info("根证书正在后台重新生成，请等待完成后再试"));
            cx.notify();
            return;
        };
        let home = self.home.clone();
        let slot = self.ca_slot.clone();
        let spawned = std::thread::Builder::new()
            .name("ds-ca-reset".to_string())
            .spawn(move || {
                let result = CertificateAuthority::reset(&home)
                    .map(|ca| ca.fingerprint())
                    .map_err(|error| format!("{error:#}"));
                let mut queue = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                queue.push(CaCompletion::Reset { id, result });
            });
        match spawned {
            Ok(_) => {
                self.notice = Some(Notice::info("正在后台重新生成根证书…"));
            }
            Err(error) => {
                self.ca_reset_ui.abort_action(id);
                self.notice = Some(Notice::error(format!("无法启动根证书后台任务：{error}")));
            }
        }
        cx.notify();
    }

    fn handle_ca_completion(&mut self, completion: CaCompletion) {
        match completion {
            CaCompletion::Startup { result } => {
                self.ca_loading = false;
                match result {
                    Ok(fingerprint) => {
                        self.ca_fingerprint = Some(fingerprint);
                        self.ca_error = None;
                    }
                    Err(error) => {
                        self.ca_fingerprint = None;
                        self.ca_error = Some(error);
                    }
                }
            }
            CaCompletion::Reset { id, result } => {
                if !self.ca_reset_ui.finish_action(id) {
                    return;
                }
                match result {
                    Ok(fingerprint) => {
                        self.ca_fingerprint = Some(fingerprint);
                        self.ca_error = None;
                        self.notice = Some(Notice::warning(
                            "已生成新的本地根证书。旧根证书仍可能被系统信任：请先在系统证书管理器中移除旧的 DevSidecar Rust Local Root CA，再安装并信任新证书。",
                        ));
                    }
                    Err(error) => {
                        self.ca_error = Some(error.clone());
                        self.notice = Some(Notice::error(format!("重新生成根证书失败：{error}")));
                    }
                }
            }
            CaCompletion::Fingerprint { fingerprint } => {
                self.ca_fingerprint = Some(fingerprint);
                self.ca_error = None;
            }
            #[cfg(not(windows))]
            CaCompletion::InstallGuide { result } => {
                self.cert_install_running = false;
                match result {
                    Ok(guide) => {
                        self.notice = Some(Notice::info(format!(
                            "当前平台不会自动安装证书。请按系统指引手动信任 {}（证书中心提供路径与说明）",
                            guide.cert_path.display()
                        )));
                        self.ca_fingerprint = Some(guide.fingerprint);
                        self.ca_error = None;
                    }
                    Err(error) => {
                        self.notice = Some(Notice::error(format!("无法准备根证书：{error}")));
                    }
                }
            }
        }
    }

    fn install_ca(&mut self, cx: &mut Context<Self>) {
        if self.cert_install_running
            || self.cert_removal_running
            || self.pending_cert_removal.is_some()
            || self.ca_loading
            || self.ca_reset_ui.is_action_running()
        {
            self.notice = Some(Notice::info(
                "已有证书准备、安装、移除或重新生成流程未结束（含待确认移除）；请先完成或取消该操作",
            ));
            cx.notify();
            return;
        }
        #[cfg(not(windows))]
        {
            // `ensure` may recover a pending CA intent or generate a new root;
            // run it on a worker thread so the window does not block.
            let home = self.home.clone();
            let slot = self.ca_slot.clone();
            let spawned = std::thread::Builder::new()
                .name("ds-ca-guide".to_string())
                .spawn(move || {
                    let result = CertificateAuthority::ensure(&home)
                        .map(|ca| CaInstallGuide {
                            fingerprint: ca.fingerprint(),
                            cert_path: ca.paths().cert.clone(),
                        })
                        .map_err(|error| format!("{error:#}"));
                    let mut queue = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    queue.push(CaCompletion::InstallGuide { result });
                });
            match spawned {
                Ok(_) => {
                    self.cert_install_running = true;
                    self.notice = Some(Notice::info("正在后台准备根证书并生成系统信任指引…"));
                }
                Err(_) => {
                    // Fallback so the manual guide is still shown when a
                    // worker thread cannot be started.
                    match CertificateAuthority::ensure(&self.home) {
                        Ok(ca) => {
                            let cert_path = ca.paths().cert.clone();
                            self.notice = Some(Notice::info(format!(
                                "当前平台不会自动安装证书。请按系统指引手动信任 {}（证书中心提供路径与说明）",
                                cert_path.display()
                            )));
                            self.ca_fingerprint = Some(ca.fingerprint());
                            self.ca_error = None;
                        }
                        Err(ensure_error) => {
                            self.notice =
                                Some(Notice::error(format!("无法准备根证书：{ensure_error:#}")));
                        }
                    }
                }
            }
            cx.notify();
        }
        #[cfg(windows)]
        {
            *self
                .cert_install_slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            let slot = self.cert_install_slot.clone();
            let ca_slot = self.ca_slot.clone();
            let home = self.home.clone();
            let waited = std::thread::Builder::new()
                .name("ds-certutil".to_string())
                .spawn(move || {
                    let result = match CertificateAuthority::ensure(&home) {
                        Ok(ca) => {
                            publish_ca_fingerprint(&ca_slot, ca.fingerprint());
                            let cert_path = ca.paths().cert.clone();
                            install_certutil_root(&SystemCertutilRunner, &cert_path)
                                .map_err(|error| format!("{error:#}"))
                        }
                        Err(error) => Err(format!("无法准备根证书：{error:#}")),
                    };
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(result);
                    }
                });
            if let Err(error) = waited {
                self.notice = Some(Notice::error(format!(
                    "无法启动证书安装等待线程：{error}。请在系统证书管理器中确认或手动导入本地根证书（路径见证书中心）"
                )));
            } else {
                self.cert_install_running = true;
                self.notice = Some(Notice::info(
                    "已启动 certutil 安装流程，请在系统窗口确认；本应用会等待进程退出，并尝试用 SHA-1 指纹核对当前用户 Root 证书存储列表。",
                ));
            }
            cx.notify();
        }
    }

    fn prepare_remove_ca(&mut self, cx: &mut Context<Self>) {
        if self.cert_install_running
            || self.cert_removal_running
            || self.pending_cert_removal.is_some()
            || self.ca_loading
            || self.ca_reset_ui.is_action_running()
        {
            self.notice = Some(Notice::info(
                "已有证书准备、安装、移除或重新生成流程未结束（含待确认移除）；请先完成或取消该操作",
            ));
            cx.notify();
            return;
        }
        #[cfg(not(windows))]
        {
            self.notice = Some(Notice::info(
                "自动移除信任当前仅在 Windows 当前用户 Root 存储提供；其他平台不会执行删除，请使用系统证书管理器手动处理。",
            ));
            cx.notify();
            return;
        }
        #[cfg(windows)]
        {
            let slot = self.cert_removal_slot.clone();
            let ca_slot = self.ca_slot.clone();
            let home = self.home.clone();
            let spawned = std::thread::Builder::new()
                .name("ds-certutil-remove-check".to_string())
                .spawn(move || {
                    let result = match CertificateAuthority::ensure(&home) {
                        Ok(ca) => {
                            publish_ca_fingerprint(&ca_slot, ca.fingerprint());
                            let cert_path = ca.paths().cert.clone();
                            prepare_certutil_removal(&SystemCertutilRunner, &cert_path)
                                .map(|(sha1, present)| CertRemovalOutcome::Preview {
                                    sha1,
                                    present,
                                })
                                .map_err(|error| format!("{error:#}"))
                        }
                        Err(error) => Err(format!("无法准备当前根证书：{error:#}")),
                    };
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(result);
                    }
                });
            match spawned {
                Ok(_) => {
                    self.cert_removal_running = true;
                    self.notice = Some(Notice::info(
                        "正在计算当前根证书 SHA-1 指纹并只读检查当前用户 Root 存储列表；尚未删除任何证书。",
                    ));
                }
                Err(error) => {
                    self.notice = Some(Notice::error(format!(
                        "无法启动根证书移除预览线程：{error}。未删除任何证书"
                    )));
                }
            }
        }
        cx.notify();
    }

    fn cancel_remove_ca(&mut self, cx: &mut Context<Self>) {
        if self.cert_removal_running {
            self.notice = Some(Notice::info(
                "证书移除检查或 certutil 调用正在后台等待，当前不能取消已启动的进程；请等待结果。",
            ));
            cx.notify();
            return;
        }
        if self.pending_cert_removal.take().is_some() {
            self.notice = Some(Notice::info("已取消根证书移除；未执行删除。"));
        } else {
            self.notice = Some(Notice::info("当前没有待确认的根证书移除。"));
        }
        cx.notify();
    }

    fn confirm_remove_ca(&mut self, cx: &mut Context<Self>) {
        if self.cert_install_running
            || self.cert_removal_running
            || self.ca_loading
            || self.ca_reset_ui.is_action_running()
        {
            self.notice = Some(Notice::info(
                "已有证书准备、安装、移除或重新生成流程正在运行，请等待完成后再确认。",
            ));
            cx.notify();
            return;
        }
        let Some(sha1) = self.pending_cert_removal.clone() else {
            self.notice = Some(Notice::info(
                "没有待确认的根证书移除；请先准备移除并核对指纹。",
            ));
            cx.notify();
            return;
        };
        #[cfg(windows)]
        {
            let slot = self.cert_removal_slot.clone();
            let ca_slot = self.ca_slot.clone();
            let home = self.home.clone();
            let sha1_for_thread = sha1.clone();
            let spawned = std::thread::Builder::new()
                .name("ds-certutil-remove".to_string())
                .spawn(move || {
                    let result = match CertificateAuthority::ensure(&home) {
                        Ok(ca) => {
                            publish_ca_fingerprint(&ca_slot, ca.fingerprint());
                            let cert_path = ca.paths().cert.clone();
                            remove_certutil_root(
                                &SystemCertutilRunner,
                                &sha1_for_thread,
                                &cert_path,
                            )
                            .map(|verified_absent| CertRemovalOutcome::Removed { verified_absent })
                            .map_err(|error| format!("{error:#}"))
                        }
                        Err(error) => Err(format!("无法读取当前根证书，未执行移除：{error:#}")),
                    };
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(result);
                    }
                });
            match spawned {
                Ok(_) => {
                    self.pending_cert_removal = None;
                    self.cert_removal_running = true;
                    self.notice = Some(Notice::info(format!(
                        "已确认移除指纹 {sha1}：正在后台调用 certutil 删除当前用户 Root 存储中的此证书，完成后会再次只读检查 store 列表；本地证书文件不删除。"
                    )));
                }
                Err(error) => {
                    self.notice = Some(Notice::error(format!(
                        "无法启动根证书移除线程：{error}；待确认状态保留，未执行删除。"
                    )));
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = sha1;
            self.notice = Some(Notice::info(
                "当前平台不提供自动移除信任，未执行删除；请在系统证书管理器手动处理。",
            ));
        }
        cx.notify();
    }

    fn clear_traffic(&mut self, cx: &mut Context<Self>) {
        self.stats.clear_recent();
        self.snapshot = self.stats.snapshot();
        self.notice = Some(Notice::ok("已清空最近请求列表；累计计数与日志文件保留"));
        cx.notify();
    }

    fn open_path(&mut self, path: PathBuf, label: &str, cx: &mut Context<Self>) {
        if let Err(error) = fs_open(&path) {
            self.notice = Some(Notice::error(format!(
                "无法打开{label} {}：{error}",
                path.display()
            )));
        }
        cx.notify();
    }

    fn open_url(&mut self, url: &str, cx: &mut Context<Self>) {
        if let Err(error) = open_url(url) {
            self.notice = Some(Notice::error(format!("无法打开浏览器：{error}")));
        }
        cx.notify();
    }

    fn nav_item(&self, page: Page, label: &str, cx: &mut Context<Self>) -> AnyElement {
        let active = self.page == page;
        let fg = if active { ACCENT } else { TEXT_SOFT };
        let bg = if active { ACCENT_SOFT } else { SIDEBAR };
        let hover_bg = if active { ACCENT_SOFT } else { PANEL };
        div()
            .id(SharedString::from(format!("nav-{}", page.code())))
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .rounded_lg()
            .cursor_pointer()
            .bg(rgb(bg))
            .text_color(rgb(fg))
            .hover(move |style| style.bg(rgb(hover_bg)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.page = page;
                cx.notify();
            }))
            .child(
                div()
                    .w(px(24.0))
                    .flex_none()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(if active { ACCENT } else { MUTED }))
                    .child(page.code()),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .child(label.to_string()),
            )
            .into_any_element()
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let running = self.running.is_some();
        let mut sidebar = div()
            .w(px(228.0))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(SIDEBAR))
            .border_r_1()
            .border_color(rgb(BORDER))
            .px_4()
            .py_5()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .mb_6()
                    .child(
                        div()
                            .size(px(38.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_lg()
                            .bg(rgb(ACCENT))
                            .text_color(rgb(INK))
                            .font_weight(FontWeight::BOLD)
                            .child("DS"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::BOLD)
                                    .child("DevSidecar"),
                            )
                            .child(div().text_xs().text_color(rgb(MUTED)).child("GPUI NATIVE")),
                    ),
            )
            .child(
                div()
                    .px_2()
                    .mb_2()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("工作台"),
            );

        for (page, label) in [
            (Page::Overview, "总览"),
            (Page::Rules, "代理规则"),
            (Page::Traffic, "流量日志"),
            (Page::Certificate, "证书中心"),
            (Page::System, "系统与设置"),
            (Page::Toolchain, "开发工具"),
            (Page::Diagnostics, "网络诊断"),
            (Page::About, "关于与迁移"),
        ] {
            sidebar = sidebar.child(self.nav_item(page, label, cx));
        }

        sidebar = sidebar.child(div().flex_1()).child(
            div()
                .mt_4()
                .p_4()
                .rounded_xl()
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(BORDER))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().size(px(8.0)).rounded_full().bg(rgb(if running {
                            ACCENT
                        } else {
                            MUTED
                        })))
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(
                            if running {
                                "边车运行中"
                            } else {
                                "边车未启动"
                            },
                        )),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(format!("Rust core v{}", ds_core::VERSION)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child("GPUI 0.3.0 · MPL-2.0"),
                ),
        );
        sidebar.into_any_element()
    }

    fn render_topbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let running = self.running.is_some();
        let kind = if running {
            ButtonKind::Danger
        } else {
            ButtonKind::Primary
        };
        div()
            .h(px(72.0))
            .flex_none()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .px_6()
            .bg(rgb(TOPBAR))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.page.title()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(self.page.subtitle()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(pill(
                        if running {
                            "● 代理运行中"
                        } else if self.proxy_starting {
                            "◌ 正在启动代理"
                        } else {
                            "○ 代理未启动"
                        },
                        if running { ACCENT } else { MUTED },
                        if running { ACCENT_SOFT } else { PANEL },
                    ))
                    .child(
                        button(
                            if running {
                                "停止代理"
                            } else if self.proxy_starting {
                                "正在启动…"
                            } else {
                                "启动代理"
                            },
                            kind,
                        )
                        .id("topbar-toggle-proxy")
                        .hover(move |style| style.bg(rgb(hover_bg(kind))))
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_proxy(cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_notice(&self) -> Option<AnyElement> {
        self.notice.as_ref().map(|notice| {
            let (foreground, background) = match notice.kind {
                NoticeKind::Ok => (ACCENT, ACCENT_SOFT),
                NoticeKind::Info => (BLUE, BLUE_SOFT),
                NoticeKind::Warning => (WARN, WARN_SOFT),
                NoticeKind::Error => (DANGER, DANGER_SOFT),
            };
            div()
                .w_full()
                .p_3()
                .rounded_lg()
                .bg(rgb(background))
                .text_color(rgb(foreground))
                .text_sm()
                .child(notice.text.clone())
                .into_any_element()
        })
    }

    fn render_overview(&self, cx: &mut Context<Self>) -> AnyElement {
        let running = self.running.is_some();
        let listen_addr = self
            .running
            .as_ref()
            .map(|proxy| proxy.local_addr().to_string())
            .unwrap_or_else(|| self.config.server.client_address());
        let enabled_rules = self.config.enabled_rule_count();
        let total_rules = self.config.rules.len();
        let switch_kind = if running {
            ButtonKind::Danger
        } else {
            ButtonKind::Primary
        };
        let next_page = if running { Page::Traffic } else { Page::Rules };
        let next_label = if running {
            "查看流量"
        } else {
            "查看规则"
        };

        let mut root = div().flex().flex_col().gap_5().w_full();
        root = root.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap_6()
                .p_6()
                .rounded_xl()
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(BORDER))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(pill("RUST + GPUI", ACCENT, ACCENT_SOFT))
                                .child(pill("LOCAL MITM PROXY", BLUE, BLUE_SOFT)),
                        )
                        .child(
                            div()
                                .text_3xl()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(TEXT))
                                .child("开发者边车 · 原生版"),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(MUTED))
                                .child("为开发者打辅助的本地边车：规则拦截、镜像重定向、HTTPS 解密与流量观测，全部运行在一个 Rust 进程中。"),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .mt_2()
                                .child(
                                    button(
                                        if running {
                                            "停止代理"
                                        } else if self.proxy_starting {
                                            "正在启动…"
                                        } else {
                                            "启动代理"
                                        },
                                        switch_kind,
                                    )
                                    .id("overview-toggle-proxy")
                                    .hover(move |style| style.bg(rgb(hover_bg(switch_kind))))
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_proxy(cx))),
                                )
                                .child(
                                    button(next_label, ButtonKind::Secondary)
                                        .id("overview-next-page")
                                        .hover(|style| style.bg(rgb(PANEL_HOVER)))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.page = next_page;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .w(px(160.0))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .size(px(88.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(rgb(if running { ACCENT_SOFT } else { PANEL_ALT }))
                                .border_1()
                                .border_color(rgb(if running { ACCENT } else { BORDER }))
                                .text_2xl()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(if running { ACCENT } else { MUTED }))
                                .child(if running { "ON" } else { "OFF" }),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child(if running { "边车正在工作" } else { "等待启动" }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(listen_addr.clone()),
                        ),
                ),
        );
        if let Some(notice) = self.render_notice() {
            root = root.child(notice);
        }

        let total = self.snapshot.total;
        root = root.child(
            div()
                .w_full()
                .flex()
                .gap_4()
                .child(metric_card(
                    "监听地址",
                    listen_addr,
                    if running {
                        "已绑定，等待本地连接"
                    } else {
                        "启动后监听此地址"
                    },
                    ACCENT,
                ))
                .child(metric_card(
                    "已启用规则",
                    format!("{enabled_rules} / {total_rules}"),
                    "开关即时生效并写回配置",
                    BLUE,
                ))
                .child(metric_card(
                    "已处理请求",
                    total.to_string(),
                    format!(
                        "重定向 {} · 模拟 {} · 失败 {}",
                        self.snapshot.redirected, self.snapshot.mocked, self.snapshot.failed
                    ),
                    PURPLE,
                ))
                .child(metric_card(
                    "本次运行",
                    if running {
                        format_uptime(self.snapshot.uptime_secs)
                    } else {
                        "—".to_string()
                    },
                    format!("累计转发 {} 字节", format_bytes(self.snapshot.bytes)),
                    WARN,
                )),
        );

        let recent = self
            .snapshot
            .recent
            .iter()
            .rev()
            .take(5)
            .cloned()
            .collect::<Vec<_>>();
        let mut recent_panel = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .flex_1()
            .min_w_0()
            .rounded_xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("最近流量"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("仅展示最近 5 条"),
                    ),
            );
        if recent.is_empty() {
            recent_panel = recent_panel.child(
                div()
                    .py_8()
                    .flex()
                    .justify_center()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child(
                        "暂无请求。启动代理并把应用或系统代理指向本机端口后，流量会出现在这里。",
                    ),
            );
        } else {
            for record in recent {
                recent_panel = recent_panel.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .py_2()
                        .border_b_1()
                        .border_color(rgb(BORDER))
                        .child(
                            div()
                                .w(px(48.0))
                                .flex_none()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(BLUE))
                                .child(record.method),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_sm()
                                .child(format!("{}{}", record.host, record.path)),
                        )
                        .child(pill(
                            record.outcome.label(),
                            outcome_color(record.outcome),
                            outcome_bg(record.outcome),
                        )),
                );
            }
        }

        let capabilities = div()
            .flex()
            .flex_col()
            .gap_4()
            .p_5()
            .flex_1()
            .min_w_0()
            .rounded_xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("已实现的核心能力"),
            )
            .child(feature_row(
                "R",
                ACCENT,
                ACCENT_SOFT,
                "规则引擎",
                "精确 / 通配 / 正则主机匹配，路径正则与首个启用规则生效。",
            ))
            .child(feature_row(
                "T",
                BLUE,
                BLUE_SOFT,
                "HTTPS MITM",
                "只为命中规则的主机签发叶证书并解密，其余 CONNECT 保持不透明隧道。",
            ))
            .child(feature_row(
                "M",
                PURPLE,
                PURPLE_SOFT,
                "镜像与改写",
                "302 镜像前缀、上游主机改写、阻断与本地 Mock，均可独立开关。",
            ))
            .child(feature_row(
                "L",
                WARN,
                WARN_SOFT,
                "可观测性",
                "实时计数、最近流量列表，以及不含查询串与请求头的 JSONL 日志。",
            ));

        root = root.child(
            div()
                .w_full()
                .flex()
                .items_start()
                .gap_4()
                .child(recent_panel)
                .child(capabilities),
        );
        root.into_any_element()
    }

    fn render_rules(&self, cx: &mut Context<Self>) -> AnyElement {
        let rules = self.config.rules.clone();
        let enabled = self.config.enabled_rule_count();
        let mut root = div().flex().flex_col().gap_4().w_full().child(page_header(
            "代理规则",
            format!(
                "共 {} 条，已启用 {} 条。从上到下匹配，首个同时命中 host 与 path 的启用规则生效；切换开关会即时热更新并写回配置。",
                rules.len(),
                enabled
            ),
        ));
        if let Some(notice) = self.render_notice() {
            root = root.child(notice);
        }
        let templates = rule_templates();
        let mut template_panel = div()
            .w_full()
            .rounded_xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT))
                            .child("规则模板库"),
                    )
                    .child(pill(
                        format!("{} 个本地静态模板", templates.len()),
                        BLUE,
                        BLUE_SOFT,
                    )),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("模板仅包含本地静态 host、path 与动作定义，不联网、不执行脚本；添加后默认停用，不会自动改变正在运行的规则。启用前请阅读说明并确认第三方镜像风险。"),
            );
        for template in templates {
            let present = template.existing_rule(&rules).map(|rule| rule.id.clone());
            let action_label = template.rule.action_label();
            let (action_fg, action_bg) = action_colors(&template.rule.action);
            let key = template.key;
            let mut row = div()
                .w_full()
                .flex()
                .items_start()
                .gap_3()
                .p_3()
                .rounded_lg()
                .bg(rgb(PANEL_ALT))
                .border_1()
                .border_color(rgb(BORDER))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT))
                                        .child(template.rule.name.clone()),
                                )
                                .child(pill(action_label, action_fg, action_bg)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(template.summary.to_string()),
                        )
                        .child(code_chip(format!(
                            "host  {} · path  {}",
                            template.rule.host, template.rule.path
                        )))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(format!("动作：{}", template.rule.action.detail())),
                        ),
                );
            if let Some(existing_id) = present {
                row = row.child(pill(format!("已存在 · {existing_id}"), MUTED, PANEL).flex_none());
            } else {
                row = row.child(
                    button("添加模板", ButtonKind::Secondary)
                        .flex_none()
                        .id(SharedString::from(format!("rule-template-add-{key}")))
                        .hover(|style| style.bg(rgb(PANEL_HOVER)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.add_rule_template(key, cx);
                        })),
                );
            }
            template_panel = template_panel.child(row);
        }
        root = root.child(template_panel);

        // Local JSON5 rule import: read-only preview, explicit apply.
        let mut import_panel = div()
            .w_full()
            .rounded_xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT))
                            .child("导入本地 JSON5 规则"),
                    )
                    .child(pill("仅本地 · 不联网", BLUE, BLUE_SOFT)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("从本地文件或剪贴板读取上游 JSON5 的 server.intercepts，静态转换为停用规则。脚本、SNI 改写、关闭证书校验、动态占位符及未知字段一律拒绝，不会执行脚本或联网。确认前不会写入配置。"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        button("从本地文件读取", ButtonKind::Secondary)
                            .id("rule-import-file")
                            .hover(|style| style.bg(rgb(PANEL_HOVER)))
                            .on_click(cx.listener(|this, _, _, cx| this.import_from_file(cx))),
                    )
                    .child(
                        button("从剪贴板读取", ButtonKind::Secondary)
                            .id("rule-import-clipboard")
                            .hover(|style| style.bg(rgb(PANEL_HOVER)))
                            .on_click(cx.listener(|this, _, _, cx| this.import_from_clipboard(cx))),
                    ),
            );
        if let Some(error) = &self.import_error {
            import_panel = import_panel.child(
                div()
                    .text_xs()
                    .text_color(rgb(DANGER))
                    .child(format!("导入失败：{error}")),
            );
        }
        if let Some(outcome) = &self.import_report {
            import_panel =
                import_panel.child(div().text_xs().text_color(rgb(MUTED)).child(format!(
                    "预览：可添加 {} 条停用规则，拒绝 {} 条。",
                    outcome.accepted_count(),
                    outcome.rejected_count()
                )));
            for finding in &outcome.findings {
                let (tone_fg, tone_bg) = match finding.kind {
                    ImportFindingKind::Accepted => (ACCENT, ACCENT_SOFT),
                    ImportFindingKind::Rejected => (DANGER, DANGER_SOFT),
                    ImportFindingKind::Skipped => (MUTED, PANEL_ALT),
                };
                let label = finding.kind.label();
                let detail = if finding.path.is_empty() {
                    finding.subject.clone()
                } else {
                    format!("{} · {}", finding.subject, finding.path)
                };
                import_panel = import_panel.child(
                    div()
                        .w_full()
                        .flex()
                        .items_start()
                        .gap_2()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(PANEL_ALT))
                        .child(pill(label, tone_fg, tone_bg).flex_none())
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .flex_1()
                                .min_w_0()
                                .child(div().text_xs().text_color(rgb(TEXT_SOFT)).child(detail))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(MUTED))
                                        .child(finding.reason.clone()),
                                ),
                        ),
                );
            }
            import_panel = import_panel.child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        button("应用导入", ButtonKind::Primary)
                            .id("rule-import-apply")
                            .hover(|style| style.bg(rgb(ACCENT_HOVER)))
                            .on_click(cx.listener(|this, _, _, cx| this.apply_import(cx))),
                    )
                    .child(
                        button("清除预览", ButtonKind::Secondary)
                            .id("rule-import-clear")
                            .hover(|style| style.bg(rgb(PANEL_HOVER)))
                            .on_click(cx.listener(|this, _, _, cx| this.clear_import(cx))),
                    ),
            );
        }
        root = root.child(import_panel);

        // Local strict-JSON rule bundle: export to clipboard and read-only diff
        // preview. This increment never applies a package or performs I/O.
        let mut bundle_panel = div()
            .w_full()
            .rounded_xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT))
                            .child("本地规则包（预览后显式确认）"),
                    )
                    .child(pill("需确认 · 失败回滚", BLUE, BLUE_SOFT)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("将当前全部规则导出为严格 JSON 规则包并写入剪贴板；包内保留完整静态配置，可能包含自定义敏感请求头、私有镜像或带令牌 URL，请仅在可信环境使用。从剪贴板读取规则包时先做格式/编译校验与差异预览：列出完全相同、同 ID 不同、新 ID、包中不存在的当前 ID，以及新 ID 中与已有规则 host/path/动作 相同的条目。最多 1024 条、16 MiB（与配置加载上限匹配），未知字段/版本、重复或空 ID、非法正则/动作均拒绝。预览不会修改规则；只有用户显式选择“合并”或“替换”并再次确认后才应用：新增规则一律停用，替换会移除包中不存在的规则；应用前自动备份 config.json5.bak，编译/热更新/保存失败回滚。不访问网络。"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        button("复制当前规则包", ButtonKind::Secondary)
                            .id("rule-bundle-copy")
                            .hover(|style| style.bg(rgb(PANEL_HOVER)))
                            .on_click(cx.listener(|this, _, _, cx| this.copy_rule_bundle(cx))),
                    )
                    .child(
                        button("校验剪贴板规则包", ButtonKind::Secondary)
                            .id("rule-bundle-inspect")
                            .hover(|style| style.bg(rgb(PANEL_HOVER)))
                            .on_click(cx.listener(|this, _, _, cx| this.inspect_rule_bundle(cx))),
                    ),
            );
        if let Some(error) = &self.bundle_error {
            bundle_panel = bundle_panel.child(
                div()
                    .w_full()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(DANGER_SOFT))
                    .text_xs()
                    .text_color(rgb(DANGER))
                    .child(format!("规则包校验失败：{error}")),
            );
        }
        if let Some(report) = &self.bundle_report {
            let ids = |values: &[String]| {
                if values.is_empty() {
                    "无".to_string()
                } else {
                    values.join("、")
                }
            };
            bundle_panel = bundle_panel.child(
                div()
                    .w_full()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(PANEL_ALT))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_xs()
                    .text_color(rgb(TEXT_SOFT))
                    .child(format!(
                        "规则包共 {} 条；完全相同的规则 ID：{}",
                        report.rule_count,
                        ids(&report.identical_ids)
                    ))
                    .child(format!(
                        "同 ID 但字段不同的规则 ID：{}",
                        ids(&report.changed_ids)
                    ))
                    .child(format!("当前不存在的规则 ID：{}", ids(&report.added_ids)))
                    .child(format!(
                        "新 ID 中与已有规则 host/path/动作相同：{}",
                        ids(&report.same_semantics_ids)
                    ))
                    .child(format!(
                        "包中不存在的当前规则 ID（仅替换模式移除）：{}",
                        ids(&report.removed_ids)
                    ))
                    .child("提示：当前只是只读差异预览，尚未修改当前规则。"),
            );
            if self.bundle_candidate.is_some() {
                bundle_panel = bundle_panel.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            button("按合并方式应用…", ButtonKind::Secondary)
                                .id("rule-bundle-merge")
                                .hover(|style| style.bg(rgb(PANEL_HOVER)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.request_bundle_apply(RuleBundleMode::Merge, cx);
                                })),
                        )
                        .child(
                            button("按替换方式应用…", ButtonKind::Secondary)
                                .id("rule-bundle-replace")
                                .hover(|style| style.bg(rgb(PANEL_HOVER)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.request_bundle_apply(RuleBundleMode::Replace, cx);
                                })),
                        ),
                );
            }
        }
        if let Some(mode) = self.pending_bundle_apply {
            bundle_panel = bundle_panel.child(
                div()
                    .w_full()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(WARN_SOFT))
                    .border_1()
                    .border_color(rgb(0x5b4625))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .text_xs()
                    .text_color(rgb(WARN))
                    .child(format!(
                        "待确认：将按“{}”方式应用规则包。新增规则 ID 强制停用；替换模式移除包中不存在的当前规则。点击“确认应用”前不会修改配置。",
                        mode.label()
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                button("确认应用规则包", ButtonKind::Primary)
                                    .id("rule-bundle-confirm")
                                    .hover(|style| style.bg(rgb(ACCENT_HOVER)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.confirm_bundle_apply(cx);
                                    })),
                            )
                            .child(
                                button("取消", ButtonKind::Secondary)
                                    .id("rule-bundle-cancel")
                                    .hover(|style| style.bg(rgb(PANEL_HOVER)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_bundle_apply(cx);
                                    })),
                            ),
                    ),
            );
        }
        root = root.child(bundle_panel);

        // Static PAC preview: copy-only, no AutoConfigURL/registry/file writes.
        let imported_patterns = self
            .pac_import
            .as_ref()
            .map(|import| import.host_patterns.as_slice())
            .unwrap_or(&[]);
        match generate_pac_preview_with_extra_patterns(
            &rules,
            imported_patterns,
            &self.config.server.client_address(),
        ) {
            Ok(preview) => {
                let mut panel = div()
                    .w_full()
                    .rounded_xl()
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT))
                                    .child("PAC 预览（只读）"),
                            )
                            .child(pill("仅复制 · 不写入系统设置", BLUE, BLUE_SOFT)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("从当前启用的规则和本地导入域名生成静态 JavaScript 文本。PAC 只在 host 粒度判断：命中的 host 返回 PROXY，未命中返回 DIRECT；path 粒度不参与 PAC，可能比代理规则多路由但不会漏掉启用规则的 host。所有启用动作（含 pass）都按走代理处理，不为命中项提供 DIRECT 回退。若存在无法保守转换的 host 正则，则整个 PAC 回退为所有 URL 走 PROXY。"),
                    );
                let mut import_buttons = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        button("从本地文件导入…", ButtonKind::Secondary)
                            .id("pac-import-file")
                            .hover(|style| style.bg(rgb(PANEL_HOVER)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.import_pac_domains_from_file(cx);
                            })),
                    )
                    .child(
                        button("从剪贴板导入", ButtonKind::Secondary)
                            .id("pac-import-clipboard")
                            .hover(|style| style.bg(rgb(PANEL_HOVER)))
                            .on_click(cx.listener(|this, _, _, cx| this.import_pac_domains(cx))),
                    );
                if self.pac_import.is_some() {
                    import_buttons = import_buttons.child(
                        button("清除导入", ButtonKind::Secondary)
                            .id("pac-import-clear")
                            .hover(|style| style.bg(rgb(PANEL_HOVER)))
                            .on_click(cx.listener(|this, _, _, cx| this.clear_pac_domains(cx))),
                    );
                }
                let mut import_panel = div()
                    .w_full()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(PANEL_ALT))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("本地域名源导入（仅内存）：从用户显式选择的本地 UTF-8 文件（≤ 1 MiB）或剪贴板读取 GFWList（base64/明文）或 ABP 风格的简单域名行，只抽取 `||域名^`（域名及子域）与裸域名（精确主机）；例外 @@、路径、通配符、正则、选项和其他语法会跳过。不会自动读取、下载更新、修改规则、保存导入或写入系统设置。"),
                    )
                    .child(import_buttons);
                if let Some(import) = &self.pac_import {
                    import_panel = import_panel.child(
                        div()
                            .text_xs()
                            .text_color(rgb(TEXT_SOFT))
                            .child(format!("当前导入：{}", pac_import_summary(import))),
                    );
                }
                if let Some(error) = &self.pac_import_error {
                    import_panel = import_panel.child(
                        div()
                            .text_xs()
                            .text_color(rgb(WARN))
                            .child(format!("最近一次导入失败（当前导入保持不变）：{error}")),
                    );
                }
                panel = panel.child(import_panel);
                if preview.fallback_all_proxy {
                    panel = panel.child(
                        div()
                            .w_full()
                            .p_3()
                            .rounded_lg()
                            .bg(rgb(WARN_SOFT))
                            .text_xs()
                            .text_color(rgb(WARN))
                            .child(format!(
                                "全代理回退：启用的 host 正则规则无法按 host 安全转换（规则：{}）。",
                                preview.unsupported_rule_ids.join(", ")
                            )),
                    );
                } else if preview.host_patterns.is_empty() {
                    panel =
                        panel.child(div().text_xs().text_color(rgb(MUTED)).child(
                            "当前没有启用规则或导入域名，因此 PAC 对所有 URL 返回 DIRECT。",
                        ));
                } else {
                    let shown = preview
                        .host_patterns
                        .iter()
                        .take(12)
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join("、");
                    let truncated = if preview.host_patterns.len() > 12 {
                        "；仅显示前 12 个"
                    } else {
                        ""
                    };
                    panel = panel.child(div().text_xs().text_color(rgb(MUTED)).child(format!(
                        "已归并为 {} 个去重 host 模式：{}{}",
                        preview.host_patterns.len(),
                        shown,
                        truncated
                    )));
                }
                panel = panel
                    .child(
                        div()
                            .id("pac-preview-script")
                            .w_full()
                            .p_3()
                            .rounded_lg()
                            .bg(rgb(PANEL_ALT))
                            .border_1()
                            .border_color(rgb(BORDER))
                            .font_family("Consolas")
                            .text_xs()
                            .text_color(rgb(TEXT_SOFT))
                            .child(preview.script.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                button("复制 PAC 文本", ButtonKind::Secondary)
                                    .id("pac-copy-script")
                                    .hover(|style| style.bg(rgb(PANEL_HOVER)))
                                    .on_click(cx.listener(|this, _, _, cx| this.copy_pac_preview(cx))),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child("只写剪贴板；不写入 Windows AutoConfigURL、注册表或文件，也不执行脚本。"),
                            ),
                    );
                root = root.child(panel);
            }
            Err(error) => {
                root = root.child(
                    div()
                        .w_full()
                        .p_3()
                        .rounded_xl()
                        .bg(rgb(WARN_SOFT))
                        .text_xs()
                        .text_color(rgb(WARN))
                        .child(format!("无法生成 PAC 预览：{error:#}")),
                );
            }
        }

        if let Ok(set) = RuleSet::compile(&rules) {
            let report = set.audit_report();
            let findings = &report.findings;
            if !findings.is_empty() || !report.is_complete() {
                let security_count = findings
                    .iter()
                    .filter(|finding| finding.kind.is_security())
                    .count();
                let tone = if security_count > 0 {
                    (DANGER, DANGER_SOFT)
                } else {
                    (WARN, WARN_SOFT)
                };
                let mut panel = div()
                    .w_full()
                    .rounded_xl()
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(tone.0))
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT))
                                    .child("规则审计"),
                            )
                            .child(pill(
                                format!(
                                    "{} 条提示{}",
                                    findings.len(),
                                    if !report.is_complete() {
                                        " · 结果不完整".to_string()
                                    } else if security_count > 0 {
                                        format!(" · {security_count} 条安全风险")
                                    } else {
                                        String::new()
                                    }
                                ),
                                tone.0,
                                tone.1,
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("只读检查，不会修改规则、启用状态或代理行为。提示仅帮助发现常见配置风险，不代表穷尽审计。"),
                    );
                if !report.is_complete() {
                    panel = panel.child(
                        div()
                            .text_xs()
                            .text_color(rgb(WARN))
                            .child(format!(
                                "审计预算已耗尽：启用 {} 条，已进入成对分析 {} 条，已比较 {} 对（上限 {} 条规则 / {} 对）。剩余组合未检查，不能把“无提示”视为无风险。",
                                report.enabled_rules,
                                report.rules_considered,
                                report.pairs_examined,
                                ds_core::rule_audit::MAX_AUDIT_RULES,
                                ds_core::rule_audit::MAX_AUDIT_PAIRS,
                            )),
                    );
                }
                for finding in findings {
                    let (finding_fg, finding_bg) = match finding.kind {
                        RuleAuditKind::Shadowed
                        | RuleAuditKind::PartialOverlap
                        | RuleAuditKind::NeedsManualReview => (MUTED, PANEL_ALT),
                        RuleAuditKind::CatchAllInterception
                        | RuleAuditKind::InsecureUpstream
                        | RuleAuditKind::SensitiveRequestHeader
                        | RuleAuditKind::RedirectCredentials => (DANGER, DANGER_SOFT),
                    };
                    let actionable = finding.kind == RuleAuditKind::Shadowed;
                    let copied = finding.clone();
                    let repair_finding = finding.clone();
                    let mut row = div()
                        .w_full()
                        .flex()
                        .items_start()
                        .gap_2()
                        .child(div().flex_none().child(pill(
                            finding.kind.label(),
                            finding_fg,
                            finding_bg,
                        )))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .text_color(rgb(TEXT_SOFT))
                                .child(format!("规则 `{}`：{}", finding.rule_id, finding.message)),
                        )
                        .child(
                            button("复制建议", ButtonKind::Secondary)
                                .id(SharedString::from(format!(
                                    "audit-copy-{}",
                                    finding.rule_id
                                )))
                                .hover(|style| style.bg(rgb(PANEL_HOVER)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.copy_audit_suggestion(&copied, cx);
                                })),
                        );
                    if actionable {
                        row = row.child(
                            button("修复", ButtonKind::Secondary)
                                .id(SharedString::from(format!("audit-fix-{}", finding.rule_id)))
                                .hover(|style| style.bg(rgb(PANEL_HOVER)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.request_repair(&repair_finding, cx);
                                })),
                        );
                    }
                    panel = panel.child(row);
                }
                // Explicit confirmation preview: nothing has been written yet.
                if let Some(plan) = &self.pending_repair {
                    panel = panel
                        .child(
                            div()
                                .w_full()
                                .rounded_md()
                                .bg(rgb(WARN_SOFT))
                                .p_3()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(TEXT))
                                        .child(format!(
                                            "待确认修复：{}「{}」",
                                            plan.kind.label(),
                                            plan.rule_name
                                        )),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(MUTED))
                                        .child("确认后将停用该规则并保存配置；可在规则列表中随时重新启用。确认前配置未修改。"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .flex_wrap()
                                        .gap_2()
                                        .child(
                                            button("确认修复", ButtonKind::Primary)
                                                .id("audit-repair-confirm")
                                                .hover(|style| style.bg(rgb(ACCENT_HOVER)))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.confirm_repair(cx);
                                                })),
                                        )
                                        .child(
                                            button("取消", ButtonKind::Secondary)
                                                .id("audit-repair-cancel")
                                                .hover(|style| style.bg(rgb(PANEL_HOVER)))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.cancel_repair(cx);
                                                })),
                                        ),
                                ),
                        );
                }
                root = root.child(panel);
            }
        }
        for rule in rules {
            root = root.child(self.render_rule_card(rule, cx));
        }
        root.into_any_element()
    }

    fn render_rule_card(&self, rule: Rule, cx: &mut Context<Self>) -> AnyElement {
        let (action_fg, action_bg) = action_colors(&rule.action);
        let enabled = rule.enabled;
        let click_id = rule.id.clone();
        div()
            .w_full()
            .flex()
            .items_start()
            .gap_4()
            .p_4()
            .rounded_xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(if enabled { BORDER } else { 0x172231 }))
            .child(
                toggle(enabled)
                    .id(SharedString::from(format!("rule-toggle-{}", rule.id)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_rule(&click_id, cx))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(if enabled { TEXT } else { MUTED }))
                                    .child(rule.name.clone()),
                            )
                            .child(pill(rule.action_label(), action_fg, action_bg))
                            .child(pill(
                                if enabled { "已启用" } else { "已停用" },
                                if enabled { ACCENT } else { MUTED },
                                if enabled { ACCENT_SOFT } else { PANEL_ALT },
                            )),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(MUTED))
                            .child(rule.description.clone()),
                    )
                    .child(code_chip(format!("host  {}", rule.host)))
                    .child(code_chip(format!("path  {}", rule.path)))
                    .child(div().text_xs().text_color(rgb(MUTED)).child(format!(
                        "动作：{} · id: {}",
                        rule.action.detail(),
                        rule.id
                    ))),
            )
            .into_any_element()
    }

    fn render_traffic(&self, cx: &mut Context<Self>) -> AnyElement {
        let records = self
            .snapshot
            .recent
            .iter()
            .rev()
            .take(80)
            .cloned()
            .collect::<Vec<_>>();
        let logs_dir = self.store.logs_dir();
        let mut root = div()
            .flex()
            .flex_col()
            .gap_4()
            .w_full()
            .child(
                div()
                    .flex()
                    .items_end()
                    .justify_between()
                    .gap_4()
            .child(page_header(
                "流量日志",
                "最近请求来自内存环形缓冲区（最多 300 条，本页展示最近 80 条）；完整记录写入 logs/traffic.jsonl，超过阈值自动轮转并只保留配置份数，不包含查询串、请求头与请求体。".into(),
            ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_none()
                            .child(
                                button("清空列表", ButtonKind::Secondary)
                                    .id("traffic-clear")
                                    .hover(|style| style.bg(rgb(PANEL_HOVER)))
                                    .on_click(cx.listener(|this, _, _, cx| this.clear_traffic(cx))),
                            )
                            .child(
                                button("打开日志目录", ButtonKind::Secondary)
                                    .id("traffic-open-logs")
                                    .hover(|style| style.bg(rgb(PANEL_HOVER)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_path(logs_dir.clone(), "日志目录", cx);
                                    })),
                            ),
                    ),
            );
        if let Some(notice) = self.render_notice() {
            root = root.child(notice);
        }
        if let Some(error) = &self.snapshot.last_log_error {
            root = root.child(
                div()
                    .w_full()
                    .p_4()
                    .rounded_xl()
                    .bg(rgb(WARN_SOFT))
                    .border_1()
                    .border_color(rgb(0x5b4625))
                    .text_xs()
                    .text_color(rgb(WARN))
                    .child(format!(
                        "流量日志写入异常（累计 {} 次失败）：{error}。代理仍继续运行，但文件持久化可能不完整；请检查日志目录权限、可用空间及轮转文件。",
                        self.snapshot.log_write_failures
                    )),
            );
        }
        root = root.child(
            div()
                .w_full()
                .flex()
                .gap_4()
                .child(metric_card(
                    "请求总数",
                    self.snapshot.total.to_string(),
                    format!("本次会话累计 {}", format_bytes(self.snapshot.bytes)),
                    ACCENT,
                ))
                .child(metric_card(
                    "转发成功",
                    self.snapshot.forwarded.to_string(),
                    "含直连转发、镜像改写与 CONNECT 隧道",
                    BLUE,
                ))
                .child(metric_card(
                    "本地处理",
                    (self.snapshot.redirected + self.snapshot.blocked + self.snapshot.mocked)
                        .to_string(),
                    format!(
                        "重定向 {} · 阻断 {} · 模拟 {}",
                        self.snapshot.redirected, self.snapshot.blocked, self.snapshot.mocked
                    ),
                    PURPLE,
                ))
                .child(metric_card(
                    "失败",
                    self.snapshot.failed.to_string(),
                    "连接、TLS 或上游错误",
                    DANGER,
                )),
        );

        let mut table = div()
            .w_full()
            .flex()
            .flex_col()
            .rounded_xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .bg(rgb(PANEL_ALT))
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(div().w(px(64.0)).flex_none().child("时间"))
                    .child(div().w(px(54.0)).flex_none().child("方法"))
                    .child(div().flex_1().min_w_0().child("主机 / 路径"))
                    .child(div().w(px(92.0)).flex_none().child("动作"))
                    .child(div().w(px(46.0)).flex_none().child("状态"))
                    .child(div().w(px(72.0)).flex_none().child("耗时"))
                    .child(div().w(px(72.0)).flex_none().child("流量")),
            );
        if records.is_empty() {
            table = table.child(
                div()
                    .py_10()
                    .flex()
                    .justify_center()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child("暂无请求记录。启动代理后，命中规则的请求会显示在这里。"),
            );
        } else {
            for record in records {
                let (fg, bg) = outcome_colors(record.outcome);
                table = table.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_4()
                        .py_3()
                        .border_b_1()
                        .border_color(rgb(BORDER))
                        .child(
                            div()
                                .w(px(64.0))
                                .flex_none()
                                .text_xs()
                                .font_family("Consolas")
                                .text_color(rgb(MUTED))
                                .child(record.at.clone()),
                        )
                        .child(
                            div()
                                .w(px(54.0))
                                .flex_none()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(BLUE))
                                .child(record.method.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(TEXT))
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .child(record.host.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(MUTED))
                                        .font_family("Consolas")
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .child(record.path.clone()),
                                ),
                        )
                        .child(
                            div()
                                .w(px(92.0))
                                .flex_none()
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_xs()
                                .text_color(rgb(fg))
                                .child(record.action.clone()),
                        )
                        .child(
                            div()
                                .w(px(46.0))
                                .flex_none()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(
                                    record
                                        .status
                                        .map(|status| status.to_string())
                                        .unwrap_or_else(|| "—".to_string()),
                                ),
                        )
                        .child(
                            div()
                                .w(px(72.0))
                                .flex_none()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(format!("{} ms", record.latency_ms)),
                        )
                        .child(
                            div()
                                .w(px(72.0))
                                .flex_none()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(format_bytes(record.bytes)),
                        )
                        .child(pill(record.outcome.label(), fg, bg)),
                );
            }
        }
        root = root.child(table);
        root.into_any_element()
    }

    fn render_certificate(&self, cx: &mut Context<Self>) -> AnyElement {
        let ca_dir = self.store.ca_dir();
        let cert_path = ca_dir.join("root-ca.crt");
        let key_path = ca_dir.join("root-ca.key");
        let patterns = RuleSet::compile(&self.config.rules)
            .map(|set| set.intercepted_host_patterns())
            .unwrap_or_default();
        let mut root = div().flex().flex_col().gap_4().w_full().child(page_header(
            "证书中心",
            "根证书只在本机生成和保存。代理仅对命中启用规则的 HTTPS 主机做 TLS 终止，其余连接保持透明隧道。".into(),
        ));
        if let Some(notice) = self.render_notice() {
            root = root.child(notice);
        }
        let mut status_card = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_6()
            .p_5()
            .rounded_xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("本地根证书"),
                            )
                            .child(pill(
                                if self.ca_loading {
                                    "准备中"
                                } else if self.ca_fingerprint.is_some() {
                                    "已生成"
                                } else {
                                    "不可用"
                                },
                                if self.ca_loading {
                                    MUTED
                                } else if self.ca_fingerprint.is_some() {
                                    ACCENT
                                } else {
                                    DANGER
                                },
                                if self.ca_loading {
                                    PANEL_ALT
                                } else if self.ca_fingerprint.is_some() {
                                    ACCENT_SOFT
                                } else {
                                    DANGER_SOFT
                                },
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("ECDSA P-256 · 有效期 10 年 · 仅供本机 dev-sidecar-gpui 使用"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("PEM SHA-256 前缀（人工核对用）"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_family("Consolas")
                            .text_color(rgb(TEXT_SOFT))
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(if self.ca_loading {
                                "正在后台准备根证书…".to_string()
                            } else {
                                self.ca_fingerprint
                                    .clone()
                                    .unwrap_or_else(|| "生成失败，请查看下方错误".to_string())
                            }),
                    )
                    .child(code_chip(format!("cert  {}", cert_path.display())))
                    .child(code_chip(format!("key   {}", key_path.display()))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .flex_none()
                    .child(
                        button("安装到当前用户", ButtonKind::Primary)
                            .id("cert-install")
                            .hover(|style| style.bg(rgb(ACCENT_HOVER)))
                            .on_click(cx.listener(|this, _, _, cx| this.install_ca(cx))),
                    )
                    .child(
                        button("准备移除当前根证书信任…", ButtonKind::Secondary)
                            .id("cert-remove-prepare")
                            .hover(|style| style.bg(rgb(PANEL_HOVER)))
                            .on_click(cx.listener(|this, _, _, cx| this.prepare_remove_ca(cx))),
                    )
                    .child(
                        button("重新生成根证书", ButtonKind::Secondary)
                            .id("cert-regenerate")
                            .hover(|style| style.bg(rgb(PANEL_HOVER)))
                            .on_click(cx.listener(|this, _, _, cx| this.regenerate_ca(cx))),
                    )
                    .child(
                        button("打开证书目录", ButtonKind::Secondary)
                            .id("cert-open-dir")
                            .hover(|style| style.bg(rgb(PANEL_HOVER)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_path(ca_dir.clone(), "证书目录", cx);
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(WARN))
                            .child("重新生成不会移除系统信任存储中的旧根证书；请先移除旧证书，再安装并信任新证书。"),
                    ),
            );
        if let Some(sha1) = self.pending_cert_removal.clone() {
            let mut confirm = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .p_3()
                .rounded_lg()
                .bg(rgb(DANGER_SOFT))
                .border_1()
                .border_color(rgb(DANGER))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(DANGER))
                        .child(format!(
                            "待确认：从当前用户 Root 存储移除指纹 {sha1}？该操作只影响当前用户信任，不删除本地证书文件。"
                        )),
                )
                .child(
                    button("确认移除当前根证书信任", ButtonKind::Danger)
                        .id("cert-remove-confirm")
                        .hover(|style| style.bg(rgb(0x552831)))
                        .on_click(cx.listener(|this, _, _, cx| this.confirm_remove_ca(cx))),
                )
                .child(
                    button("取消移除", ButtonKind::Secondary)
                        .id("cert-remove-cancel")
                        .hover(|style| style.bg(rgb(PANEL_HOVER)))
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_remove_ca(cx))),
                );
            if self.cert_removal_running {
                confirm = confirm.child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child("后台 certutil 调用正在运行；等待结果后才能继续。"),
                );
            }
            status_card = status_card.child(confirm);
        } else if self.cert_removal_running {
            status_card = status_card.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("正在后台只读检查当前用户 Root 存储列表或等待 certutil 移除结果；尚未确认时会先显示待确认提示。"),
            );
        }
        if self.ca_loading {
            status_card = status_card.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("正在后台准备根证书材料（恢复未完成提交、读取或生成并校验）；完成后显示指纹，期间不执行安装、移除或重新生成。"),
            );
        } else if self.ca_reset_ui.is_action_running() {
            status_card = status_card.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("正在后台重新生成根证书并更新指纹；完成后会提示移除系统信任中的旧根。"),
            );
        }
        if let Some(error) = &self.ca_error {
            status_card = status_card.child(
                div()
                    .text_xs()
                    .text_color(rgb(DANGER))
                    .child(format!("证书错误：{error}")),
            );
        }
        root = root.child(status_card);

        root = root.child(
            div()
                .w_full()
                .flex()
                .gap_4()
                .child(step_card(
                    "1",
                    "生成根证书",
                    "首次启动自动在本机生成，不联网、不上传私钥。",
                    ACCENT,
                    ACCENT_SOFT,
                ))
                .child(step_card(
                    "2",
                    "安装并信任",
                    "Windows 点击上方按钮；浏览器或系统可能要求确认。",
                    BLUE,
                    BLUE_SOFT,
                ))
                .child(step_card(
                    "3",
                    "启动代理",
                    "将系统或应用代理指向本机端口；HTTPS 解密开启时规则才生效。",
                    PURPLE,
                    PURPLE_SOFT,
                )),
        );

        let mut hosts = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .rounded_xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("可能被解密的 HTTPS 主机模式"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("来自当前启用的非 Pass 规则。未列出的 CONNECT 主机只做加密隧道转发，不会签发叶证书。"),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(patterns.iter().map(|pattern| {
                        pill(pattern.clone(), BLUE, BLUE_SOFT).into_any_element()
                    })),
            );
        if patterns.is_empty() {
            hosts = hosts.child(
                div()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child("当前没有启用的拦截规则。"),
            );
        }
        root = root.child(hosts);
        root = root.child(
            div()
                .w_full()
                .p_4()
                .rounded_xl()
                .bg(rgb(WARN_SOFT))
                .border_1()
                .border_color(rgb(0x5b4625))
                .text_xs()
                .text_color(rgb(WARN))
                .child("安全提示：根证书私钥拥有解密本机流量的能力，请勿分享 root-ca.key。重新生成根证书后，旧证书应立即从系统信任存储中移除。停止使用本应用前，请在系统证书管理器中删除 DevSidecar Rust Local Root CA。"),
        );
        root.into_any_element()
    }

    fn render_system(&self, cx: &mut Context<Self>) -> AnyElement {
        let running = self.running.is_some();
        let owned = self.system_proxy_owned.load(Ordering::SeqCst);
        let addr = self.config.server.client_address();
        let backend_help = if system_proxy::is_supported() {
            if cfg!(windows) {
                "Windows 通过 HKCU Internet Settings 写入并通知 WinINet 刷新；默认覆盖 HTTP 与 HTTPS，也可只覆盖 HTTPS；停止代理或退出应用时会尝试恢复应用前的系统代理设置。"
            } else if cfg!(target_os = "macos") {
                "macOS 通过 networksetup 对已启用的网络服务设置 HTTP/HTTPS 代理，默认两者都覆盖，也可只覆盖 HTTPS；停止或退出时尝试恢复应用前各启用服务的代理状态与绕过列表。该后端尚未在 macOS 实机验证，失败时请按提示检查或手动配置。"
            } else if cfg!(target_os = "linux") {
                "Linux 通过 GNOME gsettings 设置当前用户 HTTP/HTTPS 手动代理，默认两者都覆盖，也可只覆盖 HTTPS；停止或退出时尝试恢复应用前的 GNOME 代理设置。需系统提供 GNOME 会话、gsettings 与代理 schema，尚未在 Linux 实机验证；非 GNOME 桌面不会自动设置。"
            } else {
                "当前平台暂不支持自动设置系统代理，请手动将 HTTP 与 HTTPS 代理指向本应用地址。"
            }
        } else {
            "当前平台暂不支持自动设置系统代理，请手动将 HTTP 与 HTTPS 代理指向本应用地址。"
        };
        let (status_label, status_fg, status_bg, server_line, help_line) = if self
            .system_proxy_loading
        {
            (
                "读取中",
                MUTED,
                PANEL_ALT,
                "正在后台读取当前用户系统代理状态…".to_string(),
                "读取完成后会显示真实状态；在此期间启动代理、系统代理操作与退出会等待读取完成。"
                    .to_string(),
            )
        } else {
            match &self.system_status {
                Err(error) => (
                    "状态未知",
                    WARN,
                    WARN_SOFT,
                    format!(
                        "无法读取当前用户系统代理状态：{error}。本应用不会把读取失败显示为“未开启”。"
                    ),
                    "状态未知时不会自动判断归属、覆盖当前代理或清除归属记录；请检查系统代理后端权限/命令后重试，必要时在系统设置中手动确认。".to_string(),
                ),
                Ok(status) if !status.supported => (
                    "平台不支持",
                    MUTED,
                    PANEL_ALT,
                    "当前平台不支持自动读取系统代理状态，请手动检查系统设置。".to_string(),
                    backend_help.to_string(),
                ),
                Ok(status) => (
                    if status.enabled { "已开启" } else { "未开启" },
                    if status.enabled { WARN } else { MUTED },
                    if status.enabled { WARN_SOFT } else { PANEL_ALT },
                    format!(
                        "当前系统代理服务器：{}。本应用目标地址：{addr}。下次应用协议范围：{}。",
                        status.server.as_deref().unwrap_or("未设置"),
                        match self.config.system_proxy.protocols {
                            system_proxy::SystemProxyProtocols::HttpAndHttps => "HTTP + HTTPS",
                            system_proxy::SystemProxyProtocols::HttpsOnly => "仅 HTTPS",
                        }
                    ),
                    backend_help.to_string(),
                ),
            }
        };
        let busy = self.system_proxy_ui.is_action_running();
        let server_line = if busy {
            format!("{server_line}（系统代理操作正在后台执行，完成后会自动刷新状态）")
        } else {
            server_line
        };
        let (ownership_label, ownership_fg, ownership_bg) = if self.system_proxy_loading {
            ("读取中", MUTED, PANEL_ALT)
        } else if owned {
            if self.system_status.is_err() {
                ("归属记录待确认", WARN, WARN_SOFT)
            } else {
                ("由本应用设置", ACCENT, ACCENT_SOFT)
            }
        } else {
            ("非本应用接管", MUTED, PANEL_ALT)
        };
        let mut proxy_buttons = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_none()
            .child(
                button("设为系统代理", ButtonKind::Primary)
                    .id("system-enable")
                    .hover(|style| style.bg(rgb(ACCENT_HOVER)))
                    .on_click(cx.listener(|this, _, _, cx| this.enable_system_proxy(cx))),
            )
            .child(
                button("恢复原配置", ButtonKind::Secondary)
                    .id("system-disable")
                    .hover(|style| style.bg(rgb(PANEL_HOVER)))
                    .on_click(cx.listener(|this, _, _, cx| this.disable_system_proxy(cx))),
            );
        if busy {
            proxy_buttons = proxy_buttons.child(
                button("取消系统代理操作", ButtonKind::Secondary)
                    .id("system-proxy-cancel")
                    .hover(|style| style.bg(rgb(PANEL_HOVER)))
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_system_proxy_action(cx))),
            );
        }
        let mut root = div().flex().flex_col().gap_4().w_full().child(page_header(
            "系统与设置",
            "修改监听端口、HTTPS 解密、上游证书校验和请求体流式选项前，请先停止代理；规则开关不受影响。".into(),
        ));
        if let Some(notice) = self.render_notice() {
            root = root.child(notice);
        }

        root = root.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap_6()
                .p_5()
                .rounded_xl()
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(BORDER))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_base()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("当前用户系统代理"),
                                )
                                .child(pill(status_label, status_fg, status_bg))
                                .child(pill(ownership_label, ownership_fg, ownership_bg)),
                        )
                        .child(div().text_sm().text_color(rgb(MUTED)).child(server_line))
                        .child(div().text_xs().text_color(rgb(MUTED)).child(help_line)),
                )
                .child(proxy_buttons),
        );

        let mut settings = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .rounded_xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("代理服务设置"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .py_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("监听端口"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child("默认 31181，与上游 dev-sidecar 一致；仅可在代理停止时修改。"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(port_button("-100", -100, cx))
                            .child(port_button("-1", -1, cx))
                            .child(
                                div()
                                    .px_3()
                                    .py_2()
                                    .rounded_lg()
                                    .bg(rgb(0x0b131d))
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .font_family("Consolas")
                                    .text_lg()
                                    .text_color(rgb(ACCENT))
                                    .child(self.config.server.port.to_string()),
                            )
                            .child(port_button("+1", 1, cx))
                            .child(port_button("+100", 100, cx)),
                    ),
            )
            .child(setting_toggle_row(
                "HTTPS 解密拦截",
                "开启后，对命中启用规则的 HTTPS 主机做 MITM；需要系统信任本地根证书。关闭时所有 HTTPS 仅隧道转发，重定向/Mock/阻断规则不会作用于 HTTPS。",
                self.config.server.intercept,
                running,
                "toggle-intercept",
                cx.listener(|this, _, _, cx| this.toggle_intercept(cx)),
            ))
            .child(setting_toggle_row(
                "校验上游 TLS 证书",
                "默认开启。关闭后代理会接受任意上游证书，仅用于可信网络中的排障，不建议长期关闭。",
                self.config.server.verify_upstream_tls,
                running,
                "toggle-verify-upstream",
                cx.listener(|this, _, _, cx| this.toggle_verify_upstream(cx)),
            ))
            .child(setting_toggle_row(
                "有界流式转发请求体（实验）",
                "默认关闭。开启后，对将被转发的已知正数 Content-Length 或唯一精确 chunked 请求体按块流式上传，不再整块缓冲；仍受 max_request_body_bytes 与每次读写超时限制，不进入上游池、不自动重试。chunked 保留分块 framing，trailer 校验但不转发。运行中锁定，下次启动生效。",
                self.config.server.stream_request_body,
                running,
                "toggle-stream-request-body",
                cx.listener(|this, _, _, cx| this.toggle_stream_request_body(cx)),
            ))
            .child(setting_toggle_row(
                "启动后自动设置系统代理",
                "开启后，启动代理成功时自动写入当前用户系统代理，停止时恢复；下次启动生效。",
                self.config.system_proxy.auto_enable,
                false,
                "toggle-auto-system-proxy",
                cx.listener(|this, _, _, cx| this.toggle_auto_system_proxy(cx)),
            ))
            .child(setting_toggle_row(
                "系统代理仅覆盖 HTTPS",
                "默认关闭：HTTP 与 HTTPS 都走本应用。开启后只覆盖 HTTPS，HTTP 保持直连；下次设为系统代理或自动设置时生效，已写入的代理需重新应用。",
                self.config.system_proxy.protocols
                    == system_proxy::SystemProxyProtocols::HttpsOnly,
                false,
                "toggle-system-proxy-https-only",
                cx.listener(|this, _, _, cx| this.toggle_system_proxy_https_only(cx)),
            ))
            .child(setting_toggle_row(
                "开机自启",
                "仅写入当前用户 Run 项（无管理员权限）；开启后登录系统时自动启动本应用。",
                self.config.autostart,
                !autostart_supported(),
                "toggle-autostart",
                cx.listener(|this, _, _, cx| this.toggle_autostart(cx)),
            ));
        if running {
            settings = settings.child(
                div()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(WARN_SOFT))
                    .text_xs()
                    .text_color(rgb(WARN))
                    .child("代理正在运行：端口、HTTPS 解密、上游证书校验与请求体流式选项已锁定。请先停止代理再修改这些选项。"),
            );
        }
        root = root.child(settings);
        root =
            root.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_5()
                    .rounded_xl()
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("系统代理绕过列表"),
                    )
                    .child(div().text_xs().text_color(rgb(MUTED)).child(
                        "写入 Windows ProxyOverride；可在配置文件中修改 system_proxy.bypass。",
                    ))
                    .child(div().flex().flex_wrap().gap_2().children(
                        self.config.system_proxy.bypass.iter().map(|entry| {
                            pill(entry.clone(), TEXT_SOFT, PANEL_ALT).into_any_element()
                        }),
                    )),
            );
        let mut backup_panel = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_5()
            .rounded_xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("完整配置备份（本地剪贴板）"),
                    )
                    .child(pill("校验和 · 显式确认", BLUE, BLUE_SOFT)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("导出当前全部配置（规则、server、system_proxy、dns_routing、autostart 等）为带格式/版本/SHA-256 校验的严格 JSON 并复制到剪贴板。备份可能包含规则中的静态敏感头或镜像 URL，不含 CA 私钥、工具链原文快照或系统代理归属记录。恢复前先校验并预览；只有再次确认且代理已停止时才原子保存，覆盖前自动保留 config.json5.bak。恢复只写配置，不修改系统代理、DNS、工具链、CA 或注册表；备份中的 autostart 值会被忽略并保留当前系统状态。"),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        button("复制完整配置备份", ButtonKind::Secondary)
                            .id("config-backup-copy")
                            .hover(|style| style.bg(rgb(PANEL_HOVER)))
                            .on_click(cx.listener(|this, _, _, cx| this.copy_config_backup(cx))),
                    )
                    .child(
                        button("校验剪贴板配置备份", ButtonKind::Secondary)
                            .id("config-backup-inspect")
                            .hover(|style| style.bg(rgb(PANEL_HOVER)))
                            .on_click(cx.listener(|this, _, _, cx| this.inspect_config_backup(cx))),
                    ),
            );
        if let Some(error) = &self.config_backup_error {
            backup_panel = backup_panel.child(
                div()
                    .w_full()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(DANGER_SOFT))
                    .text_xs()
                    .text_color(rgb(DANGER))
                    .child(format!("配置备份校验失败：{error}")),
            );
        }
        if let Some(preview) = &self.config_backup_preview {
            let short_checksum = preview.checksum_sha256.chars().take(16).collect::<String>();
            backup_panel = backup_panel
                .child(
                    div()
                        .w_full()
                        .p_3()
                        .rounded_lg()
                        .bg(rgb(PANEL_ALT))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .text_xs()
                        .text_color(rgb(TEXT_SOFT))
                        .child(format!(
                            "备份创建时间（Unix 秒）：{}；规则 {} 条；校验和前 16 位：{}",
                            preview.created_unix, preview.rule_count, short_checksum
                        ))
                        .child(if preview.identical_to_current {
                            "与当前规则/设置完全一致；没有必要恢复。"
                        } else {
                            "与当前规则/设置存在差异；请确认恢复会影响全部配置。"
                        })
                        .child(if preview.autostart_differs {
                            "备份的 autostart 与当前不同：恢复时保留当前值，不写系统 Run 注册表。"
                        } else {
                            "autostart 保持一致或无需改写。"
                        }),
                )
                .child(
                    button("恢复配置…", ButtonKind::Secondary)
                        .id("config-backup-restore")
                        .hover(|style| style.bg(rgb(PANEL_HOVER)))
                        .on_click(cx.listener(|this, _, _, cx| this.request_config_restore(cx))),
                );
        }
        if self.pending_config_restore {
            backup_panel = backup_panel.child(
                div()
                    .w_full()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(WARN_SOFT))
                    .border_1()
                    .border_color(rgb(0x5b4625))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .text_xs()
                    .text_color(rgb(WARN))
                    .child("待确认：覆盖当前全部规则与设置（保留当前 autostart）。只写配置文件，不修改系统侧状态；覆盖前备份为 config.json5.bak。点击“确认恢复”前不会修改配置。")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                button("确认恢复配置", ButtonKind::Primary)
                                    .id("config-backup-confirm")
                                    .hover(|style| style.bg(rgb(ACCENT_HOVER)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.confirm_config_restore(cx);
                                    })),
                            )
                            .child(
                                button("取消", ButtonKind::Secondary)
                                    .id("config-backup-cancel")
                                    .hover(|style| style.bg(rgb(PANEL_HOVER)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_config_restore(cx);
                                    })),
                            ),
                    ),
            );
        }
        root = root.child(backup_panel);
        root.into_any_element()
    }

    fn render_toolchain(&self, cx: &mut Context<Self>) -> AnyElement {
        let running = self.running.is_some();
        let proxy_url = format!("http://{}", self.config.server.client_address());
        let applied_count = self
            .toolchain_statuses
            .iter()
            .filter(|status| matches!(&status.state, ToolchainState::Applied))
            .count();
        let mut root = div().flex().flex_col().gap_4().w_full().child(page_header(
            "开发工具",
            "把 Git、npm、pip 的用户级配置指向本地代理，并可为 npm / pip 显式切换包源。只有点击按钮才会写入，二者共用原文快照并可恢复。".into(),
        ));
        if let Some(notice) = self.render_notice() {
            root = root.child(notice);
        }
        if self.toolchain_ui.is_action_running() {
            root = root.child(div().text_xs().text_color(rgb(MUTED)).child(
                "开发工具配置操作正在后台执行，完成后自动刷新状态；此期间其他开发工具操作不可用。",
            ));
        }
        if self.toolchain_loading {
            root = root.child(div().text_xs().text_color(rgb(MUTED)).child(
                "正在后台检查开发工具配置并恢复未完成的事务，完成后自动显示状态；此期间开发工具配置操作不可用。",
            ));
        }

        root = root.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap_6()
                .p_5()
                .rounded_xl()
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(BORDER))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_base()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("本地代理地址"),
                                )
                                .child(pill(
                                    if running { "代理运行中" } else { "代理未启动" },
                                    if running { ACCENT } else { WARN },
                                    if running { ACCENT_SOFT } else { WARN_SOFT },
                                ))
                                .child(pill(
                                    format!("{applied_count} 项已应用"),
                                    if applied_count > 0 { BLUE } else { MUTED },
                                    if applied_count > 0 { BLUE_SOFT } else { PANEL_ALT },
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(code_chip(format!("http://{}", self.config.server.client_address())))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(MUTED))
                                        .child("目标工具将经此 HTTP 代理访问网络"),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child("只写入当前用户配置，不修改系统环境变量、项目文件或注册表；不会关闭 TLS 证书校验。"),
                        ),
                ),
        );

        if !running && applied_count > 0 {
            root = root.child(
                div()
                    .w_full()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(DANGER_SOFT))
                    .text_xs()
                    .text_color(rgb(DANGER))
                    .child("代理当前未运行，但仍有工具配置指向本地端口。请启动代理，或在下方恢复这些配置。"),
            );
        }

        for status in &self.toolchain_statuses {
            root = root.child(self.render_toolchain_card(status, running, &proxy_url, cx));
        }

        root = root.child(
            div()
                .w_full()
                .p_4()
                .rounded_xl()
                .bg(rgb(WARN_SOFT))
                .border_1()
                .border_color(rgb(0x5b4625))
                .text_xs()
                .text_color(rgb(WARN))
                .child("恢复依据保存在本机数据目录的 toolchain 子目录中，可能包含应用前的代理值（如原地址内嵌凭据）与包源配置。请勿分享该目录。若应用后手工改过受管配置文件，自动恢复会拒绝覆盖并提示检查。包源预设只接受 HTTPS，第三方镜像会看到你的包请求与来源 IP；本页不会修改环境变量、工具信任库或关闭 TLS 校验；若请求命中 HTTPS 拦截规则，请先把本地根证书加入对应工具的信任库。")
        );
        root.into_any_element()
    }

    fn render_toolchain_card(
        &self,
        status: &ToolchainStatus,
        running: bool,
        proxy_url: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tool = status.tool;
        let (description, keys) = match status.tool {
            Tool::Git => (
                "写入用户主目录的 ~/.gitconfig；通过 git config --file 修改，需要 git 命令在 PATH 中。可配置工具级 no-proxy 主机模式（HTTP/HTTPS 的 URL 级空代理覆盖）。",
                "http.proxy、https.proxy、按 URL no-proxy",
            ),
            Tool::Npm => (
                "写入用户主目录的 ~/.npmrc；保留其他键与注释，不修改 strict-ssl。可选切换 registry 包源。",
                "proxy、https-proxy、registry",
            ),
            Tool::Pip => (
                "写入当前用户的 pip 配置文件（Windows 为 %APPDATA%\\pip\\pip.ini）；只管理 [global] 段的 proxy 与 index-url。",
                "global.proxy、global.index-url",
            ),
            Tool::YarnClassic => (
                "写入用户主目录的 ~/.yarnrc（Yarn 1.x Classic）；管理 proxy、https-proxy，并可选切换 registry 包源预设；保留注释与其他配置，不适用于 Berry .yarnrc.yml。",
                "proxy、https-proxy、registry",
            ),
            Tool::YarnBerry => (
                "写入用户主目录的 ~/.yarnrc.yml（Yarn 2+ Berry）；管理顶层 httpProxy、httpsProxy，并可选切换 npmRegistryServer 包源预设；不改项目级配置，其他 Yarn 设置/注释与他键保留。",
                "httpProxy、httpsProxy、npmRegistryServer",
            ),
        };
        let (state_text, state_fg, state_bg, can_restore, can_apply) = match &status.state {
            ToolchainState::Applied => ("已应用", ACCENT, ACCENT_SOFT, true, true),
            ToolchainState::Modified => ("配置已被外部修改", WARN, WARN_SOFT, false, false),
            ToolchainState::Invalid(_) => ("状态异常", DANGER, DANGER_SOFT, false, false),
            ToolchainState::NotApplied => (
                if status.config_exists {
                    "未应用"
                } else {
                    "未应用 · 配置文件尚不存在"
                },
                MUTED,
                PANEL_ALT,
                false,
                true,
            ),
        };
        let mut actions = div().flex().items_center().gap_2().flex_none();
        if can_apply {
            actions = actions.child(
                button(
                    if matches!(&status.state, ToolchainState::Applied) {
                        "重新应用当前地址"
                    } else {
                        "应用本地代理"
                    },
                    ButtonKind::Primary,
                )
                .id(SharedString::from(format!(
                    "toolchain-apply-{}",
                    tool.key()
                )))
                .hover(|style| style.bg(rgb(ACCENT_HOVER)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.apply_toolchain(tool, cx);
                })),
            );
        }
        if can_restore {
            actions = actions.child(
                button("恢复应用前配置", ButtonKind::Secondary)
                    .id(SharedString::from(format!(
                        "toolchain-restore-{}",
                        tool.key()
                    )))
                    .hover(|style| style.bg(rgb(PANEL_HOVER)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.restore_toolchain(tool, cx);
                    })),
            );
        }

        let mut card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .rounded_xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(tool_display_name(status.tool)),
                            )
                            .child(pill(state_text, state_fg, state_bg))
                            .child(pill(format!("管理 {keys}"), TEXT_SOFT, PANEL_ALT)),
                    )
                    .child(actions),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(TEXT_SOFT))
                    .child(description),
            )
            .child(code_chip(format!("配置  {}", status.config_path.display())));

        if status.tool == Tool::Git {
            let entries = &self.config.toolchain.git_no_proxy;
            let summary = if entries.is_empty() {
                "Git no-proxy：未配置（在 config.json5 的 toolchain.git_no_proxy 添加精确主机或整段 * 模式）".to_string()
            } else {
                format!(
                    "Git no-proxy：{}（在 config.json5 的 toolchain.git_no_proxy 修改；* 只匹配一个主机标签）",
                    entries.join("，")
                )
            };
            card = card.child(div().text_xs().text_color(rgb(MUTED)).child(summary));
        }

        let presets = package_source_presets(tool);
        if can_apply && !presets.is_empty() {
            let mut sources = div().flex().flex_wrap().items_center().gap_2().child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("包源预设（显式切换，可恢复）："),
            );
            for (label, source_url, slug) in presets {
                let label = *label;
                let source_url = *source_url;
                sources = sources.child(
                    button(label, ButtonKind::Secondary)
                        .id(SharedString::from(format!(
                            "toolchain-source-{}-{}",
                            tool.key(),
                            slug
                        )))
                        .hover(|style| style.bg(rgb(PANEL_HOVER)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.apply_package_source(tool, source_url, label, cx);
                        })),
                );
            }
            card = card.child(sources);
        }

        if let Some(applied_source) = &status.applied_source
            && matches!(
                &status.state,
                ToolchainState::Applied | ToolchainState::Modified
            )
        {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(format!("本应用写入的包源：{applied_source}")),
            );
        }

        if let Some(observed_source) = &status.observed_source
            && status.applied_source.as_deref() != Some(observed_source.as_str())
        {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(format!("当前配置中的包源（只读）：{observed_source}")),
            );
        }

        if let Some((source_url, source_note)) = toolchain_export_source(status) {
            let mut snippets = div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_lg()
                .bg(rgb(PANEL_ALT))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child("临时包源环境片段（只复制，不落盘、不执行、不修改系统环境；仅在执行它的当前 shell 中生效）："),
                )
                .child(div().text_xs().text_color(rgb(MUTED)).child(source_note));
            for shell in [
                ShellFlavor::PowerShell,
                ShellFlavor::Cmd,
                ShellFlavor::Posix,
            ] {
                if let Ok(snippet) = package_source_environment_snippet(tool, &source_url, shell) {
                    let source_for_copy = source_url.clone();
                    snippets = snippets.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(code_chip(snippet))
                            .child(
                                button(format!("复制 {}", shell.label()), ButtonKind::Secondary)
                                    .id(SharedString::from(format!(
                                        "toolchain-env-{}-{}",
                                        shell.label().to_ascii_lowercase(),
                                        tool.key()
                                    )))
                                    .hover(|style| style.bg(rgb(PANEL_HOVER)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.copy_package_source_environment_snippet(
                                            tool,
                                            shell,
                                            source_for_copy.clone(),
                                            cx,
                                        );
                                    })),
                            ),
                    );
                }
            }
            card = card.child(snippets);
        } else if matches!(
            status.tool,
            Tool::Npm | Tool::Pip | Tool::YarnClassic | Tool::YarnBerry
        ) && matches!(status.state, ToolchainState::NotApplied)
            && status.observed_source.is_some()
        {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("当前配置中的包源不是内置预设或含隐藏部分，暂不生成临时环境片段，避免导出错误地址。"),
            );
        }

        if let Some(applied_proxy) = &status.applied_proxy
            && matches!(
                &status.state,
                ToolchainState::Applied | ToolchainState::Modified
            )
        {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(format!("本应用写入的代理地址：{applied_proxy}")),
            );
        }
        if !running && can_apply {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(rgb(WARN))
                    .child("请先在右上角启动代理，再应用本地代理配置。"),
            );
        }
        match &status.state {
            ToolchainState::Modified => {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(rgb(WARN))
                        .child("配置文件在应用后已被修改。为避免覆盖手工改动，本应用不会自动恢复；请检查该文件并手动移除其中的代理或包源项。"),
                );
            }
            ToolchainState::Invalid(error) => {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(rgb(DANGER))
                        .child(format!("无法安全读取工具配置状态：{error}")),
                );
            }
            _ => {}
        }
        if running && can_apply {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(format!("点击后写入的代理地址：{proxy_url}")),
            );
        }
        card.into_any_element()
    }

    fn render_diagnostics(&self, cx: &mut Context<Self>) -> AnyElement {
        let running = self.diagnostics_running;
        let (badge_text, badge_fg, badge_bg) = if running {
            ("诊断进行中", BLUE, BLUE_SOFT)
        } else if let Some(report) = &self.diagnostics_report {
            if report.is_reachable() {
                ("GitHub 可达", ACCENT, ACCENT_SOFT)
            } else {
                ("存在异常环节", DANGER, DANGER_SOFT)
            }
        } else {
            ("尚未运行", MUTED, PANEL_ALT)
        };
        let button_kind = if running {
            ButtonKind::Secondary
        } else {
            ButtonKind::Primary
        };
        let mut root = div().flex().flex_col().gap_4().w_full().child(page_header(
            "网络诊断",
            "按需检查 GitHub 的系统 DNS、DoH、候选 IP TCP 延迟、TLS 握手与 HTTP 响应；下方可显式启用用户态 DNS 路由优选（默认关闭，不改系统 DNS）。".into(),
        ));
        if let Some(notice) = self.render_notice() {
            root = root.child(notice);
        }

        root = root.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap_6()
                .p_5()
                .rounded_xl()
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(BORDER))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_base()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("GitHub 分层连通性"),
                                )
                                .child(pill(badge_text, badge_fg, badge_bg)),
                        )
                        .child(code_chip(format!(
                            "固定目标  {DIAGNOSTIC_TARGET}:{DIAGNOSTIC_PORT}  ·  DoH  5 个内置解析器（地区优先，国际回退）"
                        )))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child("本卡片只有点击按钮才会发起单目标探测；不写入 traffic.jsonl。下方的 DNS 优选路由默认关闭，只有显式开启自动刷新且代理运行时才会周期探测。"),
                        ),
                )
                .child(
                    button(
                        if running {
                            "诊断中…"
                        } else {
                            "开始 GitHub 诊断"
                        },
                        button_kind,
                    )
                    .id("diagnostics-run")
                    .hover(move |style| style.bg(rgb(hover_bg(button_kind))))
                    .on_click(cx.listener(|this, _, _, cx| this.run_diagnostics(cx))),
                ),
        );

        if let Some(report) = &self.diagnostics_report {
            let mut results = div()
                .w_full()
                .flex()
                .flex_col()
                .gap_3()
                .p_5()
                .rounded_xl()
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(BORDER))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("分层结果"),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(pill(
                                    if report.is_reachable() {
                                        "整体可达"
                                    } else {
                                        "整体不可达"
                                    },
                                    if report.is_reachable() {
                                        ACCENT
                                    } else {
                                        DANGER
                                    },
                                    if report.is_reachable() {
                                        ACCENT_SOFT
                                    } else {
                                        DANGER_SOFT
                                    },
                                ))
                                .child(pill(
                                    format!("{} 个 TCP 候选", report.candidates.len()),
                                    TEXT_SOFT,
                                    PANEL_ALT,
                                ))
                                .child(pill(
                                    format!("总耗时 {} ms", report.total_ms),
                                    BLUE,
                                    BLUE_SOFT,
                                )),
                        ),
                );
            for stage in &report.stages {
                results = results.child(self.render_diagnostic_stage(stage));
            }
            if !report.candidate_checks.is_empty() {
                let mut candidate_panel = div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_4()
                    .rounded_lg()
                    .bg(rgb(PANEL_ALT))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("逐候选 TLS / HTTP 校验（按 TCP 延迟排序）"),
                    );
                for check in &report.candidate_checks {
                    let mut row = div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .text_color(rgb(TEXT_SOFT))
                        .child(
                            div()
                                .font_family("Consolas")
                                .text_color(rgb(TEXT))
                                .child(check.address.to_string()),
                        );
                    for stage in [&check.tls, &check.http] {
                        let (label, fg, bg) = match stage.status {
                            CheckStatus::Passed => ("通过", ACCENT, ACCENT_SOFT),
                            CheckStatus::Failed => ("失败", DANGER, DANGER_SOFT),
                            CheckStatus::Skipped => ("跳过", WARN, WARN_SOFT),
                        };
                        row = row.child(pill(
                            format!("{} {label}", diagnostic_stage_title(stage.kind)),
                            fg,
                            bg,
                        ));
                    }
                    candidate_panel = candidate_panel.child(row).child(
                        div().text_xs().text_color(rgb(MUTED)).child(format!(
                            "TLS：{}；HTTP：{}",
                            check.tls.summary, check.http.summary
                        )),
                    );
                }
                results = results.child(candidate_panel);
            }
            root = root.child(results);
        } else {
            root = root.child(
                div()
                    .w_full()
                    .p_5()
                    .rounded_xl()
                    .bg(rgb(if running { BLUE_SOFT } else { PANEL }))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_sm()
                    .text_color(rgb(if running { BLUE } else { MUTED }))
                    .child(if running {
                        "正在后台执行分层探测；单步超时 3 秒，最坏情况下需等待数十秒。结果会在本次运行内存中显示。"
                    } else {
                        "尚未运行诊断。点击上方按钮后，将依次检查系统 DNS、DoH、TCP、TLS 与 HTTP。"
                    }),
            );
        }

        root = root.child(self.render_dns_routing_panel(cx));

        root = root.child(
            div()
                .w_full()
                .p_4()
                .rounded_xl()
                .bg(rgb(WARN_SOFT))
                .border_1()
                .border_color(rgb(0x5b4625))
                .flex()
                .flex_col()
                .gap_1()
                .text_xs()
                .text_color(rgb(WARN))
                .child("网络与隐私：分层诊断直接探测 github.com:443；DNS 优选测速会对已配置的 DNS 路由目标与内置 DoH 端点 dns.alidns.com、doh.pub、doh.360.cn、dns.google、cloudflare-dns.com 发起 HTTPS/TCP 请求，不携带 Cookie、规则、查询串或流量内容；TLS 使用内置可信根证书校验。DoH 服务会看到对这些固定域名的解析请求。")
                .child("用户态路由只修改本进程代理连接的目标 IP，不修改系统 DNS、hosts、注册表或系统代理；测速缓存仅在内存保留 30 分钟。诊断通过或应用 IP 都不代表 GitHub 服务等级承诺，也不保证绕过整条直连路径的封锁。"),
        );
        root.into_any_element()
    }

    fn render_dns_routing_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let snapshot = self.dns_router.snapshot();
        let probe_running = self.dns_probe_running;
        let route_count = snapshot.routes.len();
        let mut panel = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .rounded_xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("DNS 优选与用户态路由"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child("默认关闭。只影响本进程代理出站连接；不修改系统 DNS、hosts、注册表或系统代理。"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(pill(
                                if snapshot.enabled {
                                    "路由已开启"
                                } else {
                                    "路由未开启"
                                },
                                if snapshot.enabled { ACCENT } else { MUTED },
                                if snapshot.enabled {
                                    ACCENT_SOFT
                                } else {
                                    PANEL_ALT
                                },
                            ))
                            .child(pill(
                                if snapshot.auto_refresh {
                                    "自动刷新开"
                                } else {
                                    "自动刷新关"
                                },
                                if snapshot.auto_refresh { BLUE } else { MUTED },
                                if snapshot.auto_refresh {
                                    BLUE_SOFT
                                } else {
                                    PANEL_ALT
                                },
                            ))
                            .child(pill(
                                format!("已应用 {route_count} 条"),
                                TEXT_SOFT,
                                PANEL_ALT,
                            )),
                    ),
            )
            .child(div().text_xs().text_color(rgb(MUTED)).child(format!(
                "已配置白名单 {} 个目标 · 测速缓存仅内存保留 30 分钟 · 单步超时 {} ms · 并发 {} · 自动刷新间隔 {} 秒",
                snapshot.targets.len(),
                snapshot.probe_timeout_ms,
                snapshot.max_concurrent_targets,
                snapshot.refresh_interval_secs
            )))
            .child(setting_toggle_row(
                "启用 DNS 优选路由",
                "关闭后立即清空内存路由；只有开启并点击“应用最快 IP”后，代理才会使用同时通过可信 TLS 与最小 HTTP 响应校验的候选 IP。",
                snapshot.enabled,
                false,
                "toggle-dns-routing",
                cx.listener(|this, _, _, cx| this.toggle_dns_routing(cx)),
            ))
            .child(setting_toggle_row(
                "自动刷新",
                "默认关闭。仅在已启用 DNS 路由且本地代理运行时，按配置间隔刷新；对已手动应用过的目标，即使因连接失败被淘汰或测速无结果被撤下，后续找到通过 TLS 与 HTTP 校验的候选也会自动恢复。不会自动应用从未点击过的目标；关闭开关或停止代理即取消任务。",
                snapshot.auto_refresh,
                false,
                "toggle-dns-auto-refresh",
                cx.listener(|this, _, _, cx| this.toggle_dns_auto_refresh(cx)),
            ));

        let probe_kind = if probe_running {
            ButtonKind::Secondary
        } else {
            ButtonKind::Primary
        };
        let apply_kind = if snapshot.enabled {
            ButtonKind::Primary
        } else {
            ButtonKind::Secondary
        };
        let mut actions = div().flex().flex_wrap().items_center().gap_2().pt_1();
        actions = actions.child(
            button(
                if probe_running {
                    "测速中…"
                } else {
                    "测速"
                },
                probe_kind,
            )
            .id("dns-routing-probe")
            .hover(move |style| style.bg(rgb(hover_bg(probe_kind))))
            .on_click(cx.listener(|this, _, _, cx| this.run_dns_probe(cx))),
        );
        actions = actions.child(
            button("应用最快 IP", apply_kind)
                .id("dns-routing-apply")
                .hover(move |style| style.bg(rgb(hover_bg(apply_kind))))
                .on_click(cx.listener(|this, _, _, cx| this.apply_dns_fastest(cx))),
        );
        actions = actions.child(
            button("恢复系统 DNS", ButtonKind::Secondary)
                .id("dns-routing-clear")
                .hover(|style| style.bg(rgb(PANEL_HOVER)))
                .on_click(cx.listener(|this, _, _, cx| this.restore_system_dns_route(cx))),
        );
        panel = panel.child(actions);

        if let Some(last) = &snapshot.last_fallback {
            let pending_restore = self.dns_router.pending_auto_restore(&last.target);
            panel = panel.child(
                div()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(WARN_SOFT))
                    .border_1()
                    .border_color(rgb(0x5b4625))
                    .text_xs()
                    .text_color(rgb(WARN))
                    .child(format!(
                        "最近回退：{} 的优选 IP {} 已被淘汰，后续连接{}。原因：{}",
                        last.target,
                        last.ip,
                        if pending_restore {
                            "暂时使用系统 DNS；自动刷新找到同时通过 TLS 与 HTTP 校验的候选后会自动恢复"
                        } else {
                            "使用系统 DNS"
                        },
                        last.reason
                    )),
            );
        }

        let now = Instant::now();
        let mut rows = div().flex().flex_col().gap_2();
        for target in &snapshot.targets {
            let report = snapshot
                .reports
                .iter()
                .find(|report| report.target.as_str() == target.as_str());
            let route = snapshot
                .routes
                .iter()
                .find(|route| route.target.as_str() == target.as_str());
            let pending_restore = self.dns_router.pending_auto_restore(target);
            let mut row = div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_lg()
                .bg(rgb(PANEL_ALT))
                .border_1()
                .border_color(rgb(BORDER))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child((*target).to_string()),
                        )
                        .child(if let Some(route) = route {
                            pill(
                                format!("已应用 {}（TLS {} ms）", route.ip, route.tls_latency_ms),
                                ACCENT,
                                ACCENT_SOFT,
                            )
                        } else if snapshot
                            .last_fallback
                            .as_ref()
                            .is_some_and(|fallback| fallback.target.as_str() == target.as_str())
                        {
                            pill(
                                if pending_restore {
                                    "已回退系统 DNS · 等待自动恢复"
                                } else {
                                    "已回退系统 DNS"
                                },
                                WARN,
                                WARN_SOFT,
                            )
                        } else if pending_restore {
                            pill("等待自动刷新恢复", WARN, WARN_SOFT)
                        } else {
                            pill("系统 DNS", MUTED, PANEL_ALT)
                        }),
                );
            if let Some(report) = report {
                if report.is_expired(now) {
                    row = row.child(pill("测速结果已过期，请重新测速", WARN, WARN_SOFT));
                }
                row = row.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_SOFT))
                                .child(format!("系统 DNS：{}", report.system_dns.summary)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(TEXT_SOFT))
                                .child(format!("DoH：{}", report.doh.summary)),
                        ),
                );
                if report.candidates.is_empty() {
                    row = row.child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("没有候选 IP（系统 DNS 与 DoH 均未返回地址）。"),
                    );
                } else {
                    for candidate in &report.candidates {
                        let tcp = if candidate.tcp.reachable {
                            format!("TCP {} ms", candidate.tcp.latency_ms)
                        } else {
                            format!("TCP 失败 {} ms", candidate.tcp.latency_ms)
                        };
                        let tls = if candidate.tls_verified {
                            format!("TLS {} ms", candidate.tls_latency_ms.unwrap_or(0))
                        } else if let Some(error) = &candidate.tls_error {
                            format!("TLS 失败：{error}")
                        } else if !candidate.tcp.reachable {
                            format!(
                                "TCP 失败：{}",
                                candidate.tcp.error.as_deref().unwrap_or("未知错误")
                            )
                        } else {
                            "TLS 未验证".to_string()
                        };
                        let http = if candidate.http_verified {
                            format!(
                                "HTTP {} · {} ms",
                                candidate.http_status.unwrap_or(0),
                                candidate.http_latency_ms.unwrap_or(0)
                            )
                        } else if let Some(error) = &candidate.http_error {
                            format!("HTTP 校验失败：{error}")
                        } else {
                            "HTTP 未验证".to_string()
                        };
                        row = row.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .font_family("Consolas")
                                        .text_xs()
                                        .text_color(rgb(TEXT_SOFT))
                                        .child(candidate.address.to_string()),
                                )
                                .child(pill(
                                    tcp,
                                    if candidate.tcp.reachable {
                                        BLUE
                                    } else {
                                        DANGER
                                    },
                                    if candidate.tcp.reachable {
                                        BLUE_SOFT
                                    } else {
                                        DANGER_SOFT
                                    },
                                ))
                                .child(pill(
                                    tls,
                                    if candidate.tls_verified {
                                        ACCENT
                                    } else {
                                        DANGER
                                    },
                                    if candidate.tls_verified {
                                        ACCENT_SOFT
                                    } else {
                                        DANGER_SOFT
                                    },
                                ))
                                .child(pill(
                                    http,
                                    if candidate.http_verified {
                                        ACCENT
                                    } else {
                                        DANGER
                                    },
                                    if candidate.http_verified {
                                        ACCENT_SOFT
                                    } else {
                                        DANGER_SOFT
                                    },
                                )),
                        );
                    }
                    if let Some(ip) = report.fastest_verified {
                        row = row.child(div().text_xs().text_color(rgb(ACCENT)).child(format!(
                            "最快可用候选（TLS 与 HTTP 响应校验通过）：{}（TLS {} ms）",
                            ip,
                            report.fastest_tls_latency_ms.unwrap_or(0)
                        )));
                    } else {
                        row = row.child(
                            div()
                                .text_xs()
                                .text_color(rgb(DANGER))
                                .child("没有同时通过 TLS 与 HTTP 响应校验的候选，不能应用路由。"),
                        );
                    }
                }
            } else {
                row = row.child(div().text_xs().text_color(rgb(MUTED)).child(
                    "尚未测速。点击“测速”后显示系统 DNS/DoH 候选、TCP 延迟、TLS 校验与最小 HTTP 响应结果。",
                ));
            }
            rows = rows.child(row);
        }
        panel = panel.child(rows);
        panel
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("测速要求 TLS 证书校验通过且 HEAD / 在超时内返回 HTTP 响应，避免选中“能握手但不回包”的 IP。应用后仅对未被 rewrite_host 改写的白名单原始目标使用选定 IP，仍保留原 Host/SNI 并用内置可信根校验证书；连接失败/超时会淘汰该 IP 并回退一次系统 DNS。"),
            )
            .into_any_element()
    }

    fn render_diagnostic_stage(&self, stage: &DiagnosticStage) -> AnyElement {
        let (status_text, status_fg, status_bg) = match stage.status {
            CheckStatus::Passed => ("通过", ACCENT, ACCENT_SOFT),
            CheckStatus::Failed => ("失败", DANGER, DANGER_SOFT),
            CheckStatus::Skipped => ("跳过", WARN, WARN_SOFT),
        };
        let mut meta = div().flex().items_center().gap_2();
        if let Some(latency) = stage.latency_ms {
            meta = meta.child(
                div()
                    .font_family("Consolas")
                    .text_xs()
                    .text_color(rgb(TEXT_SOFT))
                    .child(format!("{latency} ms")),
            );
        }
        meta = meta.child(pill(status_text, status_fg, status_bg));

        let mut card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .rounded_lg()
            .bg(rgb(PANEL_ALT))
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(diagnostic_stage_title(stage.kind)),
                    )
                    .child(meta),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(TEXT_SOFT))
                    .child(stage.summary.clone()),
            );
        if let Some(detail) = &stage.detail {
            card = card.child(div().text_xs().text_color(rgb(MUTED)).child(detail.clone()));
        }
        card.into_any_element()
    }

    fn render_about(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut root = div().flex().flex_col().gap_4().w_full().child(page_header(
            "关于与迁移",
            "dev-sidecar-gpui 是对 docmirror/dev-sidecar 的原生桌面重写：保留开发者边车的核心使用方式，用 Rust 与 GPUI 替换 Electron + Node.js。".into(),
        ));
        if let Some(notice) = self.render_notice() {
            root = root.child(notice);
        }
        root = root.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap_6()
                .p_5()
                .rounded_xl()
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(BORDER))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_lg()
                                .font_weight(FontWeight::BOLD)
                                .child(format!("DevSidecar GPUI v{}", env!("CARGO_PKG_VERSION"))),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(MUTED))
                                .child(format!(
                                    "原生核心 v{} · 界面 GPUI 0.3.0 · Rust 2024 edition · MPL-2.0",
                                    ds_core::VERSION
                                )),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child("本机只保存源代码，不安装 cargo / rustc / rustup；格式化、Clippy、测试与 release 构建全部在 GitHub Actions 的 windows-latest runner 上执行。"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .flex_none()
                        .child(
                            button("打开本项目仓库", ButtonKind::Primary)
                                .id("about-project")
                                .hover(|style| style.bg(rgb(ACCENT_HOVER)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_url(
                                        "https://github.com/SilkKirk/dev-sidecar-gpui",
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            button("打开上游 dev-sidecar", ButtonKind::Secondary)
                                .id("about-upstream")
                                .hover(|style| style.bg(rgb(PANEL_HOVER)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_url(
                                        "https://github.com/docmirror/dev-sidecar",
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            button("打开 GPUI 仓库", ButtonKind::Secondary)
                                .id("about-gpui")
                                .hover(|style| style.bg(rgb(PANEL_HOVER)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_url("https://github.com/zed-industries/gpui", cx);
                                })),
                        ),
                ),
        );

        let origin = self.config_origin;
        let config_path = self.store.config_path().display().to_string();
        let data_home = self.home.display().to_string();
        let origin_body = format!(
            "{} 配置文件：{}；数据目录：{}。",
            origin.detail(),
            config_path,
            data_home
        );
        let origin_heading = format!("配置来源与文件：{}", origin.label());
        let configured_host_port = self.config.server.client_address();
        let listener_body = listener_summary(
            &configured_host_port,
            self.running.as_ref().map(RunningProxy::local_addr),
        );
        let behavior_body = format!(
            "HTTPS 拦截：{}；上游 TLS 校验：{}；请求体流式转发：{}；DNS 优选路由：{}（目标 {} 个）；系统代理协议范围：{}；启动后自动系统代理：{}；开机自启配置：{}。这些是当前内存配置值；服务级选项按界面提示需要重启代理，DNS 路由仅在显式开启或应用后生效。",
            toggle_text(self.config.server.intercept),
            toggle_text(self.config.server.verify_upstream_tls),
            toggle_text(self.config.server.stream_request_body),
            toggle_text(self.config.dns_routing.enabled),
            self.config.dns_routing.targets.len(),
            match self.config.system_proxy.protocols {
                system_proxy::SystemProxyProtocols::HttpAndHttps => "HTTP + HTTPS",
                system_proxy::SystemProxyProtocols::HttpsOnly => "仅 HTTPS",
            },
            toggle_text(self.config.system_proxy.auto_enable),
            toggle_text(self.config.autostart),
        );
        let enabled_rules = self.config.rules.iter().filter(|rule| rule.enabled).count();
        let rules_body = format!(
            "当前配置中启用 {} / 共 {} 条。保存与规则热更新成功后才影响运行时；此计数不代表规则命中情况。",
            enabled_rules,
            self.config.rules.len(),
        );
        let health = toolchain_health(&self.toolchain_statuses);
        let toolchain_body = format!(
            "已应用 {}；外部修改 {}；异常 {}；Git no-proxy 模式 {} 项。状态来自最近一次工具链检查（启动或操作后刷新），外部修改与异常均会单列，不会显示成未应用；各工具详情见“开发工具”。",
            health.applied,
            health.modified,
            health.invalid,
            self.config.toolchain.git_no_proxy.len(),
        );
        let platform_capability = if system_proxy::is_supported() {
            "已编译系统代理后端（CI 与 fake 测试不等同于目标平台实机验证）"
        } else {
            "当前平台不支持自动系统代理，仅提供手动配置说明"
        };
        let system_state = match &self.system_status {
            Ok(status) if !status.supported => "后端报告当前平台不支持".to_string(),
            Ok(status) if status.enabled => match &status.server {
                Some(server) => format!("已读取为启用（端点 {server}）"),
                None => "已读取为启用，但后端未报告端点".to_string(),
            },
            Ok(_) => "已读取为未开启".to_string(),
            Err(error) => format!("状态未知（{error}），未按未开启处理"),
        };
        let ownership = if self.system_proxy_owned.load(Ordering::SeqCst) {
            "本次运行已标记为应用设置"
        } else {
            "本次运行未标记应用归属（不代表系统代理一定未开启）"
        };
        let system_body = format!(
            "平台能力：{platform_capability}。当前系统代理：{system_state}。归属标记：{ownership}。"
        );
        let verification_body = "此面板只读，不编辑 JSON5，也不更改任何配置。CI 与单元测试不等同于目标平台实机验证；系统代理、证书信任、剪贴板、文件对话框、真实工具链和网络行为仍需按平台人工验收。";
        let overview_panel = list_panel(
            "当前生效概览",
            if origin == ConfigOrigin::FallbackDefault {
                WARN
            } else {
                ACCENT
            },
            vec![
                ("i", origin_heading.as_str(), origin_body.as_str()),
                ("i", "监听与运行状态", listener_body.as_str()),
                ("i", "行为配置（当前内存值）", behavior_body.as_str()),
                ("i", "规则", rules_body.as_str()),
                ("i", "开发工具配置状态", toolchain_body.as_str()),
                ("i", "系统代理与平台能力", system_body.as_str()),
                ("!", "验证边界", verification_body),
            ],
        );
        root = root.child(overview_panel);

        let implemented = [
            (
                "JSON5 配置与校验",
                "~/.dev-sidecar-gpui/config.json5（独立数据目录），首次启动生成默认配置，非法文件保留备份。",
            ),
            (
                "规则引擎与安全规则",
                "精确 / 通配 / 正则 host、路径正则、运行中热更新；含只读审计、11 个本地模板、静态 JSON5 导入、规则包只读差异预览。",
            ),
            (
                "HTTP / HTTPS 代理",
                "单端口 31181；HTTP 转发、CONNECT 隧道、按需 MITM、条件下 keep-alive、可选流式请求体传输与 WebSocket 空闲超时。",
            ),
            (
                "本地 CA 与叶证书",
                "ECDSA P-256 根证书、按主机签发与缓存、PEM 指纹展示。",
            ),
            (
                "镜像与改写动作",
                "302 重定向、上游主机改写、阻断、Mock、直连放行，以及受校验的静态请求/响应头编辑。",
            ),
            (
                "流量统计与日志",
                "实时计数、最近 300 条请求、脱敏 JSONL 日志。",
            ),
            (
                "系统代理与恢复保护",
                "Windows 当前用户系统代理；macOS networksetup 与 Linux GNOME 命令后端尚未实机验证。支持默认覆盖 HTTP+HTTPS 或显式仅覆盖 HTTPS；退出/停止时尝试恢复应用前系统代理设置并阻止静默失败。",
            ),
            (
                "Windows 用户级开机自启",
                "通过 HKCU Run 项显式开启/关闭；不静默覆盖指向其他路径的同名值。",
            ),
            (
                "开发工具配置",
                "Git、npm、pip、Yarn Classic、Yarn Berry 用户级代理的显式应用与快照恢复，npm/pip/Yarn HTTPS 包源预设，Git no-proxy 主机覆盖，npm/pip/Yarn 包源临时环境片段复制（仅当前 shell）。",
            ),
            (
                "网络诊断",
                "手动只读的 GitHub DNS/DoH/TCP/TLS/HTTP 分层检查；另有默认关闭的 DNS 优选与进程内上游路由，默认 7 个 GitHub 目标，可在配置中扩展公开域名白名单。",
            ),
            (
                "原生桌面界面",
                "总览、规则、流量、证书、系统设置、开发工具、网络诊断、关于八个页面。",
            ),
        ];
        let pending = [
            (
                "高级规则与完整上游插件",
                "多镜像自动切换、缓存、URL 替换等高级规则尚未迁移；Xget 仅两个静态 302 示例，free-eye/P2P/远程配置与脚本注入未迁移或已明确不做。",
            ),
            (
                "跨平台系统代理与证书信任",
                "macOS 与 Linux GNOME 尚无目标平台实机验证；已实现应用前代理原值快照与恢复，仍缺平台级单步原子回滚与真实平台实机记录；证书信任安装/移除仅 Windows 有限支持。",
            ),
            (
                "PAC、增强模式与工具链自动化",
                "PAC 仅静态预览，不写入系统设置；Overwall 未迁移。npm/pip 持久环境变量自动化按 RFC 5.4 暂缓，仅提供当前 shell 片段。",
            ),
            ("桌面交付", "托盘、安装包、代码签名与自动更新尚未实现。"),
        ];
        let implemented_panel = list_panel(
            "已实现",
            ACCENT,
            implemented
                .iter()
                .map(|(title, body)| ("✓", *title, *body))
                .collect(),
        );
        let pending_panel = list_panel(
            "尚未迁移",
            WARN,
            pending
                .iter()
                .map(|(title, body)| ("–", *title, *body))
                .collect(),
        );
        root = root.child(
            div()
                .w_full()
                .flex()
                .items_start()
                .gap_4()
                .child(implemented_panel)
                .child(pending_panel),
        );
        root = root.child(
            div()
                .w_full()
                .p_4()
                .rounded_xl()
                .bg(rgb(PANEL))
                .border_1()
                .border_color(rgb(BORDER))
                .text_xs()
                .text_color(rgb(MUTED))
                .child("许可证：本项目沿用上游的 MPL-2.0；GPUI 使用 Apache-2.0。上游 dev-sidecar 的名称与图标不属于本项目，本项目是独立重写实现。"),
        );
        root.into_any_element()
    }
}

impl Render for DevSidecarApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page: AnyElement = match self.page {
            Page::Overview => self.render_overview(cx),
            Page::Rules => self.render_rules(cx),
            Page::Traffic => self.render_traffic(cx),
            Page::Certificate => self.render_certificate(cx),
            Page::System => self.render_system(cx),
            Page::Toolchain => self.render_toolchain(cx),
            Page::Diagnostics => self.render_diagnostics(cx),
            Page::About => self.render_about(cx),
        };
        let sidebar = self.render_sidebar(cx);
        let topbar = self.render_topbar(cx);
        let mut content = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(topbar)
            .child(
                div().flex_1().min_w_0().overflow_hidden().child(
                    div()
                        .id("page-scroll")
                        .size_full()
                        .overflow_y_scroll()
                        .child(div().w_full().p_6().child(page)),
                ),
            );
        // Blocking recovery panel: while shown, the user must explicitly
        // retry, cancel or force-quit. No exit is performed silently.
        if let ExitGuardState::Blocked { reasons, attempts } = &self.exit_guard {
            content = content.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(0x00000099))
                    .child(
                        div()
                            .w(px(560.0))
                            .rounded_xl()
                            .bg(rgb(PANEL))
                            .border_1()
                            .border_color(rgb(DANGER))
                            .p_6()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(DANGER))
                                    .child("退出前恢复失败"),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(TEXT_SOFT))
                                    .child(blocked_message(reasons)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child(format!("已尝试恢复 {attempts} 次")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(
                                        button("重试恢复", ButtonKind::Primary)
                                            .id("exit-guard-retry")
                                            .hover(|style| style.bg(rgb(ACCENT_HOVER)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.handle_guard_decision(ExitDecision::Retry, cx);
                                            })),
                                    )
                                    .child(
                                        button("取消退出", ButtonKind::Secondary)
                                            .id("exit-guard-cancel")
                                            .hover(|style| style.bg(rgb(PANEL_HOVER)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.handle_guard_decision(
                                                    ExitDecision::Cancel,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        button("强制退出", ButtonKind::Danger)
                                            .id("exit-guard-force")
                                            .hover(|style| style.bg(rgb(0x552831)))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.handle_guard_decision(
                                                    ExitDecision::ForceQuit,
                                                    cx,
                                                );
                                            })),
                                    ),
                            ),
                    ),
            );
        }
        div()
            .size_full()
            .flex()
            .relative()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .font_family("Microsoft YaHei")
            .child(sidebar)
            .child(content)
    }
}

impl Drop for DevSidecarApp {
    fn drop(&mut self) {
        // Drop cannot wait for a background restore; this remains the
        // best-effort synchronous cleanup fallback.
        let _ = clear_applied_toolchain_proxies_with(&self.toolchain);
        if self.running.is_some() {
            let _ = self.running.take().map(RunningProxy::stop);
        }
        if self.system_proxy_owned.swap(false, Ordering::SeqCst) {
            let _ = system_proxy::disable_owned(&self.home);
        }
    }
}

/// Startup reconciliation run on a worker thread: finish any pending
/// compensation, read the live system-proxy state and detect a legacy
/// ownership record that still points at this application.
fn perform_system_proxy_startup(home: &Path) -> SystemProxyStartupReport {
    let compensation =
        system_proxy::recover_compensation(home).map_err(|error| format!("{error:#}"));
    let status = system_proxy::status().map_err(|error| format!("{error:#}"));
    let recoverable = system_proxy::recoverable_ownership(home)
        .map(|record| record.map(|ownership| ownership.endpoint))
        .map_err(|error| format!("{error:#}"));
    SystemProxyStartupReport {
        compensation,
        status,
        recoverable,
    }
}

/// Turn a startup reconciliation report into the owned flag and user notice,
/// combining with any notice raised while loading configuration.
fn system_proxy_startup_result(
    report: &SystemProxyStartupReport,
    existing_notice: Option<Notice>,
) -> (bool, Option<Notice>) {
    let mut notice = existing_notice;
    let mut owned = false;
    let compensation_notice = match &report.compensation {
        Ok(true) => Some(Notice::warning(
            "检测到上次未完成的系统代理恢复，已按原配置快照完成补偿并清理归属记录。",
        )),
        Ok(false) => None,
        Err(error) => {
            owned = true;
            Some(Notice::error(format!(
                "系统代理补偿记录尚未完成：{error}。请到“系统与设置”页检查系统代理状态；停止或退出时会再次尝试恢复，不会覆盖已被外部修改的字段。"
            )))
        }
    };
    if let Some(recovery_notice) = compensation_notice {
        notice = Some(match notice {
            Some(existing) => {
                let kind = if existing.kind == NoticeKind::Error
                    || recovery_notice.kind == NoticeKind::Error
                {
                    NoticeKind::Error
                } else {
                    recovery_notice.kind
                };
                Notice {
                    text: format!("{}；{}", existing.text, recovery_notice.text),
                    kind,
                }
            }
            None => recovery_notice,
        });
    }
    let recovery_message = match &report.recoverable {
        Ok(Some(endpoint)) => {
            owned = true;
            Some(format!(
                "检测到上次运行遗留的系统代理设置 {endpoint}，当前仍指向本应用。请到“系统与设置”页点击“恢复原配置”，或正常退出以尝试恢复。"
            ))
        }
        Ok(None) => None,
        Err(error) => Some(format!(
            "无法确认上次系统代理设置是否仍生效：{error}。请检查“系统与设置”页、后端权限/命令和系统代理状态；本应用不会把未知状态当作未开启，也不会覆盖无法确认的代理设置。"
        )),
    };
    if let Some(recovery_message) = recovery_message {
        notice = Some(match notice {
            Some(existing) if existing.kind == NoticeKind::Error => {
                Notice::error(format!("{}；{recovery_message}", existing.text))
            }
            _ => Notice::error(recovery_message),
        });
    }
    (owned, notice)
}

/// Whether any toolchain snapshot still requires proxy-key cleanup. Unreadable
/// or invalid snapshots count as owned so they are never treated as absent.
fn toolchain_owns_proxy(statuses: &[ToolchainStatus]) -> bool {
    statuses.iter().any(|status| match &status.state {
        ToolchainState::Applied | ToolchainState::Modified => status.applied_proxy.is_some(),
        ToolchainState::Invalid(_) => true,
        ToolchainState::NotApplied => false,
    })
}

fn proxy_start_notice(result: std::result::Result<&str, &str>) -> Notice {
    match result {
        Ok(addr) => Notice::ok(format!("代理已启动，监听 {addr}")),
        Err(error) => Notice::error(format!("启动失败：{error}")),
    }
}

fn system_proxy_enable_notice(
    address: &str,
    launched_by_start: bool,
    result: &std::result::Result<(), String>,
    cancelled: bool,
) -> Notice {
    match result {
        Ok(()) => Notice::ok(if launched_by_start {
            format!("代理已启动，并将当前用户系统代理设为 {address}")
        } else {
            format!("系统代理已设为 {address}")
        }),
        Err(error) if cancelled => Notice::warning(if launched_by_start {
            format!("代理已启动，但系统代理设置已取消：{error}；请检查系统代理或在系统与设置页重试")
        } else {
            format!("系统代理设置已取消：{error}；请检查系统代理或在系统与设置页重试")
        }),
        Err(error) => Notice::error(if launched_by_start {
            format!("代理已启动，但设置系统代理失败：{error}")
        } else {
            format!("设置系统代理失败：{error}")
        }),
    }
}

fn system_proxy_disable_notice(
    result: &std::result::Result<(), String>,
    cancelled: bool,
) -> Notice {
    match result {
        Ok(()) => Notice::ok("系统代理恢复操作已完成，请以刷新后的状态为准"),
        Err(error) if cancelled => Notice::warning(format!(
            "恢复系统代理已取消：{error}；已写入的部分设置可能尚未还原，请在系统与设置页检查或重试"
        )),
        Err(error) => Notice::error(format!("恢复系统代理失败：{error}")),
    }
}

fn collect_toolchain_recovery_errors(toolchain: &ToolchainManager) -> Vec<String> {
    toolchain
        .recover_pending_all()
        .into_iter()
        .filter_map(|(tool, result)| {
            result
                .err()
                .map(|error| format!("{}：{error:#}", tool_display_name(tool)))
        })
        .collect()
}

fn toolchain_recovery_notice(existing: Option<Notice>, errors: &[String]) -> Notice {
    let recovery_message = format!(
        "检测到未完成的工具配置事务且无法自动恢复：{}",
        errors.join("；")
    );
    match existing {
        Some(existing) if existing.kind == NoticeKind::Error => {
            Notice::error(format!("{}；{recovery_message}", existing.text))
        }
        _ => Notice::error(recovery_message),
    }
}

fn clear_applied_toolchain_proxies_with(toolchain: &ToolchainManager) -> (usize, Vec<String>) {
    let mut cleared = 0;
    let mut errors = Vec::new();
    for status in toolchain.inspect_all() {
        let name = tool_display_name(status.tool);
        match &status.state {
            ToolchainState::Applied if status.applied_proxy.is_some() => {
                match toolchain.clear_proxy(status.tool) {
                    Ok(true) => cleared += 1,
                    Ok(false) => {}
                    Err(error) => errors.push(format!("移除{name}本地代理配置失败：{error:#}")),
                }
            }
            ToolchainState::Modified if status.applied_proxy.is_some() => errors.push(format!(
                "{name} 配置在应用后已被修改，未能自动移除本地代理项，请到「开发工具」页检查"
            )),
            ToolchainState::Invalid(error) => {
                errors.push(format!("{name} 工具配置状态异常：{error}"));
            }
            _ => {}
        }
    }
    (cleared, errors)
}

/// Restore every owned resource through the pure recovery state machine.
/// Runs on a worker thread; every owned resource must report an explicit
/// result and an unreadable toolchain snapshot counts as owned.
fn perform_restore(home: &Path, system_owned: bool) -> RestoreReport {
    let toolchain = ToolchainManager::new(home.to_path_buf());
    let statuses = toolchain.inspect_all();
    let mut owned = Vec::new();
    let mut results = Vec::new();
    if toolchain_owns_proxy(&statuses) {
        owned.push(OwnedResource::ToolchainProxy);
        let (_, errors) = clear_applied_toolchain_proxies_with(&toolchain);
        let result = if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("；"))
        };
        results.push((OwnedResource::ToolchainProxy, result));
    }
    let mut system_proxy_owned = system_owned;
    if system_owned {
        owned.push(OwnedResource::SystemProxy);
        let result = match system_proxy::disable_owned(home) {
            Ok(()) => {
                system_proxy_owned = false;
                Ok(())
            }
            Err(error) => Err(format!("恢复系统代理失败：{error:#}")),
        };
        results.push((OwnedResource::SystemProxy, result));
    }
    RestoreReport {
        outcome: evaluate_recovery(&owned, &results),
        toolchain_statuses: toolchain.inspect_all(),
        system_proxy_owned,
    }
}

/// Decide what the UI should do after a background restore completes.
fn restore_completion(
    trigger: RestoreTrigger,
    outcome: &RecoveryOutcome,
    guard_context: GuardContext,
    exit_requested: bool,
) -> RestoreCompletion {
    let succeeded = matches!(
        outcome,
        RecoveryOutcome::NothingToRestore | RecoveryOutcome::Restored
    );
    if !succeeded {
        if exit_requested {
            return RestoreCompletion::Block(GuardContext::Exit);
        }
        return RestoreCompletion::Block(match trigger {
            RestoreTrigger::Stop => GuardContext::Stop,
            RestoreTrigger::Exit => GuardContext::Exit,
            RestoreTrigger::Retry => guard_context,
        });
    }
    match trigger {
        RestoreTrigger::Stop => {
            if exit_requested {
                RestoreCompletion::Quit
            } else {
                RestoreCompletion::Idle
            }
        }
        RestoreTrigger::Exit => RestoreCompletion::Quit,
        RestoreTrigger::Retry => {
            if guard_context == GuardContext::Exit || exit_requested {
                RestoreCompletion::Quit
            } else {
                RestoreCompletion::Idle
            }
        }
    }
}

fn config_origin_for(path_existed: bool, load_succeeded: bool) -> ConfigOrigin {
    if !load_succeeded {
        ConfigOrigin::FallbackDefault
    } else if path_existed {
        ConfigOrigin::ExistingFile
    } else {
        ConfigOrigin::GeneratedDefault
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ToolchainHealth {
    applied: usize,
    modified: usize,
    invalid: usize,
}

fn toolchain_health(statuses: &[ToolchainStatus]) -> ToolchainHealth {
    let mut health = ToolchainHealth {
        applied: 0,
        modified: 0,
        invalid: 0,
    };
    for status in statuses {
        match &status.state {
            ToolchainState::Applied => health.applied += 1,
            ToolchainState::Modified => health.modified += 1,
            ToolchainState::Invalid(_) => health.invalid += 1,
            ToolchainState::NotApplied => {}
        }
    }
    health
}

/// Describe the configured and actual listener separately. A saved address is
/// never presented as an active bind when the runtime is stopped or bound
/// elsewhere.
fn listener_summary(configured_host_port: &str, actual: Option<SocketAddr>) -> String {
    match actual {
        None => format!(
            "代理未启动，当前没有监听；已保存配置为 http://{configured_host_port}，下次启动时使用（监听主机/端口修改需重启）。"
        ),
        Some(addr) => {
            if configured_host_port.parse::<SocketAddr>().ok() == Some(addr) {
                format!("代理运行中，实际监听 http://{addr}（与已保存配置一致）。")
            } else {
                format!(
                    "代理运行中，实际监听 http://{addr}；已保存配置为 http://{configured_host_port}，两者不同。修改监听配置后需停止并重新启动代理。"
                )
            }
        }
    }
}

fn toggle_text(enabled: bool) -> &'static str {
    if enabled { "开启" } else { "关闭" }
}

fn rollback_on_save_error<T, E>(
    value: &mut T,
    previous: T,
    save_result: Result<(), E>,
) -> Result<(), E> {
    if let Err(error) = save_result {
        *value = previous;
        Err(error)
    } else {
        Ok(())
    }
}

/// Build the notice shown after a rule mutation was rolled back in memory.
/// `reload_error` is the result of pushing the rolled-back rules back into a
/// running proxy; a failure must never be reported as a clean rollback.
fn rule_rollback_notice(context: &str, error: &str, reload_error: Option<&str>) -> String {
    match reload_error {
        Some(reload_error) => format!(
            "{context}失败，已回滚内存规则：{error}；但重新加载运行中旧规则也失败：{reload_error}。运行中规则可能与内存配置不一致，请停止并重新启动代理"
        ),
        None => format!("{context}失败，已回滚内存与运行中规则：{error}"),
    }
}

fn read_pac_import_file(path: &Path) -> std::result::Result<String, String> {
    let file = std::fs::File::open(path).map_err(|_| "无法打开所选文件".to_string())?;
    let metadata = file
        .metadata()
        .map_err(|_| "无法读取所选文件信息".to_string())?;
    if !metadata.is_file() {
        return Err("所选路径不是普通文件".to_string());
    }
    if metadata.len() > PAC_IMPORT_MAX_BYTES as u64 {
        return Err("PAC 域名源文件超过 1 MiB 上限".to_string());
    }
    let mut bytes = Vec::new();
    let mut limited = file.take(PAC_IMPORT_MAX_BYTES as u64 + 1);
    limited
        .read_to_end(&mut bytes)
        .map_err(|_| "无法读取所选文件".to_string())?;
    if bytes.len() > PAC_IMPORT_MAX_BYTES {
        return Err("PAC 域名源文件超过 1 MiB 上限".to_string());
    }
    String::from_utf8(bytes).map_err(|_| "PAC 域名源文件不是有效的 UTF-8 文本".to_string())
}

fn read_rule_import_file(path: &Path) -> std::result::Result<String, String> {
    let file = std::fs::File::open(path).map_err(|_| "无法打开所选规则文件".to_string())?;
    let metadata = file
        .metadata()
        .map_err(|_| "无法读取所选规则文件信息".to_string())?;
    if !metadata.is_file() {
        return Err("所选路径不是普通文件".to_string());
    }
    if metadata.len() > MAX_IMPORT_BYTES as u64 {
        return Err("JSON5 规则文件超过 512 KiB 上限".to_string());
    }
    let mut bytes = Vec::new();
    let mut limited = file.take(MAX_IMPORT_BYTES as u64 + 1);
    limited
        .read_to_end(&mut bytes)
        .map_err(|_| "无法读取所选规则文件".to_string())?;
    if bytes.len() > MAX_IMPORT_BYTES {
        return Err("JSON5 规则文件超过 512 KiB 上限".to_string());
    }
    String::from_utf8(bytes).map_err(|_| "JSON5 规则文件不是有效的 UTF-8 文本".to_string())
}

fn pac_import_summary(import: &PacDomainImport) -> String {
    format!(
        "{} 个去重 host 模式（接受 {} 行，跳过 {} 条其他规则；{}）",
        import.host_patterns.len(),
        import.accepted_lines,
        import.skipped_lines,
        if import.base64_decoded {
            "Base64 解码"
        } else {
            "明文文本"
        }
    )
}

fn tool_display_name(tool: Tool) -> &'static str {
    match tool {
        Tool::Git => "Git",
        Tool::Npm => "npm",
        Tool::Pip => "pip",
        Tool::YarnClassic => "Yarn Classic",
        Tool::YarnBerry => "Yarn Berry",
    }
}

fn official_package_source_url(tool: Tool) -> Option<&'static str> {
    match tool {
        Tool::Npm => Some("https://registry.npmjs.org/"),
        Tool::Pip => Some("https://pypi.org/simple/"),
        Tool::YarnClassic | Tool::YarnBerry => Some("https://registry.yarnpkg.com/"),
        Tool::Git => None,
    }
}

fn toolchain_export_source(status: &ToolchainStatus) -> Option<(String, &'static str)> {
    if !matches!(
        status.tool,
        Tool::Npm | Tool::Pip | Tool::YarnClassic | Tool::YarnBerry
    ) {
        return None;
    }
    let presets = package_source_presets(status.tool);
    let official_url = official_package_source_url(status.tool);
    let official =
        || official_url.map(|url| (url.to_string(), "当前未应用自定义包源，使用官方默认源片段"));
    let recognized = |observed: &str| {
        if official_url.is_some_and(|url| url == observed) {
            Some((observed.to_string(), "使用当前配置文件中识别到的官方默认源"))
        } else {
            presets
                .iter()
                .find(|(_, url, _)| *url == observed)
                .map(|(_, url, _)| ((*url).to_string(), "使用当前配置文件中识别到的内置包源"))
        }
    };
    match &status.state {
        ToolchainState::Applied => match status.applied_source.as_ref() {
            Some(source) => Some((source.clone(), "使用本应用当前写入的包源")),
            // Applying only the proxy leaves applied_source empty. In that case
            // only emit the official snippet when the file really has no source
            // or currently points at the official preset, never for a custom or
            // redacted observed value.
            None => match status.observed_source.as_deref() {
                None => official(),
                Some(observed) => recognized(observed),
            },
        },
        ToolchainState::NotApplied => match status.observed_source.as_deref() {
            None => official(),
            Some(observed) => recognized(observed),
        },
        ToolchainState::Modified | ToolchainState::Invalid(_) => None,
    }
}

fn diagnostic_stage_title(kind: DiagnosticStageKind) -> &'static str {
    match kind {
        DiagnosticStageKind::SystemDns => "系统 DNS",
        DiagnosticStageKind::Doh => "DoH 解析",
        DiagnosticStageKind::Tcp => "TCP 连接与候选 IP 延迟",
        DiagnosticStageKind::Tls => "TLS 握手",
        DiagnosticStageKind::Http => "GitHub HTTP 响应",
    }
}

fn outcome_color(outcome: Outcome) -> u32 {
    match outcome {
        Outcome::Forwarded => ACCENT,
        Outcome::Redirected => BLUE,
        Outcome::Blocked | Outcome::Failed => DANGER,
        Outcome::Mocked => PURPLE,
    }
}

fn outcome_bg(outcome: Outcome) -> u32 {
    match outcome {
        Outcome::Forwarded => ACCENT_SOFT,
        Outcome::Redirected => BLUE_SOFT,
        Outcome::Blocked | Outcome::Failed => DANGER_SOFT,
        Outcome::Mocked => PURPLE_SOFT,
    }
}

fn outcome_colors(outcome: Outcome) -> (u32, u32) {
    (outcome_color(outcome), outcome_bg(outcome))
}

fn action_colors(action: &Action) -> (u32, u32) {
    match action {
        Action::Redirect { .. } => (BLUE, BLUE_SOFT),
        Action::RewriteHost { .. } => (PURPLE, PURPLE_SOFT),
        Action::Block { .. } => (DANGER, DANGER_SOFT),
        Action::Mock { .. } => (ACCENT, ACCENT_SOFT),
        Action::Pass => (TEXT_SOFT, PANEL_ALT),
    }
}

fn step_card(number: &str, title: &str, body: &str, accent: u32, accent_bg: u32) -> AnyElement {
    div()
        .flex()
        .items_start()
        .gap_3()
        .p_4()
        .flex_1()
        .min_w_0()
        .rounded_xl()
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(BORDER))
        .child(
            div()
                .size(px(30.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(rgb(accent_bg))
                .text_color(rgb(accent))
                .font_weight(FontWeight::BOLD)
                .child(number.to_string()),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.to_string()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(body.to_string()),
                ),
        )
        .into_any_element()
}

fn port_button(label: &'static str, delta: i32, cx: &mut Context<DevSidecarApp>) -> AnyElement {
    button(label, ButtonKind::Secondary)
        .id(SharedString::from(format!("port-{delta}")))
        .hover(|style| style.bg(rgb(PANEL_HOVER)))
        .on_click(cx.listener(move |this, _, _, cx| this.adjust_port(delta, cx)))
        .into_any_element()
}

fn setting_toggle_row(
    title: &'static str,
    body: &'static str,
    enabled: bool,
    locked: bool,
    id: &'static str,
    listener: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_5()
        .py_3()
        .border_t_1()
        .border_color(rgb(BORDER))
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(if locked { MUTED } else { TEXT }))
                                .child(title),
                        )
                        .child(pill(
                            if enabled { "已开启" } else { "已关闭" },
                            if enabled { ACCENT } else { MUTED },
                            if enabled { ACCENT_SOFT } else { PANEL_ALT },
                        ))
                        .child(if locked {
                            pill("运行中锁定", WARN, WARN_SOFT)
                        } else {
                            pill("可修改", BLUE, BLUE_SOFT)
                        }),
                )
                .child(div().text_xs().text_color(rgb(MUTED)).child(body)),
        )
        .child(toggle(enabled).id(id).cursor_pointer().on_click(listener))
        .into_any_element()
}

fn list_panel(title: &str, marker_color: u32, entries: Vec<(&str, &str, &str)>) -> AnyElement {
    let mut panel = div()
        .flex()
        .flex_col()
        .gap_3()
        .p_5()
        .flex_1()
        .min_w_0()
        .rounded_xl()
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(BORDER))
        .child(
            div()
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(marker_color))
                .child(title.to_string()),
        );
    for (marker, heading, body) in entries {
        panel = panel.child(
            div()
                .flex()
                .items_start()
                .gap_3()
                .child(
                    div()
                        .w(px(18.0))
                        .flex_none()
                        .text_sm()
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(marker_color))
                        .child(marker.to_string()),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child(heading.to_string()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(body.to_string()),
                        ),
                ),
        );
    }
    panel.into_any_element()
}

fn fs_open(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        Command::new("explorer").arg(path).spawn().map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(path).spawn().map(|_| ())
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        Command::new("xdg-open").arg(path).spawn().map(|_| ())
    }
}

fn open_url(url: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
            .map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(url).spawn().map(|_| ())
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        Command::new("xdg-open").arg(url).spawn().map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEMP_TEST_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn temp_test_directory(label: &str) -> std::path::PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = TEMP_TEST_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "dev-sidecar-gpui-{label}-{}-{nonce}-{sequence}",
            std::process::id()
        ))
    }

    #[test]
    fn config_origin_distinguishes_existing_generated_and_fallback() {
        assert_eq!(config_origin_for(true, true), ConfigOrigin::ExistingFile);
        assert_eq!(
            config_origin_for(false, true),
            ConfigOrigin::GeneratedDefault
        );
        assert_eq!(
            config_origin_for(true, false),
            ConfigOrigin::FallbackDefault
        );
        assert_eq!(
            config_origin_for(false, false),
            ConfigOrigin::FallbackDefault
        );
    }

    #[test]
    fn pac_import_summary_reports_counts_without_raw_input() {
        let import = PacDomainImport {
            host_patterns: vec![
                "example.com".into(),
                "*.example.com".into(),
                "api.example.org".into(),
            ],
            accepted_lines: 2,
            skipped_lines: 4,
            base64_decoded: true,
        };
        let summary = pac_import_summary(&import);
        assert_eq!(
            summary,
            "3 个去重 host 模式（接受 2 行，跳过 4 条其他规则；Base64 解码）"
        );
        assert!(!summary.contains("||"));
    }

    #[test]
    fn save_failure_restores_previous_value_and_success_keeps_new_value() {
        let mut value = true;
        assert!(rollback_on_save_error(&mut value, false, Ok::<(), &str>(())).is_ok());
        assert!(value);

        let mut value = true;
        let error =
            rollback_on_save_error(&mut value, false, Err::<(), &str>("disk full")).unwrap_err();
        assert_eq!(error, "disk full");
        assert!(!value);
    }

    #[test]
    fn rule_rollback_notice_reports_reload_failure_without_claiming_consistency() {
        let clean = rule_rollback_notice("导入规则保存", "disk full", None);
        assert!(clean.contains("导入规则保存失败"));
        assert!(clean.contains("已回滚内存与运行中规则"));
        assert!(clean.contains("disk full"));

        let stale = rule_rollback_notice("导入规则保存", "disk full", Some("compile failed"));
        assert!(stale.contains("已回滚内存规则"));
        assert!(stale.contains("disk full"));
        assert!(stale.contains("重新加载运行中旧规则也失败"));
        assert!(stale.contains("compile failed"));
        assert!(stale.contains("运行中规则可能与内存配置不一致"));
        assert!(stale.contains("请停止并重新启动代理"));
        assert!(
            !stale.contains("已回滚内存与运行中规则"),
            "a failed reload must not be presented as a clean running-rule rollback"
        );
    }

    #[test]
    fn pac_import_file_read_is_bounded_and_requires_utf8() {
        let directory = temp_test_directory("pac-file");
        std::fs::create_dir_all(&directory).unwrap();

        let valid = directory.join("valid.txt");
        std::fs::write(&valid, "||Example.COM.^\n").unwrap();
        assert_eq!(read_pac_import_file(&valid).unwrap(), "||Example.COM.^\n");

        let oversized = directory.join("oversized-sentinel.txt");
        std::fs::write(&oversized, vec![b'a'; PAC_IMPORT_MAX_BYTES + 1]).unwrap();
        let error = read_pac_import_file(&oversized).unwrap_err();
        assert!(error.contains("1 MiB"));
        assert!(!error.contains("oversized-sentinel"));

        let invalid = directory.join("invalid-utf8.txt");
        std::fs::write(&invalid, [0xff, 0xfe, 0xfd]).unwrap();
        assert!(
            read_pac_import_file(&invalid)
                .unwrap_err()
                .contains("UTF-8")
        );

        let nested = directory.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        assert!(read_pac_import_file(&nested).is_err());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn rule_import_file_read_is_bounded_and_requires_utf8() {
        let directory = temp_test_directory("rule-file");
        std::fs::create_dir_all(&directory).unwrap();

        let valid = directory.join("valid.json5");
        std::fs::write(&valid, "{ server: { port: 31181 } }\n").unwrap();
        assert_eq!(
            read_rule_import_file(&valid).unwrap(),
            "{ server: { port: 31181 } }\n"
        );

        let oversized = directory.join("oversized-sentinel.json5");
        std::fs::write(&oversized, vec![b'a'; MAX_IMPORT_BYTES + 1]).unwrap();
        let error = read_rule_import_file(&oversized).unwrap_err();
        assert!(error.contains("512 KiB"), "{error}");
        assert!(!error.contains("oversized-sentinel"), "{error}");

        let invalid = directory.join("invalid-utf8.json5");
        std::fs::write(&invalid, [0xff, 0xfe, 0xfd]).unwrap();
        assert!(
            read_rule_import_file(&invalid)
                .unwrap_err()
                .contains("UTF-8")
        );

        let nested = directory.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        assert!(read_rule_import_file(&nested).is_err());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn listener_summary_keeps_saved_and_actual_addresses_distinct() {
        let stopped = listener_summary("127.0.0.1:31181", None);
        assert!(stopped.contains("未启动"));
        assert!(stopped.contains("当前没有监听"));
        assert!(stopped.contains("已保存配置为 http://127.0.0.1:31181"));

        let equivalent_ipv6 = listener_summary(
            "[0:0:0:0:0:0:0:1]:31181",
            Some("[::1]:31181".parse().unwrap()),
        );
        assert!(equivalent_ipv6.contains("实际监听 http://[::1]:31181"));
        assert!(equivalent_ipv6.contains("一致"));

        let changed = listener_summary("127.0.0.1:31185", Some("127.0.0.1:31181".parse().unwrap()));
        assert!(changed.contains("实际监听 http://127.0.0.1:31181"));
        assert!(changed.contains("已保存配置为 http://127.0.0.1:31185"));
        assert!(changed.contains("两者不同"));
    }

    #[test]
    fn toolchain_health_counts_explicit_states_without_assuming_success() {
        fn status(tool: Tool, state: ToolchainState) -> ToolchainStatus {
            ToolchainStatus {
                tool,
                config_path: PathBuf::from("test-config"),
                state,
                applied_proxy: None,
                applied_source: None,
                observed_source: None,
                config_exists: false,
            }
        }

        let statuses = vec![
            status(Tool::Git, ToolchainState::Applied),
            status(Tool::Npm, ToolchainState::Applied),
            status(Tool::Pip, ToolchainState::Modified),
            status(Tool::YarnClassic, ToolchainState::Invalid("损坏".into())),
            status(Tool::YarnBerry, ToolchainState::NotApplied),
        ];
        assert_eq!(
            toolchain_health(&statuses),
            ToolchainHealth {
                applied: 2,
                modified: 1,
                invalid: 1,
            }
        );
        assert_eq!(
            toolchain_health(&[]),
            ToolchainHealth {
                applied: 0,
                modified: 0,
                invalid: 0,
            }
        );
    }

    #[test]
    fn toolchain_export_source_uses_tool_official_defaults_and_yarn_presets() {
        let status = |tool: Tool,
                      state: ToolchainState,
                      applied_source: Option<&str>,
                      observed_source: Option<&str>| {
            ToolchainStatus {
                tool,
                config_path: PathBuf::from("test-config"),
                state,
                applied_proxy: None,
                applied_source: applied_source.map(|value| value.to_string()),
                observed_source: observed_source.map(|value| value.to_string()),
                config_exists: false,
            }
        };

        for (tool, official) in [
            (Tool::Npm, "https://registry.npmjs.org/"),
            (Tool::Pip, "https://pypi.org/simple/"),
            (Tool::YarnClassic, "https://registry.yarnpkg.com/"),
            (Tool::YarnBerry, "https://registry.yarnpkg.com/"),
        ] {
            let result =
                toolchain_export_source(&status(tool, ToolchainState::NotApplied, None, None))
                    .unwrap();
            assert_eq!(result.0.as_str(), official);
            let observed = toolchain_export_source(&status(
                tool,
                ToolchainState::NotApplied,
                None,
                Some(official),
            ))
            .unwrap();
            assert_eq!(observed.0.as_str(), official);
        }

        let yarn_preset = toolchain_export_source(&status(
            Tool::YarnBerry,
            ToolchainState::NotApplied,
            None,
            Some("https://registry.npmmirror.com/"),
        ))
        .unwrap();
        assert_eq!(yarn_preset.0.as_str(), "https://registry.npmmirror.com/");

        assert!(
            toolchain_export_source(&status(
                Tool::YarnClassic,
                ToolchainState::NotApplied,
                None,
                Some("https://custom.example/"),
            ))
            .is_none()
        );
        assert!(
            toolchain_export_source(&status(Tool::Git, ToolchainState::NotApplied, None, None,))
                .is_none()
        );
    }

    #[test]
    fn system_proxy_ui_allows_one_active_action_and_discards_stale_results() {
        let mut ui = SystemProxyUi::default();
        assert!(!ui.is_action_running());
        assert!(!ui.request_cancel());
        let (first, first_control) = ui.try_start_action().unwrap();
        assert!(ui.is_action_running());
        assert!(!first_control.is_cancelled());
        assert!(
            ui.try_start_action().is_none(),
            "a second click while running must not start another action"
        );
        assert!(ui.request_cancel());
        assert!(first_control.is_cancelled());
        assert!(
            !ui.finish_action(first + 1),
            "a result for an unknown id must be discarded"
        );
        assert!(
            ui.is_action_running(),
            "a stale result must not clear the active action"
        );
        assert!(ui.finish_action(first));
        assert!(!ui.is_action_running());
        assert!(!ui.request_cancel());

        let (second, second_control) = ui.try_start_action().unwrap();
        assert!(second > first);
        assert!(!second_control.is_cancelled());
        ui.abort_action(first);
        assert!(
            ui.is_action_running(),
            "aborting an old id must not clear a newer action"
        );
        ui.abort_action(second);
        assert!(!ui.is_action_running());
        assert!(!ui.request_cancel());
    }

    #[test]
    fn system_proxy_ui_accepts_only_the_latest_status_refresh() {
        let mut ui = SystemProxyUi::default();
        assert!(!ui.accept_status(0));
        let first = ui.issue_status_request();
        assert!(ui.accept_status(first));
        let second = ui.issue_status_request();
        assert!(ui.accept_status(second));
        assert!(
            !ui.accept_status(first),
            "an older status read finishing late is stale"
        );
        assert!(!ui.accept_status(second + 1));
        assert!(ui.accept_status(second));
    }

    #[test]
    fn restore_completion_decides_idle_quit_and_block_from_trigger_and_outcome() {
        let ok = RecoveryOutcome::Restored;
        let failed = RecoveryOutcome::Failed(vec!["SystemProxy: 恢复失败".into()]);

        // Stop: succeeds to idle, unless a window close was requested while
        // the background restore was still running.
        assert_eq!(
            restore_completion(RestoreTrigger::Stop, &ok, GuardContext::Stop, false),
            RestoreCompletion::Idle
        );
        assert_eq!(
            restore_completion(RestoreTrigger::Stop, &ok, GuardContext::Stop, true),
            RestoreCompletion::Quit
        );
        // Exit: success quits; failure blocks under the exit context.
        assert_eq!(
            restore_completion(
                RestoreTrigger::Exit,
                &RecoveryOutcome::NothingToRestore,
                GuardContext::Exit,
                false
            ),
            RestoreCompletion::Quit
        );
        assert_eq!(
            restore_completion(RestoreTrigger::Exit, &failed, GuardContext::Exit, false),
            RestoreCompletion::Block(GuardContext::Exit)
        );
        // Retry: quits only for an exit context or a pending close request.
        assert_eq!(
            restore_completion(RestoreTrigger::Retry, &ok, GuardContext::Exit, false),
            RestoreCompletion::Quit
        );
        assert_eq!(
            restore_completion(RestoreTrigger::Retry, &ok, GuardContext::Stop, false),
            RestoreCompletion::Idle
        );
        assert_eq!(
            restore_completion(RestoreTrigger::Retry, &ok, GuardContext::Stop, true),
            RestoreCompletion::Quit
        );
        assert_eq!(
            restore_completion(RestoreTrigger::Retry, &failed, GuardContext::Stop, false),
            RestoreCompletion::Block(GuardContext::Stop)
        );
        // A close requested during a stop restore that then fails blocks as exit.
        assert_eq!(
            restore_completion(RestoreTrigger::Stop, &failed, GuardContext::Stop, true),
            RestoreCompletion::Block(GuardContext::Exit)
        );
        assert_eq!(
            restore_completion(RestoreTrigger::Stop, &failed, GuardContext::Stop, false),
            RestoreCompletion::Block(GuardContext::Stop)
        );
    }

    #[test]
    fn toolchain_owns_proxy_counts_applied_modified_and_invalid_snapshots() {
        fn status(
            tool: Tool,
            state: ToolchainState,
            applied_proxy: Option<String>,
        ) -> ToolchainStatus {
            ToolchainStatus {
                tool,
                config_path: PathBuf::from("test-config"),
                state,
                applied_proxy,
                applied_source: None,
                observed_source: None,
                config_exists: false,
            }
        }
        assert!(!toolchain_owns_proxy(&[]));
        assert!(!toolchain_owns_proxy(&[status(
            Tool::Npm,
            ToolchainState::NotApplied,
            None
        )]));
        assert!(!toolchain_owns_proxy(&[status(
            Tool::Npm,
            ToolchainState::Applied,
            None
        )]));
        assert!(toolchain_owns_proxy(&[status(
            Tool::Git,
            ToolchainState::Applied,
            Some("http://127.0.0.1:31181".into())
        )]));
        assert!(toolchain_owns_proxy(&[status(
            Tool::Pip,
            ToolchainState::Modified,
            Some("http://127.0.0.1:31181".into())
        )]));
        assert!(toolchain_owns_proxy(&[status(
            Tool::YarnClassic,
            ToolchainState::Invalid("损坏".into()),
            None
        )]));
    }

    #[test]
    fn system_proxy_startup_result_reports_owned_legacy_and_failures() {
        let ok_status = Ok(system_proxy::SystemProxyStatus {
            supported: true,
            enabled: false,
            server: None,
            observed: None,
        });
        // Clean start: nothing owned and any existing notice stays untouched.
        let clean = SystemProxyStartupReport {
            compensation: Ok(false),
            status: ok_status.clone(),
            recoverable: Ok(None),
        };
        let (owned, notice) = system_proxy_startup_result(&clean, None);
        assert!(!owned);
        assert!(notice.is_none());

        // Completed compensation: warning combined with an existing notice.
        let compensated = SystemProxyStartupReport {
            compensation: Ok(true),
            status: ok_status.clone(),
            recoverable: Ok(None),
        };
        let (owned, notice) =
            system_proxy_startup_result(&compensated, Some(Notice::info("既有提示")));
        assert!(!owned);
        let notice = notice.unwrap();
        assert_eq!(notice.kind, NoticeKind::Warning);
        assert!(notice.text.contains("既有提示"));
        assert!(notice.text.contains("补偿"));

        // Legacy ownership record still pointing at this app.
        let legacy = SystemProxyStartupReport {
            compensation: Ok(false),
            status: ok_status.clone(),
            recoverable: Ok(Some("127.0.0.1:31181".into())),
        };
        let (owned, notice) = system_proxy_startup_result(&legacy, Some(Notice::info("既有提示")));
        assert!(owned);
        let notice = notice.unwrap();
        assert_eq!(notice.kind, NoticeKind::Error);
        assert!(notice.text.contains("127.0.0.1:31181"));

        // Failed compensation and failed ownership check both surface as errors.
        let failed = SystemProxyStartupReport {
            compensation: Err("损坏".into()),
            status: Err("status denied".into()),
            recoverable: Err("read denied".into()),
        };
        let (owned, notice) = system_proxy_startup_result(&failed, None);
        assert!(owned);
        let notice = notice.unwrap();
        assert_eq!(notice.kind, NoticeKind::Error);
        assert!(notice.text.contains("补偿记录尚未完成"));
        assert!(notice.text.contains("read denied"));
    }

    #[test]
    fn toolchain_ui_allows_one_active_action_and_discards_stale_results() {
        let mut ui = ToolchainUi::default();
        assert!(!ui.is_action_running());
        let first = ui.try_start_action().unwrap();
        assert!(ui.is_action_running());
        assert_eq!(
            ui.try_start_action(),
            None,
            "a second toolchain action while one is running must be refused"
        );
        assert!(
            !ui.finish_action(first + 1),
            "a result for an unknown id must be discarded"
        );
        assert!(
            ui.is_action_running(),
            "a stale result must not clear the active action"
        );
        assert!(ui.finish_action(first));
        assert!(!ui.is_action_running());

        let second = ui.try_start_action().unwrap();
        assert!(second > first);
        ui.abort_action(first);
        assert!(
            ui.is_action_running(),
            "aborting an old id must not clear a newer action"
        );
        ui.abort_action(second);
        assert!(!ui.is_action_running());
    }

    #[test]
    fn ca_reset_ui_allows_one_active_action_and_discards_stale_results() {
        let mut ui = CaResetUi::default();
        assert!(!ui.is_action_running());
        let first = ui.try_start_action().unwrap();
        assert!(ui.is_action_running());
        assert_eq!(
            ui.try_start_action(),
            None,
            "a second CA reset while one is running must be refused"
        );
        assert!(
            !ui.finish_action(first + 1),
            "a result for an unknown id must be discarded"
        );
        assert!(
            ui.is_action_running(),
            "a stale result must not clear the active action"
        );
        assert!(ui.finish_action(first));
        assert!(!ui.is_action_running());

        let second = ui.try_start_action().unwrap();
        assert!(second > first);
        ui.abort_action(first);
        assert!(
            ui.is_action_running(),
            "aborting an old id must not clear a newer action"
        );
        ui.abort_action(second);
        assert!(!ui.is_action_running());
    }

    #[test]
    fn toolchain_recovery_notice_merges_existing_error_and_replaces_other_notices() {
        let errors = vec!["npm：事务记录损坏".to_string()];
        let merged = toolchain_recovery_notice(Some(Notice::error("既有错误")), &errors);
        assert_eq!(merged.kind, NoticeKind::Error);
        assert!(merged.text.starts_with("既有错误；"), "{}", merged.text);
        assert!(
            merged
                .text
                .contains("检测到未完成的工具配置事务且无法自动恢复")
        );
        assert!(merged.text.contains("npm：事务记录损坏"));

        let replaced = toolchain_recovery_notice(Some(Notice::ok("既有成功")), &errors);
        assert_eq!(replaced.kind, NoticeKind::Error);
        assert!(!replaced.text.contains("既有成功"), "{}", replaced.text);
        assert!(replaced.text.contains("npm：事务记录损坏"));

        let fresh = toolchain_recovery_notice(None, &errors);
        assert_eq!(fresh.kind, NoticeKind::Error);
        assert!(fresh.text.contains("npm：事务记录损坏"));
    }

    #[test]
    fn proxy_start_notice_reports_success_and_failure_without_claiming_start() {
        let ok = proxy_start_notice(Ok("127.0.0.1:31181"));
        assert_eq!(ok.kind, NoticeKind::Ok);
        assert!(ok.text.contains("代理已启动，监听 127.0.0.1:31181"));

        let failed = proxy_start_notice(Err("无法监听 127.0.0.1:31181"));
        assert_eq!(failed.kind, NoticeKind::Error);
        assert!(failed.text.contains("启动失败"));
        assert!(failed.text.contains("无法监听"));
        assert!(!failed.text.contains("代理已启动"));
    }

    #[test]
    fn exit_waits_for_all_background_checks_and_actions() {
        assert!(!ExitBackground::default().must_wait());
        let blockers = [
            ExitBackground {
                system_proxy_loading: true,
                ..Default::default()
            },
            ExitBackground {
                toolchain_loading: true,
                ..Default::default()
            },
            ExitBackground {
                proxy_starting: true,
                ..Default::default()
            },
            ExitBackground {
                restore_running: true,
                ..Default::default()
            },
            ExitBackground {
                system_proxy_action_running: true,
                ..Default::default()
            },
            ExitBackground {
                toolchain_action_running: true,
                ..Default::default()
            },
        ];
        for blocker in blockers {
            assert!(blocker.must_wait(), "{blocker:?}");
        }
    }

    #[test]
    fn system_proxy_action_notices_distinguish_cancel_from_success_and_failure() {
        let ok = system_proxy_enable_notice("127.0.0.1:31181", false, &Ok(()), false);
        assert_eq!(ok.kind, NoticeKind::Ok);
        assert!(ok.text.contains("系统代理已设为 127.0.0.1:31181"));

        let cancelled = system_proxy_enable_notice(
            "127.0.0.1:31181",
            false,
            &Err("系统代理操作已取消，已停止执行后续步骤".into()),
            true,
        );
        assert_eq!(cancelled.kind, NoticeKind::Warning);
        assert!(cancelled.text.contains("系统代理设置已取消"));
        assert!(!cancelled.text.contains("代理已启动"));

        let started_cancelled = system_proxy_enable_notice(
            "127.0.0.1:31181",
            true,
            &Err("系统代理操作已取消，已停止执行后续步骤".into()),
            true,
        );
        assert_eq!(started_cancelled.kind, NoticeKind::Warning);
        assert!(
            started_cancelled
                .text
                .contains("代理已启动，但系统代理设置已取消")
        );

        let failed =
            system_proxy_enable_notice("127.0.0.1:31181", false, &Err("拒绝访问".into()), false);
        assert_eq!(failed.kind, NoticeKind::Error);
        assert!(failed.text.contains("设置系统代理失败"));

        let disabled = system_proxy_disable_notice(&Ok(()), false);
        assert_eq!(disabled.kind, NoticeKind::Ok);
        assert!(disabled.text.contains("恢复操作已完成"));
        assert!(!disabled.text.contains("已关闭"));

        let disable_cancelled =
            system_proxy_disable_notice(&Err("系统代理操作已取消".into()), true);
        assert_eq!(disable_cancelled.kind, NoticeKind::Warning);
        assert!(disable_cancelled.text.contains("恢复系统代理已取消"));
        assert!(disable_cancelled.text.contains("检查或重试"));

        let disable_failed = system_proxy_disable_notice(&Err("拒绝访问".into()), false);
        assert_eq!(disable_failed.kind, NoticeKind::Error);
        assert!(disable_failed.text.contains("恢复系统代理失败"));
    }
}
