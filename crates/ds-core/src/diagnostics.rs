//! Read-only, user-triggered connectivity diagnostics for GitHub.
//!
//! The probe covers system DNS, DNS-over-HTTPS (JSON API), TCP latency for the
//! resolved candidate addresses, a verified TLS handshake, and a minimal HTTP
//! status request. It never changes DNS, proxy rules or routing. Every external
//! endpoint is fixed in this module so the UI cannot be used as a generic SSRF or
//! port-scanning primitive.

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use serde::Deserialize;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, lookup_host},
    runtime::Builder,
    time::timeout,
};
use tokio_rustls::TlsConnector;

use crate::ca::crypto_provider;

pub const DIAGNOSTIC_TARGET: &str = "github.com";
pub const DIAGNOSTIC_PORT: u16 = 443;
const MAX_TCP_CANDIDATES: usize = 4;
const MAX_DOH_RESPONSE_BYTES: usize = 128 * 1024;
const MAX_HTTP_RESPONSE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct DiagnosticsOptions {
    /// Per-step timeout. A full run may take longer because it has several steps.
    pub timeout: Duration,
}

impl Default for DiagnosticsOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(3),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticStageKind {
    SystemDns,
    Doh,
    Tcp,
    Tls,
    Http,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Passed,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticStage {
    pub kind: DiagnosticStageKind,
    pub status: CheckStatus,
    pub summary: String,
    pub detail: Option<String>,
    pub latency_ms: Option<u64>,
}

impl DiagnosticStage {
    fn passed(
        kind: DiagnosticStageKind,
        summary: impl Into<String>,
        detail: Option<String>,
        latency_ms: u64,
    ) -> Self {
        Self {
            kind,
            status: CheckStatus::Passed,
            summary: summary.into(),
            detail,
            latency_ms: Some(latency_ms),
        }
    }

    fn failed(
        kind: DiagnosticStageKind,
        summary: impl Into<String>,
        detail: Option<String>,
        latency_ms: Option<u64>,
    ) -> Self {
        Self {
            kind,
            status: CheckStatus::Failed,
            summary: summary.into(),
            detail,
            latency_ms,
        }
    }

    fn skipped(kind: DiagnosticStageKind, summary: impl Into<String>) -> Self {
        Self {
            kind,
            status: CheckStatus::Skipped,
            summary: summary.into(),
            detail: None,
            latency_ms: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TcpCandidate {
    pub address: IpAddr,
    pub reachable: bool,
    pub latency_ms: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DiagnosticReport {
    pub target: String,
    pub port: u16,
    pub total_ms: u64,
    pub stages: Vec<DiagnosticStage>,
    pub candidates: Vec<TcpCandidate>,
    /// Per-reachable-candidate TLS/HTTP results (bounded by the TCP candidate
    /// limit). A fast TCP endpoint that fails TLS or HTTP no longer hides a
    /// slower candidate that passes both.
    pub candidate_checks: Vec<CandidateCheck>,
}

#[derive(Debug, Clone)]
pub struct CandidateCheck {
    pub address: IpAddr,
    pub tls: DiagnosticStage,
    pub http: DiagnosticStage,
}

impl DiagnosticReport {
    pub fn is_reachable(&self) -> bool {
        self.stage(DiagnosticStageKind::Http)
            .is_some_and(|stage| stage.status == CheckStatus::Passed)
    }

    pub fn stage(&self, kind: DiagnosticStageKind) -> Option<&DiagnosticStage> {
        self.stages.iter().find(|stage| stage.kind == kind)
    }
}

struct DohProvider {
    name: &'static str,
    host: &'static str,
    endpoint: &'static str,
}

impl DohProvider {
    fn query_path(&self, target: &str) -> String {
        self.query_path_for_type(target, "A")
    }

    fn query_path_for_type(&self, target: &str, record_type: &str) -> String {
        format!("{}?name={target}&type={record_type}", self.endpoint)
    }
}

const DOH_PROVIDERS: [DohProvider; 5] = [
    DohProvider {
        name: "阿里云公共 DNS",
        host: "dns.alidns.com",
        endpoint: "/resolve",
    },
    DohProvider {
        name: "DNSPod DoH",
        host: "doh.pub",
        endpoint: "/dns-query",
    },
    DohProvider {
        name: "360 DoH",
        host: "doh.360.cn",
        endpoint: "/resolve",
    },
    DohProvider {
        name: "Google Public DNS",
        host: "dns.google",
        endpoint: "/resolve",
    },
    DohProvider {
        name: "Cloudflare DoH",
        host: "cloudflare-dns.com",
        endpoint: "/dns-query",
    },
];

pub(crate) const DOH_PROVIDER_COUNT: usize = DOH_PROVIDERS.len();

pub(crate) struct DohOutcome {
    pub(crate) stage: DiagnosticStage,
    pub(crate) addresses: Vec<IpAddr>,
}

/// Run all diagnostics on a dedicated current-thread runtime.
///
/// The GUI calls this from a worker thread so DNS, TLS and HTTP waits never block
/// the GPUI main thread.
pub fn run_github_diagnostics_blocking(options: &DiagnosticsOptions) -> DiagnosticReport {
    let runtime = match Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => return runtime_failure_report(format!("无法创建诊断运行时：{error}")),
    };
    runtime.block_on(run_github_diagnostics(options))
}

/// Async entry point used by the blocking wrapper and headless callers.
pub async fn run_github_diagnostics(options: &DiagnosticsOptions) -> DiagnosticReport {
    let overall_started = Instant::now();
    let mut stages = Vec::with_capacity(5);
    let mut candidates = Vec::new();

    let (system_stage, system_addresses) =
        probe_system_dns_for(DIAGNOSTIC_TARGET, options.timeout).await;
    stages.push(system_stage);

    let doh = probe_doh_for(DIAGNOSTIC_TARGET, options.timeout).await;
    stages.push(doh.stage);
    let selected = select_candidates(&doh.addresses, &system_addresses, MAX_TCP_CANDIDATES);
    if selected.is_empty() {
        stages.push(DiagnosticStage::skipped(
            DiagnosticStageKind::Tcp,
            "没有候选 IP，跳过 TCP 连接测试",
        ));
        stages.push(DiagnosticStage::skipped(
            DiagnosticStageKind::Tls,
            "没有可连接的地址，跳过 TLS 握手",
        ));
        stages.push(DiagnosticStage::skipped(
            DiagnosticStageKind::Http,
            "TLS 未建立，未发送 HTTP 请求",
        ));
        return DiagnosticReport {
            target: DIAGNOSTIC_TARGET.to_string(),
            port: DIAGNOSTIC_PORT,
            total_ms: elapsed_ms(overall_started),
            stages,
            candidates,
            candidate_checks: Vec::new(),
        };
    }

    for address in &selected {
        candidates.push(probe_tcp(*address, DIAGNOSTIC_PORT, options.timeout).await);
    }
    let tcp_stage = summarize_tcp(&candidates);
    stages.push(tcp_stage);

    let mut reachable = candidates
        .iter()
        .filter(|candidate| candidate.reachable)
        .collect::<Vec<_>>();
    reachable.sort_by_key(|candidate| candidate.latency_ms);
    if reachable.is_empty() {
        stages.push(DiagnosticStage::skipped(
            DiagnosticStageKind::Tls,
            "所有候选地址均未建立 TCP 连接，跳过 TLS 握手",
        ));
        stages.push(DiagnosticStage::skipped(
            DiagnosticStageKind::Http,
            "TLS 未建立，未发送 HTTP 请求",
        ));
        return DiagnosticReport {
            target: DIAGNOSTIC_TARGET.to_string(),
            port: DIAGNOSTIC_PORT,
            total_ms: elapsed_ms(overall_started),
            stages,
            candidates,
            candidate_checks: Vec::new(),
        };
    }
    let mut candidate_checks = Vec::with_capacity(reachable.len());
    for candidate in reachable {
        let (tls, http) = probe_tls_http(candidate.address, options.timeout).await;
        candidate_checks.push(CandidateCheck {
            address: candidate.address,
            tls,
            http,
        });
    }
    let (tls_stage, http_stage) = summarize_candidate_checks(&candidate_checks);
    stages.push(tls_stage);
    stages.push(http_stage);
    DiagnosticReport {
        target: DIAGNOSTIC_TARGET.to_string(),
        port: DIAGNOSTIC_PORT,
        total_ms: elapsed_ms(overall_started),
        stages,
        candidates,
        candidate_checks,
    }
}

pub(crate) async fn probe_system_dns_for(
    target: &str,
    timeout_duration: Duration,
) -> (DiagnosticStage, Vec<IpAddr>) {
    let started = Instant::now();
    match timeout(timeout_duration, lookup_host((target, DIAGNOSTIC_PORT))).await {
        Ok(Ok(addresses)) => {
            let mut ips = Vec::new();
            for address in addresses {
                if !ips.contains(&address.ip()) {
                    ips.push(address.ip());
                }
            }
            sort_ipv4_first(&mut ips);
            let latency = elapsed_ms(started);
            if ips.is_empty() {
                return (
                    DiagnosticStage::failed(
                        DiagnosticStageKind::SystemDns,
                        "系统 DNS 没有返回任何地址",
                        None,
                        Some(latency),
                    ),
                    ips,
                );
            }
            let detail = ips
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" · ");
            (
                DiagnosticStage::passed(
                    DiagnosticStageKind::SystemDns,
                    format!("系统 DNS 解析到 {} 个地址", ips.len()),
                    Some(detail),
                    latency,
                ),
                ips,
            )
        }
        Ok(Err(error)) => (
            DiagnosticStage::failed(
                DiagnosticStageKind::SystemDns,
                format!("系统 DNS 解析失败：{error}"),
                None,
                Some(elapsed_ms(started)),
            ),
            Vec::new(),
        ),
        Err(_) => (
            DiagnosticStage::failed(
                DiagnosticStageKind::SystemDns,
                format!("系统 DNS 解析超时（{} ms）", timeout_duration.as_millis()),
                None,
                Some(elapsed_ms(started)),
            ),
            Vec::new(),
        ),
    }
}

/// Query one fixed DoH provider by its position in [`DOH_PROVIDERS`].
///
/// Routing uses this to try the next provider only when the candidates from
/// earlier providers all failed verification. Diagnostics keeps its
/// first-success behavior through [`probe_doh_for`].
pub(crate) async fn probe_doh_provider(
    index: usize,
    target: &str,
    timeout_duration: Duration,
) -> std::result::Result<(DiagnosticStage, Vec<IpAddr>), String> {
    let Some(provider) = DOH_PROVIDERS.get(index) else {
        return Err(format!("DoH 解析器索引 {index} 不在内置列表中"));
    };
    let started = Instant::now();
    match timeout(timeout_duration, fetch_doh_addresses(provider, target)).await {
        Ok(Ok(addresses)) => {
            let detail = format!(
                "解析器：{}（{}） · {}",
                provider.name,
                provider.host,
                addresses
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" · ")
            );
            Ok((
                DiagnosticStage::passed(
                    DiagnosticStageKind::Doh,
                    format!("{} 解析到 {} 个 A/AAAA 地址", provider.name, addresses.len()),
                    Some(detail),
                    elapsed_ms(started),
                ),
                addresses,
            ))
        }
        Ok(Err(error)) => Err(format!("{}：{error:#}", provider.name)),
        Err(_) => Err(format!(
            "{}：超时（{} ms）",
            provider.name,
            timeout_duration.as_millis()
        )),
    }
}

pub(crate) fn failed_doh_stage(errors: &[String], latency_ms: u64) -> DiagnosticStage {
    DiagnosticStage::failed(
        DiagnosticStageKind::Doh,
        "DoH 解析失败，已尝试全部内置解析器",
        Some(errors.join("；")),
        Some(latency_ms),
    )
}

pub(crate) async fn probe_doh_for(target: &str, timeout_duration: Duration) -> DohOutcome {
    let overall_started = Instant::now();
    let mut errors = Vec::new();
    for index in 0..DOH_PROVIDER_COUNT {
        match probe_doh_provider(index, target, timeout_duration).await {
            Ok((mut stage, addresses)) => {
                stage.latency_ms = Some(elapsed_ms(overall_started));
                return DohOutcome { stage, addresses };
            }
            Err(error) => errors.push(error),
        }
    }
    DohOutcome {
        stage: failed_doh_stage(&errors, elapsed_ms(overall_started)),
        addresses: Vec::new(),
    }
}

async fn fetch_doh_addresses(provider: &DohProvider, target: &str) -> Result<Vec<IpAddr>> {
    let (a, aaaa) = tokio::join!(
        fetch_doh(provider, target, "A"),
        fetch_doh(provider, target, "AAAA")
    );
    merge_doh_results(a, aaaa)
}

fn merge_doh_results(a: Result<Vec<IpAddr>>, aaaa: Result<Vec<IpAddr>>) -> Result<Vec<IpAddr>> {
    match (a, aaaa) {
        (Ok(mut addresses), Ok(mut aaaa)) => {
            for address in aaaa.drain(..) {
                if !addresses.contains(&address) {
                    addresses.push(address);
                }
            }
            sort_ipv4_first(&mut addresses);
            Ok(addresses)
        }
        (Ok(addresses), Err(_)) => Ok(addresses),
        (Err(_), Ok(aaaa)) => Ok(aaaa),
        (Err(a), Err(aaaa)) => Err(a).context(format!("AAAA 查询也失败：{aaaa:#}")),
    }
}

async fn fetch_doh(
    provider: &DohProvider,
    target: &str,
    record_type: &str,
) -> Result<Vec<IpAddr>> {
    let tcp = TcpStream::connect((provider.host, DIAGNOSTIC_PORT))
        .await
        .with_context(|| format!("无法连接 DoH 服务 {}", provider.host))?;
    let server_name = ServerName::try_from(provider.host.to_string())
        .with_context(|| format!("无效的 DoH TLS 主机名 {}", provider.host))?;
    let mut stream = tls_connector()?
        .connect(server_name, tcp)
        .await
        .with_context(|| format!("DoH TLS 握手失败：{}", provider.host))?;
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nAccept: application/dns-json\r\nUser-Agent: dev-sidecar-gpui-diagnostics\r\nConnection: close\r\n\r\n",
        provider.query_path_for_type(target, record_type),
        provider.host
    );
    stream
        .write_all(request.as_bytes())
        .await
        .with_context(|| format!("无法发送 DoH 请求：{}", provider.host))?;
    stream
        .flush()
        .await
        .with_context(|| format!("无法刷新 DoH 请求：{}", provider.host))?;
    let response = read_http_response(&mut stream, MAX_DOH_RESPONSE_BYTES, true)
        .await
        .with_context(|| format!("读取 DoH 响应失败：{}", provider.host))?;
    if response.status != 200 {
        bail!("DoH 服务返回 HTTP {}", response.status);
    }
    parse_doh_document(&response.body)
}

pub(crate) async fn probe_tcp(
    address: IpAddr,
    port: u16,
    timeout_duration: Duration,
) -> TcpCandidate {
    let started = Instant::now();
    match timeout(
        timeout_duration,
        TcpStream::connect(SocketAddr::new(address, port)),
    )
    .await
    {
        Ok(Ok(stream)) => {
            drop(stream);
            TcpCandidate {
                address,
                reachable: true,
                latency_ms: elapsed_ms(started),
                error: None,
            }
        }
        Ok(Err(error)) => TcpCandidate {
            address,
            reachable: false,
            latency_ms: elapsed_ms(started),
            error: Some(error.to_string()),
        },
        Err(_) => TcpCandidate {
            address,
            reachable: false,
            latency_ms: elapsed_ms(started),
            error: Some(format!("超时（{} ms）", timeout_duration.as_millis())),
        },
    }
}

fn summarize_tcp(candidates: &[TcpCandidate]) -> DiagnosticStage {
    let total = candidates.len();
    let reachable = candidates
        .iter()
        .filter(|candidate| candidate.reachable)
        .collect::<Vec<_>>();
    let detail = Some(
        candidates
            .iter()
            .map(|candidate| {
                if candidate.reachable {
                    format!("{}：{} ms", candidate.address, candidate.latency_ms)
                } else {
                    format!(
                        "{}：失败（{}）",
                        candidate.address,
                        candidate.error.as_deref().unwrap_or("未知错误")
                    )
                }
            })
            .collect::<Vec<_>>()
            .join("；"),
    );
    if let Some(fastest) = reachable
        .iter()
        .min_by_key(|candidate| candidate.latency_ms)
    {
        DiagnosticStage::passed(
            DiagnosticStageKind::Tcp,
            format!(
                "{}/{} 个地址可连接，最快 {}（{} ms）",
                reachable.len(),
                total,
                fastest.address,
                fastest.latency_ms
            ),
            detail,
            fastest.latency_ms,
        )
    } else {
        DiagnosticStage::failed(
            DiagnosticStageKind::Tcp,
            format!("{total} 个候选地址都无法建立 TCP 连接"),
            detail,
            candidates
                .iter()
                .map(|candidate| candidate.latency_ms)
                .min(),
        )
    }
}

async fn probe_tls_http(
    address: IpAddr,
    timeout_duration: Duration,
) -> (DiagnosticStage, DiagnosticStage) {
    let tcp = match timeout(
        timeout_duration,
        TcpStream::connect(SocketAddr::new(address, DIAGNOSTIC_PORT)),
    )
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            return tls_failure(
                format!("无法重新连接 {address}:{DIAGNOSTIC_PORT} 进行 TLS 握手：{error}"),
                None,
            );
        }
        Err(_) => {
            return tls_failure(
                format!(
                    "连接 {address}:{DIAGNOSTIC_PORT} 进行 TLS 握手超时（{} ms）",
                    timeout_duration.as_millis()
                ),
                None,
            );
        }
    };
    let connector = match tls_connector() {
        Ok(connector) => connector,
        Err(error) => return tls_failure("无法初始化 TLS 客户端", Some(format!("{error:#}"))),
    };
    let server_name = match ServerName::try_from(DIAGNOSTIC_TARGET.to_string()) {
        Ok(name) => name,
        Err(error) => {
            return tls_failure("无效的诊断 TLS 主机名", Some(error.to_string()));
        }
    };

    let tls_started = Instant::now();
    let mut stream = match timeout(timeout_duration, connector.connect(server_name, tcp)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            return tls_failure(
                format!("TLS 握手失败（{address}）：{error}"),
                Some("上游证书校验失败或服务器拒绝了握手".to_string()),
            );
        }
        Err(_) => {
            return tls_failure(
                format!(
                    "TLS 握手超时（{address}，{} ms）",
                    timeout_duration.as_millis()
                ),
                None,
            );
        }
    };
    let tls_stage = DiagnosticStage::passed(
        DiagnosticStageKind::Tls,
        format!("TLS 握手成功，证书校验通过（{address}）"),
        Some(format!("SNI：{DIAGNOSTIC_TARGET}")),
        elapsed_ms(tls_started),
    );

    let request = "HEAD / HTTP/1.1\r\nHost: github.com\r\nUser-Agent: dev-sidecar-gpui-diagnostics\r\nAccept: */*\r\nConnection: close\r\n\r\n";
    let http_started = Instant::now();
    let result = timeout(timeout_duration, async {
        stream
            .write_all(request.as_bytes())
            .await
            .context("发送 HTTP 请求失败")?;
        stream.flush().await.context("刷新 HTTP 请求失败")?;
        read_http_response(&mut stream, MAX_HTTP_RESPONSE_BYTES, false).await
    })
    .await;
    let http_stage = match result {
        Ok(Ok(response)) if (200..400).contains(&response.status) => DiagnosticStage::passed(
            DiagnosticStageKind::Http,
            format!("GitHub 返回 HTTP {}", response.status),
            Some("已读取 HEAD / 响应头，未下载页面正文".to_string()),
            elapsed_ms(http_started),
        ),
        Ok(Ok(response)) => DiagnosticStage::failed(
            DiagnosticStageKind::Http,
            format!("GitHub 返回 HTTP {}", response.status),
            Some("TLS 正常，但 HTTP 状态不在 2xx/3xx 范围内".to_string()),
            Some(elapsed_ms(http_started)),
        ),
        Ok(Err(error)) => DiagnosticStage::failed(
            DiagnosticStageKind::Http,
            "读取 GitHub HTTP 响应失败",
            Some(format!("{error:#}")),
            Some(elapsed_ms(http_started)),
        ),
        Err(_) => DiagnosticStage::failed(
            DiagnosticStageKind::Http,
            format!(
                "等待 GitHub HTTP 响应超时（{} ms）",
                timeout_duration.as_millis()
            ),
            None,
            Some(elapsed_ms(http_started)),
        ),
    };
    (tls_stage, http_stage)
}

fn summarize_candidate_checks(checks: &[CandidateCheck]) -> (DiagnosticStage, DiagnosticStage) {
    let total = checks.len();
    let detail = Some(
        checks
            .iter()
            .map(|check| {
                format!(
                    "{}：TLS {}；HTTP {}",
                    check.address, check.tls.summary, check.http.summary
                )
            })
            .collect::<Vec<_>>()
            .join("；"),
    );
    let tls_passed = checks
        .iter()
        .filter(|check| check.tls.status == CheckStatus::Passed)
        .collect::<Vec<_>>();
    let tls_stage = if tls_passed.is_empty() {
        DiagnosticStage::failed(
            DiagnosticStageKind::Tls,
            format!("{total} 个可达候选均未通过 TLS 握手/证书校验"),
            detail.clone(),
            checks.iter().filter_map(|check| check.tls.latency_ms).min(),
        )
    } else {
        DiagnosticStage::passed(
            DiagnosticStageKind::Tls,
            format!(
                "TLS 握手成功且证书校验通过（{}/{} 个可达候选）",
                tls_passed.len(),
                total
            ),
            detail.clone(),
            tls_passed
                .iter()
                .filter_map(|check| check.tls.latency_ms)
                .min()
                .unwrap_or(0),
        )
    };
    let http_passed = checks
        .iter()
        .filter(|check| check.http.status == CheckStatus::Passed)
        .collect::<Vec<_>>();
    let http_stage = if !http_passed.is_empty() {
        DiagnosticStage::passed(
            DiagnosticStageKind::Http,
            format!(
                "{}/{} 个可达候选通过 TLS 且 HTTP 响应有效",
                http_passed.len(),
                total
            ),
            detail,
            http_passed
                .iter()
                .filter_map(|check| check.http.latency_ms)
                .min()
                .unwrap_or(0),
        )
    } else if checks
        .iter()
        .all(|check| check.http.status == CheckStatus::Skipped)
    {
        DiagnosticStage::skipped(
            DiagnosticStageKind::Http,
            "所有候选 TLS 未建立，未发送 HTTP 请求",
        )
    } else {
        DiagnosticStage::failed(
            DiagnosticStageKind::Http,
            format!("{total} 个可达候选均未通过 HTTP 响应校验"),
            detail,
            checks
                .iter()
                .filter_map(|check| check.http.latency_ms)
                .min(),
        )
    };
    (tls_stage, http_stage)
}

fn tls_failure(
    summary: impl Into<String>,
    detail: Option<String>,
) -> (DiagnosticStage, DiagnosticStage) {
    (
        DiagnosticStage::failed(DiagnosticStageKind::Tls, summary, detail, None),
        DiagnosticStage::skipped(DiagnosticStageKind::Http, "TLS 未建立，未发送 HTTP 请求"),
    )
}

pub(crate) fn tls_connector() -> Result<TlsConnector> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let mut config = ClientConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsConnector::from(Arc::new(config)))
}

fn sort_ipv4_first(addresses: &mut [IpAddr]) {
    addresses.sort_by_key(|address| if address.is_ipv4() { 0 } else { 1 });
}

pub(crate) fn select_candidates(
    primary: &[IpAddr],
    fallback: &[IpAddr],
    limit: usize,
) -> Vec<IpAddr> {
    let mut candidates = Vec::new();
    for address in primary.iter().chain(fallback.iter()) {
        if !candidates.contains(address) {
            candidates.push(*address);
        }
    }
    sort_ipv4_first(&mut candidates);
    candidates.truncate(limit);
    candidates
}

pub(crate) fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
}

fn runtime_failure_report(error: String) -> DiagnosticReport {
    DiagnosticReport {
        target: DIAGNOSTIC_TARGET.to_string(),
        port: DIAGNOSTIC_PORT,
        total_ms: 0,
        stages: vec![
            DiagnosticStage::failed(DiagnosticStageKind::SystemDns, error, None, None),
            DiagnosticStage::skipped(DiagnosticStageKind::Doh, "诊断运行时不可用"),
            DiagnosticStage::skipped(DiagnosticStageKind::Tcp, "诊断运行时不可用"),
            DiagnosticStage::skipped(DiagnosticStageKind::Tls, "诊断运行时不可用"),
            DiagnosticStage::skipped(DiagnosticStageKind::Http, "诊断运行时不可用"),
        ],
        candidates: Vec::new(),
        candidate_checks: Vec::new(),
    }
}

#[derive(Debug, Deserialize)]
struct DnsJson {
    #[serde(rename = "Status")]
    status: u16,
    #[serde(rename = "Answer", default)]
    answer: Vec<DnsAnswer>,
}

#[derive(Debug, Deserialize)]
struct DnsAnswer {
    #[serde(rename = "type")]
    record_type: u16,
    data: String,
}

fn parse_doh_document(body: &[u8]) -> Result<Vec<IpAddr>> {
    let document: DnsJson = serde_json::from_slice(body).context("DoH JSON 响应解析失败")?;
    if document.status != 0 {
        bail!(
            "DoH 返回 DNS 状态码 {}（{}）",
            document.status,
            dns_error_name(document.status)
        );
    }
    let mut addresses = Vec::new();
    for answer in document.answer {
        if !matches!(answer.record_type, 1 | 28) {
            continue;
        }
        if let Ok(address) = answer.data.parse::<IpAddr>()
            && !addresses.contains(&address)
        {
            addresses.push(address);
        }
    }
    if addresses.is_empty() {
        bail!("DoH 响应中没有可用的 A/AAAA 地址");
    }
    sort_ipv4_first(&mut addresses);
    Ok(addresses)
}

fn dns_error_name(code: u16) -> &'static str {
    match code {
        1 => "FORMERR",
        2 => "SERVFAIL",
        3 => "NXDOMAIN",
        5 => "REFUSED",
        _ => "DNS 错误",
    }
}

#[derive(Debug)]
pub(crate) struct HttpResponse {
    pub(crate) status: u16,
    pub(crate) body: Vec<u8>,
}

struct HttpResponseHead {
    len: usize,
    status: u16,
    headers: Vec<(String, String)>,
}

impl HttpResponseHead {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn is_chunked(&self) -> bool {
        self.header("transfer-encoding").is_some_and(|value| {
            value
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("chunked"))
        })
    }

    fn content_length(&self) -> Result<Option<usize>> {
        let mut length = None;
        for (_, value) in self
            .headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case("content-length"))
        {
            let parsed = value
                .trim()
                .parse::<usize>()
                .with_context(|| format!("无效的 Content-Length: {value}"))?;
            if let Some(previous) = length
                && previous != parsed
            {
                bail!("冲突的 Content-Length");
            }
            length = Some(parsed);
        }
        Ok(length)
    }
}

fn parse_response_head(buffer: &[u8]) -> Result<Option<HttpResponseHead>> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut response = httparse::Response::new(&mut headers);
    match response.parse(buffer).context("HTTP 响应头解析失败")? {
        httparse::Status::Partial => Ok(None),
        httparse::Status::Complete(len) => {
            let status = response.code.context("HTTP 响应缺少状态码")?;
            let headers = response
                .headers
                .iter()
                .filter(|header| !header.name.is_empty())
                .map(|header| {
                    (
                        header.name.to_string(),
                        String::from_utf8_lossy(header.value).trim().to_string(),
                    )
                })
                .collect();
            Ok(Some(HttpResponseHead {
                len,
                status,
                headers,
            }))
        }
    }
}

pub(crate) async fn read_http_response<S>(
    stream: &mut S,
    max_bytes: usize,
    expect_body: bool,
) -> Result<HttpResponse>
where
    S: AsyncRead + Unpin,
{
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let read = stream
            .read(&mut chunk)
            .await
            .context("读取 HTTP 响应失败")?;
        if read > 0 {
            buffer.extend_from_slice(&chunk[..read]);
            if buffer.len() > max_bytes {
                bail!("HTTP 响应超过上限 {max_bytes} 字节");
            }
            if let Some(head) = parse_response_head(&buffer)? {
                if !expect_body || (100..200).contains(&head.status) || head.status == 204 {
                    return Ok(HttpResponse {
                        status: head.status,
                        body: Vec::new(),
                    });
                }
                if head.is_chunked() {
                    if read == 0 {
                        let body = decode_chunked_body(&buffer[head.len..])?;
                        return Ok(HttpResponse {
                            status: head.status,
                            body,
                        });
                    }
                    continue;
                }
                if let Some(length) = head.content_length()? {
                    let total = head.len.checked_add(length).context("HTTP 响应长度溢出")?;
                    if total > max_bytes {
                        bail!("HTTP 响应体 {length} 字节超过上限 {max_bytes}");
                    }
                    if buffer.len() >= total {
                        buffer.truncate(total);
                        return Ok(HttpResponse {
                            status: head.status,
                            body: buffer[head.len..].to_vec(),
                        });
                    }
                }
            }
        }
        if read == 0 {
            if buffer.is_empty() {
                bail!("HTTP 响应为空");
            }
            let head = parse_response_head(&buffer)?.context("HTTP 响应头不完整")?;
            let body = if head.is_chunked() {
                decode_chunked_body(&buffer[head.len..])?
            } else {
                if let Some(length) = head.content_length()?
                    && buffer.len() < head.len.saturating_add(length)
                {
                    bail!("HTTP 响应体提前结束");
                }
                buffer[head.len..].to_vec()
            };
            return Ok(HttpResponse {
                status: head.status,
                body,
            });
        }
    }
}

fn decode_chunked_body(input: &[u8]) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut position = 0usize;
    loop {
        let rest = &input[position..];
        let line_end = rest
            .windows(2)
            .position(|window| window == b"\r\n")
            .context("chunked 响应缺少分块长度行")?;
        let line = std::str::from_utf8(&rest[..line_end]).context("chunked 长度不是 ASCII")?;
        let size_text = line.split(';').next().unwrap_or(line).trim();
        let size = usize::from_str_radix(size_text, 16)
            .with_context(|| format!("无效的 chunked 分块长度: {size_text}"))?;
        position += line_end + 2;
        if size == 0 {
            break;
        }
        let end = position
            .checked_add(size)
            .and_then(|value| value.checked_add(2))
            .context("chunked 分块长度溢出")?;
        if end > input.len() {
            bail!("chunked 响应体提前结束");
        }
        output.extend_from_slice(&input[position..position + size]);
        if &input[position + size..end] != b"\r\n" {
            bail!("chunked 分块末尾缺少 CRLF");
        }
        position = end;
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    fn test_runtime() -> tokio::runtime::Runtime {
        Builder::new_current_thread().enable_all().build().unwrap()
    }

    #[test]
    fn doh_json_parser_keeps_unique_a_and_aaaa_records() {
        let body = br#"{
            "Status": 0,
            "Answer": [
                {"name": "github.com.", "type": 5, "TTL": 60, "data": "github.com.cdn.example."},
                {"name": "github.com.", "type": 1, "TTL": 60, "data": "140.82.112.4"},
                {"name": "github.com.", "type": 1, "TTL": 60, "data": "140.82.112.4"},
                {"name": "github.com.", "type": 1, "TTL": 60, "data": "20.205.243.166"},
                {"name": "github.com.", "type": 28, "TTL": 60, "data": "2606:50c0:8000::153"}
            ]
        }"#;
        let addresses = parse_doh_document(body).unwrap();
        assert_eq!(
            addresses,
            vec![
                "140.82.112.4".parse::<IpAddr>().unwrap(),
                "20.205.243.166".parse::<IpAddr>().unwrap(),
                "2606:50c0:8000::153".parse::<IpAddr>().unwrap(),
            ]
        );
    }

    #[test]
    fn doh_json_parser_reports_dns_errors_and_empty_answers() {
        let nxdomain = parse_doh_document(br#"{"Status": 3, "Answer": []}"#).unwrap_err();
        assert!(format!("{nxdomain:#}").contains("NXDOMAIN"));
        let empty = parse_doh_document(br#"{"Status": 0, "Answer": []}"#).unwrap_err();
        assert!(format!("{empty:#}").contains("没有可用"));
        assert!(parse_doh_document(b"not json").is_err());
    }

    #[test]
    fn candidate_selection_deduplicates_prefers_ipv4_and_caps_results() {
        let doh = [
            "2606:50c0:8000::153".parse::<IpAddr>().unwrap(),
            "140.82.112.4".parse::<IpAddr>().unwrap(),
        ];
        let system = [
            "140.82.112.4".parse::<IpAddr>().unwrap(),
            "140.82.113.4".parse::<IpAddr>().unwrap(),
            "2606:50c0:8001::153".parse::<IpAddr>().unwrap(),
        ];
        assert_eq!(
            select_candidates(&doh, &system, 3),
            vec![
                "140.82.112.4".parse::<IpAddr>().unwrap(),
                "140.82.113.4".parse::<IpAddr>().unwrap(),
                "2606:50c0:8000::153".parse::<IpAddr>().unwrap(),
            ]
        );
    }

    #[test]
    fn tcp_summary_reports_fastest_working_candidate_or_all_failures() {
        let working = summarize_tcp(&[
            TcpCandidate {
                address: "127.0.0.1".parse().unwrap(),
                reachable: true,
                latency_ms: 18,
                error: None,
            },
            TcpCandidate {
                address: "127.0.0.2".parse().unwrap(),
                reachable: true,
                latency_ms: 7,
                error: None,
            },
        ]);
        assert_eq!(working.status, CheckStatus::Passed);
        assert!(working.summary.contains("2/2"));
        assert!(working.summary.contains("127.0.0.2"));
        assert_eq!(working.latency_ms, Some(7));

        let failed = summarize_tcp(&[TcpCandidate {
            address: "127.0.0.1".parse().unwrap(),
            reachable: false,
            latency_ms: 3000,
            error: Some("超时".into()),
        }]);
        assert_eq!(failed.status, CheckStatus::Failed);
        assert!(failed.summary.contains("1 个候选地址"));
        assert!(failed.detail.as_deref().unwrap().contains("超时"));
    }

    #[test]
    fn http_reader_returns_content_length_body() {
        test_runtime().block_on(async {
            let (mut client, mut server) = duplex(4096);
            server
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/dns-json\r\nContent-Length: 5\r\n\r\nhello",
                )
                .await
                .unwrap();
            let response = read_http_response(&mut client, 1024, true).await.unwrap();
            assert_eq!(response.status, 200);
            assert_eq!(response.body, b"hello".to_vec());
        });
    }

    #[test]
    fn http_reader_decodes_chunked_body_and_rejects_truncation() {
        test_runtime().block_on(async {
            let (mut client, mut server) = duplex(4096);
            server
                .write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6;ext=1\r\n world\r\n0\r\n\r\n",
                )
                .await
                .unwrap();
            drop(server);
            let response = read_http_response(&mut client, 1024, true).await.unwrap();
            assert_eq!(response.status, 200);
            assert_eq!(response.body, b"hello world".to_vec());

            let (mut client, mut server) = duplex(4096);
            server
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nhi")
                .await
                .unwrap();
            drop(server);
            let error = read_http_response(&mut client, 1024, true)
                .await
                .unwrap_err();
            assert!(format!("{error:#}").contains("提前结束"));
            assert!(decode_chunked_body(b"zz\r\n").is_err());
        });
    }

    #[test]
    fn http_reader_can_stop_after_headers_for_head_requests() {
        test_runtime().block_on(async {
            let (mut client, mut server) = duplex(4096);
            server
                .write_all(b"HTTP/1.1 204 No Content\r\nServer: test\r\n\r\n")
                .await
                .unwrap();
            let response = read_http_response(&mut client, 1024, false).await.unwrap();
            assert_eq!(response.status, 204);
            assert!(response.body.is_empty());
        });
    }

    #[test]
    fn tcp_probe_reports_a_local_listener_as_reachable() {
        test_runtime().block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let accept = tokio::spawn(async move {
                let _ = listener.accept().await;
            });
            let candidate = probe_tcp(address.ip(), address.port(), Duration::from_secs(2)).await;
            assert!(candidate.reachable);
            assert_eq!(candidate.error, None);
            accept.await.unwrap();
        });
    }

    #[test]
    fn report_reachability_requires_a_passed_http_stage() {
        let report = DiagnosticReport {
            target: DIAGNOSTIC_TARGET.into(),
            port: DIAGNOSTIC_PORT,
            total_ms: 1,
            stages: vec![
                DiagnosticStage::passed(DiagnosticStageKind::Tls, "ok", None, 1),
                DiagnosticStage::failed(DiagnosticStageKind::Http, "bad", None, Some(1)),
            ],
            candidates: Vec::new(),
            candidate_checks: Vec::new(),
        };
        assert!(!report.is_reachable());
        assert_eq!(
            report.stage(DiagnosticStageKind::Tls).unwrap().status,
            CheckStatus::Passed
        );
        assert!(report.stage(DiagnosticStageKind::Tcp).is_none());
    }

    fn check(address: &str, tls: CheckStatus, http: CheckStatus) -> CandidateCheck {
        let address = address.parse::<IpAddr>().unwrap();
        let tls_stage = match tls {
            CheckStatus::Passed => DiagnosticStage::passed(
                DiagnosticStageKind::Tls,
                format!("TLS 握手成功，证书校验通过（{address}）"),
                None,
                10,
            ),
            CheckStatus::Failed => DiagnosticStage::failed(
                DiagnosticStageKind::Tls,
                format!("TLS 握手失败（{address}）"),
                None,
                Some(5),
            ),
            CheckStatus::Skipped => DiagnosticStage::skipped(DiagnosticStageKind::Tls, "跳过"),
        };
        let http_stage = match http {
            CheckStatus::Passed => {
                DiagnosticStage::passed(DiagnosticStageKind::Http, "GitHub 返回 HTTP 200", None, 20)
            }
            CheckStatus::Failed => DiagnosticStage::failed(
                DiagnosticStageKind::Http,
                "读取 GitHub HTTP 响应失败",
                None,
                Some(6),
            ),
            CheckStatus::Skipped => {
                DiagnosticStage::skipped(DiagnosticStageKind::Http, "TLS 未建立，未发送 HTTP 请求")
            }
        };
        CandidateCheck {
            address,
            tls: tls_stage,
            http: http_stage,
        }
    }

    #[test]
    fn aggregate_diagnostics_falls_back_to_a_slower_working_candidate() {
        let checks = vec![
            check("140.82.112.4", CheckStatus::Failed, CheckStatus::Skipped),
            check("140.82.113.4", CheckStatus::Passed, CheckStatus::Passed),
        ];
        let (tls, http) = summarize_candidate_checks(&checks);
        assert_eq!(tls.status, CheckStatus::Passed);
        assert!(tls.summary.contains("1/2"));
        assert_eq!(http.status, CheckStatus::Passed);
        assert!(http.summary.contains("1/2"));
        let report = DiagnosticReport {
            target: DIAGNOSTIC_TARGET.into(),
            port: DIAGNOSTIC_PORT,
            total_ms: 1,
            stages: vec![tls, http],
            candidates: Vec::new(),
            candidate_checks: checks,
        };
        assert!(report.is_reachable());
    }

    #[test]
    fn aggregate_diagnostics_reports_all_failed_candidates() {
        let checks = vec![
            check("140.82.112.4", CheckStatus::Failed, CheckStatus::Skipped),
            check("140.82.113.4", CheckStatus::Passed, CheckStatus::Failed),
        ];
        let (tls, http) = summarize_candidate_checks(&checks);
        assert_eq!(tls.status, CheckStatus::Passed);
        assert_eq!(http.status, CheckStatus::Failed);
        assert!(http.summary.contains("2 个可达候选"));
        assert!(http.detail.unwrap().contains("140.82.113.4"));
    }

    #[test]
    fn doh_providers_put_regional_fallbacks_before_global_endpoints() {
        let names = DOH_PROVIDERS
            .iter()
            .map(|provider| provider.name)
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec![
                "阿里云公共 DNS",
                "DNSPod DoH",
                "360 DoH",
                "Google Public DNS",
                "Cloudflare DoH",
            ]
        );
        for provider in &DOH_PROVIDERS {
            assert_eq!(
                provider.query_path(DIAGNOSTIC_TARGET),
                format!("{}?name=github.com&type=A", provider.endpoint)
            );
            assert_eq!(
                provider.query_path_for_type(DIAGNOSTIC_TARGET, "AAAA"),
                format!("{}?name=github.com&type=AAAA", provider.endpoint)
            );
            assert!(!provider.host.is_empty());
        }
    }

    #[test]
    fn doh_merge_prefers_ipv4_and_ignores_failed_aaaa() {
        let v4 = "140.82.112.4".parse::<IpAddr>().unwrap();
        let v6 = "2606:50c0:8000::153".parse::<IpAddr>().unwrap();
        let other_v6 = "2606:50c0:8001::153".parse::<IpAddr>().unwrap();
        assert_eq!(
            merge_doh_results(
                Ok(vec![v6, v4]),
                Ok(vec![v6, other_v6]),
            )
            .unwrap(),
            vec![v4, v6, other_v6]
        );
        assert_eq!(
            merge_doh_results(Ok(vec![v4]), Err(anyhow::anyhow!("no AAAA"))).unwrap(),
            vec![v4]
        );
        assert_eq!(
            merge_doh_results(Err(anyhow::anyhow!("A failed")), Ok(vec![v6])).unwrap(),
            vec![v6]
        );
        assert!(
            merge_doh_results(
                Err(anyhow::anyhow!("A failed")),
                Err(anyhow::anyhow!("AAAA failed"))
            )
            .is_err()
        );
    }
}
