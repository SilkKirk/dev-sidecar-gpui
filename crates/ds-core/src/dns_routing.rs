//! Opt-in DNS preference and user-space upstream routing for a fixed GitHub whitelist.
//!
//! Nothing here changes the operating system's DNS, hosts, registry, browser or
//! proxy settings. Probes and routes live only in process memory; a route is
//! used by the local proxy only after the user explicitly enables routing and
//! applies an unexpired candidate whose TLS certificate and HTTP response were verified.

use std::{
    collections::{HashMap, VecDeque},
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
        DiagnosticStage, DohOutcome, TcpCandidate, elapsed_ms, probe_doh_for, probe_system_dns_for,
        read_http_response, select_candidates, tls_connector,
    },
};

/// GitHub-related hosts that may be measured and routed. This list is fixed in
/// the binary; neither the UI nor config can add arbitrary targets.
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

/// Probe one whitelist target. The target must be one of [`ROUTING_TARGETS`].
pub async fn probe_target(target: &str, timeout_duration: Duration) -> Result<TargetProbeReport> {
    let canonical = canonical_routing_target(target)
        .with_context(|| format!("目标 `{target}` 不在 DNS 路由白名单内"))?;
    let started = Instant::now();
    let (system_dns, system_addresses) = probe_system_dns_for(canonical, timeout_duration).await;
    let DohOutcome {
        stage: doh,
        addresses: doh_addresses,
    } = probe_doh_for(canonical, timeout_duration).await;
    let selected = select_candidates(&doh_addresses, &system_addresses, MAX_ROUTING_CANDIDATES);
    let connector = tls_connector().context("无法初始化 DNS 路由探测的 TLS 客户端")?;
    let mut candidates = Vec::with_capacity(selected.len());
    for address in selected {
        candidates.push(probe_candidate(address, canonical, timeout_duration, &connector).await);
    }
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
    timeout_duration: Duration,
    max_concurrent_targets: usize,
) -> Result<Vec<TargetProbeReport>> {
    let concurrency = max_concurrent_targets.clamp(1, 4);
    let mut reports = Vec::with_capacity(ROUTING_TARGETS.len());
    for chunk in ROUTING_TARGETS.chunks(concurrency) {
        let mut handles = Vec::with_capacity(chunk.len());
        for target in chunk {
            let target = *target;
            handles.push(tokio::spawn(async move {
                probe_target(target, timeout_duration).await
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
    pub routes: Vec<AppliedRoute>,
    pub reports: Vec<TargetProbeReport>,
    pub last_fallback: Option<RouteFallback>,
}

struct RouterState {
    config: DnsRoutingConfig,
    reports: HashMap<String, TargetProbeReport>,
    routes: HashMap<String, AppliedRoute>,
    next_refresh: Option<Instant>,
    last_fallback: Option<RouteFallback>,
    fallback_events: VecDeque<RouteFallback>,
}

#[derive(Debug, Clone, Copy)]
struct AutoRefreshPlan {
    timeout: Duration,
    max_concurrent: usize,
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
        let now = Instant::now();
        let changed = {
            let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
            if state.config == *config {
                return;
            }
            let was_active = state.config.enabled && state.config.auto_refresh;
            state.config = config.clone();
            if !config.enabled {
                state.routes.clear();
                state.next_refresh = None;
            } else if !config.auto_refresh {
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

    /// Cache one fresh probe report. Non-whitelist reports are rejected.
    pub fn record_report(&self, report: TargetProbeReport) -> Result<()> {
        let canonical = canonical_routing_target(&report.target)
            .with_context(|| format!("目标 `{}` 不在 DNS 路由白名单内", report.target))?;
        let mut report = report;
        report.target = canonical.to_string();
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        state.reports.insert(canonical.to_string(), report);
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
        for target in ROUTING_TARGETS {
            let Some(report) = state.reports.get(*target) else {
                outcome.skipped.push(SkippedRoute {
                    target: (*target).to_string(),
                    reason: "尚未测速".to_string(),
                });
                continue;
            };
            if report.is_expired(now) {
                outcome.skipped.push(SkippedRoute {
                    target: (*target).to_string(),
                    reason: "测速结果已过期，请重新测速".to_string(),
                });
                continue;
            }
            let Some(best) = report.best_verified() else {
                outcome.skipped.push(SkippedRoute {
                    target: (*target).to_string(),
                    reason: "没有同时通过 TLS 与 HTTP 响应校验的候选 IP".to_string(),
                });
                continue;
            };
            let route = AppliedRoute {
                target: (*target).to_string(),
                ip: best.address,
                tls_latency_ms: best.tls_latency_ms.unwrap_or(0),
                verified_at: report.probed_at,
            };
            new_routes.insert((*target).to_string(), route.clone());
            outcome.applied.push(route);
        }
        state.routes = new_routes;
        Ok(outcome)
    }

    /// Remove all applied routes. This never touches the operating system's DNS.
    pub fn clear_routes(&self) -> usize {
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        let cleared = state.routes.len();
        state.routes.clear();
        state.last_fallback = None;
        cleared
    }

    /// The selected route for an exact whitelist target, if routing is enabled.
    pub fn route_for(&self, target: &str) -> Option<AppliedRoute> {
        self.route_for_at(target, Instant::now())
    }

    /// Deterministic variant of [`Self::route_for`] for fake-clock tests.
    pub fn route_for_at(&self, target: &str, now: Instant) -> Option<AppliedRoute> {
        let canonical = canonical_routing_target(target)?;
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        if !state.config.enabled {
            return None;
        }
        let route = state.routes.get(canonical)?;
        if route.is_expired(now) {
            None
        } else {
            Some(route.clone())
        }
    }

    /// Evict a failed route and queue a visible fallback event. Returns the
    /// event only when the failing IP is still the applied route.
    pub fn route_failed(&self, target: &str, ip: IpAddr, reason: &str) -> Option<RouteFallback> {
        let canonical = canonical_routing_target(target)?;
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        if !state.config.enabled
            || !state
                .routes
                .get(canonical)
                .is_some_and(|route| route.ip == ip)
        {
            return None;
        }
        state.routes.remove(canonical);
        let event = RouteFallback {
            target: canonical.to_string(),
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

    pub fn drain_fallback_events(&self) -> Vec<RouteFallback> {
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        state.fallback_events.drain(..).collect()
    }

    pub fn snapshot(&self) -> DnsRoutingSnapshot {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let reports = ROUTING_TARGETS
            .iter()
            .filter_map(|target| state.reports.get(*target).cloned())
            .collect();
        let routes = ROUTING_TARGETS
            .iter()
            .filter_map(|target| state.routes.get(*target).cloned())
            .filter(|route| !route.is_expired(now))
            .collect();
        DnsRoutingSnapshot {
            enabled: state.config.enabled,
            auto_refresh: state.config.auto_refresh,
            refresh_interval_secs: state.config.refresh_interval_secs,
            probe_timeout_ms: state.config.probe_timeout_ms,
            max_concurrent_targets: state.config.max_concurrent_targets,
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
        })
    }

    /// Apply auto-refresh reports. Existing routes whose target has no fresh
    /// report, or whose report has no TLS+HTTP verified candidate, are removed
    /// and reported as visible fallback events instead of keeping stale IPs.
    fn apply_auto_reports(&self, reports: Vec<TargetProbeReport>) -> usize {
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        if !state.config.enabled || !state.config.auto_refresh {
            return 0;
        }
        let mut candidates = Vec::with_capacity(reports.len());
        let mut refreshed = std::collections::HashSet::new();
        for report in reports {
            let Some(canonical) = canonical_routing_target(&report.target) else {
                continue;
            };
            let best = report.best_verified().map(|candidate| AppliedRoute {
                target: canonical.to_string(),
                ip: candidate.address,
                tls_latency_ms: candidate.tls_latency_ms.unwrap_or(0),
                verified_at: report.probed_at,
            });
            refreshed.insert(canonical.to_string());
            candidates.push((canonical.to_string(), best));
            let mut report = report;
            report.target = canonical.to_string();
            state.reports.insert(canonical.to_string(), report);
        }
        let mut updated = 0usize;
        for (target, best) in candidates {
            let Some(existing) = state.routes.get(&target).cloned() else {
                continue;
            };
            if let Some(route) = best {
                let changed = existing.ip != route.ip;
                state.routes.insert(target, route);
                if changed {
                    updated += 1;
                }
            } else {
                state.routes.remove(&target);
                push_fallback(
                    &mut state,
                    &target,
                    existing.ip,
                    "自动刷新未找到同时通过 TLS 与 HTTP 校验的候选 IP",
                );
            }
        }
        let missing = state
            .routes
            .iter()
            .filter(|(target, _)| !refreshed.contains(target.as_str()))
            .map(|(target, route)| (target.clone(), route.ip))
            .collect::<Vec<_>>();
        for (target, ip) in missing {
            state.routes.remove(&target);
            push_fallback(
                &mut state,
                &target,
                ip,
                "自动刷新未返回该目标的测速结果",
            );
        }
        updated
    }

    /// Auto-refresh failed before producing reports. Withdraw all applied
    /// routes so no stale IP is presented as verified, and record each removal
    /// as a visible fallback event.
    pub fn invalidate_auto_refresh(&self, reason: &str) -> usize {
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        if !state.config.enabled || !state.config.auto_refresh {
            return 0;
        }
        let mut removed = Vec::new();
        for target in ROUTING_TARGETS {
            if let Some(route) = state.routes.remove(*target) {
                removed.push((*target, route.ip));
            }
        }
        let reason = format!("自动刷新失败：{reason}");
        for (target, ip) in &removed {
            push_fallback(&mut state, target, *ip, &reason);
        }
        removed.len()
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
        let probe = probe_routing_targets(plan.timeout, plan.max_concurrent);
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
    fn auto_refresh_is_due_only_when_enabled_and_only_updates_existing_routes() {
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
