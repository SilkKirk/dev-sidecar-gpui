//! Opt-in DNS preference and user-space upstream routing for a public DNS whitelist.
//!
//! Nothing here changes the operating system's DNS, hosts, registry, browser or
//! proxy settings. Probes and routes live only in process memory; a route is
//! used by the local proxy only after the user explicitly enables routing and
//! applies an unexpired candidate whose TLS certificate and HTTP response were verified.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::{IpAddr, SocketAddr},
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use rustls::pki_types::ServerName;
use tokio::{io::AsyncWriteExt, net::TcpStream, runtime::Builder, sync::watch, time::timeout};
use tokio_rustls::TlsConnector;

use crate::{
    config::DnsRoutingConfig,
    diagnostics::{
        DOH_PROVIDER_COUNT, DiagnosticStage, TcpCandidate, elapsed_ms, failed_doh_stage,
        probe_doh_provider, probe_system_dns_for, read_http_response, select_candidates,
        tls_connector,
    },
};

/// Default GitHub-related hosts. The config may replace or extend this list
/// with other validated public hostnames; IP literals and local names are
/// always rejected.
pub const ROUTING_TARGETS: &[&str] = &[
    "github.com",
    "api.github.com",
    "github.githubassets.com",
    "avatars.githubusercontent.com",
    "raw.githubusercontent.com",
    "objects.githubusercontent.com",
    "codeload.github.com",
];

pub const ROUTING_PORT: u16 = 443;
pub const MAX_ROUTING_CANDIDATES: usize = 4;
/// Probe reports are usable for applying a route for 30 minutes.
pub const PROBE_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_FALLBACK_EVENTS: usize = 32;
/// Only the HTTP response head is needed to prove the selected IP actually
/// returns application data; TLS handshakes alone can succeed on a stalled path.
const MAX_HTTP_PROBE_BYTES: usize = 16 * 1024;

/// Return the canonical whitelist entry for a normalized proxy host.
pub fn canonical_routing_target(host: &str) -> Option<&'static str> {
    let host = host.trim().trim_end_matches('.');
    ROUTING_TARGETS
        .iter()
        .copied()
        .find(|target| target.eq_ignore_ascii_case(host))
}

pub fn is_routing_target(host: &str) -> bool {
    canonical_routing_target(host).is_some()
}

/// Normalize and validate a user-configured DNS routing target.
///
/// Only public DNS hostnames are accepted. IP literals, single-label names,
/// and local/reserved suffixes are rejected so the configured whitelist cannot
/// turn the probe into a LAN scanner. Targets are still probed only on port
/// 443 and must pass TLS certificate and HTTP response verification.
pub fn normalize_routing_target(host: &str) -> Result<String> {
    let normalized = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty() || normalized.len() > 253 {
        bail!("DNS 路由目标长度无效");
    }
    if normalized.parse::<IpAddr>().is_ok() {
        bail!("DNS 路由目标不能是 IP 地址");
    }
    if normalized
        .chars()
        .any(|character| !character.is_ascii_alphanumeric() && character != '.' && character != '-')
    {
        bail!("DNS 路由目标包含无效字符");
    }
    let labels: Vec<&str> = normalized.split('.').collect();
    if labels.len() < 2 {
        bail!("DNS 路由目标必须是至少两段的公开域名");
    }
    for label in &labels {
        if label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-') {
            bail!("DNS 路由目标的域名标签无效");
        }
    }
    if labels
        .last()
        .is_some_and(|label| label.chars().all(|character| character.is_ascii_digit()))
    {
        bail!("DNS 路由目标不能是 IP 地址");
    }
    if matches!(normalized.as_str(), "localhost")
        || normalized.ends_with(".localhost")
        || normalized.ends_with(".local")
        || normalized.ends_with(".internal")
        || normalized.ends_with(".lan")
        || normalized.ends_with(".home.arpa")
        || normalized.ends_with(".arpa")
        || normalized.ends_with(".invalid")
        || normalized.ends_with(".test")
        || normalized.ends_with(".example")
    {
        bail!("DNS 路由目标不能是本地或保留域名");
    }
    Ok(normalized)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateProbe {
    pub address: IpAddr,
    pub tcp: TcpCandidate,
    pub tls_verified: bool,
    pub tls_latency_ms: Option<u64>,
    pub tls_error: Option<String>,
    /// A bounded HTTP/1.1 `HEAD /` response after the verified TLS handshake.
    /// This is required in addition to TLS verification before applying a route.
    pub http_verified: bool,
    pub http_status: Option<u16>,
    pub http_latency_ms: Option<u64>,
    pub http_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetProbeReport {
    pub target: String,
    pub port: u16,
    pub probed_at: Instant,
    pub total_ms: u64,
    pub system_dns: DiagnosticStage,
    pub doh: DiagnosticStage,
    pub candidates: Vec<CandidateProbe>,
    pub fastest_verified: Option<IpAddr>,
    pub fastest_tls_latency_ms: Option<u64>,
}

impl TargetProbeReport {
    pub fn best_verified(&self) -> Option<&CandidateProbe> {
        best_verified_candidate(&self.candidates)
    }

    pub fn is_expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.probed_at) > PROBE_CACHE_TTL
    }
}

fn best_verified_candidate(candidates: &[CandidateProbe]) -> Option<&CandidateProbe> {
    candidates
        .iter()
        .filter(|candidate| candidate.tls_verified && candidate.http_verified)
        .min_by_key(|candidate| candidate.tls_latency_ms.unwrap_or(u64::MAX))
}

fn incomplete_candidate(address: IpAddr, tcp: TcpCandidate) -> CandidateProbe {
    CandidateProbe {
        address,
        tcp,
        tls_verified: false,
        tls_latency_ms: None,
        tls_error: None,
        http_verified: false,
        http_status: None,
        http_latency_ms: None,
        http_error: None,
    }
}

async fn probe_candidate(
    address: IpAddr,
    target: &str,
    timeout_duration: Duration,
    connector: &TlsConnector,
) -> CandidateProbe {
    let tcp_started = Instant::now();
    let tcp = match timeout(
        timeout_duration,
        TcpStream::connect(SocketAddr::new(address, ROUTING_PORT)),
    )
    .await
    {
        Ok(Ok(stream)) => {
            let tcp = TcpCandidate {
                address,
                reachable: true,
                latency_ms: elapsed_ms(tcp_started),
                error: None,
            };
            let server_name = match ServerName::try_from(target.to_string()) {
                Ok(name) => name,
                Err(error) => {
                    let mut candidate = incomplete_candidate(address, tcp);
                    candidate.tls_error = Some(format!("无效的目标 TLS 主机名：{error}"));
                    return candidate;
                }
            };
            let tls_started = Instant::now();
            let tls = match timeout(timeout_duration, connector.connect(server_name, stream)).await
            {
                Ok(Ok(tls)) => tls,
                Ok(Err(error)) => {
                    let mut candidate = incomplete_candidate(address, tcp);
                    candidate.tls_error = Some(format!("TLS 握手或证书校验失败：{error}"));
                    return candidate;
                }
                Err(_) => {
                    let mut candidate = incomplete_candidate(address, tcp);
                    candidate.tls_error = Some(format!(
                        "TLS 握手超时（{} ms）",
                        timeout_duration.as_millis()
                    ));
                    return candidate;
                }
            };
            return verify_http_on_tls(
                address,
                target,
                tcp,
                elapsed_ms(tls_started),
                tls,
                timeout_duration,
            )
            .await;
        }
        Ok(Err(error)) => TcpCandidate {
            address,
            reachable: false,
            latency_ms: elapsed_ms(tcp_started),
            error: Some(error.to_string()),
        },
        Err(_) => TcpCandidate {
            address,
            reachable: false,
            latency_ms: elapsed_ms(tcp_started),
            error: Some(format!(
                "TCP 连接超时（{} ms）",
                timeout_duration.as_millis()
            )),
        },
    };
    incomplete_candidate(address, tcp)
}

async fn verify_http_on_tls(
    address: IpAddr,
    target: &str,
    tcp: TcpCandidate,
    tls_latency_ms: u64,
    mut tls: tokio_rustls::client::TlsStream<TcpStream>,
    timeout_duration: Duration,
) -> CandidateProbe {
    let request = format!(
        "HEAD / HTTP/1.1\r\nHost: {target}\r\nUser-Agent: dev-sidecar-gpui-dns-routing-probe\r\nAccept: */*\r\nConnection: close\r\n\r\n"
    );
    let http_started = Instant::now();
    let response = timeout(timeout_duration, async {
        tls.write_all(request.as_bytes())
            .await
            .context("发送 HTTP 校验请求失败")?;
        tls.flush().await.context("刷新 HTTP 校验请求失败")?;
        read_http_response(&mut tls, MAX_HTTP_PROBE_BYTES, false).await
    })
    .await;
    let http_latency_ms = elapsed_ms(http_started);
    match response {
        Ok(Ok(response)) if (200..600).contains(&response.status) => CandidateProbe {
            address,
            tcp,
            tls_verified: true,
            tls_latency_ms: Some(tls_latency_ms),
            tls_error: None,
            http_verified: true,
            http_status: Some(response.status),
            http_latency_ms: Some(http_latency_ms),
            http_error: None,
        },
        Ok(Ok(response)) => CandidateProbe {
            address,
            tcp,
            tls_verified: true,
            tls_latency_ms: Some(tls_latency_ms),
            tls_error: None,
            http_verified: false,
            http_status: Some(response.status),
            http_latency_ms: Some(http_latency_ms),
            http_error: Some(format!("HTTP 校验返回非最终响应状态 {}", response.status)),
        },
        Ok(Err(error)) => CandidateProbe {
            address,
            tcp,
            tls_verified: true,
            tls_latency_ms: Some(tls_latency_ms),
            tls_error: None,
            http_verified: false,
            http_status: None,
            http_latency_ms: Some(http_latency_ms),
            http_error: Some(format!("等待 HTTP 响应失败：{error:#}")),
        },
        Err(_) => CandidateProbe {
            address,
            tcp,
            tls_verified: true,
            tls_latency_ms: Some(tls_latency_ms),
            tls_error: None,
            http_verified: false,
            http_status: None,
            http_latency_ms: Some(http_latency_ms),
            http_error: Some(format!(
                "等待 HTTP 响应超时（{} ms）",
                timeout_duration.as_millis()
            )),
        },
    }
}

/// Candidate budget shared by all DNS sources for one routing probe.
///
/// The first successful DoH provider keeps priority, followed by system DNS.
/// When every candidate from those sources fails verification, leftover slots
/// let later DoH providers contribute different addresses without ever
/// exceeding [`MAX_ROUTING_CANDIDATES`] probes for the target.
#[derive(Default)]
struct CandidateBudget {
    attempted: Vec<IpAddr>,
}

impl CandidateBudget {
    fn is_full(&self) -> bool {
        self.attempted.len() >= MAX_ROUTING_CANDIDATES
    }

    fn probe_next(&mut self, primary: &[IpAddr], fallback: &[IpAddr]) -> Vec<IpAddr> {
        let remaining = MAX_ROUTING_CANDIDATES.saturating_sub(self.attempted.len());
        if remaining == 0 {
            return Vec::new();
        }
        let fresh_primary = primary
            .iter()
            .copied()
            .filter(|address| !self.attempted.contains(address))
            .collect::<Vec<_>>();
        let fresh_fallback = fallback
            .iter()
            .copied()
            .filter(|address| !self.attempted.contains(address))
            .collect::<Vec<_>>();
        let batch = select_candidates(&fresh_primary, &fresh_fallback, remaining);
        self.attempted.extend(batch.iter().copied());
        batch
    }
}

fn merge_doh_stage(slot: &mut Option<DiagnosticStage>, stage: DiagnosticStage) {
    let Some(existing) = slot.as_mut() else {
        *slot = Some(stage);
        return;
    };
    existing.summary.push('；');
    existing.summary.push_str(&stage.summary);
    existing.detail = match (existing.detail.take(), stage.detail) {
        (Some(left), Some(right)) => Some(format!("{left}；{right}")),
        (Some(left), None) => Some(left),
        (None, right) => right,
    };
    existing.latency_ms = existing
        .latency_ms
        .zip(stage.latency_ms)
        .map(|(left, right)| left.saturating_add(right));
}

/// Probe one configured public whitelist target. The target must pass
/// [`normalize_routing_target`]; callers are still responsible for checking
/// that it belongs to the active configured whitelist.
///
/// Providers are consulted in the fixed regional-first order. The first
/// successful provider plus system DNS normally settles the probe. Only when
/// none of those candidates passes both TLS and HTTP verification, and the
/// four-candidate budget still has room, are later DoH providers asked for
/// different addresses. A verified candidate always stops further queries.
pub async fn probe_target(target: &str, timeout_duration: Duration) -> Result<TargetProbeReport> {
    let canonical = normalize_routing_target(target)
        .with_context(|| format!("目标 `{target}` 不是可探测的公开 DNS 路由目标"))?;
    let started = Instant::now();
    let (system_dns, system_addresses) =
        probe_system_dns_for(&canonical, timeout_duration).await;
    let connector = tls_connector().context("无法初始化 DNS 路由探测的 TLS 客户端")?;
    let mut budget = CandidateBudget::default();
    let mut candidates = Vec::new();
    let mut doh_stage = None;
    let mut doh_errors = Vec::new();
    let doh_started = Instant::now();
    let mut system_considered = false;
    for index in 0..DOH_PROVIDER_COUNT {
        if budget.is_full() {
            break;
        }
        match probe_doh_provider(index, &canonical, timeout_duration).await {
            Ok((stage, addresses)) => {
                merge_doh_stage(&mut doh_stage, stage);
                let system_fallback: &[IpAddr] = if system_considered {
                    &[]
                } else {
                    &system_addresses
                };
                system_considered = true;
                for address in budget.probe_next(&addresses, system_fallback) {
                    candidates.push(
                        probe_candidate(address, &canonical, timeout_duration, &connector).await,
                    );
                }
                if best_verified_candidate(&candidates).is_some() {
                    break;
                }
            }
            Err(error) => doh_errors.push(error),
        }
    }
    if !system_considered && !budget.is_full() {
        for address in budget.probe_next(&[], &system_addresses) {
            candidates
                .push(probe_candidate(address, &canonical, timeout_duration, &connector).await);
        }
    }
    let doh = doh_stage.unwrap_or_else(|| failed_doh_stage(&doh_errors, elapsed_ms(doh_started)));
    let fastest = best_verified_candidate(&candidates)
        .map(|candidate| (candidate.address, candidate.tls_latency_ms));
    Ok(TargetProbeReport {
        target: canonical.to_string(),
        port: ROUTING_PORT,
        probed_at: started,
        total_ms: elapsed_ms(started),
        system_dns,
        doh,
        candidates,
        fastest_verified: fastest.map(|(address, _)| address),
        fastest_tls_latency_ms: fastest.and_then(|(_, latency_ms)| latency_ms),
    })
}

/// Probe every whitelist target with bounded target concurrency.
pub async fn probe_routing_targets(
    targets: &[String],
    timeout_duration: Duration,
    max_concurrent_targets: usize,
) -> Result<Vec<TargetProbeReport>> {
    let concurrency = max_concurrent_targets.clamp(1, 4);
    let mut reports = Vec::with_capacity(targets.len());
    for chunk in targets.chunks(concurrency) {
        let mut handles = Vec::with_capacity(chunk.len());
        for target in chunk {
            let target = target.clone();
            handles.push(tokio::spawn(async move {
                probe_target(&target, timeout_duration).await
            }));
        }
        for handle in handles {
            let report = handle
                .await
                .context("DNS 路由探测任务异常终止")?
                .context("DNS 路由目标探测失败")?;
            reports.push(report);
        }
    }
    Ok(reports)
}

/// Blocking wrapper for the GPUI worker thread. It never runs on the UI thread.
pub fn run_routing_probes_blocking(
    targets: &[String],
    timeout_duration: Duration,
    max_concurrent_targets: usize,
) -> Result<Vec<TargetProbeReport>> {
    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("ds-dns-routing")
        .enable_all()
        .build()
        .context("无法创建 DNS 路由探测运行时")?;
    runtime.block_on(probe_routing_targets(
        targets,
        timeout_duration,
        max_concurrent_targets,
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedRoute {
    pub target: String,
    pub ip: IpAddr,
    pub tls_latency_ms: u64,
    /// Probe start time this route was verified at; routes expire after
    /// [`PROBE_CACHE_TTL`] even if auto-refresh has not run yet.
    pub verified_at: Instant,
}

impl AppliedRoute {
    pub fn is_expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.verified_at) > PROBE_CACHE_TTL
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedRoute {
    pub target: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyOutcome {
    pub applied: Vec<AppliedRoute>,
    pub skipped: Vec<SkippedRoute>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteFallback {
    pub target: String,
    pub ip: IpAddr,
    pub reason: String,
    pub at: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsRoutingSnapshot {
    pub enabled: bool,
    pub auto_refresh: bool,
    pub refresh_interval_secs: u64,
    pub probe_timeout_ms: u64,
    pub max_concurrent_targets: usize,
    pub targets: Vec<String>,
    pub routes: Vec<AppliedRoute>,
    pub reports: Vec<TargetProbeReport>,
    pub last_fallback: Option<RouteFallback>,
}

struct RouterState {
    config: DnsRoutingConfig,
    reports: HashMap<String, TargetProbeReport>,
    routes: HashMap<String, AppliedRoute>,
    /// Targets the user explicitly applied and has not withdrawn. Intent
    /// survives a single failed connection and auto-refresh withdrawals, so a
    /// later verified candidate can restore the route without another click.
    armed_targets: HashSet<String>,
    next_refresh: Option<Instant>,
    last_fallback: Option<RouteFallback>,
    fallback_events: VecDeque<RouteFallback>,
}

#[derive(Debug, Clone, Copy)]
struct AutoRefreshPlan {
    timeout: Duration,
    max_concurrent: usize,
    targets: Vec<String>,
}

/// Shared in-memory routing state used by both the UI and the proxy runtime.
pub struct DnsRouter {
    state: RwLock<RouterState>,
    generation_tx: watch::Sender<u64>,
}

impl Default for DnsRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl DnsRouter {
    pub fn new() -> Self {
        let (generation_tx, _) = watch::channel(0u64);
        Self {
            state: RwLock::new(RouterState {
                config: DnsRoutingConfig::default(),
                reports: HashMap::new(),
                routes: HashMap::new(),
                armed_targets: HashSet::new(),
                next_refresh: None,
                last_fallback: None,
                fallback_events: VecDeque::new(),
            }),
            generation_tx,
        }
    }

    /// Update runtime switches. Disabling routing immediately clears routes.
    /// Enabling auto-refresh makes the next refresh due immediately.
    pub fn configure(&self, config: &DnsRoutingConfig) {
        let mut normalized = config.clone();
        normalized.targets = config.normalized_targets().unwrap_or_else(|_| {
            DnsRoutingConfig::default().targets
        });
        let now = Instant::now();
        let changed = {
            let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
            if state.config == normalized {
                return;
            }
            let was_active = state.config.enabled && state.config.auto_refresh;
            state.config = normalized;
            if !state.config.enabled {
                state.routes.clear();
                state.armed_targets.clear();
                state.last_fallback = None;
                state.next_refresh = None;
            } else if !state.config.auto_refresh {
                state.next_refresh = None;
            } else if !was_active || state.next_refresh.is_none() {
                state.next_refresh = Some(now);
            }
            true
        };
        if changed {
            self.generation_tx.send_modify(|generation| {
                *generation = generation.wrapping_add(1);
            });
        }
    }

    fn subscribe_config_changes(&self) -> watch::Receiver<u64> {
        self.generation_tx.subscribe()
    }

    /// Return the configured canonical target for a host, if it is in the
    /// current public whitelist. The host is normalized the same way as the
    /// configuration values.
    pub fn canonical_target(&self, host: &str) -> Option<String> {
        let normalized = normalize_routing_target(host).ok()?;
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        state
            .config
            .targets
            .iter()
            .find(|target| *target == &normalized)
            .cloned()
    }

    /// Cache one fresh probe report. Non-whitelist reports are rejected.
    pub fn record_report(&self, report: TargetProbeReport) -> Result<()> {
        let normalized = normalize_routing_target(&report.target)
            .with_context(|| format!("目标 `{}` 不是可探测的公开 DNS 路由目标", report.target))?;
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        let Some(canonical) = state
            .config
            .targets
            .iter()
            .find(|target| *target == &normalized)
            .cloned()
        else {
            bail!("目标 `{}` 不在当前 DNS 路由白名单内", report.target);
        };
        let mut report = report;
        report.target = canonical.clone();
        state.reports.insert(canonical, report);
        Ok(())
    }

    pub fn record_reports(&self, reports: Vec<TargetProbeReport>) -> Result<()> {
        for report in reports {
            self.record_report(report)?;
        }
        Ok(())
    }

    /// Apply the fastest candidate that passed both TLS and HTTP verification
    /// for each whitelist target with a fresh report. Any target without one is left unapplied and previous
    /// routes are removed so the UI never shows an unverified IP as applied.
    pub fn apply_fastest(&self, now: Instant) -> Result<ApplyOutcome> {
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        if !state.config.enabled {
            bail!("请先开启 DNS 优选路由，再应用最快 IP");
        }
        let mut new_routes = HashMap::new();
        let mut outcome = ApplyOutcome::default();
        let targets = state.config.targets.clone();
        for target in &targets {
            let Some(report) = state.reports.get(target) else {
                outcome.skipped.push(SkippedRoute {
                    target: target.clone(),
                    reason: "尚未测速".to_string(),
                });
                continue;
            };
            if report.is_expired(now) {
                outcome.skipped.push(SkippedRoute {
                    target: target.clone(),
                    reason: "测速结果已过期，请重新测速".to_string(),
                });
                continue;
            }
            let Some(best) = report.best_verified() else {
                outcome.skipped.push(SkippedRoute {
                    target: target.clone(),
                    reason: "没有同时通过 TLS 与 HTTP 响应校验的候选 IP".to_string(),
                });
                continue;
            };
            let route = AppliedRoute {
                target: target.clone(),
                ip: best.address,
                tls_latency_ms: best.tls_latency_ms.unwrap_or(0),
                verified_at: report.probed_at,
            };
            new_routes.insert(target.clone(), route.clone());
            outcome.applied.push(route);
        }
        state.routes = new_routes;
        state.armed_targets = state.routes.keys().cloned().collect();
        clear_recovered_fallback(&mut state);
        Ok(outcome)
    }

    /// Remove all applied routes and the user's apply intent. This never
    /// touches the operating system's DNS.
    pub fn clear_routes(&self) -> usize {
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        let cleared = state.routes.len();
        state.routes.clear();
        state.armed_targets.clear();
        state.last_fallback = None;
        cleared
    }

    /// The selected route for an exact whitelist target, if routing is enabled.
    pub fn route_for(&self, target: &str) -> Option<AppliedRoute> {
        self.route_for_at(target, Instant::now())
    }

    /// Deterministic variant of [`Self::route_for`] for fake-clock tests.
    pub fn route_for_at(&self, target: &str, now: Instant) -> Option<AppliedRoute> {
        let canonical = normalize_routing_target(target).ok()?;
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        if !state.config.enabled || !state.config.targets.contains(&canonical) {
            return None;
        }
        let route = state.routes.get(&canonical)?;
        if route.is_expired(now) {
            None
        } else {
            Some(route.clone())
        }
    }

    /// Evict a failed route and queue a visible fallback event. Returns the
    /// event only when the failing IP is still the applied route. The target
    /// stays armed so auto-refresh may restore it with a later verified IP.
    pub fn route_failed(&self, target: &str, ip: IpAddr, reason: &str) -> Option<RouteFallback> {
        let canonical = normalize_routing_target(target).ok()?;
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        if !state.config.enabled
            || !state.config.targets.contains(&canonical)
            || !state
                .routes
                .get(&canonical)
                .is_some_and(|route| route.ip == ip)
        {
            return None;
        }
        state.routes.remove(&canonical);
        let event = RouteFallback {
            target: canonical,
            ip,
            reason: reason.chars().take(240).collect(),
            at: Instant::now(),
        };
        state.last_fallback = Some(event.clone());
        state.fallback_events.push_back(event.clone());
        while state.fallback_events.len() > MAX_FALLBACK_EVENTS {
            state.fallback_events.pop_front();
        }
        Some(event)
    }

    /// Whether auto-refresh is currently expected to restore this target's
    /// route after eviction. Requires enabled routing, auto-refresh on, and a
    /// still-armed target with no unexpired active route.
    pub fn pending_auto_restore(&self, target: &str) -> bool {
        let Ok(canonical) = normalize_routing_target(target) else {
            return false;
        };
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        if !state.config.enabled
            || !state.config.auto_refresh
            || !state.config.targets.contains(&canonical)
        {
            return false;
        }
        state.armed_targets.contains(&canonical)
            && !state
                .routes
                .get(&canonical)
                .is_some_and(|route| !route.is_expired(Instant::now()))
    }

    pub fn drain_fallback_events(&self) -> Vec<RouteFallback> {
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        state.fallback_events.drain(..).collect()
    }

    pub fn snapshot(&self) -> DnsRoutingSnapshot {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let targets = state.config.targets.clone();
        let reports = targets
            .iter()
            .filter_map(|target| state.reports.get(target).cloned())
            .collect();
        let routes = targets
            .iter()
            .filter_map(|target| state.routes.get(target).cloned())
            .filter(|route| !route.is_expired(now))
            .collect();
        DnsRoutingSnapshot {
            enabled: state.config.enabled,
            auto_refresh: state.config.auto_refresh,
            refresh_interval_secs: state.config.refresh_interval_secs,
            probe_timeout_ms: state.config.probe_timeout_ms,
            max_concurrent_targets: state.config.max_concurrent_targets,
            targets,
            routes,
            reports,
            last_fallback: state.last_fallback.clone(),
        }
    }

    fn auto_refresh_wait(&self, now: Instant) -> Option<Duration> {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        if !state.config.enabled || !state.config.auto_refresh {
            return None;
        }
        Some(
            state
                .next_refresh
                .map_or(Duration::ZERO, |due| due.saturating_duration_since(now)),
        )
    }

    fn begin_auto_refresh(&self, now: Instant) -> Option<AutoRefreshPlan> {
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        if !state.config.enabled || !state.config.auto_refresh {
            return None;
        }
        let interval = Duration::from_secs(state.config.refresh_interval_secs);
        state.next_refresh = Some(now + interval);
        Some(AutoRefreshPlan {
            timeout: Duration::from_millis(state.config.probe_timeout_ms),
            max_concurrent: state.config.max_concurrent_targets,
            targets: state.config.targets.clone(),
        })
    }

    /// Apply auto-refresh reports. Targets the user explicitly applied are
    /// restored when a fresh report contains a TLS+HTTP verified candidate,
    /// even if an earlier failure evicted the active route. Armed targets with
    /// an active route but no fresh verified candidate are withdrawn with a
    /// visible fallback event instead of keeping a stale IP. Targets never
    /// applied by the user are only cached, never routed.
    fn apply_auto_reports(&self, reports: Vec<TargetProbeReport>) -> usize {
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        if !state.config.enabled || !state.config.auto_refresh {
            return 0;
        }
        let mut updated = 0usize;
        let mut refreshed = HashSet::new();
        for mut report in reports {
            let Ok(normalized) = normalize_routing_target(&report.target) else {
                continue;
            };
            let Some(canonical) = state
                .config
                .targets
                .iter()
                .find(|target| *target == &normalized)
                .cloned()
            else {
                continue;
            };
            let best = report.best_verified().map(|candidate| AppliedRoute {
                target: canonical.clone(),
                ip: candidate.address,
                tls_latency_ms: candidate.tls_latency_ms.unwrap_or(0),
                verified_at: report.probed_at,
            });
            refreshed.insert(canonical.clone());
            report.target = canonical.clone();
            state.reports.insert(canonical.clone(), report);
            if !state.armed_targets.contains(&canonical) {
                continue;
            }
            match (state.routes.get(&canonical).cloned(), best) {
                (_, Some(route)) => {
                    let changed = state
                        .routes
                        .get(&canonical)
                        .is_none_or(|existing| existing.ip != route.ip);
                    state.routes.insert(canonical.clone(), route);
                    if changed {
                        updated += 1;
                    }
                    clear_fallback_for(&mut state, &canonical);
                }
                (Some(existing), None) => {
                    state.routes.remove(&canonical);
                    push_fallback(
                        &mut state,
                        &canonical,
                        existing.ip,
                        "自动刷新未找到同时通过 TLS 与 HTTP 校验的候选 IP",
                    );
                }
                // Already evicted and still armed: wait for a later refresh
                // instead of emitting the same fallback event every round.
                (None, None) => {}
            }
        }
        let missing = state
            .armed_targets
            .iter()
            .filter(|target| !refreshed.contains(target.as_str()))
            .filter_map(|target| {
                state
                    .routes
                    .get(target)
                    .map(|route| (target.clone(), route.ip))
            })
            .collect::<Vec<_>>();
        for (target, ip) in missing {
            state.routes.remove(&target);
            push_fallback(&mut state, &target, ip, "自动刷新未返回该目标的测速结果");
        }
        updated
    }

    /// Auto-refresh failed before producing reports. Withdraw all applied
    /// routes so no stale IP is presented as verified, and record each removal
    /// as a visible fallback event. Armed targets remain armed for a later
    /// successful refresh; an explicit restore or disabling routing withdraws
    /// them.
    pub fn invalidate_auto_refresh(&self, reason: &str) -> usize {
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        if !state.config.enabled || !state.config.auto_refresh {
            return 0;
        }
        let mut removed = Vec::new();
        let targets = state.config.targets.clone();
        for target in &targets {
            if let Some(route) = state.routes.remove(target) {
                removed.push((target.clone(), route.ip));
            }
        }
        let reason = format!("自动刷新失败：{reason}");
        for (target, ip) in &removed {
            push_fallback(&mut state, target, *ip, &reason);
        }
        removed.len()
    }
}

/// Clear the "most recent fallback" banner once the affected target has a
/// verified active route again. The bounded event history is left untouched.
fn clear_fallback_for(state: &mut RouterState, target: &str) {
    if state
        .last_fallback
        .as_ref()
        .is_some_and(|fallback| fallback.target == target)
    {
        state.last_fallback = None;
    }
}

fn clear_recovered_fallback(state: &mut RouterState) {
    if state
        .last_fallback
        .as_ref()
        .is_some_and(|fallback| state.routes.contains_key(&fallback.target))
    {
        state.last_fallback = None;
    }
}

fn push_fallback(state: &mut RouterState, target: &str, ip: IpAddr, reason: &str) {
    let event = RouteFallback {
        target: target.to_string(),
        ip,
        reason: reason.chars().take(240).collect(),
        at: Instant::now(),
    };
    state.last_fallback = Some(event.clone());
    state.fallback_events.push_back(event);
    while state.fallback_events.len() > MAX_FALLBACK_EVENTS {
        state.fallback_events.pop_front();
    }
}

/// Background task owned by the proxy runtime. It is woken by config changes,
/// waits until auto-refresh is due, and cancels an in-flight probe if any
/// switch changes. Dropping the runtime aborts it on stop/exit.
pub async fn run_auto_refresh_loop(router: Arc<DnsRouter>) {
    let mut changes = router.subscribe_config_changes();
    loop {
        let Some(wait) = router.auto_refresh_wait(Instant::now()) else {
            if changes.changed().await.is_err() {
                return;
            }
            continue;
        };
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            changed = changes.changed() => {
                if changed.is_err() {
                    return;
                }
                continue;
            }
        }
        let Some(plan) = router.begin_auto_refresh(Instant::now()) else {
            continue;
        };
        let probe = probe_routing_targets(&plan.targets, plan.timeout, plan.max_concurrent);
        tokio::select! {
            result = probe => {
                match result {
                    Ok(reports) => {
                        let _ = router.apply_auto_reports(reports);
                    }
                    Err(error) => {
                        let cleared = router.invalidate_auto_refresh(&format!("{error:#}"));
                        eprintln!(
                            "[ds-dns-routing] 自动刷新失败，已撤下 {cleared} 条优选路由: {error:#}"
                        );
                    }
                }
            }
            changed = changes.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::{CheckStatus, DiagnosticStageKind};

    fn stage(kind: DiagnosticStageKind) -> DiagnosticStage {
        DiagnosticStage {
            kind,
            status: CheckStatus::Passed,
            summary: "test".into(),
            detail: None,
            latency_ms: Some(1),
        }
    }

    fn candidate(address: &str, tcp_ms: u64, tls_ms: Option<u64>) -> CandidateProbe {
        let address = address.parse::<IpAddr>().unwrap();
        CandidateProbe {
            address,
            tcp: TcpCandidate {
                address,
                reachable: true,
                latency_ms: tcp_ms,
                error: None,
            },
            tls_verified: tls_ms.is_some(),
            tls_latency_ms: tls_ms,
            tls_error: tls_ms.is_none().then_some("证书校验失败".to_string()),
            http_verified: tls_ms.is_some(),
            http_status: tls_ms.map(|_| 200),
            http_latency_ms: tls_ms.map(|latency| latency + 10),
            http_error: tls_ms
                .is_none()
                .then_some("TLS 未建立，未发送 HTTP 请求".to_string()),
        }
    }

    fn report(
        target: &str,
        candidates: Vec<CandidateProbe>,
        probed_at: Instant,
    ) -> TargetProbeReport {
        let fastest = best_verified_candidate(&candidates);
        TargetProbeReport {
            target: target.to_string(),
            port: ROUTING_PORT,
            probed_at,
            total_ms: 10,
            system_dns: stage(DiagnosticStageKind::SystemDns),
            doh: stage(DiagnosticStageKind::Doh),
            fastest_verified: fastest.map(|candidate| candidate.address),
            fastest_tls_latency_ms: fastest.and_then(|candidate| candidate.tls_latency_ms),
            candidates,
        }
    }

    fn enabled_router() -> DnsRouter {
        let router = DnsRouter::new();
        router.configure(&DnsRoutingConfig {
            enabled: true,
            ..DnsRoutingConfig::default()
        });
        router
    }

    fn ipv4(address: &str) -> IpAddr {
        address.parse().unwrap()
    }

    #[test]
    fn candidate_budget_backfills_from_a_later_doh_provider() {
        let mut budget = CandidateBudget::default();
        let first = budget.probe_next(&[ipv4("57.155.223.240")], &[ipv4("57.155.223.240")]);
        assert_eq!(first, vec![ipv4("57.155.223.240")]);
        assert!(!budget.is_full());

        let second = budget.probe_next(&[ipv4("20.205.243.166")], &[ipv4("57.155.223.240")]);
        assert_eq!(second, vec![ipv4("20.205.243.166")]);
        assert!(!budget.is_full());
        let remaining = budget.probe_next(&[ipv4("20.205.243.170"), ipv4("20.205.243.171")], &[]);
        assert_eq!(
            remaining,
            vec![ipv4("20.205.243.170"), ipv4("20.205.243.171")]
        );
        assert!(budget.is_full());
        assert!(budget.probe_next(&[ipv4("20.205.243.172")], &[]).is_empty());
    }

    #[test]
    fn candidate_budget_is_ipv4_first_deduplicated_and_bounded() {
        let mut budget = CandidateBudget::default();
        let first = budget.probe_next(
            &[ipv4("2606:50c0:8000::153"), ipv4("140.82.112.4")],
            &[
                ipv4("140.82.112.4"),
                ipv4("140.82.113.4"),
                ipv4("2606:50c0:8001::153"),
            ],
        );
        assert_eq!(
            first,
            vec![
                ipv4("140.82.112.4"),
                ipv4("140.82.113.4"),
                ipv4("2606:50c0:8000::153"),
                ipv4("2606:50c0:8001::153"),
            ]
        );
        assert!(budget.is_full());
    }

    #[test]
    fn merged_doh_stage_lists_every_provider_that_supplied_candidates() {
        let mut slot = None;
        for (name, detail, latency) in [
            ("阿里云公共 DNS", "阿里云地址", 12),
            ("DNSPod DoH", "DNSPod 地址", 30),
        ] {
            merge_doh_stage(
                &mut slot,
                DiagnosticStage {
                    kind: DiagnosticStageKind::Doh,
                    status: CheckStatus::Passed,
                    summary: format!("{name} 解析到 1 个 A 记录"),
                    detail: Some(detail.to_string()),
                    latency_ms: Some(latency),
                },
            );
        }
        let merged = slot.unwrap();
        assert!(merged.summary.contains("阿里云公共 DNS"));
        assert!(merged.summary.contains("DNSPod DoH"));
        assert_eq!(merged.detail.as_deref(), Some("阿里云地址；DNSPod 地址"));
        assert_eq!(merged.latency_ms, Some(42));
    }

    #[test]
    fn whitelist_is_exact_case_insensitive_and_rejects_arbitrary_hosts() {
        assert_eq!(canonical_routing_target("github.com"), Some("github.com"));
        assert_eq!(
            canonical_routing_target("API.GITHUB.COM."),
            Some("api.github.com")
        );
        assert!(!is_routing_target("evil.example"));
        assert!(!is_routing_target("github.com.evil.example"));
        assert!(!is_routing_target(""));
        assert_eq!(ROUTING_TARGETS.len(), 7);
    }

    #[test]
    fn configured_targets_replace_the_default_whitelist() {
        let router = DnsRouter::new();
        router.configure(&DnsRoutingConfig {
            enabled: true,
            targets: vec!["Example.COM.".into()],
            ..DnsRoutingConfig::default()
        });
        assert_eq!(
            router.canonical_target("example.com"),
            Some("example.com".to_string())
        );
        assert_eq!(router.canonical_target("github.com"), None);
        assert_eq!(
            router.snapshot().targets,
            vec!["example.com".to_string()]
        );

        let report = TargetProbeReport {
            target: "example.com".into(),
            port: ROUTING_PORT,
            probed_at: Instant::now(),
            total_ms: 1,
            system_dns: stage(DiagnosticStageKind::SystemDns),
            doh: stage(DiagnosticStageKind::Doh),
            candidates: Vec::new(),
            fastest_verified: None,
            fastest_tls_latency_ms: None,
        };
        router.record_report(report.clone()).unwrap();
        assert!(
            router
                .record_report(TargetProbeReport {
                    target: "github.com".into(),
                    ..report
                })
                .is_err()
        );
    }

    #[test]
    fn public_target_normalization_rejects_local_and_ip_literals() {
        assert_eq!(
            normalize_routing_target(" Example.COM. ").unwrap(),
            "example.com"
        );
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
            assert!(
                normalize_routing_target(target).is_err(),
                "target should be rejected: {target}"
            );
        }
    }

    #[test]
    fn best_verified_candidate_ignores_faster_tcp_only_and_tls_failures() {
        let candidates = vec![
            candidate("140.82.112.4", 5, None),
            candidate("140.82.113.4", 20, Some(120)),
            candidate("140.82.114.4", 15, Some(60)),
        ];
        let best = best_verified_candidate(&candidates).unwrap();
        assert_eq!(best.address, "140.82.114.4".parse::<IpAddr>().unwrap());
        assert_eq!(best.tls_latency_ms, Some(60));
    }

    #[test]
    fn best_verified_candidate_ignores_tls_success_without_http_response() {
        let mut stalled = candidate("140.82.112.4", 5, Some(20));
        stalled.http_verified = false;
        stalled.http_status = None;
        stalled.http_latency_ms = Some(3_000);
        stalled.http_error = Some("等待 HTTP 响应超时（3000 ms）".to_string());
        let candidates = vec![stalled, candidate("140.82.113.4", 20, Some(120))];
        let best = best_verified_candidate(&candidates).unwrap();
        assert_eq!(best.address, "140.82.113.4".parse::<IpAddr>().unwrap());
        assert!(best.http_verified);
        assert_eq!(best.http_status, Some(200));

        let router = enabled_router();
        let now = Instant::now();
        router
            .record_report(report("github.com", candidates, now))
            .unwrap();
        let outcome = router.apply_fastest(now).unwrap();
        assert_eq!(outcome.applied.len(), 1);
        assert_eq!(
            outcome.applied[0].ip,
            "140.82.113.4".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn applying_requires_enabled_router_fresh_report_and_verified_tls() {
        let router = DnsRouter::new();
        let now = Instant::now();
        router
            .record_report(report(
                "github.com",
                vec![candidate("140.82.112.4", 5, Some(60))],
                now,
            ))
            .unwrap();
        assert!(router.apply_fastest(now).is_err());
        assert!(router.route_for("github.com").is_none());

        router.configure(&DnsRoutingConfig {
            enabled: true,
            ..DnsRoutingConfig::default()
        });
        router
            .record_report(report(
                "api.github.com",
                vec![candidate("140.82.113.4", 5, None)],
                now,
            ))
            .unwrap();
        let outcome = router.apply_fastest(now).unwrap();
        assert_eq!(outcome.applied.len(), 1);
        assert_eq!(outcome.applied[0].target, "github.com");
        assert!(
            outcome
                .skipped
                .iter()
                .any(|skipped| skipped.target == "api.github.com"
                    && skipped.reason.contains("TLS"))
        );
        assert!(router.route_for("api.github.com").is_none());
        assert_eq!(
            router.route_for("github.com").unwrap().ip,
            "140.82.112.4".parse::<IpAddr>().unwrap()
        );
        assert!(router.route_for("evil.example").is_none());
    }

    #[test]
    fn expired_reports_are_skipped_and_disable_clears_routes() {
        let router = enabled_router();
        let now = Instant::now();
        let old = now - PROBE_CACHE_TTL - Duration::from_secs(1);
        router
            .record_report(report(
                "github.com",
                vec![candidate("140.82.112.4", 5, Some(60))],
                old,
            ))
            .unwrap();
        let outcome = router.apply_fastest(now).unwrap();
        assert!(outcome.applied.is_empty());
        assert!(
            outcome
                .skipped
                .iter()
                .any(|skipped| skipped.target == "github.com" && skipped.reason.contains("过期"))
        );
        assert!(router.route_for("github.com").is_none());

        router
            .record_report(report(
                "github.com",
                vec![candidate("140.82.112.4", 5, Some(60))],
                now,
            ))
            .unwrap();
        assert_eq!(router.apply_fastest(now).unwrap().applied.len(), 1);
        router.configure(&DnsRoutingConfig::default());
        assert!(router.route_for("github.com").is_none());
    }

    #[test]
    fn route_failure_evicts_once_and_emits_visible_fallback_event() {
        let router = enabled_router();
        let now = Instant::now();
        router
            .record_report(report(
                "github.com",
                vec![candidate("140.82.112.4", 5, Some(60))],
                now,
            ))
            .unwrap();
        router.apply_fastest(now).unwrap();
        let ip = "140.82.112.4".parse::<IpAddr>().unwrap();
        let event = router.route_failed("github.com", ip, "连接超时").unwrap();
        assert_eq!(event.target, "github.com");
        assert!(router.route_for("github.com").is_none());
        assert!(router.route_failed("github.com", ip, "再次失败").is_none());
        let events = router.drain_fallback_events();
        assert_eq!(events.len(), 1);
        assert!(events[0].reason.contains("连接超时"));
        assert!(router.drain_fallback_events().is_empty());
        assert!(router.snapshot().last_fallback.is_some());
    }

    #[test]
    fn auto_refresh_is_due_only_when_enabled_and_only_updates_user_applied_routes() {
        let router = enabled_router();
        let now = Instant::now();
        assert!(router.auto_refresh_wait(now).is_none());
        router.configure(&DnsRoutingConfig {
            enabled: true,
            auto_refresh: true,
            refresh_interval_secs: 60,
            ..DnsRoutingConfig::default()
        });
        let just_after_configure = Instant::now();
        assert!(
            router
                .auto_refresh_wait(just_after_configure)
                .is_some_and(|wait| wait <= Duration::from_secs(1))
        );
        let plan = router.begin_auto_refresh(now).unwrap();
        assert_eq!(plan.timeout, Duration::from_millis(3_000));
        assert_eq!(plan.max_concurrent, 2);
        assert_eq!(
            router.auto_refresh_wait(now + Duration::from_secs(30)),
            Some(Duration::from_secs(30))
        );

        let new_report = report(
            "github.com",
            vec![candidate("140.82.113.4", 5, Some(80))],
            now,
        );
        let other_report = report(
            "api.github.com",
            vec![candidate("140.82.114.4", 5, Some(80))],
            now,
        );
        let updated = router.apply_auto_reports(vec![new_report, other_report]);
        assert_eq!(updated, 0);
        assert!(router.route_for("github.com").is_none());
        assert!(router.route_for("api.github.com").is_none());

        router.configure(&DnsRoutingConfig {
            enabled: true,
            ..DnsRoutingConfig::default()
        });
        router
            .record_report(report(
                "github.com",
                vec![candidate("140.82.112.4", 5, Some(60))],
                now,
            ))
            .unwrap();
        router.apply_fastest(now).unwrap();
        router.configure(&DnsRoutingConfig {
            enabled: true,
            auto_refresh: true,
            ..DnsRoutingConfig::default()
        });
        let updated = router.apply_auto_reports(vec![report(
            "github.com",
            vec![candidate("140.82.113.4", 5, Some(80))],
            now,
        )]);
        assert_eq!(updated, 1);
        assert!(router.route_for("api.github.com").is_none());
        assert_eq!(
            router.route_for("github.com").unwrap().ip,
            "140.82.113.4".parse::<IpAddr>().unwrap()
        );
        router.configure(&DnsRoutingConfig {
            enabled: true,
            auto_refresh: false,
            ..DnsRoutingConfig::default()
        });
        assert!(router.auto_refresh_wait(now).is_none());
        assert!(router.route_for("github.com").is_some());
    }

    #[test]
    fn auto_refresh_restores_an_evicted_applied_route_and_clears_fallback_banner() {
        let router = enabled_router();
        let now = Instant::now();
        for target in ["github.com", "api.github.com"] {
            router
                .record_report(report(
                    target,
                    vec![candidate("140.82.112.4", 5, Some(60))],
                    now,
                ))
                .unwrap();
        }
        assert_eq!(router.apply_fastest(now).unwrap().applied.len(), 2);
        router.configure(&DnsRoutingConfig {
            enabled: true,
            auto_refresh: true,
            ..DnsRoutingConfig::default()
        });
        let failed_ip = ipv4("140.82.112.4");
        let event = router
            .route_failed("github.com", failed_ip, "上游 TLS 握手被重置")
            .unwrap();
        assert_eq!(event.target, "github.com");
        assert!(router.route_for("github.com").is_none());
        assert!(router.pending_auto_restore("github.com"));
        assert!(!router.pending_auto_restore("api.github.com"));

        // A target that was never applied must not become routed just because
        // a refreshed report now contains a verified candidate.
        let updated = router.apply_auto_reports(vec![
            report(
                "github.com",
                vec![candidate("140.82.113.4", 4, Some(55))],
                now,
            ),
            report(
                "api.github.com",
                vec![candidate("140.82.112.4", 5, Some(60))],
                now,
            ),
            report(
                "codeload.github.com",
                vec![candidate("140.82.114.4", 3, Some(50))],
                now,
            ),
        ]);
        assert_eq!(updated, 1);
        assert_eq!(
            router.route_for("github.com").unwrap().ip,
            ipv4("140.82.113.4")
        );
        assert!(router.route_for("codeload.github.com").is_none());
        assert!(router.route_for("api.github.com").is_some());
        assert!(!router.pending_auto_restore("github.com"));
        assert!(!router.pending_auto_restore("codeload.github.com"));
        assert!(router.snapshot().last_fallback.is_none());
    }

    #[test]
    fn evicted_route_intent_survives_refresh_rounds_without_a_verified_candidate() {
        let router = enabled_router();
        let now = Instant::now();
        router
            .record_report(report(
                "github.com",
                vec![candidate("140.82.112.4", 5, Some(60))],
                now,
            ))
            .unwrap();
        router.apply_fastest(now).unwrap();
        router.configure(&DnsRoutingConfig {
            enabled: true,
            auto_refresh: true,
            ..DnsRoutingConfig::default()
        });
        router
            .route_failed("github.com", ipv4("140.82.112.4"), "远程主机重置连接")
            .unwrap();
        let events_after_failure = router.drain_fallback_events();
        assert_eq!(events_after_failure.len(), 1);

        let updated = router.apply_auto_reports(vec![report(
            "github.com",
            vec![candidate("57.155.223.240", 3000, None)],
            now,
        )]);
        assert_eq!(updated, 0);
        assert!(router.route_for("github.com").is_none());
        assert!(router.pending_auto_restore("github.com"));
        assert!(router.drain_fallback_events().is_empty());
        assert_eq!(
            router.snapshot().last_fallback.unwrap().reason,
            "远程主机重置连接"
        );

        let updated = router.apply_auto_reports(vec![report(
            "github.com",
            vec![candidate("20.205.243.166", 4, Some(70))],
            now,
        )]);
        assert_eq!(updated, 1);
        assert_eq!(
            router.route_for("github.com").unwrap().ip,
            ipv4("20.205.243.166")
        );
        assert!(router.snapshot().last_fallback.is_none());
    }

    #[test]
    fn explicit_restore_and_disable_withdraw_intent_so_auto_refresh_cannot_reapply() {
        let router = enabled_router();
        let now = Instant::now();
        router
            .record_report(report(
                "github.com",
                vec![candidate("140.82.112.4", 5, Some(60))],
                now,
            ))
            .unwrap();
        router.apply_fastest(now).unwrap();
        router.configure(&DnsRoutingConfig {
            enabled: true,
            auto_refresh: true,
            ..DnsRoutingConfig::default()
        });
        router
            .route_failed("github.com", ipv4("140.82.112.4"), "连接超时")
            .unwrap();
        assert_eq!(router.clear_routes(), 0);
        assert!(!router.pending_auto_restore("github.com"));
        let verified = report(
            "github.com",
            vec![candidate("140.82.113.4", 4, Some(55))],
            now,
        );
        assert_eq!(router.apply_auto_reports(vec![verified.clone()]), 0);
        assert!(router.route_for("github.com").is_none());

        router.apply_fastest(now).unwrap();
        assert!(router.route_for("github.com").is_some());
        router.configure(&DnsRoutingConfig {
            enabled: false,
            auto_refresh: true,
            ..DnsRoutingConfig::default()
        });
        router.configure(&DnsRoutingConfig {
            enabled: true,
            auto_refresh: true,
            ..DnsRoutingConfig::default()
        });
        assert!(!router.pending_auto_restore("github.com"));
        assert_eq!(router.apply_auto_reports(vec![verified]), 0);
        assert!(router.route_for("github.com").is_none());
    }

    #[test]
    fn failed_auto_refresh_keeps_applied_intent_for_the_next_successful_round() {
        let router = enabled_router();
        let now = Instant::now();
        router
            .record_report(report(
                "github.com",
                vec![candidate("140.82.112.4", 5, Some(60))],
                now,
            ))
            .unwrap();
        router.apply_fastest(now).unwrap();
        router.configure(&DnsRoutingConfig {
            enabled: true,
            auto_refresh: true,
            ..DnsRoutingConfig::default()
        });
        assert_eq!(router.invalidate_auto_refresh("探测超时"), 1);
        assert!(router.route_for("github.com").is_none());
        assert!(router.pending_auto_restore("github.com"));
        assert_eq!(
            router.apply_auto_reports(vec![report(
                "github.com",
                vec![candidate("140.82.113.4", 4, Some(55))],
                now,
            )]),
            1
        );
        assert_eq!(
            router.route_for("github.com").unwrap().ip,
            ipv4("140.82.113.4")
        );
    }

    #[test]
    fn manual_reapply_replaces_intent_for_targets_without_a_verified_candidate() {
        let router = enabled_router();
        let now = Instant::now();
        for target in ["github.com", "api.github.com"] {
            router
                .record_report(report(
                    target,
                    vec![candidate("140.82.112.4", 5, Some(60))],
                    now,
                ))
                .unwrap();
        }
        assert_eq!(router.apply_fastest(now).unwrap().applied.len(), 2);
        router
            .record_report(report(
                "api.github.com",
                vec![candidate("140.82.113.4", 5, None)],
                now,
            ))
            .unwrap();
        let outcome = router.apply_fastest(now).unwrap();
        assert_eq!(outcome.applied.len(), 1);
        assert!(router.route_for("api.github.com").is_none());
        router.configure(&DnsRoutingConfig {
            enabled: true,
            auto_refresh: true,
            ..DnsRoutingConfig::default()
        });
        let updated = router.apply_auto_reports(vec![
            report(
                "github.com",
                vec![candidate("140.82.112.4", 5, Some(60))],
                now,
            ),
            report(
                "api.github.com",
                vec![candidate("140.82.113.4", 4, Some(55))],
                now,
            ),
        ]);
        assert_eq!(updated, 0);
        assert!(router.route_for("api.github.com").is_none());
        assert!(router.route_for("github.com").is_some());
    }

    #[test]
    fn applied_routes_expire_with_the_probe_ttl() {
        let router = enabled_router();
        let now = Instant::now();
        router
            .record_report(report(
                "github.com",
                vec![candidate("140.82.112.4", 5, Some(60))],
                now,
            ))
            .unwrap();
        router.apply_fastest(now).unwrap();
        assert!(router.route_for_at("github.com", now).is_some());
        assert!(
            router
                .route_for_at("github.com", now + PROBE_CACHE_TTL)
                .is_some()
        );
        assert!(
            router
                .route_for_at("github.com", now + PROBE_CACHE_TTL + Duration::from_secs(1))
                .is_none()
        );
        assert!(router.route_for("github.com").is_some());
    }

    #[test]
    fn auto_refresh_without_verified_candidate_withdraws_old_route_visibly() {
        let router = enabled_router();
        let now = Instant::now();
        router
            .record_report(report(
                "github.com",
                vec![candidate("140.82.112.4", 5, Some(60))],
                now,
            ))
            .unwrap();
        router.apply_fastest(now).unwrap();
        router.configure(&DnsRoutingConfig {
            enabled: true,
            auto_refresh: true,
            ..DnsRoutingConfig::default()
        });
        let updated = router.apply_auto_reports(vec![report(
            "github.com",
            vec![candidate("140.82.113.4", 5, None)],
            now,
        )]);
        assert_eq!(updated, 0);
        assert!(router.route_for("github.com").is_none());
        let fallback = router.snapshot().last_fallback.unwrap();
        assert_eq!(fallback.target, "github.com");
        assert_eq!(fallback.ip, "140.82.112.4".parse::<IpAddr>().unwrap());
        assert!(fallback.reason.contains("自动刷新"));
        assert!(
            router
                .drain_fallback_events()
                .iter()
                .any(|event| event.target == "github.com")
        );
    }

    #[test]
    fn failed_auto_refresh_invalidates_routes_instead_of_keeping_stale_ip() {
        let router = enabled_router();
        let now = Instant::now();
        for target in ["github.com", "api.github.com"] {
            router
                .record_report(report(
                    target,
                    vec![candidate("140.82.112.4", 5, Some(60))],
                    now,
                ))
                .unwrap();
        }
        router.apply_fastest(now).unwrap();
        router.configure(&DnsRoutingConfig {
            enabled: true,
            auto_refresh: true,
            ..DnsRoutingConfig::default()
        });
        assert_eq!(router.invalidate_auto_refresh("探测超时"), 2);
        assert!(router.route_for("github.com").is_none());
        assert!(router.route_for("api.github.com").is_none());
        let events = router.drain_fallback_events();
        assert_eq!(events.len(), 2);
        assert!(events.iter().all(|event| event.reason.contains("探测超时")));
        assert!(router.snapshot().routes.is_empty());
    }

    #[test]
    fn concurrent_probe_wrapper_is_bounded_without_network() {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let router = Arc::new(DnsRouter::new());
            let handle = tokio::spawn(run_auto_refresh_loop(router.clone()));
            tokio::task::yield_now().await;
            handle.abort();
            let _ = handle.await;
        });
    }
}
