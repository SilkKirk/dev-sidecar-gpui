use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    net::{IpAddr, SocketAddr},
    path::Path,
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use rustls::{
    ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    runtime::{Builder, Runtime},
    sync::{Notify, Semaphore, oneshot},
    time::timeout,
};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use url::Url;

use crate::{
    ca::{CertificateAuthority, crypto_provider},
    config::Config,
    dns_routing::{DnsRouter, canonical_routing_target, run_auto_refresh_loop},
    rules::{Action, RuleSet, normalize_host},
    stats::{Outcome, Stats, TrafficRecord},
};

const MAX_HEADERS: usize = 128;

#[derive(Debug)]
struct ParsedHead {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    http11: bool,
}

fn bind_socket_addr(host: &str, port: u16) -> Result<SocketAddr> {
    let ip: IpAddr = host
        .parse()
        .with_context(|| format!("无法解析监听 IP `{host}`"))?;
    Ok(SocketAddr::new(ip, port))
}

impl ParsedHead {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Debug)]
struct RequestTarget {
    scheme: String,
    host: String,
    port: u16,
    path: String,
}

#[derive(Debug)]
struct BufferedRequestBody {
    bytes: Vec<u8>,
    had_body_framing: bool,
}

struct ProxyOptions {
    intercept: bool,
    verify_upstream_tls: bool,
    timeout_ms: u64,
    max_request_body_bytes: usize,
    max_header_bytes: usize,
    max_connections: usize,
    max_concurrent_per_target: usize,
    max_concurrent_stream_uploads: usize,
    max_concurrent_buffered_request_bodies: usize,
    transfer_total_timeout_ms: u64,
    max_requests_per_second: u32,
    stream_request_body: bool,
    websocket_idle_timeout_secs: u64,
    opaque_connect_idle_timeout_secs: u64,
    tunnel_total_timeout_secs: u64,
}

const UPSTREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const UPSTREAM_IDLE_MAX_PER_KEY: usize = 4;
const UPSTREAM_IDLE_MAX_TOTAL: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct UpstreamKey {
    scheme: String,
    host: String,
    port: u16,
    sni: Option<String>,
    insecure: bool,
}

struct IdleUpstream {
    stream: Box<dyn IoStream>,
    idle_since: Instant,
}

#[derive(Default)]
struct UpstreamPool {
    idle: Mutex<HashMap<UpstreamKey, Vec<IdleUpstream>>>,
}

impl UpstreamPool {
    fn new() -> Self {
        Self::default()
    }

    fn take(&self, key: &UpstreamKey, now: Instant) -> Option<Box<dyn IoStream>> {
        let mut idle = self.idle.lock().unwrap_or_else(|error| error.into_inner());
        Self::prune_locked(&mut idle, now);
        idle.get_mut(key)?.pop().map(|entry| entry.stream)
    }

    fn put(&self, key: UpstreamKey, stream: Box<dyn IoStream>, now: Instant) {
        let mut idle = self.idle.lock().unwrap_or_else(|error| error.into_inner());
        Self::prune_locked(&mut idle, now);
        if idle.values().map(|entries| entries.len()).sum::<usize>() >= UPSTREAM_IDLE_MAX_TOTAL {
            return;
        }
        let entries = idle.entry(key).or_default();
        if entries.len() >= UPSTREAM_IDLE_MAX_PER_KEY {
            entries.remove(0);
        }
        entries.push(IdleUpstream {
            stream,
            idle_since: now,
        });
    }

    fn prune_locked(idle: &mut HashMap<UpstreamKey, Vec<IdleUpstream>>, now: Instant) {
        idle.retain(|_, entries| {
            entries.retain(|entry| {
                now.saturating_duration_since(entry.idle_since) <= UPSTREAM_IDLE_TIMEOUT
            });
            !entries.is_empty()
        });
    }
}

struct RequestRateLimit {
    rate_per_second: u32,
    state: Mutex<(f64, Instant)>,
}

impl RequestRateLimit {
    fn new(rate_per_second: u32) -> Self {
        Self {
            rate_per_second,
            state: Mutex::new((rate_per_second as f64, Instant::now())),
        }
    }

    fn try_acquire(&self, now: Instant) -> bool {
        if self.rate_per_second == 0 {
            return true;
        }
        let capacity = self.rate_per_second as f64;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let elapsed = now.saturating_duration_since(state.1).as_secs_f64();
        state.0 = (state.0 + elapsed * capacity).min(capacity);
        state.1 = now;
        if state.0 >= 1.0 {
            state.0 -= 1.0;
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TargetQuotaKey {
    protocol: String,
    host: String,
    port: u16,
    sni: Option<String>,
}

impl TargetQuotaKey {
    fn connect(host: &str, port: u16) -> Self {
        Self {
            protocol: "connect".into(),
            host: normalize_host(host),
            port,
            sni: None,
        }
    }

    fn for_http(protocol: &str, host: &str, port: u16, sni_override: Option<&str>) -> Self {
        let protocol = protocol.to_ascii_lowercase();
        let host = normalize_host(host);
        let uses_tls = protocol == "https" || protocol == "wss";
        let sni = uses_tls.then(|| normalize_host(sni_override.unwrap_or(&host)));
        Self {
            protocol,
            host,
            port,
            sni,
        }
    }
}

#[derive(Clone)]
struct TargetConcurrencyLimit {
    max_per_target: usize,
    active: Arc<Mutex<HashMap<TargetQuotaKey, usize>>>,
}

impl TargetConcurrencyLimit {
    fn new(max_per_target: usize) -> Self {
        Self {
            max_per_target,
            active: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn try_acquire(&self, key: TargetQuotaKey) -> Option<TargetPermit> {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let count = active.entry(key.clone()).or_insert(0);
        if *count >= self.max_per_target {
            return None;
        }
        *count += 1;
        Some(TargetPermit {
            active: self.active.clone(),
            key,
        })
    }
}

struct TargetPermit {
    active: Arc<Mutex<HashMap<TargetQuotaKey, usize>>>,
    key: TargetQuotaKey,
}

impl Drop for TargetPermit {
    fn drop(&mut self) {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let remove = active.get_mut(&self.key).is_some_and(|count| {
            *count = count.saturating_sub(1);
            *count == 0
        });
        if remove {
            active.remove(&self.key);
        }
    }
}

struct ProxyRuntime {
    rules: Arc<RwLock<Arc<RuleSet>>>,
    stats: Arc<Stats>,
    ca: CertificateAuthority,
    options: ProxyOptions,
    secure_client: TlsConnector,
    insecure_client: TlsConnector,
    upstream_pool: UpstreamPool,
    stream_upload_limit: Arc<Semaphore>,
    buffered_body_limit: Arc<Semaphore>,
    request_rate: RequestRateLimit,
    target_limit: TargetConcurrencyLimit,
    dns_router: Arc<DnsRouter>,
}

trait IoStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> IoStream for T {}

/// A running local HTTP/HTTPS proxy. Dropping it stops the listener and its Tokio runtime.
pub struct RunningProxy {
    addr: SocketAddr,
    runtime: Option<Runtime>,
    shutdown: Option<oneshot::Sender<()>>,
    rules: Arc<RwLock<Arc<RuleSet>>>,
    stats: Arc<Stats>,
}

impl RunningProxy {
    /// Bind the configured address, load/create the local CA and start accepting connections.
    pub fn start(config: &Config, home: &Path, stats: Arc<Stats>) -> Result<Self> {
        Self::start_with_router(config, home, stats, Arc::new(DnsRouter::new()))
    }

    /// Start with an existing in-memory DNS router. The GUI uses this to share
    /// user-applied routes with the proxy runtime; tests can use it with an
    /// isolated router. Routes are process-local and never persisted.
    pub fn start_with_router(
        config: &Config,
        home: &Path,
        stats: Arc<Stats>,
        dns_router: Arc<DnsRouter>,
    ) -> Result<Self> {
        config.validate().context("配置校验失败")?;
        dns_router.configure(&config.dns_routing);
        let bind_addr = bind_socket_addr(&config.server.host, config.server.port)?;
        let std_listener = std::net::TcpListener::bind(bind_addr)
            .with_context(|| format!("无法监听 {bind_addr}（端口可能已被占用）"))?;
        std_listener
            .set_nonblocking(true)
            .context("无法把监听套接字设为非阻塞")?;

        let ca = CertificateAuthority::ensure(home)?;
        let rules = Arc::new(RwLock::new(Arc::new(RuleSet::compile(&config.rules)?)));
        let (secure_client, insecure_client) = build_client_configs()?;
        let options = ProxyOptions {
            intercept: config.server.intercept,
            verify_upstream_tls: config.server.verify_upstream_tls,
            timeout_ms: config.server.default_timeout_ms,
            max_request_body_bytes: config.server.max_request_body_bytes,
            max_header_bytes: config.server.max_header_bytes,
            max_connections: config.server.max_connections,
            max_concurrent_per_target: config.server.max_concurrent_per_target,
            max_concurrent_stream_uploads: config.server.max_concurrent_stream_uploads,
            max_concurrent_buffered_request_bodies: config
                .server
                .max_concurrent_buffered_request_bodies,
            transfer_total_timeout_ms: config.server.transfer_total_timeout_ms,
            max_requests_per_second: config.server.max_requests_per_second,
            stream_request_body: config.server.stream_request_body,
            websocket_idle_timeout_secs: config.server.websocket_idle_timeout_secs,
            opaque_connect_idle_timeout_secs: config.server.opaque_connect_idle_timeout_secs,
            tunnel_total_timeout_secs: config.server.tunnel_total_timeout_secs,
        };
        let max_connections = options.max_connections;
        let runtime_state = Arc::new(ProxyRuntime {
            rules: rules.clone(),
            stats: stats.clone(),
            ca,
            options,
            secure_client,
            insecure_client,
            upstream_pool: UpstreamPool::new(),
            stream_upload_limit: Arc::new(Semaphore::new(
                config.server.max_concurrent_stream_uploads,
            )),
            buffered_body_limit: Arc::new(Semaphore::new(
                config.server.max_concurrent_buffered_request_bodies,
            )),
            request_rate: RequestRateLimit::new(config.server.max_requests_per_second),
            target_limit: TargetConcurrencyLimit::new(config.server.max_concurrent_per_target),
            dns_router: dns_router.clone(),
        });

        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("ds-proxy")
            .enable_all()
            .build()
            .context("无法创建代理运行时")?;
        let listener = runtime
            .block_on(async { TcpListener::from_std(std_listener) })
            .context("无法把监听套接字交给 Tokio")?;
        let addr = listener.local_addr()?;
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let connection_limit = Arc::new(Semaphore::new(max_connections));

        runtime.spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _peer)) => match connection_limit.clone().try_acquire_owned() {
                                Ok(permit) => {
                                    let state = runtime_state.clone();
                                    tokio::spawn(async move {
                                        let _permit = permit;
                                        if let Err(error) = handle_connection(stream, state).await {
                                            eprintln!("[ds-proxy] 连接处理失败: {error:#}");
                                        }
                                    });
                                }
                                Err(_) => {
                                    // No extra task is spawned for rejected sockets, so a
                                    // connection flood cannot bypass the cap through an
                                    // unbounded rejection path.
                                    let _ = stream.try_write(
                                        b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                    );
                                }
                            },
                            Err(error) => {
                                eprintln!("[ds-proxy] 接受连接失败: {error}");
                                tokio::time::sleep(Duration::from_millis(100)).await;
                            }
                        }
                    }
                }
            }
        });
        runtime.spawn(run_auto_refresh_loop(dns_router));
        stats.reset();

        Ok(Self {
            addr,
            runtime: Some(runtime),
            shutdown: Some(shutdown_tx),
            rules,
            stats,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn stats(&self) -> Arc<Stats> {
        self.stats.clone()
    }

    /// Atomically replace the rule table. Server options and the listening port still need a restart.
    pub fn reload_rules(&self, config: &Config) -> Result<()> {
        let compiled = Arc::new(RuleSet::compile(&config.rules)?);
        *self.rules.write().unwrap_or_else(|e| e.into_inner()) = compiled;
        Ok(())
    }

    /// Stop accepting connections and give in-flight tasks a short grace period.
    pub fn stop(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        if let Some(sender) = self.shutdown.take() {
            let _ = sender.send(());
        }
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(Duration::from_millis(250));
        }
    }
}

impl Drop for RunningProxy {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

/// Shared wall-clock budget for one forwarded HTTP exchange.
///
/// The deadline is anchored at the request's `started` instant and shared by
/// request-body reads, upstream connect/TLS, request writes, response-head
/// reads, response-body relays and the final flush/shutdown. Every I/O waits
/// for at most `per_io` *and* the remaining budget, so later phases cannot
/// restart the total wall-clock limit.
#[derive(Clone, Copy)]
struct TransferBudget {
    deadline: Instant,
    per_io: Duration,
    total: Duration,
}

impl TransferBudget {
    fn new(started: Instant, per_io: Duration, total: Duration) -> Self {
        Self {
            deadline: started + total,
            per_io,
            total,
        }
    }

    /// Remaining wall-clock budget; zero once the deadline has passed.
    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    /// Timeout for one I/O step: the smaller of the per-I/O limit and the
    /// remaining total budget.
    fn io_timeout(&self) -> Duration {
        self.per_io.min(self.remaining())
    }

    /// Timeout for a locally generated status/error response. These writes are
    /// bounded by the per-I/O limit even after the forwarding budget is spent,
    /// so the client still receives the mapped 400/502/503/504 status.
    fn local_response_timeout(&self) -> Duration {
        self.per_io
    }

    /// Per-I/O idle limit without subtracting the shared budget. Streaming
    /// uploads are wrapped by the remaining budget as a whole, so expiry there
    /// still maps to the 504 total-timeout result instead of a 400 client read
    /// timeout.
    fn idle_timeout(&self) -> Duration {
        self.per_io
    }

    /// Whether the shared deadline has passed.
    fn is_exhausted(&self) -> bool {
        Instant::now() >= self.deadline
    }
}

async fn handle_connection(mut stream: TcpStream, state: Arc<ProxyRuntime>) -> Result<()> {
    let started = Instant::now();
    let (head, rest) = timeout(
        Duration::from_millis(state.options.timeout_ms),
        read_head(&mut stream, state.options.max_header_bytes),
    )
    .await
    .map_err(|_| anyhow::anyhow!("等待客户端请求头超时"))??;
    if head.method.eq_ignore_ascii_case("CONNECT") {
        return handle_connect(stream, &head, state, started).await;
    }
    serve_http_requests(&mut stream, &state, head, rest, "http", None, 80).await
}

async fn serve_http_requests<S>(
    stream: &mut S,
    state: &ProxyRuntime,
    first_head: ParsedHead,
    first_rest: Vec<u8>,
    scheme: &str,
    fallback_host: Option<&str>,
    fallback_port: u16,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut pending = Some((first_head, first_rest));
    loop {
        let Some((head, rest)) = pending.take() else {
            return Ok(());
        };
        let mut keep_alive = false;
        handle_http_exchange(
            stream,
            state,
            &head,
            rest,
            scheme,
            fallback_host,
            fallback_port,
            Instant::now(),
            &mut keep_alive,
        )
        .await?;
        if !keep_alive {
            return Ok(());
        }
        let next = timeout(
            Duration::from_millis(state.options.timeout_ms),
            read_head(stream, state.options.max_header_bytes),
        )
        .await;
        if let Ok(Ok((head, rest))) = next {
            pending = Some((head, rest));
        } else {
            return Ok(());
        }
    }
}

async fn handle_connect(
    mut client: TcpStream,
    head: &ParsedHead,
    state: Arc<ProxyRuntime>,
    started: Instant,
) -> Result<()> {
    // Do not echo the raw request target into traffic logs: a malformed target
    // can carry query parameters and credentials that must stay out of JSONL.
    let (host, port) = split_host_port(&head.target, 443).context("无效的 CONNECT 目标")?;
    let host = normalize_host(&host);
    let budget = TransferBudget::new(
        started,
        Duration::from_millis(state.options.timeout_ms),
        Duration::from_millis(state.options.transfer_total_timeout_ms),
    );
    if !state.request_rate.try_acquire(Instant::now()) {
        let message = format!(
            "请求速率超过上限（{} 次/秒），请稍后重试",
            state.options.max_requests_per_second
        );
        let _ = write_simple_response_with_timeout(
            &mut client,
            429,
            "Too Many Requests",
            &text_headers(),
            message.as_bytes(),
            budget.local_response_timeout(),
        )
        .await;
        record_traffic(
            &state.stats,
            "CONNECT",
            &host,
            "/",
            "CONNECT 速率限制",
            Outcome::Failed,
            None,
            Some(429),
            started,
            message.len() as u64,
            Some(message),
        );
        return Ok(());
    }
    let should_intercept = state.options.intercept
        && state
            .rules
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .should_intercept(&host);

    if should_intercept {
        let server_config = match state.ca.server_config(&host) {
            Ok(config) => config,
            Err(error) => {
                let message = format!("无法为 {host} 签发证书: {error:#}");
                let _ = write_simple_response_with_timeout(
                    &mut client,
                    502,
                    "Bad Gateway",
                    &text_headers(),
                    message.as_bytes(),
                    budget.local_response_timeout(),
                )
                .await;
                record_traffic(
                    &state.stats,
                    "CONNECT",
                    &host,
                    "/",
                    "签发证书失败",
                    Outcome::Failed,
                    None,
                    Some(502),
                    started,
                    message.len() as u64,
                    Some(message),
                );
                return Ok(());
            }
        };
        let handshake_timeout = budget.io_timeout();
        write_and_flush_with_timeout(
            &mut client,
            b"HTTP/1.1 200 Connection Established\r\nProxy-Agent: dev-sidecar-gpui\r\n\r\n",
            handshake_timeout,
            "回复客户端 CONNECT 200",
        )
        .await
        .map_err(anyhow::Error::msg)
        .context("无法回复 CONNECT 200")?;

        let acceptor = TlsAcceptor::from(server_config);
        let mut tls = match timeout(budget.io_timeout(), acceptor.accept(client)).await {
            Ok(Ok(tls)) => tls,
            Ok(Err(error)) => {
                let message = format!("客户端 TLS 握手失败: {error}");
                record_traffic(
                    &state.stats,
                    "CONNECT",
                    &host,
                    "/",
                    "TLS 握手失败",
                    Outcome::Failed,
                    None,
                    None,
                    started,
                    0,
                    Some(message),
                );
                return Ok(());
            }
            Err(_) => {
                let message = "客户端 TLS 握手超时".to_string();
                record_traffic(
                    &state.stats,
                    "CONNECT",
                    &host,
                    "/",
                    "TLS 握手超时",
                    Outcome::Failed,
                    None,
                    None,
                    started,
                    0,
                    Some(message),
                );
                return Ok(());
            }
        };

        let (inner_head, rest) = match timeout(
            budget.io_timeout(),
            read_head(&mut tls, state.options.max_header_bytes),
        )
        .await
        {
            Ok(Ok(value)) => value,
            Ok(Err(error)) => {
                record_traffic(
                    &state.stats,
                    "CONNECT",
                    &host,
                    "/",
                    "TLS 解密请求失败",
                    Outcome::Failed,
                    None,
                    None,
                    Instant::now(),
                    0,
                    Some(format!("{error:#}")),
                );
                return Ok(());
            }
            Err(_) => {
                record_traffic(
                    &state.stats,
                    "CONNECT",
                    &host,
                    "/",
                    "TLS 解密请求超时",
                    Outcome::Failed,
                    None,
                    None,
                    Instant::now(),
                    0,
                    Some("等待解密请求头超时".to_string()),
                );
                return Ok(());
            }
        };
        return serve_http_requests(
            &mut tls,
            &state,
            inner_head,
            rest,
            "https",
            Some(&host),
            port,
        )
        .await;
    }

    // No matching rule: keep the connection opaque. This is also the safe mode for HTTPS.
    let Some(_target_permit) = state
        .target_limit
        .try_acquire(TargetQuotaKey::connect(&host, port))
    else {
        let message = format!(
            "目标 {host}:{port} 的并发连接数已达上限（{}），请稍后重试",
            state.options.max_concurrent_per_target
        );
        let _ = write_simple_response_with_timeout(
            &mut client,
            503,
            "Service Unavailable",
            &text_headers(),
            message.as_bytes(),
            budget.local_response_timeout(),
        )
        .await;
        record_traffic(
            &state.stats,
            "CONNECT",
            &host,
            "/",
            "CONNECT 目标并发限制",
            Outcome::Failed,
            None,
            Some(503),
            started,
            message.len() as u64,
            Some(message),
        );
        return Ok(());
    };
    let mut upstream = match connect_tcp_with_route(&state, &host, port, budget.io_timeout()).await
    {
        Ok(stream) => stream,
        Err((message, status, reason)) => {
            let _ = write_simple_response_with_timeout(
                &mut client,
                status,
                reason,
                &text_headers(),
                message.as_bytes(),
                budget.local_response_timeout(),
            )
            .await;
            record_traffic(
                &state.stats,
                "CONNECT",
                &host,
                "/",
                "CONNECT 隧道",
                Outcome::Failed,
                None,
                Some(status),
                started,
                message.len() as u64,
                Some(message),
            );
            return Ok(());
        }
    };
    // If a route survived the connect, this tunnel is pinned to its IP. A
    // later interruption evicts it for subsequent connections, but cannot
    // replay bytes already exchanged through the opaque tunnel.
    let active_route_ip = state.dns_router.route_for(&host).map(|route| route.ip);

    write_and_flush_with_timeout(
        &mut client,
        b"HTTP/1.1 200 Connection Established\r\nProxy-Agent: dev-sidecar-gpui\r\n\r\n",
        budget.io_timeout(),
        "回复客户端 CONNECT 200",
    )
    .await
    .map_err(anyhow::Error::msg)
    .context("无法回复 CONNECT 200")?;
    let idle_timeout = (state.options.opaque_connect_idle_timeout_secs > 0)
        .then(|| Duration::from_secs(state.options.opaque_connect_idle_timeout_secs));
    let total_timeout = (state.options.tunnel_total_timeout_secs > 0)
        .then(|| Duration::from_secs(state.options.tunnel_total_timeout_secs));
    let copied = if idle_timeout.is_none() && total_timeout.is_none() {
        tokio::io::copy_bidirectional(&mut client, &mut upstream)
            .await
            .map_err(|error| TunnelStop::Io(format!("隧道中断: {error}")))
    } else {
        copy_bidirectional_with_tunnel_limits(
            &mut client,
            &mut upstream,
            TunnelKind::Connect,
            idle_timeout,
            total_timeout,
        )
        .await
    };
    match copied {
        Ok((sent, received)) => record_traffic(
            &state.stats,
            "CONNECT",
            &host,
            "/",
            "CONNECT 隧道",
            Outcome::Forwarded,
            None,
            Some(200),
            started,
            sent.saturating_add(received),
            None,
        ),
        Err(stop) => {
            let local_timeout = stop.is_local_timeout();
            let message = stop.into_message();
            if !local_timeout && let Some(ip) = active_route_ip {
                state.dns_router.route_failed(&host, ip, &message);
            }
            record_traffic(
                &state.stats,
                "CONNECT",
                &host,
                "/",
                "CONNECT 隧道",
                Outcome::Failed,
                None,
                Some(200),
                started,
                0,
                Some(message),
            );
        }
    }
    Ok(())
}

/// Connect to an original upstream target, preferring its applied user-space
/// route. A failed/timed-out routed TCP attempt is evicted and falls back to
/// system DNS exactly once. Non-whitelist targets and disabled routing never
/// enter this path.
async fn connect_tcp_with_route(
    state: &ProxyRuntime,
    target: &str,
    port: u16,
    timeout_duration: Duration,
) -> std::result::Result<TcpStream, (String, u16, &'static str)> {
    with_route_fallback(
        &state.dns_router,
        target,
        |ip| async move { connect_tcp_once(target, port, timeout_duration, Some(ip)).await },
        || async move { connect_tcp_once(target, port, timeout_duration, None).await },
    )
    .await
}

async fn connect_tcp_once(
    target: &str,
    port: u16,
    timeout_duration: Duration,
    route_ip: Option<IpAddr>,
) -> std::result::Result<TcpStream, (String, u16, &'static str)> {
    let connect = async {
        match route_ip {
            Some(ip) => TcpStream::connect(SocketAddr::new(ip, port)).await,
            None => TcpStream::connect((target, port)).await,
        }
    };
    match timeout(timeout_duration, connect).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(error)) => {
            let via = route_ip
                .map(|ip| format!("（优选 IP {ip}）"))
                .unwrap_or_default();
            Err((
                format!("无法连接 {target}:{port}{via}: {error}"),
                502,
                "Bad Gateway",
            ))
        }
        Err(_) => {
            let via = route_ip
                .map(|ip| format!("（优选 IP {ip}）"))
                .unwrap_or_default();
            Err((
                format!("连接 {target}:{port}{via} 超时"),
                504,
                "Gateway Timeout",
            ))
        }
    }
}

/// Run a routed attempt when one is applied; on any failure evict that route
/// and call the system-DNS attempt exactly once. The two attempts share this
/// state machine so TCP-only tunnels and verified-TLS upstreams cannot drift.
async fn with_route_fallback<T, FR, FS>(
    router: &DnsRouter,
    target: &str,
    route_attempt: impl FnOnce(IpAddr) -> FR,
    system_attempt: impl FnOnce() -> FS,
) -> std::result::Result<T, (String, u16, &'static str)>
where
    FR: Future<Output = std::result::Result<T, (String, u16, &'static str)>>,
    FS: Future<Output = std::result::Result<T, (String, u16, &'static str)>>,
{
    if let Some(route) = router.route_for(target) {
        match route_attempt(route.ip).await {
            Ok(value) => return Ok(value),
            Err((message, _, _)) => {
                router.route_failed(target, route.ip, &message);
            }
        }
    }
    system_attempt().await
}

fn upstream_pool_key(
    scheme: &str,
    host: &str,
    port: u16,
    sni: Option<&str>,
    insecure: bool,
) -> UpstreamKey {
    if scheme == "https" {
        UpstreamKey {
            scheme: "https".to_string(),
            host: host.to_string(),
            port,
            sni: Some(sni.unwrap_or(host).to_string()),
            insecure,
        }
    } else {
        UpstreamKey {
            scheme: scheme.to_string(),
            host: host.to_string(),
            port,
            sni: None,
            insecure: false,
        }
    }
}

#[derive(Clone, Copy)]
struct UpstreamConnectSpec<'a> {
    scheme: &'a str,
    host: &'a str,
    port: u16,
    sni: Option<&'a str>,
    insecure: bool,
    route_target: Option<&'a str>,
}

async fn open_upstream_connection(
    state: &ProxyRuntime,
    spec: &UpstreamConnectSpec<'_>,
    budget: TransferBudget,
) -> std::result::Result<Box<dyn IoStream>, (String, u16, &'static str)> {
    with_route_fallback(
        &state.dns_router,
        spec.route_target.unwrap_or(""),
        |ip| async move { open_upstream_connection_once(state, spec, Some(ip), budget).await },
        || async move { open_upstream_connection_once(state, spec, None, budget).await },
    )
    .await
}

async fn open_upstream_connection_once(
    state: &ProxyRuntime,
    spec: &UpstreamConnectSpec<'_>,
    route_ip: Option<IpAddr>,
    budget: TransferBudget,
) -> std::result::Result<Box<dyn IoStream>, (String, u16, &'static str)> {
    let UpstreamConnectSpec {
        scheme,
        host: upstream_host,
        port: upstream_port,
        sni: upstream_sni,
        insecure: insecure_upstream,
        route_target: _,
    } = *spec;
    let connect = async {
        match route_ip {
            Some(ip) => TcpStream::connect(SocketAddr::new(ip, upstream_port)).await,
            None => TcpStream::connect((upstream_host, upstream_port)).await,
        }
    };
    let tcp = match timeout(budget.io_timeout(), connect).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            let via = route_ip
                .map(|ip| format!("（优选 IP {ip}）"))
                .unwrap_or_default();
            return Err((
                format!("无法连接上游 {upstream_host}:{upstream_port}{via}: {error}"),
                502,
                "Bad Gateway",
            ));
        }
        Err(_) => {
            let via = route_ip
                .map(|ip| format!("（优选 IP {ip}）"))
                .unwrap_or_default();
            return Err((
                format!("连接上游 {upstream_host}:{upstream_port}{via} 超时"),
                504,
                "Gateway Timeout",
            ));
        }
    };
    if scheme == "https" {
        let connector = if insecure_upstream {
            &state.insecure_client
        } else {
            &state.secure_client
        };
        let server_name_text = upstream_sni.unwrap_or(upstream_host);
        let server_name = match ServerName::try_from(server_name_text.to_string()) {
            Ok(name) => name,
            Err(error) => {
                return Err((
                    format!("无效的上游 TLS 主机名 `{server_name_text}`: {error}"),
                    502,
                    "Bad Gateway",
                ));
            }
        };
        let tls_stream =
            match timeout(budget.io_timeout(), connector.connect(server_name, tcp)).await {
            Ok(Ok(tls)) => tls,
            Ok(Err(error)) => {
                return Err((
                    format!("连接上游 TLS `{server_name_text}` 失败: {error}"),
                    502,
                    "Bad Gateway",
                ));
            }
            Err(_) => {
                return Err((
                    format!("上游 TLS 握手超时: {server_name_text}"),
                    504,
                    "Gateway Timeout",
                ));
            }
        };
        Ok(Box::new(tls_stream))
    } else {
        Ok(Box::new(tcp))
    }
}

async fn write_and_flush_with_timeout<W>(
    writer: &mut W,
    bytes: &[u8],
    timeout_duration: Duration,
    label: &str,
) -> std::result::Result<(), String>
where
    W: AsyncWrite + Unpin,
{
    let operation = async {
        writer
            .write_all(bytes)
            .await
            .map_err(|error| format!("{label}失败: {error}"))?;
        writer
            .flush()
            .await
            .map_err(|error| format!("{label}刷新失败: {error}"))
    };
    match timeout(timeout_duration, operation).await {
        Ok(result) => result,
        Err(_) => Err(format!(
            "{label}超时（{} ms 内未完成）",
            timeout_duration.as_millis()
        )),
    }
}

async fn send_upstream_request(
    upstream: &mut Box<dyn IoStream>,
    outbound: &[u8],
    pending_upgrade_bytes: &[u8],
    budget: TransferBudget,
    upstream_host: &str,
    upstream_port: u16,
    first: &mut [u8],
) -> std::result::Result<usize, (String, u16, &'static str)> {
    if let Err(error) =
        write_and_flush_with_timeout(upstream, outbound, budget.io_timeout(), "向上游发送请求").await
    {
        return Err((error, 502, "Bad Gateway"));
    }
    if !pending_upgrade_bytes.is_empty()
        && let Err(error) = write_and_flush_with_timeout(
            upstream,
            pending_upgrade_bytes,
            budget.io_timeout(),
            "发送 WebSocket 升级初始数据",
        )
        .await
    {
        return Err((error, 502, "Bad Gateway"));
    }
    match timeout(budget.io_timeout(), upstream.read(first)).await {
        Ok(Ok(0)) => Err(("上游返回了空响应".to_string(), 502, "Bad Gateway")),
        Ok(Ok(read)) => Ok(read),
        Ok(Err(error)) => Err((format!("读取上游响应失败: {error}"), 502, "Bad Gateway")),
        Err(_) => Err((
            format!("等待上游响应超时: {upstream_host}:{upstream_port}"),
            504,
            "Gateway Timeout",
        )),
    }
}

/// Stream a fixed-length client body to an upstream connection.
///
/// The outbound head already carries the original Content-Length (after
/// protected headers were stripped/rebuilt), and exactly that many bytes are
/// relayed in bounded chunks. The entire body is never buffered; each client
/// read and upstream write uses `budget.io_timeout()` (the per-I/O limit capped
/// by the remaining shared total budget). Streaming requests never use the
/// upstream pool or automatic retry.
#[allow(clippy::too_many_arguments)]
async fn send_streaming_upstream_request<S>(
    upstream: &mut Box<dyn IoStream>,
    outbound_head: &[u8],
    client: &mut S,
    initial_body: &[u8],
    body_length: usize,
    budget: TransferBudget,
    upstream_host: &str,
    upstream_port: u16,
    first: &mut [u8],
) -> std::result::Result<usize, (String, u16, &'static str)>
where
    S: AsyncRead + Unpin,
{
    match timeout(budget.idle_timeout(), upstream.write_all(outbound_head)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            return Err((format!("向上游发送请求失败: {error}"), 502, "Bad Gateway"));
        }
        Err(_) => {
            return Err((
                format!("向上游发送请求超时: {upstream_host}:{upstream_port}"),
                504,
                "Gateway Timeout",
            ));
        }
    }
    match timeout(budget.idle_timeout(), upstream.flush()).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            return Err((format!("刷新上游连接失败: {error}"), 502, "Bad Gateway"));
        }
        Err(_) => {
            return Err((
                format!("刷新上游连接超时: {upstream_host}:{upstream_port}"),
                504,
                "Gateway Timeout",
            ));
        }
    }

    let mut remaining = body_length;
    let initial_take = initial_body.len().min(remaining);
    if initial_take > 0 {
        match timeout(
            budget.idle_timeout(),
            upstream.write_all(&initial_body[..initial_take]),
        )
        .await
        {
            Ok(Ok(())) => remaining -= initial_take,
            Ok(Err(error)) => {
                return Err((format!("向上游发送请求体失败: {error}"), 502, "Bad Gateway"));
            }
            Err(_) => {
                return Err((
                    format!("向上游发送请求体超时: {upstream_host}:{upstream_port}"),
                    504,
                    "Gateway Timeout",
                ));
            }
        }
    }
    let mut buffer = [0u8; 16 * 1024];
    while remaining > 0 {
        let want = remaining.min(buffer.len());
        let io_timeout = budget.idle_timeout();
        let read = match timeout(io_timeout, client.read(&mut buffer[..want])).await {
            Ok(Ok(0)) => return Err(("请求体提前结束".to_string(), 400, "Bad Request")),
            Ok(Ok(read)) => read,
            Ok(Err(error)) => {
                return Err((format!("读取客户端请求体失败: {error}"), 400, "Bad Request"));
            }
            Err(_) => {
                return Err((
                    format!("等待客户端请求体超时（{} ms）", io_timeout.as_millis()),
                    400,
                    "Bad Request",
                ));
            }
        };
        match timeout(budget.idle_timeout(), upstream.write_all(&buffer[..read])).await {
            Ok(Ok(())) => remaining -= read,
            Ok(Err(error)) => {
                return Err((format!("向上游发送请求体失败: {error}"), 502, "Bad Gateway"));
            }
            Err(_) => {
                return Err((
                    format!("向上游发送请求体超时: {upstream_host}:{upstream_port}"),
                    504,
                    "Gateway Timeout",
                ));
            }
        }
    }
    match timeout(budget.idle_timeout(), upstream.flush()).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            return Err((format!("刷新上游请求体失败: {error}"), 502, "Bad Gateway"));
        }
        Err(_) => {
            return Err((
                format!("刷新上游请求体超时: {upstream_host}:{upstream_port}"),
                504,
                "Gateway Timeout",
            ));
        }
    }
    match timeout(budget.idle_timeout(), upstream.read(first)).await {
        Ok(Ok(0)) => Err(("上游返回了空响应".to_string(), 502, "Bad Gateway")),
        Ok(Ok(read)) => Ok(read),
        Ok(Err(error)) => Err((format!("读取上游响应失败: {error}"), 502, "Bad Gateway")),
        Err(_) => Err((
            format!("等待上游响应超时: {upstream_host}:{upstream_port}"),
            504,
            "Gateway Timeout",
        )),
    }
}

async fn write_streaming_upstream_bytes(
    upstream: &mut Box<dyn IoStream>,
    bytes: &[u8],
    budget: TransferBudget,
    upstream_host: &str,
    upstream_port: u16,
) -> std::result::Result<(), (String, u16, &'static str)> {
    if bytes.is_empty() {
        return Ok(());
    }
    match timeout(budget.idle_timeout(), upstream.write_all(bytes)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err((format!("向上游发送请求体失败: {error}"), 502, "Bad Gateway")),
        Err(_) => Err((
            format!("向上游发送请求体超时: {upstream_host}:{upstream_port}"),
            504,
            "Gateway Timeout",
        )),
    }
}

/// Incremental reader for a chunked client upload. Only the currently
/// unconsumed input window, a bounded size/trailer line and at most 16 KiB of
/// fresh client data are held in memory; chunk payloads are forwarded as they
/// arrive and never accumulated into a decoded body buffer.
struct ClientChunkedUploadReader<'a, S> {
    client: &'a mut S,
    buffer: Vec<u8>,
    position: usize,
    budget: TransferBudget,
}

impl<'a, S> ClientChunkedUploadReader<'a, S>
where
    S: AsyncRead + Unpin,
{
    fn new(
        client: &'a mut S,
        initial: &[u8],
        budget: TransferBudget,
    ) -> ClientChunkedUploadReader<'a, S> {
        ClientChunkedUploadReader {
            client,
            buffer: initial.to_vec(),
            position: 0,
            budget,
        }
    }

    async fn refill(&mut self) -> std::result::Result<bool, (String, u16, &'static str)> {
        if self.position > 0 {
            self.buffer.drain(..self.position);
            self.position = 0;
        }
        let mut chunk = [0u8; 16 * 1024];
        let io_timeout = self.budget.idle_timeout();
        match timeout(io_timeout, self.client.read(&mut chunk)).await {
            Ok(Ok(0)) => Ok(false),
            Ok(Ok(read)) => {
                self.buffer.extend_from_slice(&chunk[..read]);
                Ok(true)
            }
            Ok(Err(error)) => Err((format!("读取客户端请求体失败: {error}"), 400, "Bad Request")),
            Err(_) => Err((
                format!("等待客户端请求体超时（{} ms）", io_timeout.as_millis()),
                400,
                "Bad Request",
            )),
        }
    }

    async fn read_line(
        &mut self,
        max_line: usize,
        label: &str,
    ) -> std::result::Result<Vec<u8>, (String, u16, &'static str)> {
        loop {
            if let Some(end) = self.buffer[self.position..]
                .windows(2)
                .position(|window| window == b"\r\n")
            {
                if end > max_line {
                    return Err((
                        format!("{label}超过上限 {max_line} 字节"),
                        400,
                        "Bad Request",
                    ));
                }
                let line = self.buffer[self.position..self.position + end].to_vec();
                self.position += end + 2;
                return Ok(line);
            }
            if self.buffer.len() - self.position > max_line {
                return Err((
                    format!("{label}超过上限 {max_line} 字节"),
                    400,
                    "Bad Request",
                ));
            }
            if !self.refill().await? {
                return Err((
                    format!("chunked 请求体提前结束（等待{label}）"),
                    400,
                    "Bad Request",
                ));
            }
        }
    }

    async fn forward_data(
        &mut self,
        upstream: &mut Box<dyn IoStream>,
        mut remaining: usize,
        upstream_host: &str,
        upstream_port: u16,
    ) -> std::result::Result<(), (String, u16, &'static str)> {
        while remaining > 0 {
            if self.position == self.buffer.len() && !self.refill().await? {
                return Err(("chunked 请求体提前结束".to_string(), 400, "Bad Request"));
            }
            let available = self.buffer.len() - self.position;
            let take = available.min(remaining);
            write_streaming_upstream_bytes(
                upstream,
                &self.buffer[self.position..self.position + take],
                self.budget,
                upstream_host,
                upstream_port,
            )
            .await?;
            self.position += take;
            remaining -= take;
        }
        Ok(())
    }

    async fn consume_data_crlf(&mut self) -> std::result::Result<(), (String, u16, &'static str)> {
        while self.buffer.len() - self.position < 2 {
            if !self.refill().await? {
                return Err((
                    "chunked 数据块末尾缺少 CRLF".to_string(),
                    400,
                    "Bad Request",
                ));
            }
        }
        if self.buffer.get(self.position..self.position + 2) != Some(b"\r\n".as_slice()) {
            return Err((
                "chunked 数据块末尾缺少 CRLF".to_string(),
                400,
                "Bad Request",
            ));
        }
        self.position += 2;
        Ok(())
    }
}

/// Stream a validated chunked client upload to an upstream connection.
///
/// Chunk-size lines (including extensions) and payload bytes are forwarded
/// incrementally. Trailer fields are bounded/validated but not forwarded, so
/// the upstream terminal chunk is followed by an empty trailer section. The
/// cumulative decoded payload is checked against `max_body` before each new
/// chunk is announced upstream; once a violation is detected the caller drops
/// the upstream connection and never retries the request.
#[allow(clippy::too_many_arguments)]
async fn send_chunked_streaming_upstream_request<S>(
    upstream: &mut Box<dyn IoStream>,
    outbound_head: &[u8],
    client: &mut S,
    initial_body: &[u8],
    max_body: usize,
    budget: TransferBudget,
    upstream_host: &str,
    upstream_port: u16,
    first: &mut [u8],
) -> std::result::Result<usize, (String, u16, &'static str)>
where
    S: AsyncRead + Unpin,
{
    match timeout(budget.idle_timeout(), upstream.write_all(outbound_head)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            return Err((format!("向上游发送请求失败: {error}"), 502, "Bad Gateway"));
        }
        Err(_) => {
            return Err((
                format!("向上游发送请求超时: {upstream_host}:{upstream_port}"),
                504,
                "Gateway Timeout",
            ));
        }
    }
    match timeout(budget.idle_timeout(), upstream.flush()).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            return Err((format!("刷新上游连接失败: {error}"), 502, "Bad Gateway"));
        }
        Err(_) => {
            return Err((
                format!("刷新上游连接超时: {upstream_host}:{upstream_port}"),
                504,
                "Gateway Timeout",
            ));
        }
    }

    let mut reader = ClientChunkedUploadReader::new(client, initial_body, budget);
    let mut decoded_total = 0usize;
    loop {
        let line = reader.read_line(MAX_CHUNK_LINE_BYTES, "分块长度行").await?;
        let size_part = line.split(|byte| *byte == b';').next().unwrap_or(&line);
        let size_text = std::str::from_utf8(size_part)
            .map_err(|_| ("chunked 分块长度不是 ASCII".to_string(), 400, "Bad Request"))?
            .trim();
        if size_text.is_empty() || !size_text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(("无效的 chunked 分块长度".to_string(), 400, "Bad Request"));
        }
        let size = usize::from_str_radix(size_text, 16).map_err(|_| {
            (
                "无效的 chunked 分块长度（数值溢出）".to_string(),
                400,
                "Bad Request",
            )
        })?;
        if size == 0 {
            write_streaming_upstream_bytes(
                upstream,
                &line,
                budget,
                upstream_host,
                upstream_port,
            )
            .await?;
            write_streaming_upstream_bytes(
                upstream,
                b"\r\n",
                budget,
                upstream_host,
                upstream_port,
            )
            .await?;
            let mut trailer_bytes = 0usize;
            loop {
                let trailer = reader.read_line(MAX_CHUNK_LINE_BYTES, "trailer 行").await?;
                if trailer.is_empty() {
                    break;
                }
                trailer_bytes = trailer_bytes.saturating_add(trailer.len());
                if trailer_bytes > MAX_TRAILER_BYTES {
                    return Err((
                        format!("chunked trailer 超过上限 {MAX_TRAILER_BYTES} 字节"),
                        400,
                        "Bad Request",
                    ));
                }
            }
            // Trailer fields are intentionally not forwarded; terminate the
            // chunked body with an empty trailer section.
            write_streaming_upstream_bytes(
                upstream,
                b"\r\n",
                budget,
                upstream_host,
                upstream_port,
            )
            .await?;
            break;
        }
        if size > max_body.saturating_sub(decoded_total) {
            return Err((
                format!("chunked 请求体超过上限 {max_body} 字节"),
                400,
                "Bad Request",
            ));
        }
        write_streaming_upstream_bytes(
            upstream,
            &line,
            budget,
            upstream_host,
            upstream_port,
        )
        .await?;
        write_streaming_upstream_bytes(
            upstream,
            b"\r\n",
            budget,
            upstream_host,
            upstream_port,
        )
        .await?;
        reader
            .forward_data(upstream, size, upstream_host, upstream_port)
            .await?;
        reader.consume_data_crlf().await?;
        write_streaming_upstream_bytes(
            upstream,
            b"\r\n",
            budget,
            upstream_host,
            upstream_port,
        )
        .await?;
        decoded_total += size;
    }
    match timeout(budget.idle_timeout(), upstream.flush()).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            return Err((format!("刷新上游请求体失败: {error}"), 502, "Bad Gateway"));
        }
        Err(_) => {
            return Err((
                format!("刷新上游请求体超时: {upstream_host}:{upstream_port}"),
                504,
                "Gateway Timeout",
            ));
        }
    }
    match timeout(budget.idle_timeout(), upstream.read(first)).await {
        Ok(Ok(0)) => Err(("上游返回了空响应".to_string(), 502, "Bad Gateway")),
        Ok(Ok(read)) => Ok(read),
        Ok(Err(error)) => Err((format!("读取上游响应失败: {error}"), 502, "Bad Gateway")),
        Err(_) => Err((
            format!("等待上游响应超时: {upstream_host}:{upstream_port}"),
            504,
            "Gateway Timeout",
        )),
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_http_exchange<S>(
    stream: &mut S,
    state: &ProxyRuntime,
    head: &ParsedHead,
    rest: Vec<u8>,
    scheme: &str,
    fallback_host: Option<&str>,
    fallback_port: u16,
    started: Instant,
    keep_alive: &mut bool,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let method = head.method.clone();
    let budget = TransferBudget::new(
        started,
        Duration::from_millis(state.options.timeout_ms),
        Duration::from_millis(state.options.transfer_total_timeout_ms),
    );
    let allow_local_keep_alive = local_keep_alive_allowed(head, rest.len());
    let target = match parse_request_target(head, scheme, fallback_host, fallback_port) {
        Ok(target) => target,
        Err(error) => {
            let message = format!("{error:#}");
            let _ = write_simple_response_with_timeout(
                stream,
                400,
                "Bad Request",
                &text_headers(),
                message.as_bytes(),
                budget.local_response_timeout(),
            )
            .await;
            record_traffic(
                &state.stats,
                &method,
                fallback_host.unwrap_or("unknown"),
                "/",
                "请求解析失败",
                Outcome::Failed,
                None,
                Some(400),
                started,
                message.len() as u64,
                Some(message),
            );
            return Ok(());
        }
    };

    let rule = state
        .rules
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .match_request(&target.host, &target.path)
        .cloned();
    let log_path = target.path.split('?').next().unwrap_or("/").to_string();
    if !state.request_rate.try_acquire(Instant::now()) {
        let message = format!(
            "请求速率超过上限（{} 次/秒），请稍后重试",
            state.options.max_requests_per_second
        );
        let _ = write_simple_response_with_timeout(
            stream,
            429,
            "Too Many Requests",
            &text_headers(),
            message.as_bytes(),
            budget.local_response_timeout(),
        )
        .await;
        record_traffic(
            &state.stats,
            &method,
            &target.host,
            &log_path,
            "请求速率限制",
            Outcome::Failed,
            None,
            Some(429),
            started,
            message.len() as u64,
            Some(message),
        );
        return Ok(());
    }
    let mut rule_id = None;
    let mut action_label = "直连转发".to_string();
    let mut upstream_host = target.host.clone();
    let mut upstream_port = target.port;
    let mut upstream_sni: Option<String> = None;
    let mut insecure_upstream = !state.options.verify_upstream_tls;
    let mut request_header_edits: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut response_header_edits: BTreeMap<String, Option<String>> = BTreeMap::new();

    if let Some(rule) = &rule {
        rule_id = Some(rule.id.clone());
        action_label = rule.action.label().to_string();
        match &rule.action {
            Action::Redirect {
                to,
                status,
                headers,
            } => {
                let suffix = if target.path.starts_with('/') {
                    target.path.clone()
                } else {
                    format!("/{}", target.path)
                };
                let location = format!("{}{}", to.trim_end_matches('/'), suffix);
                let body = format!("Redirecting to {location}\n");
                let mut response_headers = vec![
                    ("Location", location.clone()),
                    ("Content-Type", "text/plain; charset=utf-8".to_string()),
                ];
                for (name, value) in headers {
                    response_headers.push((name.as_str(), value.clone()));
                }
                let written = write_local_response_with_timeout(
                    stream,
                    *status,
                    reason_phrase(*status),
                    &response_headers,
                    body.as_bytes(),
                    allow_local_keep_alive,
                    budget.local_response_timeout(),
                )
                .await
                .is_ok();
                if written {
                    *keep_alive = allow_local_keep_alive;
                }
                record_traffic(
                    &state.stats,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    Outcome::Redirected,
                    rule_id,
                    Some(*status),
                    started,
                    body.len() as u64,
                    None,
                );
                return Ok(());
            }
            Action::Block {
                status,
                body,
                headers,
            } => {
                let body = body
                    .clone()
                    .unwrap_or_else(|| "Blocked by dev-sidecar-gpui\n".to_string());
                let mut response_headers = text_headers();
                for (name, value) in headers {
                    response_headers.push((name.as_str(), value.clone()));
                }
                let written = write_local_response_with_timeout(
                    stream,
                    *status,
                    reason_phrase(*status),
                    &response_headers,
                    body.as_bytes(),
                    allow_local_keep_alive,
                    budget.local_response_timeout(),
                )
                .await
                .is_ok();
                if written {
                    *keep_alive = allow_local_keep_alive;
                }
                record_traffic(
                    &state.stats,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    Outcome::Blocked,
                    rule_id,
                    Some(*status),
                    started,
                    body.len() as u64,
                    None,
                );
                return Ok(());
            }
            Action::Mock {
                status,
                content_type,
                body,
                headers,
            } => {
                let mut response_headers = vec![("Content-Type", content_type.clone())];
                for (name, value) in headers {
                    response_headers.push((name.as_str(), value.clone()));
                }
                let written = write_local_response_with_timeout(
                    stream,
                    *status,
                    reason_phrase(*status),
                    &response_headers,
                    body.as_bytes(),
                    allow_local_keep_alive,
                    budget.local_response_timeout(),
                )
                .await
                .is_ok();
                if written {
                    *keep_alive = allow_local_keep_alive;
                }
                record_traffic(
                    &state.stats,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    Outcome::Mocked,
                    rule_id,
                    Some(*status),
                    started,
                    body.len() as u64,
                    None,
                );
                return Ok(());
            }
            Action::RewriteHost {
                host,
                port,
                sni,
                insecure,
                request_headers,
                response_headers,
            } => {
                upstream_host = normalize_host(host);
                if let Some(port) = port {
                    upstream_port = *port;
                }
                upstream_sni = sni.clone();
                insecure_upstream |= *insecure;
                request_header_edits = request_headers.clone();
                response_header_edits = response_headers.clone();
            }
            Action::Pass => {}
        }
    }

    let websocket_upgrade = is_websocket_upgrade(head);
    let quota_protocol = if websocket_upgrade {
        if target.scheme == "https" {
            "wss"
        } else {
            "ws"
        }
    } else {
        target.scheme.as_str()
    };
    let quota_key = TargetQuotaKey::for_http(
        quota_protocol,
        &upstream_host,
        upstream_port,
        upstream_sni.as_deref(),
    );
    let Some(_target_permit) = state.target_limit.try_acquire(quota_key) else {
        let message = format!(
            "目标 {upstream_host}:{upstream_port} 的并发连接数已达上限（{}），请稍后重试",
            state.options.max_concurrent_per_target
        );
        let _ = write_simple_response_with_timeout(
            stream,
            503,
            "Service Unavailable",
            &text_headers(),
            message.as_bytes(),
            budget.local_response_timeout(),
        )
        .await;
        record_traffic(
            &state.stats,
            &method,
            &target.host,
            &log_path,
            "目标并发限制",
            Outcome::Failed,
            rule_id,
            Some(503),
            started,
            message.len() as u64,
            Some(message),
        );
        return Ok(());
    };
    let streaming_plan = if !websocket_upgrade && state.options.stream_request_body {
        // Invalid framing falls back to read_request_body so the existing
        // 400 path validates and reports it before any upstream connection.
        plan_streaming_request_body(head, state.options.max_request_body_bytes)
            .ok()
            .flatten()
    } else {
        None
    };
    let mut upload_permit = if streaming_plan.is_some() {
        match state.stream_upload_limit.clone().try_acquire_owned() {
            Ok(permit) => Some(permit),
            Err(_) => {
                let message = format!(
                    "并发流式上传数已达上限（{}），请稍后重试",
                    state.options.max_concurrent_stream_uploads
                );
                let _ = write_simple_response_with_timeout(
                    stream,
                    503,
                    "Service Unavailable",
                    &text_headers(),
                    message.as_bytes(),
                    budget.local_response_timeout(),
                )
                .await;
                record_traffic(
                    &state.stats,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    Outcome::Failed,
                    rule_id,
                    Some(503),
                    started,
                    message.len() as u64,
                    Some(message),
                );
                return Ok(());
            }
        }
    } else {
        None
    };
    let buffered_body_permit =
        if !websocket_upgrade && streaming_plan.is_none() && request_declares_body(head) {
            match state.buffered_body_limit.clone().try_acquire_owned() {
                Ok(permit) => Some(permit),
                Err(_) => {
                    let message = format!(
                        "并发非流式请求体缓冲数已达上限（{}），请稍后重试",
                        state.options.max_concurrent_buffered_request_bodies
                    );
                    let _ = write_simple_response_with_timeout(
                        stream,
                        503,
                        "Service Unavailable",
                        &text_headers(),
                        message.as_bytes(),
                        budget.local_response_timeout(),
                    )
                    .await;
                    record_traffic(
                        &state.stats,
                        &method,
                        &target.host,
                        &log_path,
                        &action_label,
                        Outcome::Failed,
                        rule_id,
                        Some(503),
                        started,
                        message.len() as u64,
                        Some(message),
                    );
                    return Ok(());
                }
            }
        } else {
            None
        };
    let mut streaming_upload: Option<(StreamingRequestBody, Vec<u8>)> = None;
    let (body, pending_upgrade_bytes) = if websocket_upgrade {
        (
            BufferedRequestBody {
                bytes: Vec::new(),
                had_body_framing: false,
            },
            rest,
        )
    } else if let Some(kind) = streaming_plan {
        if request_expects_continue(head) {
            let io_timeout = budget.io_timeout();
            let sent = match timeout(io_timeout, async {
                stream
                    .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                    .await
                    .context("向客户端发送 100 Continue 失败")?;
                stream.flush().await.context("刷新 100 Continue 失败")
            })
            .await
            {
                Ok(result) => result,
                Err(_) => Err(anyhow::anyhow!(
                    "向客户端发送 100 Continue 超时（{} ms 内未完成）",
                    io_timeout.as_millis()
                )),
            };
            if let Err(error) = sent {
                let message = format!("{error:#}");
                let _ = write_simple_response_with_timeout(
                    stream,
                    400,
                    "Bad Request",
                    &text_headers(),
                    message.as_bytes(),
                    budget.local_response_timeout(),
                )
                .await;
                record_traffic(
                    &state.stats,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    Outcome::Failed,
                    rule_id,
                    Some(400),
                    started,
                    message.len() as u64,
                    Some(message),
                );
                return Ok(());
            }
        }
        streaming_upload = Some((kind, rest));
        (
            BufferedRequestBody {
                bytes: Vec::new(),
                had_body_framing: true,
            },
            Vec::new(),
        )
    } else {
        let body_timeout = budget.io_timeout();
        let body_result = read_buffered_body_with_deadline(
            stream,
            head,
            rest,
            state.options.max_request_body_bytes,
            body_timeout,
        )
        .await;
        let body = match body_result {
            Ok(body) => body,
            Err(message) => {
                let _ = write_simple_response_with_timeout(
                    stream,
                    400,
                    "Bad Request",
                    &text_headers(),
                    message.as_bytes(),
                    budget.local_response_timeout(),
                )
                .await;
                record_traffic(
                    &state.stats,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    Outcome::Failed,
                    rule_id,
                    Some(400),
                    started,
                    message.len() as u64,
                    Some(message),
                );
                return Ok(());
            }
        };
        (body, Vec::new())
    };

    // DNS routing applies only to an unmodified original whitelist target.
    // A rewrite to another host/port/SNI is an explicit different upstream and
    // must never inherit the original target's selected IP. Routed targets do
    // not enter the upstream keep-alive pool, so pooled connections cannot
    // outlive or cross an IP route change.
    let route_target = if upstream_host.eq_ignore_ascii_case(&target.host)
        && upstream_port == target.port
        && upstream_sni.is_none()
        && !matches!(
            rule.as_ref().map(|rule| &rule.action),
            Some(Action::RewriteHost { .. })
        ) {
        canonical_routing_target(&target.host).map(str::to_string)
    } else {
        None
    };
    // Upstream pooling is independent from whether this client connection can
    // be kept alive: safe, bodyless HTTP/1.1 requests may reuse an upstream
    // connection even when the client asked for Connection: close or uses
    // HTTP/1.0. Routed and WebSocket requests remain excluded.
    let had_body_framing = body.had_body_framing;
    let upstream_pool_request_eligible = !websocket_upgrade
        && route_target.is_none()
        && request_allows_upstream_pool(head, had_body_framing);
    let upstream_key = upstream_pool_key(
        &target.scheme,
        &upstream_host,
        upstream_port,
        upstream_sni.as_deref(),
        insecure_upstream,
    );
    let connection_mode = if websocket_upgrade {
        UpstreamConnectionMode::Upgrade
    } else if upstream_pool_request_eligible {
        UpstreamConnectionMode::KeepAlive
    } else {
        UpstreamConnectionMode::Close
    };
    let outbound = if let Some((body_kind, _)) = &streaming_upload {
        build_streaming_upstream_request_head(
            head,
            &target,
            &upstream_host,
            upstream_port,
            &request_header_edits,
            connection_mode,
            *body_kind,
        )
    } else {
        build_upstream_request(
            head,
            &target,
            &upstream_host,
            upstream_port,
            &body,
            &request_header_edits,
            connection_mode,
        )
    };
    // The buffered request bytes are now copied into `outbound`; release the
    // original buffer before opening the upstream connection. The permit stays
    // held until the outbound request has been written and the first response
    // read completes, then `outbound` and the permit are dropped together.
    drop(body);
    let mut pooled = if upstream_pool_request_eligible {
        state.upstream_pool.take(&upstream_key, Instant::now())
    } else {
        None
    };
    let mut first = vec![0u8; 16 * 1024];
    let (mut upstream, first_len) = loop {
        let from_pool = pooled.is_some();
        let mut candidate = match pooled.take() {
            Some(stream) => stream,
            None => match open_upstream_connection(
                state,
                &UpstreamConnectSpec {
                    scheme: &target.scheme,
                    host: &upstream_host,
                    port: upstream_port,
                    sni: upstream_sni.as_deref(),
                    insecure: insecure_upstream,
                    route_target: route_target.as_deref(),
                },
                budget,
            )
            .await
            {
                Ok(stream) => stream,
                Err((message, status, reason)) => {
                    return upstream_failure(
                        stream,
                        state,
                        &method,
                        &target.host,
                        &log_path,
                        &action_label,
                        rule_id,
                        started,
                        message,
                        status,
                        reason,
                    )
                    .await;
                }
            },
        };
        let send_result = if let Some((body_kind, initial_body)) = streaming_upload.as_mut() {
            match *body_kind {
                StreamingRequestBody::FixedLength(body_length) => {
                    let future = send_streaming_upstream_request(
                        &mut candidate,
                        &outbound,
                        stream,
                        initial_body,
                        body_length,
                        budget,
                        &upstream_host,
                        upstream_port,
                        &mut first,
                    );
                    match timeout(budget.remaining(), future).await {
                        Ok(result) => result,
                        Err(_) => Err((
                            format!("流式上传超过总时限（{} ms）", budget.total.as_millis()),
                            504,
                            "Gateway Timeout",
                        )),
                    }
                }
                StreamingRequestBody::Chunked => {
                    let future = send_chunked_streaming_upstream_request(
                        &mut candidate,
                        &outbound,
                        stream,
                        initial_body,
                        state.options.max_request_body_bytes,
                        budget,
                        &upstream_host,
                        upstream_port,
                        &mut first,
                    );
                    match timeout(budget.remaining(), future).await {
                        Ok(result) => result,
                        Err(_) => Err((
                            format!("流式上传超过总时限（{} ms）", budget.total.as_millis()),
                            504,
                            "Gateway Timeout",
                        )),
                    }
                }
            }
        } else {
            send_upstream_request(
                &mut candidate,
                &outbound,
                &pending_upgrade_bytes,
                budget,
                &upstream_host,
                upstream_port,
                &mut first,
            )
            .await
        };
        // The concurrency budget protects upload relay only; once the body is
        // sent or failed, release it before any response download begins.
        drop(upload_permit.take());
        match send_result {
            Ok(first_len) => break (candidate, first_len),
            Err((message, status, reason)) => {
                drop(candidate);
                if from_pool {
                    continue;
                }
                return upstream_failure(
                    stream,
                    state,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    rule_id,
                    started,
                    message,
                    status,
                    reason,
                )
                .await;
            }
        }
    };
    drop(outbound);
    drop(buffered_body_permit);
    // A response head can arrive across several reads. When the request is
    // eligible for client reuse, collect only until the end of the head (bounded
    // by max_header_bytes) so the existing keep-alive framing decision sees the
    // complete head. Any bytes already read past the head stay as the body
    // prefix; the body itself is never buffered as a whole.
    let collected_response = if (allow_local_keep_alive || upstream_pool_request_eligible)
        && !websocket_upgrade
        && header_end(&first[..first_len]).is_none()
    {
        match read_complete_response_head(
            &mut upstream,
            &first[..first_len],
            state.options.max_header_bytes,
            budget,
        )
        .await
        {
            Ok(complete) => Some(complete),
            Err((message, status, reason)) => {
                return upstream_failure(
                    stream,
                    state,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    rule_id,
                    started,
                    format!("读取可复用上游响应头失败: {message}"),
                    status,
                    reason,
                )
                .await;
            }
        }
    } else {
        None
    };
    let response_prefix: &[u8] = collected_response.as_deref().unwrap_or(&first[..first_len]);
    let upstream_status = parse_status_code(response_prefix);

    // Forwarded responses normally stay close-delimited because upstream gets Connection: close.
    // When the client is eligible and the complete upstream head is available (possibly from
    // multiple reads above), keep the client connection alive by framing the response ourselves:
    // forward exactly Content-Length bytes, relay upstream chunked framing through its terminal
    // trailer, or convert a close-delimited body to chunked framing up to upstream EOF. A clean
    // fixed-length response from a persistent HTTP/1.1 upstream may return that connection to the
    // idle pool.
    if allow_local_keep_alive
        && !websocket_upgrade
        && let Some(head_end) = header_end(response_prefix)
        && let Some(reuse) = reusable_forwarded_response(&response_prefix[..head_end])
    {
        let raw_head = &response_prefix[..head_end];
        let head = match reuse {
            ForwardedResponseReuse::CloseDelimited => {
                rewrite_reframed_chunked_response_head(raw_head, &response_header_edits)
            }
            ForwardedResponseReuse::FixedLength(_) | ForwardedResponseReuse::Chunked => {
                rewrite_keep_alive_response_head(raw_head, &response_header_edits)
            }
        };
        let head = match head {
            Ok(head) => head,
            Err(error) => {
                return upstream_failure(
                    stream,
                    state,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    rule_id,
                    started,
                    format!("重写可复用上游响应头失败: {error:#}"),
                    502,
                    "Bad Gateway",
                )
                .await;
            }
        };
        let body_prefix = &response_prefix[head_end..];
        let relay = match reuse {
            ForwardedResponseReuse::FixedLength(body_len) => {
                write_fixed_response_body(
                    stream,
                    &mut upstream,
                    &head,
                    body_prefix,
                    body_len,
                    budget,
                )
                .await
            }
            ForwardedResponseReuse::Chunked => {
                write_chunked_response_body(
                    stream,
                    &mut upstream,
                    &head,
                    body_prefix,
                    budget,
                )
                .await
            }
            ForwardedResponseReuse::CloseDelimited => write_reframed_chunked_response_body(
                stream,
                &mut upstream,
                &head,
                body_prefix,
                budget,
            )
            .await
            .map(|written| (written, false)),
        };
        match relay {
            Ok((written_bytes, upstream_clean)) => {
                let _ = timeout(budget.io_timeout(), stream.flush()).await;
                if upstream_clean
                    && upstream_pool_request_eligible
                    && response_allows_upstream_keep_alive(raw_head)
                {
                    state
                        .upstream_pool
                        .put(upstream_key.clone(), upstream, Instant::now());
                }
                *keep_alive = true;
                record_traffic(
                    &state.stats,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    Outcome::Forwarded,
                    rule_id,
                    upstream_status,
                    started,
                    written_bytes,
                    None,
                );
                return Ok(());
            }
            Err((written, message)) => {
                record_traffic(
                    &state.stats,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    Outcome::Failed,
                    rule_id.clone(),
                    upstream_status,
                    started,
                    written,
                    Some(message),
                );
                return Ok(());
            }
        }
    }

    // The client is not reusable (for example HTTP/1.0 or Connection: close),
    // but the upstream request is still a bodyless safe method. Relay the
    // exact response framing while closing the client, and return the upstream
    // connection to the pool only after a clean fixed/chunked response (or a
    // bodyless HEAD response with no bytes beyond its head).
    if upstream_pool_request_eligible
        && let Some(head_end) = header_end(response_prefix)
        && let Some(raw_head) = response_prefix.get(..head_end)
        && let Some(mode) = upstream_pool_response_mode(&head.method, raw_head)
    {
        let mut closing_edits = response_header_edits.clone();
        closing_edits.insert("Connection".into(), Some("close".into()));
        closing_edits.insert("Proxy-Connection".into(), None);
        let client_head = match rewrite_response_header_block(raw_head, &closing_edits) {
            Ok(head) => head,
            Err(error) => {
                return upstream_failure(
                    stream,
                    state,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    rule_id,
                    started,
                    format!("重写关闭客户端的上游响应头失败: {error:#}"),
                    502,
                    "Bad Gateway",
                )
                .await;
            }
        };
        let body_prefix = &response_prefix[head_end..];
        let relay = match mode {
            UpstreamPoolResponseMode::FixedLength(body_len) => {
                write_fixed_response_body(
                    stream,
                    &mut upstream,
                    &client_head,
                    body_prefix,
                    body_len,
                    budget,
                )
                .await
            }
            UpstreamPoolResponseMode::Chunked => {
                write_chunked_response_body(
                    stream,
                    &mut upstream,
                    &client_head,
                    body_prefix,
                    budget,
                )
                .await
            }
            UpstreamPoolResponseMode::HeadNoBody => {
                let clean = body_prefix.is_empty();
                match response_write_with_timeout(
                    stream,
                    &client_head,
                    budget.io_timeout(),
                    "向客户端写入响应头",
                )
                .await
                {
                    Ok(()) => Ok((client_head.len() as u64, clean)),
                    Err(error) => Err((0, error)),
                }
            }
        };
        match relay {
            Ok((written_bytes, upstream_clean)) => {
                let _ = timeout(budget.io_timeout(), stream.flush()).await;
                let _ = timeout(budget.io_timeout(), stream.shutdown()).await;
                if upstream_clean && response_allows_upstream_keep_alive(raw_head) {
                    state
                        .upstream_pool
                        .put(upstream_key.clone(), upstream, Instant::now());
                }
                record_traffic(
                    &state.stats,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    Outcome::Forwarded,
                    rule_id,
                    upstream_status,
                    started,
                    written_bytes,
                    None,
                );
                return Ok(());
            }
            Err((written, message)) => {
                let _ = timeout(budget.io_timeout(), stream.flush()).await;
                let _ = timeout(budget.io_timeout(), stream.shutdown()).await;
                record_traffic(
                    &state.stats,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    Outcome::Failed,
                    rule_id,
                    upstream_status,
                    started,
                    written,
                    Some(message),
                );
                return Ok(());
            }
        }
    }

    let written_bytes = if response_header_edits.is_empty() {
        if let Err(error) = response_write_with_timeout(
            stream,
            response_prefix,
            budget.io_timeout(),
            "向客户端写入响应",
        )
        .await
        {
            record_traffic(
                &state.stats,
                &method,
                &target.host,
                &log_path,
                &action_label,
                Outcome::Failed,
                rule_id.clone(),
                upstream_status,
                started,
                response_prefix.len() as u64,
                Some(error),
            );
            return Ok(());
        }
        let already_written = response_prefix.len() as u64;
        match relay_response_or_upgrade(
            stream,
            &mut upstream,
            upstream_status,
            websocket_upgrade,
            already_written,
            budget,
            state.options.websocket_idle_timeout_secs,
            state.options.tunnel_total_timeout_secs,
        )
        .await
        {
            Ok(written) => written,
            Err(message) => {
                record_traffic(
                    &state.stats,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    Outcome::Failed,
                    rule_id.clone(),
                    upstream_status,
                    started,
                    already_written,
                    Some(message),
                );
                return Ok(());
            }
        }
    } else {
        let header_timeout = budget.io_timeout();
        let (head, body_prefix) = match timeout(
            header_timeout,
            read_rewritten_response_head(
                &mut upstream,
                response_prefix,
                state.options.max_header_bytes,
                &response_header_edits,
            ),
        )
        .await
        {
            Ok(Ok(value)) => value,
            Ok(Err(error)) => {
                return upstream_failure(
                    stream,
                    state,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    rule_id,
                    started,
                    format!("读取或改写上游响应头失败: {error:#}"),
                    502,
                    "Bad Gateway",
                )
                .await;
            }
            Err(_) => {
                return upstream_failure(
                    stream,
                    state,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    rule_id,
                    started,
                    format!(
                        "读取上游响应头超时（{} ms 内未完成）",
                        header_timeout.as_millis()
                    ),
                    504,
                    "Gateway Timeout",
                )
                .await;
            }
        };
        if let Err(error) =
            response_write_with_timeout(stream, &head, budget.io_timeout(), "向客户端写入响应头").await
        {
            record_traffic(
                &state.stats,
                &method,
                &target.host,
                &log_path,
                &action_label,
                Outcome::Failed,
                rule_id.clone(),
                upstream_status,
                started,
                head.len() as u64,
                Some(error),
            );
            return Ok(());
        }
        if let Err(error) =
            response_write_with_timeout(stream, &body_prefix, budget.io_timeout(), "向客户端写入响应")
                .await
        {
            record_traffic(
                &state.stats,
                &method,
                &target.host,
                &log_path,
                &action_label,
                Outcome::Failed,
                rule_id.clone(),
                upstream_status,
                started,
                head.len() as u64,
                Some(error),
            );
            return Ok(());
        }
        let already_written = head.len() as u64 + body_prefix.len() as u64;
        match relay_response_or_upgrade(
            stream,
            &mut upstream,
            upstream_status,
            websocket_upgrade,
            already_written,
            budget,
            state.options.websocket_idle_timeout_secs,
            state.options.tunnel_total_timeout_secs,
        )
        .await
        {
            Ok(written) => written,
            Err(message) => {
                record_traffic(
                    &state.stats,
                    &method,
                    &target.host,
                    &log_path,
                    &action_label,
                    Outcome::Failed,
                    rule_id.clone(),
                    upstream_status,
                    started,
                    already_written,
                    Some(message),
                );
                return Ok(());
            }
        }
    };
    let _ = timeout(budget.io_timeout(), stream.flush()).await;
    let _ = timeout(budget.io_timeout(), stream.shutdown()).await;
    record_traffic(
        &state.stats,
        &method,
        &target.host,
        &log_path,
        &action_label,
        Outcome::Forwarded,
        rule_id,
        upstream_status,
        started,
        written_bytes,
        None,
    );
    Ok(())
}

fn fixed_response_body_length(raw_head: &[u8]) -> Option<u64> {
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut response = httparse::Response::new(&mut headers);
    match response.parse(raw_head).ok()? {
        httparse::Status::Complete(_) => {}
        httparse::Status::Partial => return None,
    }
    let status = response.code?;
    if !(200..=599).contains(&status)
        || response.headers.iter().any(|header| {
            !header.name.is_empty() && header.name.eq_ignore_ascii_case("transfer-encoding")
        })
    {
        return None;
    }
    if matches!(status, 204 | 205 | 304) {
        return Some(0);
    }
    let mut lengths = response.headers.iter().filter(|header| {
        !header.name.is_empty() && header.name.eq_ignore_ascii_case("content-length")
    });
    let header = lengths.next()?;
    if lengths.next().is_some() {
        return None;
    }
    let value = std::str::from_utf8(header.value).ok()?.trim();
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

fn chunked_response_keep_alive_allowed(raw_head: &[u8]) -> bool {
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut response = httparse::Response::new(&mut headers);
    if !matches!(response.parse(raw_head), Ok(httparse::Status::Complete(_)))
        || response.version != Some(1)
    {
        return false;
    }
    let Some(status) = response.code else {
        return false;
    };
    if !(200..=599).contains(&status) || matches!(status, 204 | 205 | 304) {
        return false;
    }
    if response
        .headers
        .iter()
        .any(|header| !header.name.is_empty() && header.name.eq_ignore_ascii_case("content-length"))
    {
        return false;
    }
    let mut encodings = response.headers.iter().filter(|header| {
        !header.name.is_empty() && header.name.eq_ignore_ascii_case("transfer-encoding")
    });
    let Some(encoding) = encodings.next() else {
        return false;
    };
    if encodings.next().is_some() {
        return false;
    }
    std::str::from_utf8(encoding.value)
        .is_ok_and(|value| value.trim().eq_ignore_ascii_case("chunked"))
}

fn close_delimited_response_keep_alive_allowed(raw_head: &[u8]) -> bool {
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut response = httparse::Response::new(&mut headers);
    if !matches!(response.parse(raw_head), Ok(httparse::Status::Complete(_)))
        || response.version != Some(1)
    {
        return false;
    }
    let Some(status) = response.code else {
        return false;
    };
    if !(200..=599).contains(&status) || matches!(status, 204 | 205 | 304) {
        return false;
    }
    !response.headers.iter().any(|header| {
        !header.name.is_empty()
            && (header.name.eq_ignore_ascii_case("content-length")
                || header.name.eq_ignore_ascii_case("transfer-encoding"))
    })
}

#[derive(Clone, Copy)]
enum ForwardedResponseReuse {
    FixedLength(u64),
    Chunked,
    CloseDelimited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpstreamPoolResponseMode {
    FixedLength(u64),
    Chunked,
    HeadNoBody,
}

#[derive(Clone, Copy)]
enum UpstreamConnectionMode {
    Close,
    KeepAlive,
    Upgrade,
}

fn reusable_forwarded_response(raw_head: &[u8]) -> Option<ForwardedResponseReuse> {
    if let Some(body_len) = fixed_response_body_length(raw_head) {
        return Some(ForwardedResponseReuse::FixedLength(body_len));
    }
    if chunked_response_keep_alive_allowed(raw_head) {
        return Some(ForwardedResponseReuse::Chunked);
    }
    if close_delimited_response_keep_alive_allowed(raw_head) {
        return Some(ForwardedResponseReuse::CloseDelimited);
    }
    None
}

fn response_allows_upstream_keep_alive(raw_head: &[u8]) -> bool {
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut response = httparse::Response::new(&mut headers);
    if !matches!(response.parse(raw_head), Ok(httparse::Status::Complete(_)))
        || response.version != Some(1)
    {
        return false;
    }
    let Some(status) = response.code else {
        return false;
    };
    if !(200..=599).contains(&status) {
        return false;
    }
    for header in response
        .headers
        .iter()
        .filter(|header| !header.name.is_empty())
    {
        if !header.name.eq_ignore_ascii_case("connection")
            && !header.name.eq_ignore_ascii_case("proxy-connection")
        {
            continue;
        }
        let Ok(value) = std::str::from_utf8(header.value) else {
            return false;
        };
        if value
            .split(',')
            .map(|token| token.trim())
            .any(|token| !token.is_empty() && !token.eq_ignore_ascii_case("keep-alive"))
        {
            return false;
        }
    }
    true
}

fn head_response_allows_upstream_pooling(raw_head: &[u8]) -> bool {
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut response = httparse::Response::new(&mut headers);
    if !matches!(response.parse(raw_head), Ok(httparse::Status::Complete(_)))
        || response.version != Some(1)
    {
        return false;
    }
    let Some(status) = response.code else {
        return false;
    };
    if !(200..=599).contains(&status) {
        return false;
    }
    let mut content_length_seen = false;
    for header in response
        .headers
        .iter()
        .filter(|header| !header.name.is_empty())
    {
        if header.name.eq_ignore_ascii_case("transfer-encoding") {
            return false;
        }
        if header.name.eq_ignore_ascii_case("content-length") {
            if content_length_seen {
                return false;
            }
            content_length_seen = true;
            let Ok(value) = std::str::from_utf8(header.value) else {
                return false;
            };
            let value = value.trim();
            if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return false;
            }
        }
    }
    true
}

/// Decide whether a response may return an upstream connection to the pool.
///
/// This is deliberately independent from client-side reuse. A response to
/// HEAD never has a message body even if Content-Length describes the
/// corresponding GET; its caller must only pool when no extra bytes were
/// already read past the response head.
fn upstream_pool_response_mode(method: &str, raw_head: &[u8]) -> Option<UpstreamPoolResponseMode> {
    if !response_allows_upstream_keep_alive(raw_head) {
        return None;
    }
    if method.eq_ignore_ascii_case("HEAD") {
        return head_response_allows_upstream_pooling(raw_head)
            .then_some(UpstreamPoolResponseMode::HeadNoBody);
    }
    if !(method.eq_ignore_ascii_case("GET")
        || method.eq_ignore_ascii_case("OPTIONS")
        || method.eq_ignore_ascii_case("TRACE"))
    {
        return None;
    }
    if let Some(body_len) = fixed_response_body_length(raw_head) {
        return Some(UpstreamPoolResponseMode::FixedLength(body_len));
    }
    chunked_response_keep_alive_allowed(raw_head).then_some(UpstreamPoolResponseMode::Chunked)
}

fn rewrite_keep_alive_response_head(
    raw_head: &[u8],
    user_edits: &BTreeMap<String, Option<String>>,
) -> Result<Vec<u8>> {
    let mut edits = user_edits.clone();
    edits.insert("Connection".into(), Some("keep-alive".into()));
    edits.insert("Proxy-Connection".into(), None);
    rewrite_response_header_block(raw_head, &edits)
}

fn rewrite_reframed_chunked_response_head(
    raw_head: &[u8],
    user_edits: &BTreeMap<String, Option<String>>,
) -> Result<Vec<u8>> {
    let mut edits = user_edits.clone();
    edits.insert("Connection".into(), Some("keep-alive".into()));
    edits.insert("Proxy-Connection".into(), None);
    edits.insert("Transfer-Encoding".into(), Some("chunked".into()));
    edits.insert("Trailer".into(), None);
    rewrite_response_header_block(raw_head, &edits)
}

const MAX_RESPONSE_CHUNK_LINE_BYTES: usize = 8 * 1024;
const MAX_RESPONSE_TRAILER_BYTES: usize = 64 * 1024;

async fn response_read_with_timeout<U>(
    upstream: &mut U,
    buffer: &mut [u8],
    timeout_duration: Duration,
    label: &str,
) -> std::result::Result<usize, String>
where
    U: AsyncRead + Unpin,
{
    match timeout(timeout_duration, upstream.read(buffer)).await {
        Ok(Ok(read)) => Ok(read),
        Ok(Err(error)) => Err(format!("{label}失败: {error}")),
        Err(_) => Err(format!(
            "{label}超时（{} ms 内无进展）",
            timeout_duration.as_millis()
        )),
    }
}

async fn response_write_with_timeout<W>(
    writer: &mut W,
    bytes: &[u8],
    timeout_duration: Duration,
    label: &str,
) -> std::result::Result<(), String>
where
    W: AsyncWrite + Unpin,
{
    match timeout(timeout_duration, writer.write_all(bytes)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(format!("{label}失败: {error}")),
        Err(_) => Err(format!(
            "{label}超时（{} ms 内无进展）",
            timeout_duration.as_millis()
        )),
    }
}

#[derive(Clone, Copy)]
enum ChunkedRelayState {
    SizeLine,
    Data { remaining: u64 },
    DataCr,
    DataLf,
    Trailers,
}

async fn write_chunked_response_body<C, U>(
    client: &mut C,
    upstream: &mut U,
    head: &[u8],
    body_prefix: &[u8],
    budget: TransferBudget,
) -> std::result::Result<(u64, bool), (u64, String)>
where
    C: AsyncWrite + Unpin,
    U: AsyncRead + Unpin,
{
    let mut written = 0u64;
    let total_timeout_error = |written: u64| {
        (
            written,
            format!(
                "上游 chunked 响应体传输超过总时限（{} ms）",
                budget.total.as_millis()
            ),
        )
    };
    if let Err(error) =
        response_write_with_timeout(client, head, budget.io_timeout(), "向客户端写入响应头").await
    {
        return Err((written, error));
    }
    written = written.saturating_add(head.len() as u64);

    let mut state = ChunkedRelayState::SizeLine;
    let mut line = Vec::new();
    let mut trailer_bytes = 0usize;
    let mut pending = body_prefix.to_vec();
    loop {
        if budget.is_exhausted() {
            return Err(total_timeout_error(written));
        }
        let mut consumed = 0usize;
        let mut finished = false;
        while consumed < pending.len() {
            match state {
                ChunkedRelayState::SizeLine => {
                    let byte = pending[consumed];
                    consumed += 1;
                    if byte == b'\n' {
                        if line.last() != Some(&b'\r') {
                            return Err((written, "上游 chunked 分块长度行缺少 CRLF".to_string()));
                        }
                        let _ = line.pop();
                        let size_part = line
                            .split(|part| *part == b';')
                            .next()
                            .unwrap_or(line.as_slice());
                        let size_text = match std::str::from_utf8(size_part) {
                            Ok(text) => text.trim(),
                            Err(_) => {
                                return Err((
                                    written,
                                    "无效的上游 chunked 分块长度（非 ASCII）".to_string(),
                                ));
                            }
                        };
                        if size_text.is_empty()
                            || !size_text.bytes().all(|part| part.is_ascii_hexdigit())
                        {
                            return Err((
                                written,
                                "无效的上游 chunked 分块长度（非十六进制）".to_string(),
                            ));
                        }
                        let Ok(size) = u64::from_str_radix(size_text, 16) else {
                            return Err((
                                written,
                                "无效的上游 chunked 分块长度（数值溢出）".to_string(),
                            ));
                        };
                        line.clear();
                        state = if size == 0 {
                            ChunkedRelayState::Trailers
                        } else {
                            ChunkedRelayState::Data { remaining: size }
                        };
                    } else {
                        line.push(byte);
                        if line.len() > MAX_RESPONSE_CHUNK_LINE_BYTES {
                            return Err((
                                written,
                                format!(
                                    "上游 chunked 分块长度行超过上限 {MAX_RESPONSE_CHUNK_LINE_BYTES} 字节"
                                ),
                            ));
                        }
                    }
                }
                ChunkedRelayState::Data { remaining } => {
                    let available = (pending.len() - consumed) as u64;
                    let take = remaining.min(available);
                    consumed += take as usize;
                    let remaining = remaining - take;
                    state = if remaining == 0 {
                        ChunkedRelayState::DataCr
                    } else {
                        ChunkedRelayState::Data { remaining }
                    };
                }
                ChunkedRelayState::DataCr => {
                    if pending[consumed] != b'\r' {
                        return Err((written, "上游 chunked 数据块末尾缺少 CRLF".to_string()));
                    }
                    consumed += 1;
                    state = ChunkedRelayState::DataLf;
                }
                ChunkedRelayState::DataLf => {
                    if pending[consumed] != b'\n' {
                        return Err((written, "上游 chunked 数据块末尾缺少 CRLF".to_string()));
                    }
                    consumed += 1;
                    state = ChunkedRelayState::SizeLine;
                }
                ChunkedRelayState::Trailers => {
                    let byte = pending[consumed];
                    consumed += 1;
                    if byte == b'\n' {
                        if line.last() != Some(&b'\r') {
                            return Err((written, "上游 chunked trailer 行缺少 CRLF".to_string()));
                        }
                        let _ = line.pop();
                        if line.is_empty() {
                            finished = true;
                            break;
                        }
                        trailer_bytes = trailer_bytes.saturating_add(line.len());
                        if trailer_bytes > MAX_RESPONSE_TRAILER_BYTES {
                            return Err((
                                written,
                                format!(
                                    "上游 chunked trailer 超过上限 {MAX_RESPONSE_TRAILER_BYTES} 字节"
                                ),
                            ));
                        }
                        line.clear();
                    } else {
                        line.push(byte);
                        if line.len() > MAX_RESPONSE_CHUNK_LINE_BYTES {
                            return Err((
                                written,
                                format!(
                                    "上游 chunked trailer 行超过上限 {MAX_RESPONSE_CHUNK_LINE_BYTES} 字节"
                                ),
                            ));
                        }
                    }
                }
            }
        }
        if consumed > 0 {
            if let Err(error) = response_write_with_timeout(
                client,
                &pending[..consumed],
                budget.io_timeout(),
                "向客户端写入 chunked 响应体",
            )
            .await
            {
                if budget.is_exhausted() {
                    return Err(total_timeout_error(written));
                }
                return Err((written, error));
            }
            written = written.saturating_add(consumed as u64);
        }
        if finished {
            return Ok((written, consumed == pending.len()));
        }
        pending.clear();
        let mut chunk = [0u8; 16 * 1024];
        let read = match response_read_with_timeout(
            upstream,
            &mut chunk,
            budget.io_timeout(),
            "读取上游 chunked 响应体",
        )
        .await
        {
            Ok(0) => {
                return Err((written, "上游 chunked 响应体在结束块前关闭".to_string()));
            }
            Ok(read) => read,
            Err(_) if budget.is_exhausted() => return Err(total_timeout_error(written)),
            Err(error) => return Err((written, error)),
        };
        pending.extend_from_slice(&chunk[..read]);
    }
}

async fn write_reframed_chunked_response_body<C, U>(
    client: &mut C,
    upstream: &mut U,
    head: &[u8],
    body_prefix: &[u8],
    budget: TransferBudget,
) -> std::result::Result<u64, (u64, String)>
where
    C: AsyncWrite + Unpin,
    U: AsyncRead + Unpin,
{
    let mut written = 0u64;
    let total_timeout_error = |written: u64| {
        (
            written,
            format!(
                "无长度响应体传输超过总时限（{} ms）",
                budget.total.as_millis()
            ),
        )
    };
    if budget.is_exhausted() {
        return Err(total_timeout_error(written));
    }
    if let Err(error) =
        response_write_with_timeout(client, head, budget.io_timeout(), "向客户端写入响应头").await
    {
        return Err((written, error));
    }
    written = written.saturating_add(head.len() as u64);

    if !body_prefix.is_empty() {
        match write_reframed_chunk(client, body_prefix, budget).await {
            Ok(bytes) => written = written.saturating_add(bytes),
            Err(_) if budget.is_exhausted() => return Err(total_timeout_error(written)),
            Err(error) => return Err((written, error)),
        }
    }
    let mut buffer = [0u8; 16 * 1024];
    loop {
        if budget.is_exhausted() {
            return Err(total_timeout_error(written));
        }
        match response_read_with_timeout(
            upstream,
            &mut buffer,
            budget.io_timeout(),
            "读取上游无长度响应体",
        )
        .await
        {
            Ok(0) => {
                if let Err(error) = response_write_with_timeout(
                    client,
                    b"0\r\n\r\n",
                    budget.io_timeout(),
                    "向客户端写入 chunked 终止块",
                )
                .await
                {
                    if budget.is_exhausted() {
                        return Err(total_timeout_error(written));
                    }
                    return Err((written, error));
                }
                written = written.saturating_add(5);
                return Ok(written);
            }
            Ok(read) => match write_reframed_chunk(client, &buffer[..read], budget).await
            {
                Ok(bytes) => written = written.saturating_add(bytes),
                Err(_) if budget.is_exhausted() => return Err(total_timeout_error(written)),
                Err(error) => return Err((written, error)),
            },
            Err(_) if budget.is_exhausted() => return Err(total_timeout_error(written)),
            Err(error) => return Err((written, error)),
        }
    }
}

async fn write_reframed_chunk<C>(
    client: &mut C,
    data: &[u8],
    budget: TransferBudget,
) -> std::result::Result<u64, String>
where
    C: AsyncWrite + Unpin,
{
    let header = format!("{:x}\r\n", data.len());
    response_write_with_timeout(
        client,
        header.as_bytes(),
        budget.io_timeout(),
        "向客户端写入分块响应体",
    )
    .await?;
    response_write_with_timeout(client, data, budget.io_timeout(), "向客户端写入分块响应体").await?;
    response_write_with_timeout(client, b"\r\n", budget.io_timeout(), "向客户端写入分块响应体")
        .await?;
    Ok(header.len() as u64 + data.len() as u64 + 2)
}

async fn write_fixed_response_body<S>(
    stream: &mut S,
    upstream: &mut Box<dyn IoStream>,
    head: &[u8],
    body_prefix: &[u8],
    body_len: u64,
    budget: TransferBudget,
) -> std::result::Result<(u64, bool), (u64, String)>
where
    S: AsyncWrite + Unpin,
{
    let mut written = 0u64;
    let mut clean = (body_prefix.len() as u64) <= body_len;
    let total_timeout_error = |written: u64| {
        (
            written,
            format!(
                "定长响应体传输超过总时限（{} ms）",
                budget.total.as_millis()
            ),
        )
    };
    if let Err(error) =
        response_write_with_timeout(stream, head, budget.io_timeout(), "向客户端写入响应头").await
    {
        return Err((written, error));
    }
    written = written.saturating_add(head.len() as u64);
    let prefix_take =
        usize::try_from(body_len.min(body_prefix.len() as u64)).unwrap_or(body_prefix.len());
    if prefix_take > 0 {
        if let Err(error) = response_write_with_timeout(
            stream,
            &body_prefix[..prefix_take],
            budget.io_timeout(),
            "向客户端写入响应体",
        )
        .await
        {
            if budget.is_exhausted() {
                return Err(total_timeout_error(written));
            }
            return Err((written, error));
        }
        written = written.saturating_add(prefix_take as u64);
    }
    let mut remaining = body_len - prefix_take as u64;
    let mut buffer = [0u8; 16 * 1024];
    while remaining > 0 {
        if budget.is_exhausted() {
            return Err(total_timeout_error(written));
        }
        let read = match response_read_with_timeout(
            upstream,
            &mut buffer,
            budget.io_timeout(),
            "读取上游定长响应体",
        )
        .await
        {
            Ok(0) => {
                return Err((
                    written,
                    format!("上游响应体在 Content-Length 完成前关闭，仍缺 {remaining} 字节"),
                ));
            }
            Ok(read) => read,
            Err(_) if budget.is_exhausted() => return Err(total_timeout_error(written)),
            Err(error) => return Err((written, error)),
        };
        let take = usize::try_from((read as u64).min(remaining)).unwrap_or(read);
        if take < read {
            clean = false;
        }
        if let Err(error) = response_write_with_timeout(
            stream,
            &buffer[..take],
            budget.io_timeout(),
            "向客户端写入响应体",
        )
        .await
        {
            if budget.is_exhausted() {
                return Err(total_timeout_error(written));
            }
            return Err((written, error));
        }
        written = written.saturating_add(take as u64);
        remaining -= take as u64;
    }
    Ok((written, clean))
}

#[derive(Clone, Copy)]
enum TunnelKind {
    WebSocket,
    Connect,
}

impl TunnelKind {
    fn error_prefix(self) -> &'static str {
        match self {
            Self::WebSocket => "WebSocket 升级隧道中断",
            Self::Connect => "CONNECT 隧道中断",
        }
    }

    fn timeout_subject(self) -> &'static str {
        match self {
            Self::WebSocket => "WebSocket",
            Self::Connect => "CONNECT",
        }
    }
}

enum TunnelStop {
    Io(String),
    Idle(String),
    Total(String),
}

impl TunnelStop {
    fn into_message(self) -> String {
        match self {
            Self::Io(message) | Self::Idle(message) | Self::Total(message) => message,
        }
    }

    fn is_local_timeout(&self) -> bool {
        matches!(self, Self::Idle(_) | Self::Total(_))
    }
}

async fn copy_tunnel_direction<R, W>(
    reader: &mut R,
    writer: &mut W,
    activity: &Notify,
    kind: TunnelKind,
) -> std::result::Result<u64, String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let error_prefix = kind.error_prefix();
    let mut buffer = [0u8; 16 * 1024];
    let mut copied = 0u64;
    loop {
        let read = match reader.read(&mut buffer).await {
            Ok(0) => {
                if let Err(error) = writer.shutdown().await {
                    return Err(format!("{error_prefix}: 关闭隧道写方向失败: {error}"));
                }
                break;
            }
            Ok(read) => read,
            Err(error) => {
                return Err(format!("{error_prefix}: 读取隧道数据失败: {error}"));
            }
        };
        activity.notify_one();
        if let Err(error) = writer.write_all(&buffer[..read]).await {
            return Err(format!("{error_prefix}: 写入隧道数据失败: {error}"));
        }
        activity.notify_one();
        copied = copied.saturating_add(read as u64);
    }
    Ok(copied)
}

/// Bidirectional raw byte relay with optional shared inactivity and total
/// lifetime deadlines.
///
/// Data in either direction resets the inactivity deadline, while the total
/// lifetime is measured once from tunnel establishment and is never extended by
/// activity. When either deadline expires, the relay future is cancelled and
/// dropped; no protocol-specific Close frame or payload is synthesized.
async fn copy_bidirectional_with_tunnel_limits<S, U>(
    client: &mut S,
    upstream: &mut U,
    kind: TunnelKind,
    idle_timeout: Option<Duration>,
    total_timeout: Option<Duration>,
) -> std::result::Result<(u64, u64), TunnelStop>
where
    S: AsyncRead + AsyncWrite + Unpin,
    U: AsyncRead + AsyncWrite + Unpin,
{
    let (mut client_reader, mut client_writer) = tokio::io::split(client);
    let (mut upstream_reader, mut upstream_writer) = tokio::io::split(upstream);
    let activity = Notify::new();
    let relay = async {
        tokio::try_join!(
            copy_tunnel_direction(&mut client_reader, &mut upstream_writer, &activity, kind),
            copy_tunnel_direction(&mut upstream_reader, &mut client_writer, &activity, kind),
        )
    };
    let subject = kind.timeout_subject();
    let idle = async {
        match idle_timeout {
            Some(timeout) => loop {
                if tokio::time::timeout(timeout, activity.notified())
                    .await
                    .is_err()
                {
                    return TunnelStop::Idle(format!(
                        "{subject} 空闲超时（{} ms 内无双向数据）",
                        timeout.as_millis()
                    ));
                }
            },
            None => std::future::pending::<TunnelStop>().await,
        }
    };
    let total = async {
        match total_timeout {
            Some(timeout) => {
                tokio::time::sleep(timeout).await;
                TunnelStop::Total(format!(
                    "{subject} 隧道总寿命超时（{} ms）",
                    timeout.as_millis()
                ))
            }
            None => std::future::pending::<TunnelStop>().await,
        }
    };
    tokio::pin!(relay);
    tokio::select! {
        result = &mut relay => result.map_err(TunnelStop::Io),
        stop = idle => Err(stop),
        stop = total => Err(stop),
    }
}

async fn copy_response_body_with_timeout<U, W>(
    upstream: &mut U,
    client: &mut W,
    budget: TransferBudget,
) -> std::result::Result<u64, String>
where
    U: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut copied = 0u64;
    let mut buffer = [0u8; 16 * 1024];
    let total_timeout_error = || format!("响应体传输超过总时限（{} ms）", budget.total.as_millis());
    loop {
        if budget.is_exhausted() {
            return Err(total_timeout_error());
        }
        let read = match response_read_with_timeout(
            upstream,
            &mut buffer,
            budget.io_timeout(),
            "读取上游响应体",
        )
        .await
        {
            Ok(read) => read,
            Err(_) if budget.is_exhausted() => return Err(total_timeout_error()),
            Err(error) => return Err(error),
        };
        if read == 0 {
            return Ok(copied);
        }
        if let Err(error) = response_write_with_timeout(
            client,
            &buffer[..read],
            budget.io_timeout(),
            "向客户端写入响应体",
        )
        .await
        {
            if budget.is_exhausted() {
                return Err(total_timeout_error());
            }
            return Err(error);
        }
        copied = copied.saturating_add(read as u64);
    }
}

#[allow(clippy::too_many_arguments)]
async fn relay_response_or_upgrade<S>(
    stream: &mut S,
    upstream: &mut Box<dyn IoStream>,
    upstream_status: Option<u16>,
    websocket_upgrade: bool,
    already_written: u64,
    budget: TransferBudget,
    websocket_idle_timeout_secs: u64,
    tunnel_total_timeout_secs: u64,
) -> std::result::Result<u64, String>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if websocket_upgrade && upstream_status == Some(101) {
        let websocket_idle_timeout = (websocket_idle_timeout_secs > 0)
            .then(|| Duration::from_secs(websocket_idle_timeout_secs));
        let tunnel_total_timeout =
            (tunnel_total_timeout_secs > 0).then(|| Duration::from_secs(tunnel_total_timeout_secs));
        let copied = if websocket_idle_timeout.is_none() && tunnel_total_timeout.is_none() {
            tokio::io::copy_bidirectional(stream, upstream)
                .await
                .map_err(|error| format!("WebSocket 升级隧道中断: {error}"))
        } else {
            copy_bidirectional_with_tunnel_limits(
                stream,
                upstream,
                TunnelKind::WebSocket,
                websocket_idle_timeout,
                tunnel_total_timeout,
            )
            .await
            .map_err(TunnelStop::into_message)
        };
        match copied {
            Ok((sent, received)) => Ok(already_written
                .saturating_add(sent)
                .saturating_add(received)),
            Err(message) => Err(message),
        }
    } else {
        match copy_response_body_with_timeout(upstream, stream, budget).await {
            Ok(copied) => Ok(already_written.saturating_add(copied)),
            Err(error) => Err(format!("转发响应体时中断: {error}")),
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn upstream_failure<S>(
    stream: &mut S,
    state: &ProxyRuntime,
    method: &str,
    host: &str,
    path: &str,
    action: &str,
    rule_id: Option<String>,
    started: Instant,
    message: String,
    status: u16,
    reason: &str,
) -> Result<()>
where
    S: AsyncWrite + Unpin,
{
    let budget = TransferBudget::new(
        started,
        Duration::from_millis(state.options.timeout_ms),
        Duration::from_millis(state.options.transfer_total_timeout_ms),
    );
    let _ = write_simple_response_with_timeout(
        stream,
        status,
        reason,
        &text_headers(),
        message.as_bytes(),
        budget.local_response_timeout(),
    )
    .await;
    record_traffic(
        &state.stats,
        method,
        host,
        path,
        action,
        Outcome::Failed,
        rule_id,
        Some(status),
        started,
        message.len() as u64,
        Some(message),
    );
    Ok(())
}

fn local_keep_alive_allowed(head: &ParsedHead, buffered_bytes: usize) -> bool {
    buffered_bytes == 0 && request_allows_local_keep_alive(head)
}

/// Upstream keep-alive/pooling eligibility, independent of the client's
/// version and Connection header. Only safe methods with no request-body
/// framing qualify; POST/PUT/PATCH/DELETE and any body-bearing request stay on
/// one-shot `Connection: close` upstream connections and are never retried.
fn request_allows_upstream_pool(head: &ParsedHead, had_body_framing: bool) -> bool {
    if had_body_framing
        || !(head.method.eq_ignore_ascii_case("GET")
            || head.method.eq_ignore_ascii_case("HEAD")
            || head.method.eq_ignore_ascii_case("OPTIONS")
            || head.method.eq_ignore_ascii_case("TRACE"))
    {
        return false;
    }
    !head.headers.iter().any(|(name, _)| {
        let name = name.to_ascii_lowercase();
        matches!(
            name.as_str(),
            "content-length" | "transfer-encoding" | "expect" | "upgrade"
        )
    })
}

fn request_allows_local_keep_alive(head: &ParsedHead) -> bool {
    if !head.http11 || !head.method.eq_ignore_ascii_case("GET") {
        return false;
    }
    if head.headers.iter().any(|(name, value)| {
        let name = name.to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "content-length" | "transfer-encoding" | "expect" | "upgrade"
        ) {
            return true;
        }
        matches!(name.as_str(), "connection" | "proxy-connection")
            && value
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("close"))
    }) {
        return false;
    }
    true
}

fn request_declares_body(head: &ParsedHead) -> bool {
    head.headers.iter().any(|(name, _)| {
        name.eq_ignore_ascii_case("content-length")
            || name.eq_ignore_ascii_case("transfer-encoding")
    })
}

fn is_websocket_upgrade(head: &ParsedHead) -> bool {
    if !head.http11 || !head.method.eq_ignore_ascii_case("GET") {
        return false;
    }
    if head.headers.iter().any(|(name, _)| {
        name.eq_ignore_ascii_case("content-length")
            || name.eq_ignore_ascii_case("transfer-encoding")
    }) {
        return false;
    }
    let connection_upgrade = head
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("connection"))
        .flat_map(|(_, value)| value.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case("upgrade"));
    if !connection_upgrade {
        return false;
    }
    let mut upgrades = head
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("upgrade"));
    matches!(
        (upgrades.next(), upgrades.next()),
        (Some((_, value)), None) if value.trim().eq_ignore_ascii_case("websocket")
    )
}

fn build_upstream_request(
    head: &ParsedHead,
    target: &RequestTarget,
    upstream_host: &str,
    upstream_port: u16,
    body: &BufferedRequestBody,
    header_edits: &BTreeMap<String, Option<String>>,
    connection_mode: UpstreamConnectionMode,
) -> Vec<u8> {
    let mut outbound = build_upstream_request_head(
        head,
        target,
        upstream_host,
        upstream_port,
        header_edits,
        connection_mode,
        body.had_body_framing.then_some(body.bytes.len()),
        false,
    );
    outbound.extend_from_slice(&body.bytes);
    outbound
}

fn build_streaming_upstream_request_head(
    head: &ParsedHead,
    target: &RequestTarget,
    upstream_host: &str,
    upstream_port: u16,
    header_edits: &BTreeMap<String, Option<String>>,
    connection_mode: UpstreamConnectionMode,
    body_kind: StreamingRequestBody,
) -> Vec<u8> {
    match body_kind {
        StreamingRequestBody::FixedLength(body_length) => build_upstream_request_head(
            head,
            target,
            upstream_host,
            upstream_port,
            header_edits,
            connection_mode,
            Some(body_length),
            false,
        ),
        StreamingRequestBody::Chunked => build_upstream_request_head(
            head,
            target,
            upstream_host,
            upstream_port,
            header_edits,
            connection_mode,
            None,
            true,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_upstream_request_head(
    head: &ParsedHead,
    target: &RequestTarget,
    upstream_host: &str,
    upstream_port: u16,
    header_edits: &BTreeMap<String, Option<String>>,
    connection_mode: UpstreamConnectionMode,
    body_length: Option<usize>,
    chunked: bool,
) -> Vec<u8> {
    let host_header = host_header_value(upstream_host, upstream_port, &target.scheme);
    let mut outbound = Vec::with_capacity(512 + body_length.unwrap_or(0));
    outbound.extend_from_slice(format!("{} {} HTTP/1.1\r\n", head.method, target.path).as_bytes());
    for (name, value) in &head.headers {
        let lower = name.to_ascii_lowercase();
        if lower == "upgrade" && matches!(connection_mode, UpstreamConnectionMode::Upgrade) {
            outbound.extend_from_slice(b"Upgrade: websocket\r\n");
            continue;
        }
        if matches!(
            lower.as_str(),
            "host"
                | "connection"
                | "proxy-connection"
                | "proxy-authorization"
                | "proxy-authenticate"
                | "keep-alive"
                | "content-length"
                | "transfer-encoding"
                | "expect"
                | "te"
                | "trailer"
                | "upgrade"
        ) || find_header_edit(header_edits, name).is_some()
        {
            continue;
        }
        outbound.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    let connection = match connection_mode {
        UpstreamConnectionMode::Close => "close",
        UpstreamConnectionMode::KeepAlive => "keep-alive",
        UpstreamConnectionMode::Upgrade => "Upgrade",
    };
    outbound.extend_from_slice(
        format!("Host: {host_header}\r\nConnection: {connection}\r\n").as_bytes(),
    );
    if let Some(body_length) = body_length {
        outbound.extend_from_slice(format!("Content-Length: {body_length}\r\n").as_bytes());
    } else if chunked {
        outbound.extend_from_slice(b"Transfer-Encoding: chunked\r\n");
    }
    for (name, value) in header_edits {
        if let Some(value) = value {
            outbound.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
        }
    }
    outbound.extend_from_slice(b"\r\n");
    outbound
}

fn find_header_edit<'a>(
    edits: &'a BTreeMap<String, Option<String>>,
    name: &str,
) -> Option<&'a Option<String>> {
    edits
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value)
}

/// Collect a complete upstream response head across multiple reads.
///
/// Only the head is bounded by `max_header_bytes`; bytes already read after
/// the terminating empty line are returned as the body prefix and consumed by
/// the existing streaming relays. The whole head collection shares the
/// request's remaining total budget, capped by the per-I/O timeout.
/// Oversize, early EOF, read errors and malformed heads fail before any bytes
/// are written to the client, so the caller can return 502/Failed and close.
async fn read_complete_response_head<U>(
    upstream: &mut U,
    prefix: &[u8],
    max_header_bytes: usize,
    budget: TransferBudget,
) -> std::result::Result<Vec<u8>, (String, u16, &'static str)>
where
    U: AsyncRead + Unpin,
{
    let mut buffer = prefix.to_vec();
    let read_timeout = budget.io_timeout();
    let deadline = Instant::now() + read_timeout;
    loop {
        if let Some(end) = header_end(&buffer) {
            if end > max_header_bytes {
                return Err((
                    format!("上游响应头 {end} 字节超过上限 {max_header_bytes}"),
                    502,
                    "Bad Gateway",
                ));
            }
            let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
            let mut response = httparse::Response::new(&mut headers);
            match response.parse(&buffer[..end]) {
                Ok(httparse::Status::Complete(parsed)) if parsed == end => return Ok(buffer),
                Ok(_) => {
                    return Err(("上游响应头不完整".to_string(), 502, "Bad Gateway"));
                }
                Err(error) => {
                    return Err((format!("解析上游响应头失败: {error}"), 502, "Bad Gateway"));
                }
            }
        }
        if buffer.len() > max_header_bytes {
            return Err((
                format!("上游响应头超过上限 {max_header_bytes} 字节"),
                502,
                "Bad Gateway",
            ));
        }
        let mut chunk = [0u8; 16 * 1024];
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err((
                format!("等待上游响应头超时（{} ms）", read_timeout.as_millis()),
                504,
                "Gateway Timeout",
            ));
        }
        match timeout(remaining, upstream.read(&mut chunk)).await {
            Ok(Ok(0)) => {
                return Err(("上游在响应头完成前关闭连接".to_string(), 502, "Bad Gateway"));
            }
            Ok(Ok(read)) => buffer.extend_from_slice(&chunk[..read]),
            Ok(Err(error)) => {
                return Err((format!("读取上游响应头失败: {error}"), 502, "Bad Gateway"));
            }
            Err(_) => {
                return Err((
                    format!("等待上游响应头超时（{} ms）", read_timeout.as_millis()),
                    504,
                    "Gateway Timeout",
                ));
            }
        }
    }
}

async fn read_rewritten_response_head(
    upstream: &mut Box<dyn IoStream>,
    first: &[u8],
    max_header_bytes: usize,
    edits: &BTreeMap<String, Option<String>>,
) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut buffer = first.to_vec();
    loop {
        if let Some(end) = header_end(&buffer) {
            if end > max_header_bytes {
                bail!("上游响应头 {end} 字节超过上限 {max_header_bytes}");
            }
            let head = rewrite_response_header_block(&buffer[..end], edits)?;
            return Ok((head, buffer[end..].to_vec()));
        }
        if buffer.len() > max_header_bytes {
            bail!("上游响应头超过上限 {max_header_bytes} 字节");
        }
        let mut chunk = [0u8; 16 * 1024];
        let read = upstream
            .read(&mut chunk)
            .await
            .context("读取上游响应头失败")?;
        if read == 0 {
            bail!("上游在响应头完成前关闭连接");
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

fn rewrite_response_header_block(
    raw_head: &[u8],
    edits: &BTreeMap<String, Option<String>>,
) -> Result<Vec<u8>> {
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut response = httparse::Response::new(&mut headers);
    match response.parse(raw_head).context("解析上游响应头失败")? {
        httparse::Status::Complete(_) => {}
        httparse::Status::Partial => bail!("上游响应头不完整"),
    }
    let status_line_end = raw_head
        .windows(2)
        .position(|window| window == b"\r\n")
        .context("上游响应缺少状态行")?;
    let mut output = Vec::with_capacity(raw_head.len() + 256);
    output.extend_from_slice(&raw_head[..status_line_end + 2]);
    for header in response
        .headers
        .iter()
        .filter(|header| !header.name.is_empty())
    {
        if find_header_edit(edits, header.name).is_some() {
            continue;
        }
        output.extend_from_slice(header.name.as_bytes());
        output.extend_from_slice(b": ");
        output.extend_from_slice(header.value);
        output.extend_from_slice(b"\r\n");
    }
    for (name, value) in edits {
        if let Some(value) = value {
            output.extend_from_slice(name.as_bytes());
            output.extend_from_slice(b": ");
            output.extend_from_slice(value.as_bytes());
            output.extend_from_slice(b"\r\n");
        }
    }
    output.extend_from_slice(b"\r\n");
    Ok(output)
}

fn host_header_value(host: &str, port: u16, scheme: &str) -> String {
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let default_port = if scheme == "https" { 443 } else { 80 };
    if port == default_port {
        host
    } else {
        format!("{host}:{port}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StreamingRequestBody {
    FixedLength(usize),
    Chunked,
}

/// Decide whether the opt-in streaming upload can handle this request.
///
/// Positive fixed-length and a single exact chunked transfer encoding are
/// eligible. Absent, zero-length and `identity` bodies keep the existing
/// bounded buffering path. Invalid framing returns an error so the caller
/// preserves the existing 400 response without opening an upstream connection.
fn plan_streaming_request_body(
    head: &ParsedHead,
    max_body: usize,
) -> Result<Option<StreamingRequestBody>> {
    let encodings = head
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("transfer-encoding"))
        .flat_map(|(_, value)| value.split(','))
        .map(|token| token.trim().to_ascii_lowercase())
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    let chunked = if encodings.is_empty() || encodings.iter().all(|encoding| encoding == "identity")
    {
        false
    } else if encodings.len() == 1 && encodings[0] == "chunked" {
        true
    } else {
        bail!("仅支持 Transfer-Encoding: chunked");
    };
    if chunked {
        if head
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        {
            bail!("请求不能同时使用 Transfer-Encoding: chunked 与 Content-Length");
        }
        return Ok(Some(StreamingRequestBody::Chunked));
    }
    match request_content_length(head)? {
        Some(length) if length > 0 => {
            if length > max_body {
                bail!("请求体超过上限 {max_body} 字节");
            }
            Ok(Some(StreamingRequestBody::FixedLength(length)))
        }
        _ => Ok(None),
    }
}

fn request_expects_continue(head: &ParsedHead) -> bool {
    head.header("expect")
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("100-continue"))
}

async fn read_buffered_body_with_deadline<S>(
    stream: &mut S,
    head: &ParsedHead,
    rest: Vec<u8>,
    max_body: usize,
    timeout_duration: Duration,
) -> std::result::Result<BufferedRequestBody, String>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match timeout(
        timeout_duration,
        read_request_body(stream, head, rest, max_body),
    )
    .await
    {
        Ok(Ok(body)) => Ok(body),
        Ok(Err(error)) => Err(format!("{error:#}")),
        Err(_) => Err(format!(
            "读取请求体超时（{} ms 内未完成）",
            timeout_duration.as_millis()
        )),
    }
}

async fn read_request_body<S>(
    stream: &mut S,
    head: &ParsedHead,
    rest: Vec<u8>,
    max_body: usize,
) -> Result<BufferedRequestBody>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let encodings = head
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("transfer-encoding"))
        .flat_map(|(_, value)| value.split(','))
        .map(|token| token.trim().to_ascii_lowercase())
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    let chunked = if encodings.is_empty() || encodings.iter().all(|encoding| encoding == "identity")
    {
        false
    } else if encodings.len() == 1 && encodings[0] == "chunked" {
        true
    } else {
        bail!("仅支持 Transfer-Encoding: chunked");
    };

    let declared_length = if chunked {
        if head
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        {
            bail!("请求不能同时使用 Transfer-Encoding: chunked 与 Content-Length");
        }
        None
    } else {
        request_content_length(head)?
    };
    let expects_continue = head
        .header("expect")
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("100-continue"));
    if expects_continue && (chunked || declared_length.unwrap_or(0) > 0) {
        stream
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .await
            .context("向客户端发送 100 Continue 失败")?;
        stream.flush().await.context("刷新 100 Continue 失败")?;
    }

    if chunked {
        let bytes = ChunkedBodyReader::new(stream, rest)
            .read_body(max_body)
            .await?;
        return Ok(BufferedRequestBody {
            bytes,
            had_body_framing: true,
        });
    }

    let length = declared_length.unwrap_or(0);
    if length > max_body {
        bail!("请求体超过上限 {max_body} 字节");
    }
    let mut body = rest;
    body.truncate(length);
    while body.len() < length {
        let remaining = length - body.len();
        let mut chunk = [0u8; 16 * 1024];
        let want = remaining.min(chunk.len());
        let read = stream
            .read(&mut chunk[..want])
            .await
            .context("读取请求体失败")?;
        if read == 0 {
            bail!("请求体提前结束");
        }
        body.extend_from_slice(&chunk[..read]);
    }
    Ok(BufferedRequestBody {
        bytes: body,
        had_body_framing: declared_length.is_some(),
    })
}

fn request_content_length(head: &ParsedHead) -> Result<Option<usize>> {
    let mut length = None;
    for (_, value) in head
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
    {
        let parsed = value
            .trim()
            .parse::<usize>()
            .context("无效的 Content-Length（必须是非负十进制整数）")?;
        if let Some(previous) = length
            && previous != parsed
        {
            bail!("冲突的 Content-Length 头");
        }
        length = Some(parsed);
    }
    Ok(length)
}

const MAX_CHUNK_LINE_BYTES: usize = 8 * 1024;
const MAX_TRAILER_BYTES: usize = 64 * 1024;

struct ChunkedBodyReader<'a, S> {
    stream: &'a mut S,
    buffer: Vec<u8>,
    position: usize,
}

impl<S> ChunkedBodyReader<'_, S>
where
    S: AsyncRead + Unpin,
{
    fn new(stream: &mut S, initial: Vec<u8>) -> ChunkedBodyReader<'_, S> {
        ChunkedBodyReader {
            stream,
            buffer: initial,
            position: 0,
        }
    }

    fn compact(&mut self) {
        if self.position > 0 {
            self.buffer.drain(..self.position);
            self.position = 0;
        }
    }

    async fn read_more(&mut self) -> Result<bool> {
        self.compact();
        let mut chunk = [0u8; 16 * 1024];
        let read = self
            .stream
            .read(&mut chunk)
            .await
            .context("读取 chunked 请求体失败")?;
        if read == 0 {
            return Ok(false);
        }
        self.buffer.extend_from_slice(&chunk[..read]);
        Ok(true)
    }

    async fn read_line(&mut self, max_line: usize, label: &str) -> Result<Vec<u8>> {
        loop {
            let line_end = self.buffer[self.position..]
                .windows(2)
                .position(|window| window == b"\r\n");
            if let Some(end) = line_end {
                if end > max_line {
                    bail!("{label}超过上限 {max_line} 字节");
                }
                let line = self.buffer[self.position..self.position + end].to_vec();
                self.position += end + 2;
                return Ok(line);
            }
            if self.buffer.len() - self.position > max_line {
                bail!("{label}超过上限 {max_line} 字节");
            }
            if !self.read_more().await? {
                bail!("chunked 请求体提前结束（等待{label}）");
            }
        }
    }

    async fn ensure_bytes(&mut self, needed: usize) -> Result<()> {
        while self.buffer.len() - self.position < needed {
            if !self.read_more().await? {
                bail!("chunked 请求体提前结束");
            }
        }
        Ok(())
    }

    async fn read_body(mut self, max_body: usize) -> Result<Vec<u8>> {
        let mut body = Vec::new();
        loop {
            let line = self.read_line(MAX_CHUNK_LINE_BYTES, "分块长度行").await?;
            let size_part = line.split(|byte| *byte == b';').next().unwrap_or(&line);
            let size_text = std::str::from_utf8(size_part)
                .context("chunked 分块长度不是 ASCII")?
                .trim();
            if size_text.is_empty() || !size_text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                bail!("无效的 chunked 分块长度");
            }
            let size = usize::from_str_radix(size_text, 16).context("chunked 分块长度溢出")?;
            if size == 0 {
                let mut trailer_bytes = 0usize;
                loop {
                    let trailer = self.read_line(MAX_CHUNK_LINE_BYTES, "trailer 行").await?;
                    if trailer.is_empty() {
                        break;
                    }
                    trailer_bytes = trailer_bytes.saturating_add(trailer.len());
                    if trailer_bytes > MAX_TRAILER_BYTES {
                        bail!("chunked trailer 超过上限 {MAX_TRAILER_BYTES} 字节");
                    }
                }
                break;
            }
            if size > max_body.saturating_sub(body.len()) {
                bail!("chunked 请求体超过上限");
            }
            let needed = size.checked_add(2).context("chunked 分块长度过大")?;
            self.ensure_bytes(needed).await?;
            let data_end = self.position + size;
            if self.buffer.get(data_end..data_end + 2) != Some(b"\r\n".as_slice()) {
                bail!("chunked 数据块末尾缺少 CRLF");
            }
            body.extend_from_slice(&self.buffer[self.position..data_end]);
            self.position = data_end + 2;
        }
        Ok(body)
    }
}

async fn read_head<S>(stream: &mut S, max_header_bytes: usize) -> Result<(ParsedHead, Vec<u8>)>
where
    S: AsyncRead + Unpin,
{
    let mut buffer = Vec::with_capacity(8 * 1024);
    loop {
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await.context("读取请求头失败")?;
        if read == 0 {
            bail!("连接在请求头完成前关闭");
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(end) = header_end(&buffer) {
            if end > max_header_bytes {
                bail!("请求头 {end} 字节超过上限 {max_header_bytes}");
            }
            let head = parse_head(&buffer[..end])?;
            return Ok((head, buffer[end..].to_vec()));
        }
        if buffer.len() > max_header_bytes {
            bail!("请求头超过上限 {max_header_bytes} 字节");
        }
    }
}

fn header_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| position + 4)
}

fn parse_head(buffer: &[u8]) -> Result<ParsedHead> {
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut request = httparse::Request::new(&mut headers);
    match request.parse(buffer).context("HTTP 请求头解析失败")? {
        httparse::Status::Complete(_) => {}
        httparse::Status::Partial => bail!("HTTP 请求头不完整"),
    }
    let method = request.method.context("缺少 HTTP 方法")?.to_string();
    let target = request.path.context("缺少请求目标")?.to_string();
    let headers = request
        .headers
        .iter()
        .map(|header| {
            (
                header.name.to_string(),
                String::from_utf8_lossy(header.value).trim().to_string(),
            )
        })
        .collect();
    Ok(ParsedHead {
        method,
        target,
        headers,
        http11: request.version == Some(1),
    })
}

fn parse_request_target(
    head: &ParsedHead,
    fallback_scheme: &str,
    fallback_host: Option<&str>,
    fallback_port: u16,
) -> Result<RequestTarget> {
    if head.target.starts_with("http://") || head.target.starts_with("https://") {
        let url = Url::parse(&head.target).context("无法解析绝对 URL")?;
        let host = url.host_str().context("绝对 URL 缺少主机名")?.to_string();
        let host = normalize_host(&host);
        let port = url
            .port_or_known_default()
            .unwrap_or(if url.scheme() == "https" { 443 } else { 80 });
        let mut path = url.path().to_string();
        if path.is_empty() {
            path.push('/');
        }
        if let Some(query) = url.query() {
            path.push('?');
            path.push_str(query);
        }
        return Ok(RequestTarget {
            scheme: url.scheme().to_string(),
            host,
            port,
            path,
        });
    }

    if !head.target.starts_with('/') && head.target != "*" {
        bail!("不支持的请求目标");
    }
    let (host, port) = if let Some(host_header) = head.header("host") {
        split_host_port(host_header, fallback_port)?
    } else if let Some(host) = fallback_host {
        (host.to_string(), fallback_port)
    } else {
        bail!("请求缺少 Host 头，且不是绝对 URL 形式");
    };
    let mut path = head.target.clone();
    if path.is_empty() {
        path.push('/');
    }
    Ok(RequestTarget {
        scheme: fallback_scheme.to_string(),
        host: normalize_host(&host),
        port,
        path,
    })
}

fn split_host_port(input: &str, default_port: u16) -> Result<(String, u16)> {
    let input = input.trim();
    if input.is_empty() {
        bail!("主机为空");
    }
    if let Some(rest) = input.strip_prefix('[') {
        let end = rest.find(']').context("IPv6 主机缺少 `]`")?;
        let host = rest[..end].to_string();
        let remainder = &rest[end + 1..];
        let port = if let Some(port) = remainder.strip_prefix(':') {
            port.parse::<u16>().context("无效的端口")?
        } else if remainder.is_empty() {
            default_port
        } else {
            bail!("IPv6 主机后的内容无效");
        };
        return Ok((host, port));
    }
    if let Some((host, port)) = input.rsplit_once(':')
        && !port.is_empty()
        && port.chars().all(|ch| ch.is_ascii_digit())
    {
        return Ok((host.to_string(), port.parse::<u16>().context("无效的端口")?));
    }
    Ok((input.to_string(), default_port))
}

fn parse_status_code(buffer: &[u8]) -> Option<u16> {
    let line_end = buffer
        .windows(2)
        .position(|window| window == b"\r\n")
        .unwrap_or(buffer.len());
    let line = std::str::from_utf8(&buffer[..line_end]).ok()?;
    let mut parts = line.split_whitespace();
    let _version = parts.next()?;
    parts.next()?.parse::<u16>().ok()
}

fn text_headers() -> Vec<(&'static str, String)> {
    vec![("Content-Type", "text/plain; charset=utf-8".to_string())]
}

async fn write_simple_response<S>(
    stream: &mut S,
    status: u16,
    reason: &str,
    headers: &[(&str, String)],
    body: &[u8],
) -> Result<()>
where
    S: AsyncWrite + Unpin,
{
    write_simple_response_with_connection(stream, status, reason, headers, body, false).await
}

async fn write_simple_response_with_timeout<S>(
    stream: &mut S,
    status: u16,
    reason: &str,
    headers: &[(&str, String)],
    body: &[u8],
    timeout_duration: Duration,
) -> Result<()>
where
    S: AsyncWrite + Unpin,
{
    match timeout(
        timeout_duration,
        write_simple_response(stream, status, reason, headers, body),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err(anyhow::anyhow!(
            "向客户端写入本地响应超时（{} ms 内未完成）",
            timeout_duration.as_millis()
        )),
    }
}

async fn write_local_response_with_timeout<S>(
    stream: &mut S,
    status: u16,
    reason: &str,
    headers: &[(&str, String)],
    body: &[u8],
    keep_alive: bool,
    timeout_duration: Duration,
) -> Result<()>
where
    S: AsyncWrite + Unpin,
{
    match timeout(
        timeout_duration,
        write_simple_response_with_connection(stream, status, reason, headers, body, keep_alive),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err(anyhow::anyhow!(
            "向客户端写入本地响应超时（{} ms 内未完成）",
            timeout_duration.as_millis()
        )),
    }
}

async fn write_simple_response_with_connection<S>(
    stream: &mut S,
    status: u16,
    reason: &str,
    headers: &[(&str, String)],
    body: &[u8],
    keep_alive: bool,
) -> Result<()>
where
    S: AsyncWrite + Unpin,
{
    let connection = if keep_alive { "keep-alive" } else { "close" };
    let mut response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: {connection}\r\n",
        body.len(),
    );
    for (name, value) in headers {
        response.push_str(&format!("{name}: {value}\r\n"));
    }
    response.push_str("\r\n");
    stream.write_all(response.as_bytes()).await?;
    if !body.is_empty() {
        stream.write_all(body).await?;
    }
    stream.flush().await?;
    Ok(())
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        418 => "I'm a teapot",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Response",
    }
}

#[allow(clippy::too_many_arguments)]
fn record_traffic(
    stats: &Stats,
    method: &str,
    host: &str,
    path: &str,
    action: &str,
    outcome: Outcome,
    rule_id: Option<String>,
    status: Option<u16>,
    started: Instant,
    bytes: u64,
    error: Option<String>,
) {
    stats.record(TrafficRecord {
        seq: 0,
        at: String::new(),
        method: method.to_string(),
        host: host.to_string(),
        path: path.to_string(),
        action: action.to_string(),
        outcome,
        rule_id,
        status,
        latency_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        bytes,
        error,
    });
}

fn build_client_configs() -> Result<(TlsConnector, TlsConnector)> {
    let provider = crypto_provider();
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let secure = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let insecure = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(NoCertificateVerification(provider)))
        .with_no_client_auth();
    Ok((
        TlsConnector::from(Arc::new(secure)),
        TlsConnector::from(Arc::new(insecure)),
    ))
}

#[derive(Debug)]
struct NoCertificateVerification(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for NoCertificateVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::{CheckStatus, DiagnosticStage, DiagnosticStageKind, TcpCandidate};
    use crate::dns_routing::{CandidateProbe, TargetProbeReport};
    use crate::rules::Rule;
    use std::{
        fs,
        io::{Read, Write},
        net::TcpListener as StdTcpListener,
        thread,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn temp_home() -> std::path::PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("ds-core-proxy-{}-{nonce}", std::process::id()))
    }

    fn test_budget(per_io: Duration, total: Duration) -> TransferBudget {
        TransferBudget::new(Instant::now(), per_io, total)
    }

    fn free_port() -> u16 {
        let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    }

    fn rule(id: &str, host: &str, path: &str, action: Action) -> Rule {
        Rule {
            id: id.into(),
            name: id.into(),
            description: String::new(),
            enabled: true,
            host: host.into(),
            path: path.into(),
            action,
        }
    }

    fn test_config(rules: Vec<Rule>) -> Config {
        let mut config = Config::default();
        config.server.port = free_port();
        config.system_proxy.auto_enable = false;
        config.rules = rules;
        config
    }

    fn install_test_route(router: &DnsRouter, target: &str, ip: IpAddr) {
        let now = Instant::now();
        let report = TargetProbeReport {
            target: target.to_string(),
            port: crate::dns_routing::ROUTING_PORT,
            probed_at: now,
            total_ms: 1,
            system_dns: DiagnosticStage {
                kind: DiagnosticStageKind::SystemDns,
                status: CheckStatus::Passed,
                summary: "test".into(),
                detail: None,
                latency_ms: Some(1),
            },
            doh: DiagnosticStage {
                kind: DiagnosticStageKind::Doh,
                status: CheckStatus::Passed,
                summary: "test".into(),
                detail: None,
                latency_ms: Some(1),
            },
            candidates: vec![CandidateProbe {
                address: ip,
                tcp: TcpCandidate {
                    address: ip,
                    reachable: true,
                    latency_ms: 1,
                    error: None,
                },
                tls_verified: true,
                tls_latency_ms: Some(1),
                tls_error: None,
                http_verified: true,
                http_status: Some(200),
                http_latency_ms: Some(1),
                http_error: None,
            }],
            fastest_verified: Some(ip),
            fastest_tls_latency_ms: Some(1),
        };
        router.record_report(report).unwrap();
        let outcome = router.apply_fastest(now).unwrap();
        assert!(
            outcome
                .applied
                .iter()
                .any(|route| route.target == target && route.ip == ip)
        );
    }

    fn raw_http(addr: SocketAddr, request: &str) -> String {
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        String::from_utf8_lossy(&response).to_string()
    }

    fn read_test_response_head(socket: &mut std::net::TcpStream) -> String {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            socket.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        String::from_utf8(head).unwrap()
    }

    fn echo_test_tunnel_until_eof(socket: &mut std::net::TcpStream) -> usize {
        let mut buffer = [0u8; 1024];
        let mut echoed = 0usize;
        loop {
            match socket.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    socket.write_all(&buffer[..read]).unwrap();
                    socket.flush().unwrap();
                    echoed += read;
                }
                Err(error) => panic!("test echo tunnel read failed: {error}"),
            }
        }
        echoed
    }

    fn read_chunked_response(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let head_text = String::from_utf8(head).unwrap();
        assert!(!head_text.to_ascii_lowercase().contains("content-length"));
        let mut body = Vec::new();
        loop {
            let mut line = Vec::new();
            loop {
                stream.read_exact(&mut byte).unwrap();
                line.push(byte[0]);
                if byte[0] == b'\n' {
                    break;
                }
            }
            body.extend_from_slice(&line);
            let size_part = &line[..line.len() - 2];
            let size_text = std::str::from_utf8(size_part)
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .trim();
            let size = usize::from_str_radix(size_text, 16).unwrap();
            if size == 0 {
                loop {
                    let mut trailer = Vec::new();
                    loop {
                        stream.read_exact(&mut byte).unwrap();
                        trailer.push(byte[0]);
                        if byte[0] == b'\n' {
                            break;
                        }
                    }
                    body.extend_from_slice(&trailer);
                    if trailer == b"\r\n" {
                        break;
                    }
                }
                break;
            }
            let mut data = vec![0u8; size];
            stream.read_exact(&mut data).unwrap();
            body.extend_from_slice(&data);
            let mut crlf = [0u8; 2];
            stream.read_exact(&mut crlf).unwrap();
            assert_eq!(crlf, *b"\r\n");
            body.extend_from_slice(&crlf);
        }
        (head_text, body)
    }

    fn decode_generated_chunked_body(raw: &[u8]) -> Vec<u8> {
        let mut decoded = Vec::new();
        let mut position = 0usize;
        loop {
            let line_end = raw[position..]
                .windows(2)
                .position(|window| window == b"\r\n")
                .expect("chunk size line CRLF")
                + position;
            let size_text = std::str::from_utf8(&raw[position..line_end])
                .unwrap()
                .trim();
            let size = usize::from_str_radix(size_text, 16).unwrap();
            position = line_end + 2;
            if size == 0 {
                assert_eq!(&raw[position..], b"\r\n", "expected empty terminal trailer");
                return decoded;
            }
            let data_end = position + size;
            assert_eq!(raw.get(data_end..data_end + 2), Some(b"\r\n".as_slice()));
            decoded.extend_from_slice(&raw[position..data_end]);
            position = data_end + 2;
        }
    }

    fn read_fixed_response(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let head_text = String::from_utf8(head).unwrap();
        let length = head_text
            .split("\r\n")
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().unwrap())
            })
            .unwrap();
        let mut body = vec![0u8; length];
        stream.read_exact(&mut body).unwrap();
        (head_text, body)
    }

    #[test]
    fn bind_socket_addr_accepts_ipv4_and_bracketed_ipv6_rendering() {
        assert_eq!(
            bind_socket_addr("127.0.0.1", 31181).unwrap().to_string(),
            "127.0.0.1:31181"
        );
        assert_eq!(
            bind_socket_addr("::1", 31181).unwrap().to_string(),
            "[::1]:31181"
        );
        assert!(bind_socket_addr("not-an-ip", 31181).is_err());
    }

    #[test]
    fn redirect_mock_and_rewrite_work_over_plain_http() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            let mut request = [0u8; 4096];
            let _ = socket.read(&mut request);
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\nConnection: close\r\n\r\nhello from local",
                )
                .unwrap();
        });

        let rules = vec![
            rule(
                "mirror",
                "github.test",
                "^/[^/]+/[^/]+/releases/download/.+",
                Action::Redirect {
                    to: "https://mirror.example/https://github.test".into(),
                    status: 302,
                    headers: BTreeMap::new(),
                },
            ),
            rule(
                "mock",
                "collector.test",
                "^/github/collect(\\?.*)?$",
                Action::Mock {
                    status: 204,
                    content_type: "text/plain".into(),
                    body: String::new(),
                    headers: BTreeMap::new(),
                },
            ),
            rule(
                "rewrite",
                "origin.test",
                ".*",
                Action::RewriteHost {
                    host: "127.0.0.1".into(),
                    port: Some(origin_port),
                    sni: None,
                    insecure: false,
                    request_headers: BTreeMap::new(),
                    response_headers: BTreeMap::new(),
                },
            ),
        ];
        let config = test_config(rules);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();

        let redirect = raw_http(
            proxy.local_addr(),
            "GET http://github.test/o/r/releases/download/v1/a.zip?token=x HTTP/1.1\r\nHost: github.test\r\nConnection: close\r\n\r\n",
        );
        assert!(redirect.starts_with("HTTP/1.1 302"), "{redirect}");
        assert!(redirect.contains(
            "Location: https://mirror.example/https://github.test/o/r/releases/download/v1/a.zip?token=x"
        ));

        let mocked = raw_http(
            proxy.local_addr(),
            "GET http://collector.test/github/collect?x=1 HTTP/1.1\r\nHost: collector.test\r\nConnection: close\r\n\r\n",
        );
        assert!(mocked.starts_with("HTTP/1.1 204"), "{mocked}");

        let rewritten = raw_http(
            proxy.local_addr(),
            "GET http://origin.test/hello?x=1 HTTP/1.1\r\nHost: origin.test\r\nConnection: close\r\n\r\n",
        );
        assert!(rewritten.contains("hello from local"), "{rewritten}");
        origin_thread.join().unwrap();

        // The client can observe EOF just before the proxy task records the
        // completed request, so wait briefly for the third record to land.
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 3 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 3);
        assert_eq!(snapshot.redirected, 1);
        assert_eq!(snapshot.mocked, 1);
        assert_eq!(snapshot.forwarded, 1);
        assert_eq!(snapshot.recent[0].path, "/o/r/releases/download/v1/a.zip");
        assert_eq!(snapshot.recent[2].status, Some(200));
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn malformed_request_errors_do_not_leak_raw_query_to_logs_or_responses() {
        let config = test_config(Vec::new());
        let home = temp_home();
        let log_path = home.join("logs").join("traffic.jsonl");
        let stats = Arc::new(Stats::new(Some(log_path.clone())));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let sentinels = ["SECRET_MALFORMED_QUERY", "SECRET_UNSUPPORTED_QUERY"];

        let malformed = format!(
            "GET http://?token={} HTTP/1.1\r\nHost: invalid.test\r\nConnection: close\r\n\r\n",
            sentinels[0]
        );
        let first = raw_http(proxy.local_addr(), &malformed);
        assert!(first.starts_with("HTTP/1.1 400"), "{first}");
        assert!(!first.contains(sentinels[0]), "{first}");

        let unsupported = format!(
            "GET invalid-target?token={} HTTP/1.1\r\nHost: invalid.test\r\nConnection: close\r\n\r\n",
            sentinels[1]
        );
        let second = raw_http(proxy.local_addr(), &unsupported);
        assert!(second.starts_with("HTTP/1.1 400"), "{second}");
        assert!(!second.contains(sentinels[1]), "{second}");

        // The response can reach the client just before the failed record lands.
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 2);
        assert_eq!(snapshot.failed, 2);
        for record in &snapshot.recent {
            assert_eq!(record.path, "/");
            assert!(
                record
                    .error
                    .as_deref()
                    .is_some_and(|error| !error.is_empty())
            );
        }
        let serialized = serde_json::to_string(&snapshot).unwrap();
        let log = fs::read_to_string(&log_path).unwrap();
        for sentinel in sentinels {
            assert!(!serialized.contains(sentinel));
            assert!(!log.contains(sentinel));
        }
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn https_mitm_uses_the_local_ca_and_streams_the_upstream_response() {
        use crate::ca::crypto_provider;
        use rcgen::{CertificateParams, DnType, KeyPair};
        use rustls::{
            RootCertStore, ServerConfig,
            pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
        };

        let origin_listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
        origin_listener.set_nonblocking(true).unwrap();
        let origin_port = origin_listener.local_addr().unwrap().port();

        let origin_key = KeyPair::generate().unwrap();
        let mut origin_params = CertificateParams::new(vec!["origin.test".to_string()]).unwrap();
        origin_params
            .distinguished_name
            .push(DnType::CommonName, "origin.test");
        let origin_cert = origin_params.self_signed(&origin_key).unwrap();
        let origin_config = ServerConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![origin_cert.der().clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(origin_key.serialize_der())),
            )
            .unwrap();

        let origin_thread = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(origin_listener).unwrap();
                let (tcp, _) = listener.accept().await.unwrap();
                let acceptor = TlsAcceptor::from(Arc::new(origin_config));
                let mut tls = acceptor.accept(tcp).await.unwrap();
                let mut request = [0u8; 4096];
                let _ = tls.read(&mut request).await.unwrap();
                tls.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 14\r\nConnection: close\r\n\r\nhello from tls",
                )
                .await
                .unwrap();
                let _ = tls.shutdown().await;
            });
        });

        let config = test_config(vec![rule(
            "local-tls-origin",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: Some("origin.test".into()),
                insecure: true,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();

        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .write_all(b"CONNECT origin.test:443 HTTP/1.1\r\nHost: origin.test:443\r\n\r\n")
            .unwrap();
        client.flush().unwrap();
        let mut connect_response = Vec::new();
        let mut byte = [0u8; 1];
        while !connect_response.ends_with(b"\r\n\r\n") {
            let read = client.read(&mut byte).unwrap();
            assert!(read > 0, "proxy closed before CONNECT response");
            connect_response.push(byte[0]);
        }
        let connect_text = String::from_utf8_lossy(&connect_response);
        assert!(connect_text.starts_with("HTTP/1.1 200"), "{connect_text}");

        let ca = CertificateAuthority::ensure(&home).unwrap();
        let mut roots = RootCertStore::empty();
        for certificate in rustls_pemfile::certs(&mut ca.cert_pem().as_bytes()) {
            roots.add(certificate.unwrap()).unwrap();
        }
        let client_config = ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(client_config));

        client.set_nonblocking(true).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let response = runtime.block_on(async move {
            tokio::time::timeout(Duration::from_secs(12), async move {
                let tcp = tokio::net::TcpStream::from_std(client).unwrap();
                let server_name = ServerName::try_from("origin.test".to_string()).unwrap();
                let mut tls = connector.connect(server_name, tcp).await.unwrap();
                tls.write_all(
                    b"GET /hello HTTP/1.1\r\nHost: origin.test\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
                tls.flush().await.unwrap();
                let mut response = Vec::new();
                tls.read_to_end(&mut response).await.unwrap();
                String::from_utf8_lossy(&response).to_string()
            })
            .await
            .expect("HTTPS MITM 测试在 12 秒内未完成")
        });
        assert!(response.contains("hello from tls"), "{response}");
        origin_thread.join().unwrap();

        // The client can observe EOF just before the proxy task records the
        // completed request, so wait briefly for the record to land.
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.forwarded, 1);
        assert_eq!(snapshot.recent[0].host, "origin.test");
        assert_eq!(snapshot.recent[0].status, Some(200));
        assert_eq!(
            snapshot.recent[0].rule_id.as_deref(),
            Some("local-tls-origin")
        );
        let _ = fs::remove_dir_all(home);
    }

    fn body_test_runtime() -> Runtime {
        Builder::new_current_thread().enable_all().build().unwrap()
    }

    fn request_head(extra: &[(&str, &str)]) -> ParsedHead {
        let mut headers = vec![("host".to_string(), "origin.test".to_string())];
        headers.extend(
            extra
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string())),
        );
        ParsedHead {
            method: "POST".into(),
            target: "/upload".into(),
            headers,
            http11: true,
        }
    }

    struct FailingReadStream {
        inner: tokio::io::DuplexStream,
    }

    impl tokio::io::AsyncRead for FailingReadStream {
        fn poll_read(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Err(std::io::Error::other("injected read failure")))
        }
    }

    impl tokio::io::AsyncWrite for FailingReadStream {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            let this = self.get_mut();
            tokio::io::AsyncWrite::poll_write(std::pin::Pin::new(&mut this.inner), cx, buf)
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            let this = self.get_mut();
            tokio::io::AsyncWrite::poll_flush(std::pin::Pin::new(&mut this.inner), cx)
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            let this = self.get_mut();
            tokio::io::AsyncWrite::poll_shutdown(std::pin::Pin::new(&mut this.inner), cx)
        }
    }

    #[test]
    fn stalled_buffered_body_deadline_applies_to_fixed_and_chunked() {
        body_test_runtime().block_on(async {
            for (name, value, rest) in [
                ("Content-Length", "10", Vec::new()),
                ("Transfer-Encoding", "chunked", b"5\r\nhe".to_vec()),
            ] {
                let (mut client, _server) = tokio::io::duplex(32);
                let head = request_head(&[(name, value)]);
                let error = read_buffered_body_with_deadline(
                    &mut client,
                    &head,
                    rest,
                    1024,
                    Duration::from_millis(40),
                )
                .await
                .unwrap_err();
                assert!(error.contains("读取请求体超时（40 ms"));
            }
        });
    }

    #[test]
    fn request_framing_errors_do_not_echo_untrusted_values() {
        body_test_runtime().block_on(async {
            let content_length_sentinel = "SENTINEL-CL-QUERY-7f31";
            let (mut client, _server) = tokio::io::duplex(32);
            let head = request_head(&[("Content-Length", content_length_sentinel)]);
            let error = read_buffered_body_with_deadline(
                &mut client,
                &head,
                Vec::new(),
                1024,
                Duration::from_millis(100),
            )
            .await
            .unwrap_err();
            assert!(error.contains("无效的 Content-Length"));
            assert!(!error.contains(content_length_sentinel));

            let chunk_sentinel = "SENTINEL-CHUNK-8c42";
            let (mut client, _server) = tokio::io::duplex(32);
            let head = request_head(&[("Transfer-Encoding", "chunked")]);
            let error = read_buffered_body_with_deadline(
                &mut client,
                &head,
                format!("{chunk_sentinel}\r\n").into_bytes(),
                1024,
                Duration::from_millis(100),
            )
            .await
            .unwrap_err();
            assert!(error.contains("无效的 chunked 分块长度"));
            assert!(!error.contains(chunk_sentinel));
        });
    }

    #[test]
    fn upstream_write_flush_uses_deadline() {
        body_test_runtime().block_on(async {
            let (mut writer, _reader) = tokio::io::duplex(1);
            let bytes = vec![b'x'; 128];
            let error = write_and_flush_with_timeout(
                &mut writer,
                &bytes,
                Duration::from_millis(30),
                "测试上游写入",
            )
            .await
            .unwrap_err();
            assert!(error.contains("测试上游写入超时（30 ms"));
        });
    }

    #[test]
    fn websocket_relay_cancels_the_other_direction_on_error() {
        body_test_runtime().block_on(async {
            let (_client_peer, client) = tokio::io::duplex(64);
            let (upstream, _upstream_peer) = tokio::io::duplex(64);
            let mut client = FailingReadStream { inner: client };
            let mut upstream: Box<dyn IoStream> = Box::new(upstream);
            let result = timeout(
                Duration::from_millis(200),
                copy_bidirectional_with_tunnel_limits(
                    &mut client,
                    &mut upstream,
                    TunnelKind::WebSocket,
                    Some(Duration::from_secs(30)),
                    None,
                ),
            )
            .await;
            let error = result
                .expect("relay must cancel a pending peer direction when one direction errors")
                .unwrap_err()
                .into_message();
            assert!(error.contains("injected read failure"));
        });
    }

    #[test]
    fn tunnel_total_lifetime_cancels_active_relay_even_with_a_longer_idle_deadline() {
        body_test_runtime().block_on(async {
            let (mut client, mut client_peer) = tokio::io::duplex(1024);
            let (mut upstream, _upstream_peer) = tokio::io::duplex(1024);
            let writer = tokio::spawn(async move {
                let mut writes = 0u64;
                while client_peer.write_all(b"x").await.is_ok() {
                    writes += 1;
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                writes
            });
            let started = Instant::now();
            let result = timeout(
                Duration::from_secs(1),
                copy_bidirectional_with_tunnel_limits(
                    &mut client,
                    &mut upstream,
                    TunnelKind::Connect,
                    Some(Duration::from_secs(5)),
                    Some(Duration::from_millis(140)),
                ),
            )
            .await
            .expect("total lifetime must cancel an active relay before the test timeout");
            let error = result.unwrap_err();
            assert!(error.is_local_timeout());
            let message = error.into_message();
            assert!(
                message.contains("CONNECT 隧道总寿命超时（140 ms）"),
                "{message}"
            );
            assert!(started.elapsed() >= Duration::from_millis(100));
            drop(client);
            drop(upstream);
            let writes = writer.await.unwrap();
            assert!(
                writes >= 2,
                "traffic must be active before expiry: {writes}"
            );
        });
    }

    #[test]
    fn chunked_request_body_decodes_fragmented_chunks_extensions_and_trailers() {
        body_test_runtime().block_on(async {
            let (mut client, mut server) = tokio::io::duplex(8);
            let writer = tokio::spawn(async move {
                for part in [
                    b"ki\r\n".as_slice(),
                    b"5;ext=1\r\n".as_slice(),
                    b"pedia\r\n0\r\n".as_slice(),
                    b"X-Test: ignored\r\n\r\n".as_slice(),
                ] {
                    server.write_all(part).await.unwrap();
                }
                server.flush().await.unwrap();
            });
            let head = request_head(&[("Transfer-Encoding", "chunked")]);
            let body = read_request_body(&mut client, &head, b"4\r\nWi".to_vec(), 1024)
                .await
                .unwrap();
            writer.await.unwrap();
            assert!(body.had_body_framing);
            assert_eq!(body.bytes, b"Wikipedia");
        });
    }

    #[test]
    fn chunked_request_body_rejects_oversize_and_malformed_frames() {
        body_test_runtime().block_on(async {
            let head = request_head(&[("Transfer-Encoding", "chunked")]);
            for (wire, max_body, expected) in [
                (b"5\r\nhello\r\n0\r\n\r\n".as_slice(), 4, "超过上限"),
                (b"zz\r\n".as_slice(), 1024, "无效的 chunked 分块长度"),
                (b"3\r\nabcX\r\n0\r\n\r\n".as_slice(), 1024, "缺少 CRLF"),
                (b"5\r\nhel".as_slice(), 1024, "提前结束"),
                (b"3\r\nabc\r\n".as_slice(), 1024, "提前结束"),
                (
                    b"1\r\nx\r\nzzzzzzzzzz\r\n".as_slice(),
                    1024,
                    "无效的 chunked 分块长度",
                ),
            ] {
                let (mut client, mut server) = tokio::io::duplex(4096);
                server.write_all(wire).await.unwrap();
                drop(server);
                let error = read_request_body(&mut client, &head, Vec::new(), max_body)
                    .await
                    .unwrap_err();
                let rendered = format!("{error:#}");
                assert!(rendered.contains(expected), "{rendered}");
            }
        });
    }

    #[test]
    fn request_framing_rejects_conflicts_and_unknown_encodings() {
        body_test_runtime().block_on(async {
            let cases = [
                (
                    vec![
                        ("Transfer-Encoding", "gzip, chunked"),
                        ("Content-Length", "5"),
                    ],
                    "仅支持 Transfer-Encoding: chunked",
                ),
                (
                    vec![("Transfer-Encoding", "chunked"), ("Content-Length", "5")],
                    "不能同时使用",
                ),
                (
                    vec![("Content-Length", "5"), ("Content-Length", "6")],
                    "冲突的 Content-Length",
                ),
                (
                    vec![
                        ("Transfer-Encoding", "chunked"),
                        ("Transfer-Encoding", "chunked"),
                    ],
                    "仅支持 Transfer-Encoding: chunked",
                ),
            ];
            for (headers, expected) in cases {
                let head = request_head(&headers);
                let (mut client, _server) = tokio::io::duplex(64);
                let error = read_request_body(&mut client, &head, Vec::new(), 1024)
                    .await
                    .unwrap_err();
                assert!(format!("{error:#}").contains(expected));
            }
        });
    }

    #[test]
    fn expect_100_continue_and_fixed_length_body_are_handled() {
        body_test_runtime().block_on(async {
            let (mut client, mut server) = tokio::io::duplex(4096);
            server.write_all(b"3\r\nabc\r\n0\r\n\r\n").await.unwrap();
            let head =
                request_head(&[("Transfer-Encoding", "chunked"), ("Expect", "100-continue")]);
            let body = read_request_body(&mut client, &head, Vec::new(), 1024)
                .await
                .unwrap();
            assert_eq!(body.bytes, b"abc");
            let mut interim = [0u8; 25];
            server.read_exact(&mut interim).await.unwrap();
            assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");

            let (mut client, mut server) = tokio::io::duplex(4096);
            server.write_all(b"ed body").await.unwrap();
            let head = request_head(&[("Content-Length", "10"), ("Expect", "100-continue")]);
            let body = read_request_body(&mut client, &head, b"fix".to_vec(), 1024)
                .await
                .unwrap();
            assert!(body.had_body_framing);
            assert_eq!(body.bytes, b"fixed body");
            let mut interim = [0u8; 25];
            server.read_exact(&mut interim).await.unwrap();
            assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
        });
    }

    #[test]
    fn chunked_post_is_decoded_and_forwarded_with_content_length() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                let read = socket.read(&mut buffer).unwrap();
                assert!(read > 0, "upstream request ended before its body");
                request.extend_from_slice(&buffer[..read]);
                if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&request[..end]);
                    let length = head
                        .lines()
                        .find_map(|line| line.strip_prefix("Content-Length: "))
                        .and_then(|value| value.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            socket
                .write_all(
                    b"HTTP/1.1 201 Created\r\nContent-Length: 9\r\nConnection: close\r\n\r\nstored ok",
                )
                .unwrap();
            request
        });

        let config = test_config(vec![rule(
            "local-http-origin",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let response = raw_http(
            proxy.local_addr(),
            "POST http://origin.test/upload HTTP/1.1\r\nHost: origin.test\r\nTransfer-Encoding: chunked\r\nContent-Type: text/plain\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n4\r\nWiki\r\n5;ext=1\r\npedia\r\n0\r\nX-Trailer: ignored\r\n\r\n",
        );
        assert!(
            response.starts_with("HTTP/1.1 100 Continue\r\n\r\n"),
            "{response}"
        );
        assert!(response.contains("HTTP/1.1 201 Created"), "{response}");
        assert!(response.ends_with("stored ok"), "{response}");

        let upstream = origin_thread.join().unwrap();
        let upstream = String::from_utf8(upstream).unwrap();
        assert!(
            upstream.starts_with("POST /upload HTTP/1.1\r\n"),
            "{upstream}"
        );
        assert!(upstream.contains("\r\nContent-Length: 9\r\n"), "{upstream}");
        assert!(
            upstream.contains("\r\nContent-Type: text/plain\r\n"),
            "{upstream}"
        );
        assert!(!upstream.to_ascii_lowercase().contains("transfer-encoding"));
        assert!(!upstream.to_ascii_lowercase().contains("\r\nexpect:"));
        assert!(upstream.ends_with("\r\n\r\nWikipedia"), "{upstream}");

        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.forwarded, 1);
        assert_eq!(snapshot.recent[0].status, Some(201));
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn rewrite_host_applies_request_and_response_header_edits() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                let read = socket.read(&mut buffer).unwrap();
                assert!(read > 0, "upstream closed before request headers");
                request.extend_from_slice(&buffer[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nServer: origin-secret\r\nX-Remove-Me: yes\r\nX-Frame-Options: ALLOWALL\r\nConnection: close\r\n\r\nbody-ok",
                )
                .unwrap();
            request
        });

        let request_headers = BTreeMap::from([
            ("X-Added".to_string(), Some("request-value".to_string())),
            (
                "User-Agent".to_string(),
                Some("dev-sidecar-test".to_string()),
            ),
            ("X-Removed".to_string(), None),
            ("Authorization".to_string(), None),
        ]);
        let response_headers = BTreeMap::from([
            ("Server".to_string(), Some("dev-sidecar-test".to_string())),
            ("X-Frame-Options".to_string(), Some("DENY".to_string())),
            ("X-Remove-Me".to_string(), None),
        ]);
        let config = test_config(vec![rule(
            "header-edits",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers,
                response_headers,
            },
        )]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let response = raw_http(
            proxy.local_addr(),
            "GET http://origin.test/resource HTTP/1.1\r\nHost: origin.test\r\nUser-Agent: original-agent\r\nX-Removed: sensitive\r\nAuthorization: Bearer client-secret\r\nX-Keep: yes\r\nConnection: close\r\n\r\n",
        );
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(
            response.contains("\r\nServer: dev-sidecar-test\r\n"),
            "{response}"
        );
        assert!(
            response.contains("\r\nX-Frame-Options: DENY\r\n"),
            "{response}"
        );
        assert!(response.contains("\r\nContent-Length: 7\r\n"), "{response}");
        assert!(!response.contains("origin-secret"), "{response}");
        assert!(!response.to_ascii_lowercase().contains("\r\nx-remove-me:"));
        assert!(response.ends_with("\r\n\r\nbody-ok"), "{response}");

        let upstream = origin_thread.join().unwrap();
        let upstream = String::from_utf8(upstream).unwrap();
        assert!(
            upstream.starts_with("GET /resource HTTP/1.1\r\n"),
            "{upstream}"
        );
        assert!(
            upstream.contains("\r\nX-Added: request-value\r\n"),
            "{upstream}"
        );
        assert!(
            upstream.contains("\r\nUser-Agent: dev-sidecar-test\r\n"),
            "{upstream}"
        );
        assert!(!upstream.contains("original-agent"), "{upstream}");
        assert!(!upstream.to_ascii_lowercase().contains("\r\nx-removed:"));
        assert!(!upstream.to_ascii_lowercase().contains("\r\nauthorization:"));
        assert!(upstream.contains("\r\nX-Keep: yes\r\n"), "{upstream}");

        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.forwarded, 1);
        assert_eq!(snapshot.recent[0].status, Some(200));
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn websocket_upgrade_recognizes_only_bodyless_get_handshakes() {
        let head = |method: &str, headers: &[(&str, &str)]| ParsedHead {
            method: method.into(),
            target: "/socket".into(),
            headers: headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            http11: true,
        };
        assert!(is_websocket_upgrade(&head(
            "GET",
            &[
                ("Connection", "keep-alive, Upgrade"),
                ("Upgrade", "WebSocket"),
                ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
                ("Sec-WebSocket-Version", "13"),
            ],
        )));
        assert!(!is_websocket_upgrade(&head(
            "POST",
            &[("Connection", "Upgrade"), ("Upgrade", "websocket")],
        )));
        assert!(!is_websocket_upgrade(&head(
            "GET",
            &[("Connection", "keep-alive"), ("Upgrade", "websocket")],
        )));
        assert!(!is_websocket_upgrade(&head(
            "GET",
            &[("Connection", "Upgrade"), ("Upgrade", "h2c")],
        )));
        assert!(!is_websocket_upgrade(&head(
            "GET",
            &[
                ("Connection", "Upgrade"),
                ("Upgrade", "websocket"),
                ("Content-Length", "0"),
            ],
        )));
        assert!(!is_websocket_upgrade(&head(
            "GET",
            &[
                ("Connection", "Upgrade"),
                ("Upgrade", "websocket"),
                ("Upgrade", "websocket"),
            ],
        )));
    }

    #[test]
    fn websocket_upgrade_relays_initial_and_bidirectional_bytes() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut received = Vec::new();
            let mut buffer = [0u8; 1024];
            let header_end = loop {
                let read = socket.read(&mut buffer).unwrap();
                assert!(read > 0, "origin closed before WebSocket handshake");
                received.extend_from_slice(&buffer[..read]);
                if let Some(end) = received.windows(4).position(|window| window == b"\r\n\r\n") {
                    break end + 4;
                }
            };
            let request_head = received[..header_end].to_vec();
            let mut tunneled = received[header_end..].to_vec();
            socket
                .write_all(
                    b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: test-accept\r\n\r\n",
                )
                .unwrap();
            socket.flush().unwrap();
            while tunneled.len() < 10 {
                let read = socket.read(&mut buffer).unwrap();
                assert!(read > 0, "origin closed before receiving tunnel bytes");
                tunneled.extend_from_slice(&buffer[..read]);
            }
            socket.write_all(&tunneled[..10]).unwrap();
            socket.flush().unwrap();
            let mut eof = [0u8; 1];
            let _ = socket.read(&mut eof);
            request_head
        });

        let config = test_config(vec![rule(
            "local-websocket-origin",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .write_all(
                b"GET http://origin.test/socket HTTP/1.1\r\nHost: origin.test\r\nConnection: keep-alive, Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\nearly",
            )
            .unwrap();
        client.flush().unwrap();

        let mut response_head = Vec::new();
        let mut byte = [0u8; 1];
        while !response_head.ends_with(b"\r\n\r\n") {
            let read = client.read(&mut byte).unwrap();
            assert!(read > 0, "proxy closed before 101 response headers");
            response_head.push(byte[0]);
        }
        let response_text = String::from_utf8_lossy(&response_head);
        assert!(
            response_text.starts_with("HTTP/1.1 101 Switching Protocols\r\n"),
            "{response_text}"
        );
        assert!(response_text.contains("\r\nSec-WebSocket-Accept: test-accept\r\n"));
        assert!(response_text.contains("\r\nUpgrade: websocket\r\n"));

        client.write_all(b"later").unwrap();
        client.flush().unwrap();
        let mut echoed = [0u8; 10];
        client.read_exact(&mut echoed).unwrap();
        assert_eq!(&echoed, b"earlylater");
        let _ = client.shutdown(std::net::Shutdown::Write);
        let mut tail = Vec::new();
        let _ = client.read_to_end(&mut tail);

        let upstream_head = origin_thread.join().unwrap();
        let upstream_text = String::from_utf8(upstream_head).unwrap();
        assert!(
            upstream_text.starts_with("GET /socket HTTP/1.1\r\n"),
            "{upstream_text}"
        );
        assert!(
            upstream_text.contains("\r\nConnection: Upgrade\r\n"),
            "{upstream_text}"
        );
        assert!(
            upstream_text.contains("\r\nUpgrade: websocket\r\n"),
            "{upstream_text}"
        );
        assert!(
            upstream_text.contains("\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"),
            "{upstream_text}"
        );
        assert!(
            upstream_text.contains("\r\nSec-WebSocket-Version: 13\r\n"),
            "{upstream_text}"
        );
        assert!(
            !upstream_text
                .to_ascii_lowercase()
                .contains("proxy-connection")
        );
        assert!(!upstream_text.contains("\r\nConnection: close\r\n"));

        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.forwarded, 1);
        assert_eq!(snapshot.recent[0].status, Some(101));
        assert!(snapshot.recent[0].bytes >= 10);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn websocket_idle_timeout_resets_on_raw_traffic_and_closes_silent_tunnel() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut received = Vec::new();
            let mut buffer = [0u8; 1024];
            let header_end = loop {
                let read = socket.read(&mut buffer).unwrap();
                assert!(read > 0, "origin closed before WebSocket handshake");
                received.extend_from_slice(&buffer[..read]);
                if let Some(end) = received.windows(4).position(|window| window == b"\r\n\r\n") {
                    break end + 4;
                }
            };
            assert!(header_end > 0);
            socket
                .write_all(
                    b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: test-accept\r\n\r\n",
                )
                .unwrap();
            socket.flush().unwrap();
            let mut echoed = 0usize;
            loop {
                match socket.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => {
                        socket.write_all(&buffer[..read]).unwrap();
                        socket.flush().unwrap();
                        echoed += read;
                    }
                    Err(error) => panic!("origin tunnel read failed: {error}"),
                }
            }
            echoed
        });

        let mut config = test_config(vec![rule(
            "websocket-idle-origin",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        config.server.websocket_idle_timeout_secs = 1;
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client
            .write_all(
                b"GET http://origin.test/socket HTTP/1.1\r\nHost: origin.test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let mut response_head = Vec::new();
        let mut byte = [0u8; 1];
        while !response_head.ends_with(b"\r\n\r\n") {
            let read = client.read(&mut byte).unwrap();
            assert!(read > 0, "proxy closed before 101 response headers");
            response_head.push(byte[0]);
        }
        assert!(
            response_head.starts_with(b"HTTP/1.1 101 Switching Protocols\r\n"),
            "{}",
            String::from_utf8_lossy(&response_head)
        );

        // These are arbitrary opaque bytes, not WebSocket frames. Five
        // exchanges at 250 ms intervals keep the tunnel alive for longer than
        // the one-second idle limit, proving any traffic resets the deadline.
        let active_started = Instant::now();
        for value in [0x00u8, 0x11, 0x22, 0x33, 0x44] {
            thread::sleep(Duration::from_millis(250));
            client.write_all(&[value]).unwrap();
            client.flush().unwrap();
            let mut echoed = [0u8; 1];
            client.read_exact(&mut echoed).unwrap();
            assert_eq!(echoed, [value]);
        }
        assert!(
            active_started.elapsed() > Duration::from_secs(1),
            "active phase must outlast the idle limit"
        );

        let last_activity = Instant::now();
        let mut eof = [0u8; 1];
        let read = client.read(&mut eof).unwrap();
        assert_eq!(read, 0, "idle timeout must close without extra bytes");
        let idle_elapsed = last_activity.elapsed();
        assert!(
            idle_elapsed >= Duration::from_millis(600),
            "tunnel closed before the idle deadline: {idle_elapsed:?}"
        );
        assert!(idle_elapsed < Duration::from_secs(4));
        assert_eq!(origin_thread.join().unwrap(), 5);

        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.forwarded, 0);
        assert_eq!(snapshot.failed, 1);
        assert_eq!(snapshot.recent[0].status, Some(101));
        assert!(
            snapshot.recent[0]
                .error
                .as_deref()
                .is_some_and(|message| message.contains("WebSocket 空闲超时")),
            "{:?}",
            snapshot.recent[0].error
        );
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn websocket_upgrade_falls_back_to_regular_response_when_not_101() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 1024];
            loop {
                let read = socket.read(&mut buffer).unwrap();
                assert!(read > 0, "origin closed before upgrade rejection");
                request.extend_from_slice(&buffer[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            socket
                .write_all(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndeny",
                )
                .unwrap();
            String::from_utf8(request).unwrap()
        });
        let config = test_config(vec![rule(
            "local-websocket-reject",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let response = raw_http(
            proxy.local_addr(),
            "GET http://origin.test/socket HTTP/1.1\r\nHost: origin.test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
        );
        assert!(
            response.starts_with("HTTP/1.1 403 Forbidden\r\n"),
            "{response}"
        );
        assert!(response.ends_with("\r\n\r\ndeny"), "{response}");
        let upstream = origin_thread.join().unwrap();
        assert!(
            upstream.contains("\r\nConnection: Upgrade\r\n"),
            "{upstream}"
        );
        assert!(
            upstream.contains("\r\nUpgrade: websocket\r\n"),
            "{upstream}"
        );

        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.forwarded, 1);
        assert_eq!(snapshot.recent[0].status, Some(403));
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn local_keep_alive_requires_sequential_bodyless_http11_get() {
        let head = |method: &str, http11: bool, headers: &[(&str, &str)]| ParsedHead {
            method: method.into(),
            target: "/resource".into(),
            headers: headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            http11,
        };
        assert!(local_keep_alive_allowed(
            &head("GET", true, &[("Connection", "keep-alive")]),
            0
        ));
        assert!(!local_keep_alive_allowed(&head("GET", true, &[]), 1));
        assert!(!local_keep_alive_allowed(&head("GET", false, &[]), 0));
        assert!(!local_keep_alive_allowed(&head("HEAD", true, &[]), 0));
        assert!(!local_keep_alive_allowed(&head("POST", true, &[]), 0));
        for headers in [
            vec![("Connection", "close")],
            vec![("Connection", "keep-alive, Close")],
            vec![("Proxy-Connection", "close")],
            vec![("Content-Length", "0")],
            vec![("Transfer-Encoding", "identity")],
            vec![("Expect", "100-continue")],
            vec![("Upgrade", "websocket")],
        ] {
            assert!(
                !local_keep_alive_allowed(&head("GET", true, &headers), 0),
                "{headers:?}"
            );
        }
    }

    #[test]
    fn local_keep_alive_reuses_one_socket_for_mock_then_redirect() {
        fn read_response(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                head.push(byte[0]);
            }
            let head_text = String::from_utf8(head).unwrap();
            let length = head_text
                .split("\r\n")
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            let mut body = vec![0u8; length];
            stream.read_exact(&mut body).unwrap();
            (head_text, body)
        }

        let config = test_config(vec![
            rule(
                "local-mock",
                "mock.test",
                "^/one$",
                Action::Mock {
                    status: 200,
                    content_type: "text/plain".into(),
                    body: "one".into(),
                    headers: BTreeMap::new(),
                },
            ),
            rule(
                "local-redirect",
                "redirect.test",
                "^/go$",
                Action::Redirect {
                    to: "https://mirror.example/".into(),
                    status: 302,
                    headers: BTreeMap::new(),
                },
            ),
        ]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(8)))
            .unwrap();

        client
            .write_all(
                b"GET http://mock.test/one HTTP/1.1\r\nHost: mock.test\r\nConnection: keep-alive\r\nProxy-Connection: keep-alive\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let (first_head, first_body) = read_response(&mut client);
        assert!(
            first_head.starts_with("HTTP/1.1 200 OK\r\n"),
            "{first_head}"
        );
        assert!(
            first_head.contains("\r\nConnection: keep-alive\r\n"),
            "{first_head}"
        );
        assert_eq!(first_body, b"one");

        client
            .write_all(
                b"GET http://redirect.test/go HTTP/1.1\r\nHost: redirect.test\r\nConnection: keep-alive\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let (second_head, second_body) = read_response(&mut client);
        assert!(
            second_head.starts_with("HTTP/1.1 302 Found\r\n"),
            "{second_head}"
        );
        assert!(
            second_head.contains("\r\nConnection: keep-alive\r\n"),
            "{second_head}"
        );
        assert!(
            second_head.contains("\r\nLocation: https://mirror.example/go\r\n"),
            "{second_head}"
        );
        assert_eq!(
            String::from_utf8(second_body).unwrap(),
            "Redirecting to https://mirror.example/go\n"
        );

        let _ = client.shutdown(std::net::Shutdown::Write);
        let mut tail = Vec::new();
        let _ = client.read_to_end(&mut tail);
        assert!(tail.is_empty());

        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 2);
        assert_eq!(snapshot.mocked, 1);
        assert_eq!(snapshot.redirected, 1);
        assert!(
            snapshot
                .recent
                .iter()
                .any(|record| record.status == Some(200))
        );
        assert!(
            snapshot
                .recent
                .iter()
                .any(|record| record.status == Some(302))
        );
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn mock_sends_static_headers_once_without_overriding_framing() {
        let config = test_config(vec![rule(
            "cors-json-mock",
            "api.test",
            "^/status$",
            Action::Mock {
                status: 200,
                content_type: "application/json".into(),
                body: "{\"ok\":true}".into(),
                headers: BTreeMap::from([
                    ("Access-Control-Allow-Origin".into(), "*".into()),
                    ("Cache-Control".into(), "no-store".into()),
                    ("X-Mock".into(), "yes".into()),
                ]),
            },
        )]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let response = raw_http(
            proxy.local_addr(),
            "GET http://api.test/status HTTP/1.1\r\nHost: api.test\r\nConnection: close\r\n\r\n",
        );
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(
            response.contains("\r\nContent-Type: application/json\r\n"),
            "{response}"
        );
        assert!(
            response.contains("\r\nContent-Length: 11\r\n"),
            "{response}"
        );
        assert!(response.contains("\r\nConnection: close\r\n"), "{response}");
        assert!(
            response.contains("\r\nAccess-Control-Allow-Origin: *\r\n"),
            "{response}"
        );
        assert!(
            response.contains("\r\nCache-Control: no-store\r\n"),
            "{response}"
        );
        assert!(response.contains("\r\nX-Mock: yes\r\n"), "{response}");
        assert_eq!(response.matches("Access-Control-Allow-Origin:").count(), 1);
        assert_eq!(response.matches("Content-Type:").count(), 1);
        assert_eq!(response.matches("Content-Length:").count(), 1);
        assert!(response.ends_with("\r\n\r\n{\"ok\":true}"), "{response}");

        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.mocked, 1);
        assert_eq!(snapshot.recent[0].status, Some(200));
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn redirect_and_block_send_static_headers_without_overriding_generated_fields() {
        let config = test_config(vec![
            rule(
                "headers-redirect",
                "redirect.test",
                "^/go(\\?.*)?$",
                Action::Redirect {
                    to: "https://mirror.example/base".into(),
                    status: 302,
                    headers: BTreeMap::from([
                        ("Cache-Control".into(), "no-store".into()),
                        ("X-Local".into(), "redirect".into()),
                    ]),
                },
            ),
            rule(
                "headers-block",
                "block.test",
                "^/blocked$",
                Action::Block {
                    status: 403,
                    body: Some("no".into()),
                    headers: BTreeMap::from([
                        ("Retry-After".into(), "60".into()),
                        ("X-Local".into(), "block".into()),
                    ]),
                },
            ),
        ]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let redirect = raw_http(
            proxy.local_addr(),
            "GET http://redirect.test/go?x=1 HTTP/1.1\r\nHost: redirect.test\r\nConnection: close\r\n\r\n",
        );
        let redirect_body = "Redirecting to https://mirror.example/base/go?x=1\n";
        assert!(redirect.starts_with("HTTP/1.1 302 Found\r\n"), "{redirect}");
        assert!(
            redirect.contains("\r\nLocation: https://mirror.example/base/go?x=1\r\n"),
            "{redirect}"
        );
        assert!(
            redirect.contains("\r\nCache-Control: no-store\r\n"),
            "{redirect}"
        );
        assert!(redirect.contains("\r\nX-Local: redirect\r\n"), "{redirect}");
        assert!(
            redirect.contains("\r\nContent-Type: text/plain; charset=utf-8\r\n"),
            "{redirect}"
        );
        assert_eq!(redirect.matches("Location:").count(), 1);
        assert_eq!(redirect.matches("Content-Type:").count(), 1);
        assert_eq!(
            redirect
                .matches(&format!("Content-Length: {}", redirect_body.len()))
                .count(),
            1,
            "{redirect}"
        );
        assert!(
            redirect.ends_with(&format!("\r\n\r\n{redirect_body}")),
            "{redirect}"
        );

        let blocked = raw_http(
            proxy.local_addr(),
            "GET http://block.test/blocked HTTP/1.1\r\nHost: block.test\r\nConnection: close\r\n\r\n",
        );
        assert!(
            blocked.starts_with("HTTP/1.1 403 Forbidden\r\n"),
            "{blocked}"
        );
        assert!(blocked.contains("\r\nRetry-After: 60\r\n"), "{blocked}");
        assert!(blocked.contains("\r\nX-Local: block\r\n"), "{blocked}");
        assert!(
            blocked.contains("\r\nContent-Type: text/plain; charset=utf-8\r\n"),
            "{blocked}"
        );
        assert_eq!(blocked.matches("Content-Type:").count(), 1);
        assert_eq!(blocked.matches("Content-Length: 2").count(), 1, "{blocked}");
        assert!(blocked.ends_with("\r\n\r\nno"), "{blocked}");

        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 2);
        assert_eq!(snapshot.redirected, 1);
        assert_eq!(snapshot.blocked, 1);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn complete_response_head_reassembles_fragmented_headers_and_keeps_body_prefix() {
        body_test_runtime().block_on(async {
            let wire = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 11\r\nConnection: keep-alive\r\n\r\nhello world".to_vec();
            let head_end = header_end(&wire).unwrap();
            let timeout_duration = Duration::from_secs(2);
            for split in [1usize, 2, 9, head_end - 1, head_end] {
                for step in [1usize, 3, 8] {
                    let (mut writer, mut reader) = tokio::io::duplex(8);
                    let prefix = wire[..split].to_vec();
                    let remaining = wire[split..].to_vec();
                    let writer_task = tokio::spawn(async move {
                        for part in remaining.chunks(step) {
                            writer.write_all(part).await.unwrap();
                        }
                        writer.flush().await.unwrap();
                    });
                    let collected = read_complete_response_head(
                        &mut reader,
                        &prefix,
                        head_end,
                        test_budget(timeout_duration, Duration::from_secs(60)),
                    )
                    .await
                    .unwrap();
                    assert!(collected.starts_with(&wire[..head_end]));
                    let mut rest = Vec::new();
                    reader.read_to_end(&mut rest).await.unwrap();
                    writer_task.await.unwrap();
                    let mut whole = collected;
                    whole.extend_from_slice(&rest);
                    assert_eq!(whole, wire, "split {split}, step {step}");
                }
            }
        });
    }

    #[test]
    fn complete_response_head_rejects_oversize_eof_malformed_and_timeout() {
        body_test_runtime().block_on(async {
            let timeout_duration = Duration::from_secs(2);
            let (_writer, mut reader) = tokio::io::duplex(8);
            let (error, status, _) = read_complete_response_head(
                &mut reader,
                b"HTTP/1.1 200 OK\r\n",
                16,
                test_budget(timeout_duration, Duration::from_secs(60)),
            )
            .await
            .unwrap_err();
            assert!(error.contains("超过上限"), "{error}");
            assert_eq!(status, 502);

            let (mut writer, mut reader) = tokio::io::duplex(64);
            writer.write_all(b"/1.1 200 OK\r\nX: abc").await.unwrap();
            writer.flush().await.unwrap();
            let (error, status, _) = read_complete_response_head(
                &mut reader,
                b"HTTP",
                16,
                test_budget(timeout_duration, Duration::from_secs(60)),
            )
            .await
            .unwrap_err();
            assert!(error.contains("超过上限"), "{error}");
            assert_eq!(status, 502);

            let (writer, mut reader) = tokio::io::duplex(8);
            drop(writer);
            let (error, status, _) = read_complete_response_head(
                &mut reader,
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n",
                1024,
                test_budget(timeout_duration, Duration::from_secs(60)),
            )
            .await
            .unwrap_err();
            assert!(error.contains("完成前关闭连接"), "{error}");
            assert_eq!(status, 502);

            let (mut writer, mut reader) = tokio::io::duplex(64);
            writer.write_all(b"NOT-HTTP\r\n\r\n").await.unwrap();
            drop(writer);
            let (error, status, _) = read_complete_response_head(
                &mut reader,
                b"NOT-",
                1024,
                test_budget(timeout_duration, Duration::from_secs(60)),
            )
            .await
            .unwrap_err();
            assert!(error.contains("解析上游响应头失败"), "{error}");
            assert_eq!(status, 502);

            let (_writer, mut reader) = tokio::io::duplex(8);
            let (error, status, _) = read_complete_response_head(
                &mut reader,
                b"HTTP/1.1 200 OK\r\n",
                1024,
                test_budget(Duration::from_millis(40), Duration::from_secs(60)),
            )
            .await
            .unwrap_err();
            assert!(error.contains("等待上游响应头超时"), "{error}");
            assert_eq!(status, 504);
        });
    }

    #[derive(Clone, Copy)]
    enum FragmentedResponseKind {
        Fixed,
        Chunked,
        CloseDelimited,
    }

    fn run_fragmented_header_reuse(kind: FragmentedResponseKind) {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut buffer).unwrap();
                assert!(read > 0, "origin closed before receiving request");
                request.extend_from_slice(&buffer[..read]);
            }
            let response: &[u8] = match kind {
                FragmentedResponseKind::Fixed => {
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 11\r\nServer: origin-secret\r\nConnection: keep-alive\r\n\r\nhello world"
                }
                FragmentedResponseKind::Chunked => {
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\nX-Trailer: yes\r\n\r\n"
                }
                FragmentedResponseKind::CloseDelimited => {
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nX-Origin: keep\r\nConnection: close\r\n\r\nhello close-delimited world"
                }
            };
            // The first 20 bytes end inside the status line, so the proxy's
            // initial upstream read cannot contain the complete response head.
            socket.write_all(&response[..20]).unwrap();
            socket.flush().unwrap();
            thread::sleep(Duration::from_millis(60));
            socket.write_all(&response[20..]).unwrap();
            socket.flush().unwrap();
            String::from_utf8(request).unwrap()
        });

        let response_headers = match kind {
            FragmentedResponseKind::Fixed => BTreeMap::from([
                ("Server".to_string(), Some("dev-sidecar-test".to_string())),
                ("X-Rewritten".to_string(), Some("yes".to_string())),
            ]),
            FragmentedResponseKind::Chunked | FragmentedResponseKind::CloseDelimited => {
                BTreeMap::new()
            }
        };
        let config = test_config(vec![
            rule(
                "fragmented-head-forward",
                "origin.test",
                "^/stream$",
                Action::RewriteHost {
                    host: "127.0.0.1".into(),
                    port: Some(origin_port),
                    sni: None,
                    insecure: false,
                    request_headers: BTreeMap::new(),
                    response_headers,
                },
            ),
            rule(
                "local-after-fragmented-head",
                "local.test",
                "^/next$",
                Action::Mock {
                    status: 200,
                    content_type: "text/plain".into(),
                    body: "local".into(),
                    headers: BTreeMap::new(),
                },
            ),
        ]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(8)))
            .unwrap();

        client
            .write_all(
                b"GET http://origin.test/stream HTTP/1.1\r\nHost: origin.test\r\nConnection: keep-alive\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let (first_head, first_body) = match kind {
            FragmentedResponseKind::Fixed => read_fixed_response(&mut client),
            FragmentedResponseKind::Chunked | FragmentedResponseKind::CloseDelimited => {
                read_chunked_response(&mut client)
            }
        };
        assert!(
            first_head.starts_with("HTTP/1.1 200 OK\r\n"),
            "{first_head}"
        );
        assert!(
            first_head.contains("\r\nConnection: keep-alive\r\n"),
            "{first_head}"
        );
        assert_eq!(first_head.matches("Connection:").count(), 1, "{first_head}");
        match kind {
            FragmentedResponseKind::Fixed => {
                assert!(
                    first_head.contains("\r\nServer: dev-sidecar-test\r\n"),
                    "{first_head}"
                );
                assert!(
                    first_head.contains("\r\nX-Rewritten: yes\r\n"),
                    "{first_head}"
                );
                assert!(!first_head.contains("origin-secret"), "{first_head}");
                assert_eq!(
                    first_head.matches("Content-Length: 11").count(),
                    1,
                    "{first_head}"
                );
                assert_eq!(first_body, b"hello world");
            }
            FragmentedResponseKind::Chunked => {
                assert_eq!(
                    first_head.matches("Transfer-Encoding: chunked").count(),
                    1,
                    "{first_head}"
                );
                assert_eq!(
                    first_body, b"5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\nX-Trailer: yes\r\n\r\n",
                    "{first_body:?}"
                );
            }
            FragmentedResponseKind::CloseDelimited => {
                assert_eq!(
                    first_head.matches("Transfer-Encoding: chunked").count(),
                    1,
                    "{first_head}"
                );
                assert!(
                    !first_head.to_ascii_lowercase().contains("\r\ntrailer:"),
                    "{first_head}"
                );
                assert_eq!(
                    decode_generated_chunked_body(&first_body).as_slice(),
                    b"hello close-delimited world"
                );
            }
        }
        let upstream_request = origin_thread.join().unwrap();
        assert!(
            upstream_request.contains("\r\nConnection: keep-alive\r\n"),
            "{upstream_request}"
        );
        assert!(
            !upstream_request.contains("\r\nConnection: close\r\n"),
            "{upstream_request}"
        );

        client
            .write_all(
                b"GET http://local.test/next HTTP/1.1\r\nHost: local.test\r\nConnection: keep-alive\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let _ = client.shutdown(std::net::Shutdown::Write);
        let mut second = Vec::new();
        client.read_to_end(&mut second).unwrap();
        let second = String::from_utf8(second).unwrap();
        assert!(second.starts_with("HTTP/1.1 200 OK\r\n"), "{second}");
        assert!(
            second.contains("\r\nConnection: keep-alive\r\n"),
            "{second}"
        );
        assert!(second.ends_with("\r\n\r\nlocal"), "{second}");

        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 2);
        assert_eq!(snapshot.forwarded, 1);
        assert_eq!(snapshot.mocked, 1);
        let forwarded = snapshot
            .recent
            .iter()
            .find(|record| record.outcome == Outcome::Forwarded)
            .unwrap();
        assert_eq!(forwarded.status, Some(200));
        assert_eq!(
            forwarded.bytes,
            (first_head.len() + first_body.len()) as u64
        );
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn forwarded_fixed_length_response_reuses_connection_when_head_spans_reads() {
        run_fragmented_header_reuse(FragmentedResponseKind::Fixed);
    }

    #[test]
    fn forwarded_chunked_response_reuses_connection_when_head_spans_reads() {
        run_fragmented_header_reuse(FragmentedResponseKind::Chunked);
    }

    #[test]
    fn forwarded_close_delimited_response_reuses_connection_when_head_spans_reads() {
        run_fragmented_header_reuse(FragmentedResponseKind::CloseDelimited);
    }

    fn assert_fragmented_head_failure(
        upstream_response: &[u8],
        max_header_bytes: usize,
        expected: &str,
    ) {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let wire = upstream_response.to_vec();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut buffer = [0u8; 1024];
            let _ = socket.read(&mut buffer).unwrap();
            let first = 8.min(wire.len());
            let _ = socket.write_all(&wire[..first]);
            let _ = socket.flush();
            thread::sleep(Duration::from_millis(60));
            if wire.len() > first {
                let _ = socket.write_all(&wire[first..]);
                let _ = socket.flush();
            }
            thread::sleep(Duration::from_millis(20));
        });

        let mut config = test_config(vec![rule(
            "fragmented-head-error",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        config.server.max_header_bytes = max_header_bytes;
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .write_all(
                b"GET http://origin.test/fail HTTP/1.1\r\nHost: origin.test\r\nConnection: keep-alive\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).unwrap();
        let response = String::from_utf8_lossy(&response).to_string();
        assert!(
            response.starts_with("HTTP/1.1 502 Bad Gateway\r\n"),
            "{response}"
        );
        assert!(response.contains("\r\nConnection: close\r\n"), "{response}");
        assert!(response.contains(expected), "{response}");
        origin_thread.join().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.failed, 1);
        assert_eq!(snapshot.forwarded, 0);
        assert_eq!(snapshot.recent[0].status, Some(502));
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn fragmented_response_head_errors_return_502_and_close() {
        let mut oversized = b"HTTP/1.1 200 OK\r\nX-Fill: ".to_vec();
        oversized.extend(std::iter::repeat_n(b'a', 300));
        assert_fragmented_head_failure(&oversized, 256, "超过上限");
        assert_fragmented_head_failure(
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n",
            1024,
            "完成前关闭连接",
        );
        assert_fragmented_head_failure(
            b"NOT-HTTP/1.1 200 OK\r\nX-Test: yes\r\n\r\n",
            1024,
            "解析上游响应头失败",
        );
    }

    #[test]
    fn forwarded_keep_alive_requires_single_fixed_content_length_without_transfer_encoding() {
        let response =
            |headers: &str| format!("HTTP/1.1 200 OK\r\n{headers}Connection: close\r\n\r\nbody");
        assert_eq!(
            fixed_response_body_length(response("Content-Length: 4\r\n").as_bytes()),
            Some(4)
        );
        assert_eq!(
            fixed_response_body_length(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n"),
            Some(0)
        );
        assert_eq!(
            fixed_response_body_length(b"HTTP/1.1 304 Not Modified\r\nContent-Length: 999\r\n\r\n"),
            Some(0)
        );
        for invalid in [
            response("Content-Length: 4\r\nContent-Length: 4\r\n"),
            response("Content-Length: 4\r\nTransfer-Encoding: chunked\r\n"),
            response("Transfer-Encoding: chunked\r\n"),
            response("Content-Length: +4\r\n"),
            response("Content-Length: 4, 4\r\n"),
            response("Content-Length: \r\n"),
            response("Content-Type: text/plain\r\n"),
            "HTTP/1.1 100 Continue\r\nContent-Length: 0\r\n\r\n".into(),
        ] {
            assert_eq!(
                fixed_response_body_length(invalid.as_bytes()),
                None,
                "{invalid}"
            );
        }
    }

    #[test]
    fn forwarded_fixed_length_response_reuses_client_connection_after_editing() {
        fn read_response(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                head.push(byte[0]);
            }
            let head_text = String::from_utf8(head).unwrap();
            let length = head_text
                .split("\r\n")
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            let mut body = vec![0u8; length];
            stream.read_exact(&mut body).unwrap();
            (head_text, body)
        }

        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut buffer).unwrap();
                assert!(read > 0, "origin closed before receiving request");
                request.extend_from_slice(&buffer[..read]);
            }
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 11\r\nConnection: close\r\n\r\nhello world",
                )
                .unwrap();
            socket.flush().unwrap();
            String::from_utf8(request).unwrap()
        });

        let config = test_config(vec![
            rule(
                "editable-forward",
                "origin.test",
                "^/resource$",
                Action::RewriteHost {
                    host: "127.0.0.1".into(),
                    port: Some(origin_port),
                    sni: None,
                    insecure: false,
                    request_headers: BTreeMap::new(),
                    response_headers: BTreeMap::from([("X-Rewritten".into(), Some("yes".into()))]),
                },
            ),
            rule(
                "local-after-forward",
                "local.test",
                "^/next$",
                Action::Mock {
                    status: 200,
                    content_type: "text/plain".into(),
                    body: "local".into(),
                    headers: BTreeMap::new(),
                },
            ),
        ]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(8)))
            .unwrap();

        client
            .write_all(
                b"GET http://origin.test/resource HTTP/1.1\r\nHost: origin.test\r\nConnection: keep-alive\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let (first_head, first_body) = read_response(&mut client);
        assert!(
            first_head.starts_with("HTTP/1.1 200 OK\r\n"),
            "{first_head}"
        );
        assert!(
            first_head.contains("\r\nConnection: keep-alive\r\n"),
            "{first_head}"
        );
        assert!(
            first_head.contains("\r\nX-Rewritten: yes\r\n"),
            "{first_head}"
        );
        assert_eq!(first_head.matches("Connection:").count(), 1);
        assert!(
            first_head.contains("\r\nContent-Length: 11\r\n"),
            "{first_head}"
        );
        assert_eq!(first_body, b"hello world");
        let upstream_request = origin_thread.join().unwrap();
        assert!(
            upstream_request.contains("\r\nConnection: keep-alive\r\n"),
            "{upstream_request}"
        );
        assert!(
            !upstream_request.contains("\r\nConnection: close\r\n"),
            "{upstream_request}"
        );

        client
            .write_all(
                b"GET http://local.test/next HTTP/1.1\r\nHost: local.test\r\nConnection: keep-alive\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let (second_head, second_body) = read_response(&mut client);
        assert!(
            second_head.starts_with("HTTP/1.1 200 OK\r\n"),
            "{second_head}"
        );
        assert!(
            second_head.contains("\r\nConnection: keep-alive\r\n"),
            "{second_head}"
        );
        assert_eq!(second_body, b"local");

        let _ = client.shutdown(std::net::Shutdown::Write);
        let mut tail = Vec::new();
        let _ = client.read_to_end(&mut tail);
        assert!(tail.is_empty());
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 2);
        assert_eq!(snapshot.forwarded, 1);
        assert_eq!(snapshot.mocked, 1);
        assert!(
            snapshot.recent.iter().any(|record| {
                record.outcome == Outcome::Forwarded && record.status == Some(200)
            })
        );
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn forwarded_chunked_keep_alive_requires_single_chunked_encoding_without_content_length() {
        assert!(chunked_response_keep_alive_allowed(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        ));
        assert!(chunked_response_keep_alive_allowed(
            b"HTTP/1.1 503 Service Unavailable\r\ntransfer-encoding: Chunked \r\n\r\n"
        ));
        for invalid in [
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 4\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: identity\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding:\r\n\r\n",
            "HTTP/1.1 204 No Content\r\nTransfer-Encoding: chunked\r\n\r\n",
            "HTTP/1.1 205 Reset Content\r\nTransfer-Encoding: chunked\r\n\r\n",
            "HTTP/1.1 304 Not Modified\r\nTransfer-Encoding: chunked\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\nTransfer-Encoding: chunked\r\n\r\n",
            "HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n",
        ] {
            assert!(
                !chunked_response_keep_alive_allowed(invalid.as_bytes()),
                "{invalid}"
            );
        }
    }

    #[test]
    fn chunked_response_relay_streams_fragmented_chunks_extensions_and_trailers() {
        body_test_runtime().block_on(async {
            let raw = b"5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\nX-Trailer: yes\r\n\r\n";
            let head =
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n";
            for step in [1usize, 2, 3, 5, raw.len()] {
                let (mut upstream_writer, mut upstream_reader) = tokio::io::duplex(8);
                let wire = raw.to_vec();
                let writer = tokio::spawn(async move {
                    for part in wire.chunks(step) {
                        upstream_writer.write_all(part).await.unwrap();
                    }
                    upstream_writer.flush().await.unwrap();
                });
                let (mut client_writer, mut client_reader) = tokio::io::duplex(4096);
                let (written, clean) = write_chunked_response_body(
                    &mut client_writer,
                    &mut upstream_reader,
                    head,
                    b"",
                    test_budget(Duration::from_secs(2), Duration::from_secs(60)),
                )
                .await
                .unwrap();
                writer.await.unwrap();
                drop(client_writer);
                let mut received = Vec::new();
                client_reader.read_to_end(&mut received).await.unwrap();
                let mut expected = head.to_vec();
                expected.extend_from_slice(raw);
                assert_eq!(received, expected, "step {step}");
                assert_eq!(written, expected.len() as u64, "step {step}");
                assert!(clean, "step {step}");
            }
        });
    }

    #[test]
    fn chunked_response_relay_marks_extra_bytes_after_terminal_as_not_reusable() {
        body_test_runtime().block_on(async {
            let head =
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n";
            let wire = b"5\r\nhello\r\n0\r\n\r\nEXTRA";
            let (upstream_writer, mut upstream_reader) = tokio::io::duplex(8);
            drop(upstream_writer);
            let (mut client_writer, mut client_reader) = tokio::io::duplex(4096);
            let (written, clean) = write_chunked_response_body(
                &mut client_writer,
                &mut upstream_reader,
                head,
                wire,
                test_budget(Duration::from_secs(2), Duration::from_secs(60)),
            )
            .await
            .unwrap();
            assert!(!clean);
            drop(client_writer);
            let mut output = Vec::new();
            client_reader.read_to_end(&mut output).await.unwrap();
            let mut expected = head.to_vec();
            expected.extend_from_slice(b"5\r\nhello\r\n0\r\n\r\n");
            assert_eq!(output, expected);
            assert_eq!(written, expected.len() as u64);
        });
    }

    #[test]
    fn chunked_response_relay_rejects_malformed_truncated_and_oversized_frames() {
        body_test_runtime().block_on(async {
            let head = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
            let oversized_line = format!("{}0\r\n", "a".repeat(MAX_RESPONSE_CHUNK_LINE_BYTES + 1));
            let oversized_trailer_line = format!(
                "0\r\nX: {}\r\n\r\n",
                "a".repeat(MAX_RESPONSE_CHUNK_LINE_BYTES + 1)
            );
            let mut oversized_trailers = String::from("0\r\n");
            let trailer_line = format!("X: {}\r\n", "a".repeat(1000));
            while oversized_trailers.len() <= MAX_RESPONSE_TRAILER_BYTES + 8192 {
                oversized_trailers.push_str(&trailer_line);
            }
            oversized_trailers.push_str("\r\n");
            let cases: Vec<(Vec<u8>, &str)> = vec![
                (b"zz\r\n".to_vec(), "无效的上游 chunked 分块长度"),
                (
                    b"10000000000000000\r\n".to_vec(),
                    "无效的上游 chunked 分块长度",
                ),
                (b"5\r\nhelloX\r\n0\r\n\r\n".to_vec(), "数据块末尾缺少 CRLF"),
                (b"5\r\nhello".to_vec(), "结束块前关闭"),
                (b"3\r\nabc\r\n".to_vec(), "结束块前关闭"),
                (b"0\r\nX-Test: yes\r\n".to_vec(), "结束块前关闭"),
                (b"0\r\nBadTrailer\n".to_vec(), "trailer 行缺少 CRLF"),
                (oversized_line.into_bytes(), "分块长度行超过上限"),
                (oversized_trailer_line.into_bytes(), "trailer 行超过上限"),
                (oversized_trailers.into_bytes(), "trailer 超过上限"),
            ];
            for (wire, expected) in cases {
                let (mut upstream_writer, mut upstream_reader) = tokio::io::duplex(wire.len() + 1);
                upstream_writer.write_all(&wire).await.unwrap();
                drop(upstream_writer);
                let (mut client_writer, mut client_reader) = tokio::io::duplex(128 * 1024);
                let (written, message) = write_chunked_response_body(
                    &mut client_writer,
                    &mut upstream_reader,
                    head,
                    b"",
                    test_budget(Duration::from_secs(2), Duration::from_secs(60)),
                )
                .await
                .unwrap_err();
                assert!(message.contains(expected), "{message} / {expected}");
                assert!(written >= head.len() as u64);
                drop(client_writer);
                let mut output = Vec::new();
                client_reader.read_to_end(&mut output).await.unwrap();
                assert!(output.starts_with(head));
            }
        });
    }

    #[test]
    fn forwarded_chunked_response_reuses_client_connection_after_editing() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut buffer).unwrap();
                assert!(read > 0, "origin closed before receiving request");
                request.extend_from_slice(&buffer[..read]);
            }
            let response = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\nX-Trailer: yes\r\n\r\n";
            socket.write_all(&response[..108]).unwrap();
            socket.flush().unwrap();
            socket.write_all(&response[108..]).unwrap();
            socket.flush().unwrap();
            String::from_utf8(request).unwrap()
        });

        let config = test_config(vec![
            rule(
                "editable-chunked-forward",
                "origin.test",
                "^/stream$",
                Action::RewriteHost {
                    host: "127.0.0.1".into(),
                    port: Some(origin_port),
                    sni: None,
                    insecure: false,
                    request_headers: BTreeMap::new(),
                    response_headers: BTreeMap::from([("X-Rewritten".into(), Some("yes".into()))]),
                },
            ),
            rule(
                "local-after-chunked-forward",
                "local.test",
                "^/next$",
                Action::Mock {
                    status: 200,
                    content_type: "text/plain".into(),
                    body: "local".into(),
                    headers: BTreeMap::new(),
                },
            ),
        ]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(8)))
            .unwrap();

        client
            .write_all(
                b"GET http://origin.test/stream HTTP/1.1\r\nHost: origin.test\r\nConnection: keep-alive\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let (first_head, first_body) = read_chunked_response(&mut client);
        assert!(
            first_head.starts_with("HTTP/1.1 200 OK\r\n"),
            "{first_head}"
        );
        assert!(
            first_head.contains("\r\nConnection: keep-alive\r\n"),
            "{first_head}"
        );
        assert!(
            first_head.contains("\r\nTransfer-Encoding: chunked\r\n"),
            "{first_head}"
        );
        assert!(
            first_head.contains("\r\nX-Rewritten: yes\r\n"),
            "{first_head}"
        );
        assert_eq!(first_head.matches("Connection:").count(), 1);
        assert_eq!(first_head.matches("Transfer-Encoding:").count(), 1);
        assert_eq!(
            first_body, b"5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\nX-Trailer: yes\r\n\r\n",
            "{first_body:?}"
        );
        let upstream_request = origin_thread.join().unwrap();
        assert!(
            upstream_request.contains("\r\nConnection: keep-alive\r\n"),
            "{upstream_request}"
        );
        assert!(
            !upstream_request.contains("\r\nConnection: close\r\n"),
            "{upstream_request}"
        );

        client
            .write_all(
                b"GET http://local.test/next HTTP/1.1\r\nHost: local.test\r\nConnection: keep-alive\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let _ = client.shutdown(std::net::Shutdown::Write);
        let mut second = Vec::new();
        client.read_to_end(&mut second).unwrap();
        let second = String::from_utf8(second).unwrap();
        assert!(second.starts_with("HTTP/1.1 200 OK\r\n"), "{second}");
        assert!(
            second.contains("\r\nConnection: keep-alive\r\n"),
            "{second}"
        );
        assert!(second.ends_with("\r\n\r\nlocal"), "{second}");

        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 2);
        assert_eq!(snapshot.forwarded, 1);
        assert_eq!(snapshot.mocked, 1);
        let forwarded = snapshot
            .recent
            .iter()
            .find(|record| record.outcome == Outcome::Forwarded)
            .unwrap();
        assert_eq!(forwarded.status, Some(200));
        assert_eq!(
            forwarded.bytes,
            (first_head.len() + first_body.len()) as u64
        );
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn forwarded_close_delimited_keep_alive_requires_http11_without_length_or_encoding() {
        assert!(close_delimited_response_keep_alive_allowed(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n"
        ));
        assert!(close_delimited_response_keep_alive_allowed(
            b"HTTP/1.1 404 Not Found\r\nServer: origin\r\n\r\n"
        ));
        for invalid in [
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: identity\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nTransfer-Encoding: chunked\r\n\r\n",
            "HTTP/1.1 204 No Content\r\n\r\n",
            "HTTP/1.1 205 Reset Content\r\n\r\n",
            "HTTP/1.1 304 Not Modified\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\n\r\n",
            "HTTP/1.0 200 OK\r\n\r\n",
            "HTTP/1.1 200 OK\r\n",
        ] {
            assert!(
                !close_delimited_response_keep_alive_allowed(invalid.as_bytes()),
                "{invalid}"
            );
        }
    }

    #[test]
    fn close_delimited_response_reframing_streams_chunks_and_terminates() {
        body_test_runtime().block_on(async {
            let head =
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n";
            let bodies = [
                b"".as_slice(),
                b"hello close-delimited world".as_slice(),
                b"\x00\x01\r\n0\r\n\r\nbinary\r\n".as_slice(),
            ];
            for body in bodies {
                for step in [1usize, 2, 3, 7, 64] {
                    let (mut upstream_writer, mut upstream_reader) = tokio::io::duplex(8);
                    let wire = body.to_vec();
                    let writer = tokio::spawn(async move {
                        for part in wire.chunks(step) {
                            upstream_writer.write_all(part).await.unwrap();
                        }
                        upstream_writer.flush().await.unwrap();
                    });
                    let (mut client_writer, mut client_reader) = tokio::io::duplex(4096);
                    let written = write_reframed_chunked_response_body(
                        &mut client_writer,
                        &mut upstream_reader,
                        head,
                        b"",
                        test_budget(Duration::from_secs(2), Duration::from_secs(60)),
                    )
                    .await
                    .unwrap();
                    writer.await.unwrap();
                    drop(client_writer);
                    let mut output = Vec::new();
                    client_reader.read_to_end(&mut output).await.unwrap();
                    assert!(output.starts_with(head));
                    let decoded = decode_generated_chunked_body(&output[head.len()..]);
                    assert_eq!(decoded.as_slice(), body, "step {step}");
                    assert_eq!(written, output.len() as u64, "step {step}");
                }
            }
        });
    }

    struct FailsAfterData {
        data: Vec<u8>,
        position: usize,
    }

    impl tokio::io::AsyncRead for FailsAfterData {
        fn poll_read(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            let this = self.get_mut();
            if this.position < this.data.len() {
                let start = this.position;
                let take = (this.data.len() - start).min(buf.remaining());
                buf.put_slice(&this.data[start..start + take]);
                this.position += take;
                std::task::Poll::Ready(Ok(()))
            } else {
                std::task::Poll::Ready(Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "simulated upstream reset",
                )))
            }
        }
    }

    #[test]
    fn close_delimited_response_reframing_fails_closed_on_io_errors() {
        body_test_runtime().block_on(async {
            let head =
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n";
            let mut upstream = FailsAfterData {
                data: b"hello".to_vec(),
                position: 0,
            };
            let (mut client_writer, mut client_reader) = tokio::io::duplex(1024);
            let (written, message) = write_reframed_chunked_response_body(
                &mut client_writer,
                &mut upstream,
                head,
                b"",
                test_budget(Duration::from_secs(2), Duration::from_secs(60)),
            )
            .await
            .unwrap_err();
            assert!(message.contains("读取上游无长度响应体失败"), "{message}");
            drop(client_writer);
            let mut output = Vec::new();
            client_reader.read_to_end(&mut output).await.unwrap();
            assert!(output.starts_with(head));
            assert!(output.ends_with(b"5\r\nhello\r\n"), "{output:?}");
            assert!(!output.ends_with(b"0\r\n\r\n"));
            assert_eq!(written, output.len() as u64);

            let (mut upstream_writer, mut upstream_reader) = tokio::io::duplex(64);
            upstream_writer.write_all(b"hello").await.unwrap();
            drop(upstream_writer);
            let (mut client_writer, client_reader) = tokio::io::duplex(8);
            drop(client_reader);
            let (written, message) = write_reframed_chunked_response_body(
                &mut client_writer,
                &mut upstream_reader,
                head,
                b"",
                test_budget(Duration::from_secs(2), Duration::from_secs(60)),
            )
            .await
            .unwrap_err();
            assert!(message.contains("向客户端写入"), "{message}");
            assert_eq!(written, 0);
        });
    }

    #[test]
    fn forwarded_close_delimited_response_reuses_client_connection_after_editing() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut buffer).unwrap();
                assert!(read > 0, "origin closed before receiving request");
                request.extend_from_slice(&buffer[..read]);
            }
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nX-Origin: keep\r\nTrailer: X-Ignored\r\nConnection: close\r\n\r\nhello ",
                )
                .unwrap();
            socket.flush().unwrap();
            socket.write_all(b"close-delimited world").unwrap();
            socket.flush().unwrap();
            String::from_utf8(request).unwrap()
        });

        let config = test_config(vec![
            rule(
                "editable-close-delimited-forward",
                "origin.test",
                "^/stream$",
                Action::RewriteHost {
                    host: "127.0.0.1".into(),
                    port: Some(origin_port),
                    sni: None,
                    insecure: false,
                    request_headers: BTreeMap::new(),
                    response_headers: BTreeMap::from([("X-Rewritten".into(), Some("yes".into()))]),
                },
            ),
            rule(
                "local-after-close-delimited-forward",
                "local.test",
                "^/next$",
                Action::Mock {
                    status: 200,
                    content_type: "text/plain".into(),
                    body: "local".into(),
                    headers: BTreeMap::new(),
                },
            ),
        ]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(8)))
            .unwrap();

        client
            .write_all(
                b"GET http://origin.test/stream HTTP/1.1\r\nHost: origin.test\r\nConnection: keep-alive\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let (first_head, first_wire_body) = read_chunked_response(&mut client);
        assert!(
            first_head.starts_with("HTTP/1.1 200 OK\r\n"),
            "{first_head}"
        );
        assert!(
            first_head.contains("\r\nConnection: keep-alive\r\n"),
            "{first_head}"
        );
        assert!(
            first_head.contains("\r\nTransfer-Encoding: chunked\r\n"),
            "{first_head}"
        );
        assert!(
            first_head.contains("\r\nX-Rewritten: yes\r\n"),
            "{first_head}"
        );
        assert!(
            first_head.contains("\r\nX-Origin: keep\r\n"),
            "{first_head}"
        );
        assert_eq!(first_head.matches("Connection:").count(), 1);
        assert_eq!(first_head.matches("Transfer-Encoding:").count(), 1);
        assert!(
            !first_head.to_ascii_lowercase().contains("\r\ntrailer:"),
            "{first_head}"
        );
        assert_eq!(
            decode_generated_chunked_body(&first_wire_body).as_slice(),
            b"hello close-delimited world"
        );
        let upstream_request = origin_thread.join().unwrap();
        assert!(
            upstream_request.contains("\r\nConnection: keep-alive\r\n"),
            "{upstream_request}"
        );
        assert!(
            !upstream_request.contains("\r\nConnection: close\r\n"),
            "{upstream_request}"
        );

        client
            .write_all(
                b"GET http://local.test/next HTTP/1.1\r\nHost: local.test\r\nConnection: keep-alive\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let _ = client.shutdown(std::net::Shutdown::Write);
        let mut second = Vec::new();
        client.read_to_end(&mut second).unwrap();
        let second = String::from_utf8(second).unwrap();
        assert!(second.starts_with("HTTP/1.1 200 OK\r\n"), "{second}");
        assert!(
            second.contains("\r\nConnection: keep-alive\r\n"),
            "{second}"
        );
        assert!(second.ends_with("\r\n\r\nlocal"), "{second}");

        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 2);
        assert_eq!(snapshot.forwarded, 1);
        assert_eq!(snapshot.mocked, 1);
        let forwarded = snapshot
            .recent
            .iter()
            .find(|record| record.outcome == Outcome::Forwarded)
            .unwrap();
        assert_eq!(forwarded.status, Some(200));
        assert_eq!(
            forwarded.bytes,
            (first_head.len() + first_wire_body.len()) as u64
        );
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn upstream_response_keep_alive_requires_http11_and_only_keep_alive_connection_tokens() {
        for valid in [
            b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n".as_slice(),
            b"HTTP/1.1 204 No Content\r\nConnection: keep-alive\r\n\r\n".as_slice(),
            b"HTTP/1.1 200 OK\r\nConnection: Keep-Alive\r\nProxy-Connection: keep-alive\r\n\r\n"
                .as_slice(),
        ] {
            assert!(response_allows_upstream_keep_alive(valid), "{valid:?}");
        }
        for invalid in [
            "HTTP/1.0 200 OK\r\nContent-Length: 4\r\n\r\n",
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 4\r\n\r\n",
            "HTTP/1.1 200 OK\r\nProxy-Connection: close\r\n\r\n",
            "HTTP/1.1 200 OK\r\nConnection: keep-alive, Upgrade\r\n\r\n",
            "HTTP/1.1 200 OK\r\nConnection: keep-alive, close\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\n\r\n",
            "HTTP/1.1 100 Continue\r\n\r\n",
            "HTTP/1.1 200 OK\r\n",
        ] {
            assert!(
                !response_allows_upstream_keep_alive(invalid.as_bytes()),
                "{invalid}"
            );
        }
    }

    #[test]
    fn upstream_pool_enforces_expiry_key_isolation_and_bounds() {
        body_test_runtime().block_on(async {
            fn boxed_duplex() -> Box<dyn IoStream> {
                let (client, _peer) = tokio::io::duplex(8);
                Box::new(client)
            }
            fn key(host: &str) -> UpstreamKey {
                UpstreamKey {
                    scheme: "http".into(),
                    host: host.into(),
                    port: 80,
                    sni: None,
                    insecure: false,
                }
            }
            assert_ne!(
                upstream_pool_key("https", "origin.test", 443, Some("a.test"), false),
                upstream_pool_key("https", "origin.test", 443, Some("b.test"), false)
            );
            assert_ne!(
                upstream_pool_key("https", "origin.test", 443, None, false),
                upstream_pool_key("https", "origin.test", 443, None, true)
            );
            assert_eq!(
                upstream_pool_key("http", "origin.test", 80, Some("ignored.test"), true),
                upstream_pool_key("http", "origin.test", 80, None, false)
            );

            let pool = UpstreamPool::new();
            let now = Instant::now();
            pool.put(key("a"), boxed_duplex(), now);
            assert!(pool.take(&key("b"), now).is_none());
            assert!(pool.take(&key("a"), now + Duration::from_secs(1)).is_some());
            assert!(pool.take(&key("a"), now + Duration::from_secs(1)).is_none());

            pool.put(key("expired"), boxed_duplex(), now);
            assert!(
                pool.take(
                    &key("expired"),
                    now + UPSTREAM_IDLE_TIMEOUT + Duration::from_millis(1)
                )
                .is_none()
            );

            for _ in 0..UPSTREAM_IDLE_MAX_PER_KEY + 2 {
                pool.put(key("capped"), boxed_duplex(), now);
            }
            let mut capped = 0usize;
            while pool.take(&key("capped"), now).is_some() {
                capped += 1;
            }
            assert_eq!(capped, UPSTREAM_IDLE_MAX_PER_KEY);

            for i in 0..UPSTREAM_IDLE_MAX_TOTAL {
                pool.put(key(&format!("host-{i}")), boxed_duplex(), now);
            }
            pool.put(key("overflow"), boxed_duplex(), now);
            let mut total = 0usize;
            for i in 0..UPSTREAM_IDLE_MAX_TOTAL {
                if pool.take(&key(&format!("host-{i}")), now).is_some() {
                    total += 1;
                }
            }
            assert_eq!(total, UPSTREAM_IDLE_MAX_TOTAL);
            assert!(pool.take(&key("overflow"), now).is_none());
        });
    }

    #[test]
    fn upstream_pool_reuses_persistent_fixed_length_connection() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut requests = Vec::new();
            for (index, body) in ["first", "second"].into_iter().enumerate() {
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = socket.read(&mut buffer).unwrap();
                    assert!(read > 0, "origin closed before request {index}");
                    request.extend_from_slice(&buffer[..read]);
                }
                requests.push(String::from_utf8(request).unwrap());
                let connection = if index == 0 {
                    ""
                } else {
                    "Connection: close\r\n"
                };
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n{connection}\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .unwrap();
                socket.flush().unwrap();
            }
            requests
        });

        let config = test_config(vec![rule(
            "upstream-reuse",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(8)))
            .unwrap();

        client
            .write_all(
                b"GET http://origin.test/one HTTP/1.1\r\nHost: origin.test\r\nConnection: keep-alive\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let (first_head, first_body) = read_fixed_response(&mut client);
        assert_eq!(
            first_head.matches("Connection: keep-alive").count(),
            1,
            "{first_head}"
        );
        assert_eq!(first_body, b"first");

        client
            .write_all(
                b"GET http://origin.test/two HTTP/1.1\r\nHost: origin.test\r\nConnection: keep-alive\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let (second_head, second_body) = read_fixed_response(&mut client);
        assert_eq!(
            second_head.matches("Connection: keep-alive").count(),
            1,
            "{second_head}"
        );
        assert_eq!(second_body, b"second");
        let _ = client.shutdown(std::net::Shutdown::Write);
        let mut tail = Vec::new();
        client.read_to_end(&mut tail).unwrap();
        assert!(tail.is_empty());

        let requests = origin_thread.join().unwrap();
        assert_eq!(requests.len(), 2);
        for request in &requests {
            assert!(
                request.contains("\r\nConnection: keep-alive\r\n"),
                "{request}"
            );
            assert!(!request.contains("\r\nConnection: close\r\n"), "{request}");
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 2);
        assert_eq!(snapshot.forwarded, 2);
        assert_eq!(snapshot.failed, 0);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn upstream_pool_retries_stale_idle_connection_once() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let mut requests = Vec::new();
            for (index, body) in ["first", "second"].into_iter().enumerate() {
                let (mut socket, _) = origin.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(8)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = socket.read(&mut buffer).unwrap();
                    assert!(read > 0, "origin closed before request {index}");
                    request.extend_from_slice(&buffer[..read]);
                }
                requests.push(String::from_utf8(request).unwrap());
                let connection = if index == 0 {
                    ""
                } else {
                    "Connection: close\r\n"
                };
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n{connection}\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .unwrap();
                socket.flush().unwrap();
            }
            requests
        });

        let config = test_config(vec![rule(
            "upstream-stale-retry",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(8)))
            .unwrap();

        client
            .write_all(
                b"GET http://origin.test/one HTTP/1.1\r\nHost: origin.test\r\nConnection: keep-alive\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let (_, first_body) = read_fixed_response(&mut client);
        assert_eq!(first_body, b"first");

        client
            .write_all(
                b"GET http://origin.test/two HTTP/1.1\r\nHost: origin.test\r\nConnection: keep-alive\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let (_, second_body) = read_fixed_response(&mut client);
        assert_eq!(second_body, b"second");
        let _ = client.shutdown(std::net::Shutdown::Write);
        let mut tail = Vec::new();
        client.read_to_end(&mut tail).unwrap();
        assert!(tail.is_empty());

        let requests = origin_thread.join().unwrap();
        assert_eq!(requests.len(), 2);
        for request in &requests {
            assert!(
                request.contains("\r\nConnection: keep-alive\r\n"),
                "{request}"
            );
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 2);
        assert_eq!(snapshot.forwarded, 2);
        assert_eq!(snapshot.failed, 0);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn upstream_pool_reuses_persistent_chunked_connection() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let responses = [
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\r\n5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\nX-Trailer: yes\r\n\r\n",
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n6\r\nsecond\r\n0\r\n\r\n",
            ];
            let mut requests = Vec::new();
            for (index, response) in responses.into_iter().enumerate() {
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = socket.read(&mut buffer).unwrap();
                    assert!(read > 0, "origin closed before request {index}");
                    request.extend_from_slice(&buffer[..read]);
                }
                requests.push(String::from_utf8(request).unwrap());
                socket.write_all(response.as_bytes()).unwrap();
                socket.flush().unwrap();
            }
            requests
        });

        let config = test_config(vec![rule(
            "upstream-chunked-reuse",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(8)))
            .unwrap();

        client
            .write_all(
                b"GET http://origin.test/one HTTP/1.1\r\nHost: origin.test\r\nConnection: keep-alive\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let (first_head, first_body) = read_chunked_response(&mut client);
        assert!(
            first_head.starts_with("HTTP/1.1 200 OK\r\n"),
            "{first_head}"
        );
        assert_eq!(
            first_head.matches("Connection: keep-alive").count(),
            1,
            "{first_head}"
        );
        assert_eq!(
            first_head.matches("Transfer-Encoding: chunked").count(),
            1,
            "{first_head}"
        );
        assert_eq!(
            first_body, b"5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\nX-Trailer: yes\r\n\r\n",
            "{first_body:?}"
        );

        client
            .write_all(
                b"GET http://origin.test/two HTTP/1.1\r\nHost: origin.test\r\nConnection: keep-alive\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let (second_head, second_body) = read_chunked_response(&mut client);
        assert!(
            second_head.starts_with("HTTP/1.1 200 OK\r\n"),
            "{second_head}"
        );
        assert_eq!(
            second_head.matches("Connection: keep-alive").count(),
            1,
            "{second_head}"
        );
        assert_eq!(second_body, b"6\r\nsecond\r\n0\r\n\r\n", "{second_body:?}");
        let _ = client.shutdown(std::net::Shutdown::Write);
        let mut tail = Vec::new();
        client.read_to_end(&mut tail).unwrap();
        assert!(tail.is_empty());

        let requests = origin_thread.join().unwrap();
        assert_eq!(requests.len(), 2);
        for request in &requests {
            assert!(
                request.contains("\r\nConnection: keep-alive\r\n"),
                "{request}"
            );
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 2);
        assert_eq!(snapshot.forwarded, 2);
        assert_eq!(snapshot.failed, 0);
        let _ = fs::remove_dir_all(home);
    }

    fn read_test_origin_head(socket: &mut std::net::TcpStream) -> String {
        let mut request = Vec::new();
        let mut buffer = [0u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = socket.read(&mut buffer).unwrap();
            assert!(read > 0, "origin closed before receiving request headers");
            request.extend_from_slice(&buffer[..read]);
        }
        String::from_utf8(request).unwrap()
    }

    fn read_test_origin_request_with_body(socket: &mut std::net::TcpStream) -> String {
        let mut request = Vec::new();
        let mut buffer = [0u8; 1024];
        let head_end = loop {
            if let Some(end) = header_end(&request) {
                break end;
            }
            let read = socket.read(&mut buffer).unwrap();
            assert!(read > 0, "origin closed before receiving request headers");
            request.extend_from_slice(&buffer[..read]);
        };
        let head = std::str::from_utf8(&request[..head_end]).unwrap();
        let length = head
            .split("\r\n")
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().unwrap())
            })
            .unwrap_or(0);
        while request.len() < head_end + length {
            let read = socket.read(&mut buffer).unwrap();
            assert!(read > 0, "origin closed before receiving request body");
            request.extend_from_slice(&buffer[..read]);
        }
        String::from_utf8(request[..head_end + length].to_vec()).unwrap()
    }

    #[test]
    fn upstream_pool_eligibility_is_independent_from_client_reuse() {
        fn head(method: &str, http11: bool, headers: &[(&str, &str)]) -> ParsedHead {
            ParsedHead {
                method: method.into(),
                target: "/resource".into(),
                headers: headers
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .collect(),
                http11,
            }
        }
        let closing = [("Connection", "close")];
        assert!(request_allows_upstream_pool(
            &head("GET", true, &closing),
            false
        ));
        assert!(request_allows_upstream_pool(
            &head("GET", false, &closing),
            false
        ));
        for method in ["HEAD", "OPTIONS", "TRACE"] {
            assert!(
                request_allows_upstream_pool(&head(method, true, &closing), false),
                "{method}"
            );
        }
        for method in ["POST", "PUT", "PATCH", "DELETE", "CONNECT", "CUSTOM"] {
            assert!(
                !request_allows_upstream_pool(&head(method, true, &[]), false),
                "{method}"
            );
        }
        assert!(!request_allows_upstream_pool(&head("GET", true, &[]), true));
        for headers in [
            [("Content-Length", "0")],
            [("content-length", "4")],
            [("Transfer-Encoding", "chunked")],
            [("Expect", "100-continue")],
            [("Upgrade", "websocket")],
        ] {
            assert!(
                !request_allows_upstream_pool(&head("GET", true, &headers), false),
                "{headers:?}"
            );
        }

        let fixed = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: keep-alive\r\n\r\n";
        assert_eq!(
            upstream_pool_response_mode("GET", fixed),
            Some(UpstreamPoolResponseMode::FixedLength(5))
        );
        assert_eq!(
            upstream_pool_response_mode("OPTIONS", fixed),
            Some(UpstreamPoolResponseMode::FixedLength(5))
        );
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        assert_eq!(
            upstream_pool_response_mode("TRACE", chunked),
            Some(UpstreamPoolResponseMode::Chunked)
        );
        assert_eq!(
            upstream_pool_response_mode(
                "GET",
                b"HTTP/1.1 200 OK\r\nConnection: keep-alive\r\n\r\n"
            ),
            None
        );
        assert_eq!(
            upstream_pool_response_mode(
                "GET",
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n"
            ),
            None
        );
        assert_eq!(
            upstream_pool_response_mode(
                "GET",
                b"HTTP/1.0 200 OK\r\nContent-Length: 5\r\nConnection: keep-alive\r\n\r\n"
            ),
            None
        );
        let head_response =
            b"HTTP/1.1 200 OK\r\nContent-Length: 123\r\nConnection: keep-alive\r\n\r\n";
        assert_eq!(
            upstream_pool_response_mode("HEAD", head_response),
            Some(UpstreamPoolResponseMode::HeadNoBody)
        );
        assert_eq!(
            upstream_pool_response_mode(
                "HEAD",
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n"
            ),
            None
        );
        assert_eq!(
            upstream_pool_response_mode(
                "HEAD",
                b"HTTP/1.1 200 OK\r\nContent-Length: +5\r\nConnection: keep-alive\r\n\r\n"
            ),
            None
        );
    }

    #[test]
    fn upstream_pool_reuses_fixed_connection_after_client_close() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut requests = Vec::new();
            for (index, body) in ["first", "second"].into_iter().enumerate() {
                requests.push(read_test_origin_head(&mut socket));
                let connection = if index == 0 {
                    "Connection: keep-alive\r\n"
                } else {
                    "Connection: close\r\n"
                };
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n{connection}\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .unwrap();
                socket.flush().unwrap();
            }
            requests
        });

        let config = test_config(vec![rule(
            "upstream-pool-closing-fixed",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        for (path, body) in [("one", "first"), ("two", "second")] {
            let response = raw_http(
                proxy.local_addr(),
                &format!(
                    "GET http://origin.test/{path} HTTP/1.1\r\nHost: origin.test\r\nConnection: close\r\n\r\n"
                ),
            );
            assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
            assert_eq!(response.matches("Connection:").count(), 1, "{response}");
            assert!(response.contains("\r\nConnection: close\r\n"), "{response}");
            assert!(response.ends_with(&format!("\r\n\r\n{body}")), "{response}");
        }
        let requests = origin_thread.join().unwrap();
        assert_eq!(requests.len(), 2);
        for request in &requests {
            assert!(
                request.contains("\r\nConnection: keep-alive\r\n"),
                "{request}"
            );
            assert!(!request.contains("\r\nConnection: close\r\n"), "{request}");
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 2);
        assert_eq!(snapshot.forwarded, 2);
        assert_eq!(snapshot.failed, 0);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn upstream_pool_reuses_chunked_connection_after_closing_options_client() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let first = read_test_origin_head(&mut socket);
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\nX-Trailer: yes\r\n\r\n",
                )
                .unwrap();
            socket.flush().unwrap();
            let second = read_test_origin_head(&mut socket);
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecond",
                )
                .unwrap();
            socket.flush().unwrap();
            [first, second]
        });

        let config = test_config(vec![rule(
            "upstream-pool-closing-options",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let first = raw_http(
            proxy.local_addr(),
            "OPTIONS http://origin.test/preflight HTTP/1.1\r\nHost: origin.test\r\nConnection: close\r\n\r\n",
        );
        assert!(first.starts_with("HTTP/1.1 200 OK\r\n"), "{first}");
        assert_eq!(first.matches("Connection:").count(), 1, "{first}");
        assert!(first.contains("\r\nConnection: close\r\n"), "{first}");
        assert_eq!(
            first.matches("Transfer-Encoding: chunked").count(),
            1,
            "{first}"
        );
        assert!(
            first.ends_with("5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\nX-Trailer: yes\r\n\r\n"),
            "{first}"
        );
        let second = raw_http(
            proxy.local_addr(),
            "GET http://origin.test/after HTTP/1.1\r\nHost: origin.test\r\nConnection: close\r\n\r\n",
        );
        assert!(second.starts_with("HTTP/1.1 200 OK\r\n"), "{second}");
        assert!(second.ends_with("\r\n\r\nsecond"), "{second}");
        let requests = origin_thread.join().unwrap();
        assert!(requests[0].starts_with("OPTIONS /preflight HTTP/1.1\r\n"));
        assert!(requests[1].starts_with("GET /after HTTP/1.1\r\n"));
        for request in &requests {
            assert!(
                request.contains("\r\nConnection: keep-alive\r\n"),
                "{request}"
            );
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 2);
        assert_eq!(snapshot.forwarded, 2);
        assert_eq!(snapshot.failed, 0);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn upstream_pool_handles_head_without_consuming_following_response() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let first = read_test_origin_head(&mut socket);
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 123\r\nConnection: keep-alive\r\n\r\n",
                )
                .unwrap();
            socket.flush().unwrap();
            let second = read_test_origin_head(&mut socket);
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
                )
                .unwrap();
            socket.flush().unwrap();
            [first, second]
        });

        let config = test_config(vec![rule(
            "upstream-pool-head",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let first = raw_http(
            proxy.local_addr(),
            "HEAD http://origin.test/head HTTP/1.1\r\nHost: origin.test\r\nConnection: close\r\n\r\n",
        );
        assert!(first.starts_with("HTTP/1.1 200 OK\r\n"), "{first}");
        assert_eq!(first.matches("Connection:").count(), 1, "{first}");
        assert!(first.contains("\r\nConnection: close\r\n"), "{first}");
        assert!(first.contains("\r\nContent-Length: 123\r\n"), "{first}");
        assert!(first.ends_with("\r\n\r\n"), "{first:?}");
        let second = raw_http(
            proxy.local_addr(),
            "GET http://origin.test/after-head HTTP/1.1\r\nHost: origin.test\r\nConnection: close\r\n\r\n",
        );
        assert!(second.starts_with("HTTP/1.1 200 OK\r\n"), "{second}");
        assert!(second.ends_with("\r\n\r\nhello"), "{second}");
        let requests = origin_thread.join().unwrap();
        assert!(requests[0].starts_with("HEAD /head HTTP/1.1\r\n"));
        assert!(requests[1].starts_with("GET /after-head HTTP/1.1\r\n"));
        for request in &requests {
            assert!(
                request.contains("\r\nConnection: keep-alive\r\n"),
                "{request}"
            );
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 2);
        assert_eq!(snapshot.forwarded, 2);
        assert_eq!(snapshot.failed, 0);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn upstream_pool_never_pools_post_or_body_bearing_requests() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let mut requests = Vec::new();
            for _ in 0..2 {
                let (mut socket, _) = origin.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(8)))
                    .unwrap();
                requests.push(read_test_origin_request_with_body(&mut socket));
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\nok",
                    )
                    .unwrap();
                socket.flush().unwrap();
            }
            requests
        });

        let config = test_config(vec![rule(
            "upstream-pool-never-post",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        for (method, path, body) in [("POST", "submit", "ping"), ("GET", "with-body", "data")] {
            let response = raw_http(
                proxy.local_addr(),
                &format!(
                    "{method} http://origin.test/{path} HTTP/1.1\r\nHost: origin.test\r\nConnection: close\r\nContent-Length: 4\r\n\r\n{body}"
                ),
            );
            assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
            assert!(response.ends_with("\r\n\r\nok"), "{response}");
        }
        let requests = origin_thread.join().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].starts_with("POST /submit HTTP/1.1\r\n"));
        assert!(requests[0].ends_with("\r\n\r\nping"));
        assert!(requests[1].starts_with("GET /with-body HTTP/1.1\r\n"));
        assert!(requests[1].ends_with("\r\n\r\ndata"));
        for request in &requests {
            assert!(request.contains("\r\nConnection: close\r\n"), "{request}");
            assert!(
                !request.contains("\r\nConnection: keep-alive\r\n"),
                "{request}"
            );
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 2);
        assert_eq!(snapshot.forwarded, 2);
        assert_eq!(snapshot.failed, 0);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn streaming_request_body_plan_accepts_fixed_and_chunked_within_rules() {
        fn request(headers: &[(&str, &str)]) -> ParsedHead {
            ParsedHead {
                method: "POST".into(),
                target: "/upload".into(),
                headers: headers
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .collect(),
                http11: true,
            }
        }
        assert_eq!(
            plan_streaming_request_body(&request(&[("Content-Length", "5")]), 10).unwrap(),
            Some(StreamingRequestBody::FixedLength(5))
        );
        assert_eq!(
            plan_streaming_request_body(&request(&[("Content-Length", "10")]), 10).unwrap(),
            Some(StreamingRequestBody::FixedLength(10))
        );
        assert!(plan_streaming_request_body(&request(&[("Content-Length", "11")]), 10).is_err());
        assert_eq!(
            plan_streaming_request_body(&request(&[]), 10).unwrap(),
            None
        );
        assert_eq!(
            plan_streaming_request_body(&request(&[("Content-Length", "0")]), 10).unwrap(),
            None
        );
        assert_eq!(
            plan_streaming_request_body(&request(&[("Transfer-Encoding", "chunked")]), 10).unwrap(),
            Some(StreamingRequestBody::Chunked)
        );
        assert!(
            plan_streaming_request_body(
                &request(&[("Transfer-Encoding", "chunked"), ("Content-Length", "5"),]),
                10
            )
            .is_err()
        );
        assert!(plan_streaming_request_body(&request(&[("Content-Length", "1, 1")]), 10).is_err());
        assert_eq!(
            plan_streaming_request_body(
                &request(&[("Transfer-Encoding", "identity"), ("Content-Length", "5")]),
                10
            )
            .unwrap(),
            Some(StreamingRequestBody::FixedLength(5))
        );
    }

    fn read_test_origin_head_and_extra(socket: &mut std::net::TcpStream) -> (String, Vec<u8>) {
        let mut received = Vec::new();
        let mut buffer = [0u8; 1024];
        let head_end = loop {
            if let Some(end) = header_end(&received) {
                break end;
            }
            let read = socket.read(&mut buffer).unwrap();
            assert!(read > 0, "origin closed before receiving request headers");
            received.extend_from_slice(&buffer[..read]);
        };
        let head = String::from_utf8(received[..head_end].to_vec()).unwrap();
        (head, received[head_end..].to_vec())
    }

    #[test]
    fn fixed_length_request_body_streams_before_client_finishes_and_applies_header_edits() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let (first_half_tx, first_half_rx) = std::sync::mpsc::channel();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let (head, mut body) = read_test_origin_head_and_extra(&mut socket);
            let mut buffer = [0u8; 1024];
            while body.len() < 5 {
                let read = socket.read(&mut buffer).unwrap();
                assert!(read > 0, "origin closed before first body half");
                body.extend_from_slice(&buffer[..read]);
            }
            first_half_tx.send(()).unwrap();
            while body.len() < 10 {
                let read = socket.read(&mut buffer).unwrap();
                assert!(read > 0, "origin closed before second body half");
                body.extend_from_slice(&buffer[..read]);
            }
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
            socket.flush().unwrap();
            (head, String::from_utf8(body[..10].to_vec()).unwrap())
        });

        let mut config = test_config(vec![rule(
            "stream-fixed-upload",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::from([("X-Added".to_string(), Some("yes".to_string()))]),
                response_headers: BTreeMap::new(),
            },
        )]);
        config.server.stream_request_body = true;
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .write_all(
                b"POST http://origin.test/upload HTTP/1.1\r\nHost: origin.test\r\nConnection: keep-alive\r\nContent-Length: 10\r\n\r\nhello",
            )
            .unwrap();
        client.flush().unwrap();
        // The origin must observe the first half while the client is still
        // holding the second half. A buffering proxy would time out here.
        first_half_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("origin did not receive streamed first body half");
        client.write_all(b"world").unwrap();
        client.flush().unwrap();
        let _ = client.shutdown(std::net::Shutdown::Write);
        let mut response = Vec::new();
        client.read_to_end(&mut response).unwrap();
        let response = String::from_utf8(response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(response.ends_with("\r\n\r\nok"), "{response}");
        let (head, body) = origin_thread.join().unwrap();
        assert!(head.starts_with("POST /upload HTTP/1.1\r\n"), "{head}");
        assert!(head.contains("\r\nContent-Length: 10\r\n"), "{head}");
        assert!(head.contains("\r\nConnection: close\r\n"), "{head}");
        assert!(head.contains("\r\nX-Added: yes\r\n"), "{head}");
        assert!(!head.contains("\r\nTransfer-Encoding:"), "{head}");
        assert_eq!(body, "helloworld");
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.forwarded, 1);
        assert_eq!(snapshot.failed, 0);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn concurrent_stream_uploads_reject_excess_until_body_relay_releases() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let (first_half_tx, first_half_rx) = std::sync::mpsc::channel();
        let origin_thread = thread::spawn(move || {
            let mut bodies = Vec::new();
            for _ in 0..2 {
                let (mut socket, _) = origin.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(8)))
                    .unwrap();
                let (_head, mut body) = read_test_origin_head_and_extra(&mut socket);
                let mut buffer = [0u8; 1024];
                while body.len() < 5 {
                    let read = socket.read(&mut buffer).unwrap();
                    assert!(read > 0, "origin closed before first body half arrived");
                    body.extend_from_slice(&buffer[..read]);
                }
                if bodies.is_empty() {
                    first_half_tx.send(()).unwrap();
                }
                while body.len() < 10 {
                    let read = socket.read(&mut buffer).unwrap();
                    assert!(read > 0, "origin closed before fixed upload body arrived");
                    body.extend_from_slice(&buffer[..read]);
                }
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .unwrap();
                socket.flush().unwrap();
                bodies.push(String::from_utf8(body[..10].to_vec()).unwrap());
            }
            bodies
        });

        let mut config = test_config(vec![rule(
            "stream-concurrency",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        config.server.stream_request_body = true;
        config.server.max_concurrent_stream_uploads = 1;
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();

        let mut first = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        first
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        first
            .write_all(
                b"POST http://origin.test/first HTTP/1.1\r\nHost: origin.test\r\nContent-Length: 10\r\n\r\nhello",
            )
            .unwrap();
        first.flush().unwrap();
        first_half_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first upload did not occupy the streaming permit");

        let mut excess = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        excess
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        excess
            .write_all(
                b"POST http://origin.test/excess HTTP/1.1\r\nHost: origin.test\r\nContent-Length: 10\r\nConnection: close\r\n\r\nworld",
            )
            .unwrap();
        let mut excess_response = Vec::new();
        excess.read_to_end(&mut excess_response).unwrap();
        let excess_response = String::from_utf8(excess_response).unwrap();
        assert!(
            excess_response.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
            "{excess_response}"
        );
        assert!(excess_response.contains("并发流式上传数已达上限（1）"));

        first.write_all(b"world").unwrap();
        first.flush().unwrap();
        let _ = first.shutdown(std::net::Shutdown::Write);
        let mut first_response = Vec::new();
        first.read_to_end(&mut first_response).unwrap();
        assert!(
            String::from_utf8_lossy(&first_response).starts_with("HTTP/1.1 200 OK\r\n"),
            "{first_response:?}"
        );

        let mut third = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        third
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        third
            .write_all(
                b"POST http://origin.test/third HTTP/1.1\r\nHost: origin.test\r\nContent-Length: 10\r\nConnection: close\r\n\r\nagain12345",
            )
            .unwrap();
        let mut third_response = Vec::new();
        third.read_to_end(&mut third_response).unwrap();
        assert!(
            String::from_utf8_lossy(&third_response).starts_with("HTTP/1.1 200 OK\r\n"),
            "{third_response:?}"
        );

        assert_eq!(
            origin_thread.join().unwrap(),
            vec!["helloworld".to_string(), "again12345".to_string()]
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 3 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 3);
        assert_eq!(snapshot.forwarded, 2);
        assert_eq!(snapshot.failed, 1);
        proxy.stop();
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn streamed_fixed_body_with_expect_sends_local_100_and_strips_expect_upstream() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let (head, mut body) = read_test_origin_head_and_extra(&mut socket);
            let mut buffer = [0u8; 1024];
            while body.len() < 5 {
                let read = socket.read(&mut buffer).unwrap();
                assert!(read > 0, "origin closed before request body");
                body.extend_from_slice(&buffer[..read]);
            }
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
            socket.flush().unwrap();
            (head, String::from_utf8(body[..5].to_vec()).unwrap())
        });
        let mut config = test_config(vec![rule(
            "stream-expect-upload",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        config.server.stream_request_body = true;
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .write_all(
                b"POST http://origin.test/expect HTTP/1.1\r\nHost: origin.test\r\nConnection: close\r\nContent-Length: 5\r\nExpect: 100-continue\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let mut interim = Vec::new();
        let mut byte = [0u8; 1];
        while !interim.ends_with(b"\r\n\r\n") {
            client.read_exact(&mut byte).unwrap();
            interim.push(byte[0]);
        }
        assert_eq!(interim, b"HTTP/1.1 100 Continue\r\n\r\n");
        client.write_all(b"hello").unwrap();
        client.flush().unwrap();
        let _ = client.shutdown(std::net::Shutdown::Write);
        let mut response = Vec::new();
        client.read_to_end(&mut response).unwrap();
        let response = String::from_utf8(response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(response.ends_with("\r\n\r\nok"), "{response}");
        let (head, body) = origin_thread.join().unwrap();
        assert!(head.starts_with("POST /expect HTTP/1.1\r\n"), "{head}");
        assert!(head.contains("\r\nContent-Length: 5\r\n"), "{head}");
        assert!(!head.to_ascii_lowercase().contains("\r\nexpect:"), "{head}");
        assert_eq!(body, "hello");
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.forwarded, 1);
        assert_eq!(snapshot.failed, 0);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn streaming_upload_exceeding_total_timeout_returns_504_once() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let (_head, mut body) = read_test_origin_head_and_extra(&mut socket);
            let mut buffer = [0u8; 256];
            loop {
                match socket.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => body.extend_from_slice(&buffer[..read]),
                    Err(error) => panic!("origin read failed before proxy closed: {error}"),
                }
            }
            body
        });
        let mut config = test_config(vec![rule(
            "stream-total-timeout",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        config.server.stream_request_body = true;
        config.server.transfer_total_timeout_ms = 100;
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .write_all(
                b"POST http://origin.test/slow HTTP/1.1\r\nHost: origin.test\r\nContent-Length: 10\r\nConnection: close\r\n\r\nhello",
            )
            .unwrap();
        client.flush().unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).unwrap();
        let response = String::from_utf8_lossy(&response);
        assert!(response.starts_with("HTTP/1.1 504"), "{response}");
        assert!(origin_thread.join().unwrap().starts_with(b"hello"));
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.failed, 1);
        assert_eq!(snapshot.forwarded, 0);
        proxy.stop();
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn transfer_budget_uses_the_smaller_of_per_io_and_remaining_total() {
        let started = Instant::now();
        let per_io_smaller =
            TransferBudget::new(started, Duration::from_millis(50), Duration::from_secs(60));
        assert_eq!(per_io_smaller.io_timeout(), Duration::from_millis(50));
        let total_smaller =
            TransferBudget::new(started, Duration::from_secs(50), Duration::from_millis(200));
        assert!(total_smaller.io_timeout() <= Duration::from_millis(200));
        assert!(total_smaller.io_timeout() < Duration::from_secs(50));
        let exhausted = TransferBudget::new(started, Duration::from_secs(50), Duration::ZERO);
        assert_eq!(exhausted.remaining(), Duration::ZERO);
        assert_eq!(exhausted.io_timeout(), Duration::ZERO);
        assert_eq!(exhausted.local_response_timeout(), Duration::from_secs(50));
    }

    #[test]
    fn shared_budget_deadline_bounds_later_header_and_body_phases() {
        body_test_runtime().block_on(async {
            let budget = TransferBudget::new(
                Instant::now(),
                Duration::from_secs(5),
                Duration::from_millis(200),
            );
            tokio::time::sleep(Duration::from_millis(120)).await;
            let (_writer, mut reader) = tokio::io::duplex(8);
            let started = Instant::now();
            let (error, status, _) =
                read_complete_response_head(&mut reader, b"HTTP/1.1 200 OK\r\n", 1024, budget)
                    .await
                    .unwrap_err();
            assert!(error.contains("等待上游响应头超时"), "{error}");
            assert_eq!(status, 504);
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "remaining total budget must cut the 5 s per-I/O timeout: {:?}",
                started.elapsed()
            );

            let budget = TransferBudget::new(
                Instant::now(),
                Duration::from_secs(5),
                Duration::from_millis(200),
            );
            tokio::time::sleep(Duration::from_millis(120)).await;
            let (_writer, mut reader) = tokio::io::duplex(8);
            let (mut client_writer, _client_reader) = tokio::io::duplex(1024);
            let started = Instant::now();
            let error = copy_response_body_with_timeout(&mut reader, &mut client_writer, budget)
                .await
                .unwrap_err();
            assert!(error.contains("响应体传输超过总时限"), "{error}");
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "remaining total budget must cut the 5 s per-I/O timeout: {:?}",
                started.elapsed()
            );
        });
    }

    #[test]
    fn buffered_body_read_uses_the_shared_total_budget() {
        let mut config = test_config(vec![rule(
            "slow-body-budget",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(free_port()),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        config.server.default_timeout_ms = 5000;
        config.server.transfer_total_timeout_ms = 250;
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .write_all(
                b"POST http://origin.test/upload HTTP/1.1\r\nHost: origin.test\r\nContent-Length: 10\r\nConnection: close\r\n\r\nhe",
            )
            .unwrap();
        client.flush().unwrap();
        let started = Instant::now();
        let mut response = Vec::new();
        client.read_to_end(&mut response).unwrap();
        let elapsed = started.elapsed();
        let response = String::from_utf8_lossy(&response);
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
        assert!(
            elapsed < Duration::from_secs(2),
            "buffered body read must use the 250 ms total budget, not the 5 s per-I/O timeout: {elapsed:?}"
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.failed, 1);
        proxy.stop();
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn upstream_response_head_wait_uses_the_shared_total_budget() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            let mut buffer = [0u8; 1024];
            let _ = socket.read(&mut buffer);
            thread::sleep(Duration::from_millis(1000));
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            let _ = socket.flush();
        });
        let mut config = test_config(vec![rule(
            "slow-head-budget",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        config.server.default_timeout_ms = 5000;
        config.server.transfer_total_timeout_ms = 300;
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .write_all(
                b"GET http://origin.test/slow HTTP/1.1\r\nHost: origin.test\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let started = Instant::now();
        let mut response = Vec::new();
        client.read_to_end(&mut response).unwrap();
        let elapsed = started.elapsed();
        let response = String::from_utf8_lossy(&response);
        assert!(response.starts_with("HTTP/1.1 504"), "{response}");
        assert!(
            elapsed < Duration::from_secs(2),
            "response-head wait must use the 300 ms total budget, not the 5 s per-I/O timeout: {elapsed:?}"
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.failed, 1);
        origin_thread.join().unwrap();
        proxy.stop();
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn chunked_request_body_streams_frames_before_client_finishes_and_drops_trailers() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let (first_chunk_tx, first_chunk_rx) = std::sync::mpsc::channel();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let (head, mut body) = read_test_origin_head_and_extra(&mut socket);
            let mut buffer = [0u8; 1024];
            while !body.windows(5).any(|window| window == b"hello") {
                let read = socket.read(&mut buffer).unwrap();
                assert!(read > 0, "origin closed before first chunk data");
                body.extend_from_slice(&buffer[..read]);
            }
            first_chunk_tx.send(()).unwrap();
            while !body.ends_with(b"0\r\n\r\n") {
                let read = socket.read(&mut buffer).unwrap();
                assert!(read > 0, "origin closed before terminal chunk");
                body.extend_from_slice(&buffer[..read]);
            }
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
            socket.flush().unwrap();
            (head, String::from_utf8(body).unwrap())
        });

        let mut config = test_config(vec![rule(
            "stream-chunked-upload",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::from([("X-Added".to_string(), Some("yes".to_string()))]),
                response_headers: BTreeMap::new(),
            },
        )]);
        config.server.stream_request_body = true;
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .write_all(
                b"POST http://origin.test/upload HTTP/1.1\r\nHost: origin.test\r\nConnection: keep-alive\r\nTransfer-Encoding: chunked\r\n\r\n5;ext=1\r\nhello\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        first_chunk_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("origin did not receive streamed first chunk");
        client
            .write_all(b"6\r\n world\r\n0\r\nX-Trailer: secret\r\n\r\n")
            .unwrap();
        client.flush().unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).unwrap();
        let response = String::from_utf8(response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(response.ends_with("\r\n\r\nok"), "{response}");
        let (head, body) = origin_thread.join().unwrap();
        assert!(head.starts_with("POST /upload HTTP/1.1\r\n"), "{head}");
        assert!(
            head.contains("\r\nTransfer-Encoding: chunked\r\n"),
            "{head}"
        );
        assert!(head.contains("\r\nConnection: close\r\n"), "{head}");
        assert!(head.contains("\r\nX-Added: yes\r\n"), "{head}");
        assert!(!head.contains("\r\nContent-Length:"), "{head}");
        assert!(
            !head.to_ascii_lowercase().contains("\r\ntrailer:"),
            "{head}"
        );
        assert_eq!(body, "5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\n\r\n");
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.forwarded, 1);
        assert_eq!(snapshot.failed, 0);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn chunked_request_body_over_limit_aborts_upstream_at_second_chunk() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let (head, mut body) = read_test_origin_head_and_extra(&mut socket);
            let mut buffer = [0u8; 1024];
            loop {
                match socket.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => body.extend_from_slice(&buffer[..read]),
                    Err(error) => panic!("origin read failed before proxy aborted upload: {error}"),
                }
            }
            (head, body)
        });

        let mut config = test_config(vec![rule(
            "stream-chunked-over-limit",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        config.server.stream_request_body = true;
        config.server.max_request_body_bytes = 10;
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .write_all(
                b"POST http://origin.test/too-big HTTP/1.1\r\nHost: origin.test\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).unwrap();
        let response = String::from_utf8(response).unwrap();
        assert!(
            response.starts_with("HTTP/1.1 400 Bad Request\r\n"),
            "{response}"
        );
        assert!(response.contains("超过上限"), "{response}");
        let (head, body) = origin_thread.join().unwrap();
        assert!(head.starts_with("POST /too-big HTTP/1.1\r\n"), "{head}");
        assert_eq!(
            body, b"5\r\nhello\r\n",
            "second oversized chunk must not be announced or forwarded"
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.forwarded, 0);
        assert_eq!(snapshot.failed, 1);
        assert_eq!(snapshot.recent[0].status, Some(400));
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn route_fallback_helper_evicts_failed_route_and_retries_system_dns_once() {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let router = DnsRouter::new();
            router.configure(&crate::config::DnsRoutingConfig {
                enabled: true,
                ..Default::default()
            });
            install_test_route(&router, "github.com", "127.0.0.2".parse().unwrap());
            let system_calls = std::sync::atomic::AtomicUsize::new(0);
            let result: std::result::Result<&str, (String, u16, &'static str)> =
                with_route_fallback(
                    &router,
                    "github.com",
                    |ip| async move {
                        assert_eq!(ip, "127.0.0.2".parse::<IpAddr>().unwrap());
                        Err::<&str, _>(("上游 TLS 握手超时".to_string(), 504, "Gateway Timeout"))
                    },
                    || async {
                        system_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        Ok::<&str, (String, u16, &'static str)>("fallback")
                    },
                )
                .await;
            assert_eq!(result.unwrap(), "fallback");
            assert_eq!(system_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
            assert!(router.route_for("github.com").is_none());
            let events = router.drain_fallback_events();
            assert_eq!(events.len(), 1);
            assert!(events[0].reason.contains("TLS"));
        });
    }

    #[test]
    fn route_fallback_helper_does_not_retry_system_dns_after_route_success() {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let router = DnsRouter::new();
            router.configure(&crate::config::DnsRoutingConfig {
                enabled: true,
                ..Default::default()
            });
            install_test_route(&router, "github.com", "127.0.0.2".parse().unwrap());
            let system_calls = std::sync::atomic::AtomicUsize::new(0);
            let result: std::result::Result<&str, (String, u16, &'static str)> =
                with_route_fallback(
                    &router,
                    "github.com",
                    |ip| async move {
                        assert_eq!(ip, "127.0.0.2".parse::<IpAddr>().unwrap());
                        Ok::<&str, (String, u16, &'static str)>("routed")
                    },
                    || async {
                        system_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        Ok::<&str, (String, u16, &'static str)>("system")
                    },
                )
                .await;
            assert_eq!(result.unwrap(), "routed");
            assert_eq!(system_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
            assert_eq!(
                router.route_for("github.com").unwrap().ip,
                "127.0.0.2".parse::<IpAddr>().unwrap()
            );
            assert!(router.drain_fallback_events().is_empty());
        });
    }

    #[test]
    fn routed_opaque_connect_uses_selected_ip_without_system_dns() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut ping = [0u8; 4];
            socket.read_exact(&mut ping).unwrap();
            assert_eq!(&ping, b"ping");
            socket.write_all(b"pong").unwrap();
        });
        let mut config = test_config(vec![]);
        config.dns_routing.enabled = true;
        let router = Arc::new(DnsRouter::new());
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start_with_router(&config, &home, stats, router.clone()).unwrap();
        install_test_route(&router, "github.com", "127.0.0.1".parse().unwrap());

        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        client
            .write_all(
                format!(
                    "CONNECT github.com:{origin_port} HTTP/1.1\r\nHost: github.com:{origin_port}\r\n\r\n"
                )
                .as_bytes(),
            )
            .unwrap();
        client.flush().unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            client.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let head_text = String::from_utf8(head).unwrap();
        assert!(head_text.starts_with("HTTP/1.1 200"), "{head_text}");
        client.write_all(b"ping").unwrap();
        client.flush().unwrap();
        let mut pong = [0u8; 4];
        client.read_exact(&mut pong).unwrap();
        assert_eq!(&pong, b"pong");
        let _ = client.shutdown(std::net::Shutdown::Both);
        proxy.stop();
        origin_thread.join().unwrap();
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn rewrite_host_target_does_not_inherit_original_whitelist_route() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut buffer = [0u8; 4096];
            let read = socket.read(&mut buffer).unwrap();
            let request = String::from_utf8_lossy(&buffer[..read]).to_string();
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\nrewritten",
                )
                .unwrap();
            request
        });
        let mut config = test_config(vec![rule(
            "rewrite-away",
            "github.com",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        config.dns_routing.enabled = true;
        let router = Arc::new(DnsRouter::new());
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start_with_router(&config, &home, stats, router.clone()).unwrap();
        // If the original whitelist route leaked into the rewritten target,
        // this unreachable address would make the request fail.
        install_test_route(&router, "github.com", "127.0.0.2".parse().unwrap());

        let response = raw_http(
            proxy.local_addr(),
            "GET http://github.com/rewrite HTTP/1.1\r\nHost: github.com\r\nConnection: close\r\n\r\n",
        );
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.ends_with("rewritten"), "{response}");
        let request = origin_thread.join().unwrap();
        assert!(
            request.starts_with("GET /rewrite HTTP/1.1\r\n"),
            "{request}"
        );
        proxy.stop();
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn connection_limit_rejects_excess_then_recovers_after_disconnect() {
        let home = temp_home();
        let mut config = test_config(vec![rule(
            "blocked",
            "blocked.test",
            ".*",
            Action::Block {
                status: 403,
                body: None,
                headers: BTreeMap::new(),
            },
        )]);
        config.server.max_connections = 1;
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats).unwrap();
        let addr = proxy.local_addr();
        let mut held = std::net::TcpStream::connect(addr).unwrap();
        held.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        held.write_all(b"G").unwrap();
        held.flush().unwrap();
        thread::sleep(Duration::from_millis(150));

        let request =
            b"GET http://blocked.test/ HTTP/1.1\r\nHost: blocked.test\r\nConnection: close\r\n\r\n";
        let mut rejected = String::new();
        for _ in 0..20 {
            let mut probe = std::net::TcpStream::connect(addr).unwrap();
            probe
                .set_read_timeout(Some(Duration::from_millis(500)))
                .unwrap();
            let _ = probe.write_all(request);
            let mut chunk = [0u8; 256];
            if let Ok(read) = probe.read(&mut chunk) {
                rejected.push_str(&String::from_utf8_lossy(&chunk[..read]));
                if rejected.contains("503 Service Unavailable") {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(
            rejected.contains("503 Service Unavailable"),
            "expected 503 while the only connection slot is held: {rejected}"
        );

        drop(held);
        let mut recovered = false;
        for _ in 0..40 {
            let mut probe = std::net::TcpStream::connect(addr).unwrap();
            probe
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            probe.write_all(request).unwrap();
            let mut response = String::new();
            let _ = probe.read_to_string(&mut response);
            if response.starts_with("HTTP/1.1 403") {
                recovered = true;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(
            recovered,
            "connection slot was not released after the held client disconnected"
        );
        proxy.stop();
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn response_body_relays_time_out_when_upstream_stalls() {
        body_test_runtime().block_on(async {
            let head =
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n";
            let (mut upstream_writer, mut upstream_reader) = tokio::io::duplex(1024);
            upstream_writer.write_all(b"5\r\nhe").await.unwrap();
            let (mut client_writer, _client_reader) = tokio::io::duplex(4096);
            let (written, message) = write_chunked_response_body(
                &mut client_writer,
                &mut upstream_reader,
                head,
                b"",
                test_budget(Duration::from_millis(200), Duration::from_secs(60)),
            )
            .await
            .unwrap_err();
            assert!(message.contains("读取上游 chunked 响应体超时"), "{message}");
            assert!(written >= head.len() as u64);
            drop(upstream_writer);

            let (mut upstream_writer, mut upstream_reader) = tokio::io::duplex(1024);
            upstream_writer.write_all(b"partial").await.unwrap();
            let (mut client_writer, mut client_reader) = tokio::io::duplex(4096);
            let error = copy_response_body_with_timeout(
                &mut upstream_reader,
                &mut client_writer,
                test_budget(Duration::from_millis(200), Duration::from_secs(60)),
            )
            .await
            .unwrap_err();
            assert!(error.contains("读取上游响应体超时"), "{error}");
            drop(client_writer);
            let mut delivered = Vec::new();
            client_reader.read_to_end(&mut delivered).await.unwrap();
            assert_eq!(delivered, b"partial".as_slice());
            drop(upstream_writer);

            let (mut drip_writer, mut drip_reader) = tokio::io::duplex(1024);
            let drip = tokio::spawn(async move {
                loop {
                    if drip_writer.write_all(b"x").await.is_err() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            });
            let (mut drip_client, _drip_peer) = tokio::io::duplex(1024);
            let started = Instant::now();
            let error = copy_response_body_with_timeout(
                &mut drip_reader,
                &mut drip_client,
                test_budget(Duration::from_millis(200), Duration::from_millis(120)),
            )
            .await
            .unwrap_err();
            assert!(error.contains("响应体传输超过总时限"), "{error}");
            assert!(started.elapsed() < Duration::from_secs(2));
            drip.abort();

            let (mut blocked_client, _unread_peer) = tokio::io::duplex(8);
            let payload = [b'a'; 1024];
            let error = response_write_with_timeout(
                &mut blocked_client,
                &payload,
                Duration::from_millis(60),
                "向客户端写入响应头",
            )
            .await
            .unwrap_err();
            assert!(error.contains("向客户端写入响应头超时"), "{error}");

            let (mut blocked_client, _unread_peer) = tokio::io::duplex(8);
            let error = write_simple_response_with_timeout(
                &mut blocked_client,
                503,
                "Service Unavailable",
                &text_headers(),
                &payload,
                Duration::from_millis(60),
            )
            .await
            .unwrap_err();
            assert!(
                format!("{error:#}").contains("向客户端写入本地响应超时"),
                "{error:#}"
            );
        });
    }

    #[test]
    fn request_rate_limit_token_bucket_caps_burst_and_refills() {
        let limiter = RequestRateLimit::new(2);
        let start = Instant::now();
        assert!(limiter.try_acquire(start));
        assert!(limiter.try_acquire(start));
        assert!(!limiter.try_acquire(start));
        assert!(!limiter.try_acquire(start + Duration::from_millis(499)));
        assert!(limiter.try_acquire(start + Duration::from_millis(600)));
        assert!(!limiter.try_acquire(start + Duration::from_millis(600)));
        assert!(limiter.try_acquire(start + Duration::from_secs(10)));
        assert!(limiter.try_acquire(start + Duration::from_secs(10)));
        assert!(!limiter.try_acquire(start + Duration::from_secs(10)));
        let disabled = RequestRateLimit::new(0);
        for _ in 0..10 {
            assert!(disabled.try_acquire(start));
        }
    }

    #[test]
    fn buffered_request_body_limit_rejects_excess_until_request_completes() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let mut bodies = Vec::new();
            for _ in 0..2 {
                let (mut socket, _) = origin.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(8)))
                    .unwrap();
                let (_head, mut body) = read_test_origin_head_and_extra(&mut socket);
                let mut buffer = [0u8; 1024];
                while body.len() < 10 {
                    let read = socket.read(&mut buffer).unwrap();
                    assert!(read > 0, "origin closed before buffered body arrived");
                    body.extend_from_slice(&buffer[..read]);
                }
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .unwrap();
                socket.flush().unwrap();
                bodies.push(String::from_utf8(body[..10].to_vec()).unwrap());
            }
            bodies
        });

        let mut config = test_config(vec![rule(
            "buffered-concurrency",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        config.server.max_concurrent_buffered_request_bodies = 1;
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();

        let mut first = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        first
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        first
            .write_all(
                b"POST http://origin.test/first HTTP/1.1\r\nHost: origin.test\r\nContent-Length: 10\r\nConnection: close\r\n\r\nhello",
            )
            .unwrap();
        first.flush().unwrap();
        thread::sleep(Duration::from_millis(300));

        let mut excess = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        excess
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        excess
            .write_all(
                b"POST http://origin.test/excess HTTP/1.1\r\nHost: origin.test\r\nContent-Length: 10\r\nConnection: close\r\n\r\nworld",
            )
            .unwrap();
        let mut excess_response = Vec::new();
        excess.read_to_end(&mut excess_response).unwrap();
        let excess_response = String::from_utf8_lossy(&excess_response);
        assert!(
            excess_response.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
            "{excess_response}"
        );
        assert!(
            excess_response.contains("并发非流式请求体缓冲数已达上限（1）"),
            "{excess_response}"
        );

        first.write_all(b"world").unwrap();
        first.flush().unwrap();
        let _ = first.shutdown(std::net::Shutdown::Write);
        let mut first_response = Vec::new();
        first.read_to_end(&mut first_response).unwrap();
        assert!(
            String::from_utf8_lossy(&first_response).starts_with("HTTP/1.1 200 OK\r\n"),
            "{first_response:?}"
        );

        let mut third = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        third
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        third
            .write_all(
                b"POST http://origin.test/third HTTP/1.1\r\nHost: origin.test\r\nContent-Length: 10\r\nConnection: close\r\n\r\nagain12345",
            )
            .unwrap();
        let mut third_response = Vec::new();
        third.read_to_end(&mut third_response).unwrap();
        assert!(
            String::from_utf8_lossy(&third_response).starts_with("HTTP/1.1 200 OK\r\n"),
            "{third_response:?}"
        );

        assert_eq!(
            origin_thread.join().unwrap(),
            vec!["helloworld".to_string(), "again12345".to_string()]
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 3 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 3);
        assert_eq!(snapshot.forwarded, 2);
        assert_eq!(snapshot.failed, 1);
        proxy.stop();
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn target_quota_key_normalizes_and_separates_protocol_host_port_and_sni() {
        let tls = TargetQuotaKey::for_http("https", "Example.TEST.", 443, None);
        assert_eq!(
            tls,
            TargetQuotaKey::for_http("HTTPS", " example.test ", 443, None)
        );
        assert_eq!(tls.protocol, "https");
        assert_eq!(tls.host, "example.test");
        assert_eq!(tls.sni.as_deref(), Some("example.test"));
        assert_ne!(
            tls,
            TargetQuotaKey::for_http("https", "example.test", 444, None)
        );
        assert_ne!(
            tls,
            TargetQuotaKey::for_http("http", "example.test", 443, None)
        );
        assert_ne!(
            tls,
            TargetQuotaKey::for_http("https", "example.test", 443, Some("Other.TEST."))
        );
        assert_eq!(
            TargetQuotaKey::for_http("https", "example.test", 443, Some("Other.TEST."))
                .sni
                .as_deref(),
            Some("other.test")
        );

        let plain = TargetQuotaKey::for_http("http", "Example.TEST.", 80, Some("ignored.test"));
        assert_eq!(plain.sni, None);
        assert_eq!(
            plain,
            TargetQuotaKey::for_http("http", "example.test", 80, None)
        );
        assert_eq!(
            TargetQuotaKey::for_http("ws", "Example.TEST.", 80, Some("ignored.test")).sni,
            None
        );
        assert_eq!(
            TargetQuotaKey::for_http("wss", "Example.TEST.", 443, None)
                .sni
                .as_deref(),
            Some("example.test")
        );

        let connect = TargetQuotaKey::connect("Example.TEST.", 443);
        assert_eq!(
            connect,
            TargetQuotaKey {
                protocol: "connect".into(),
                host: "example.test".into(),
                port: 443,
                sni: None,
            }
        );
        assert_ne!(connect, tls);
    }

    #[test]
    fn target_concurrency_limit_rejects_excess_then_releases_after_drop() {
        let limiter = TargetConcurrencyLimit::new(2);
        let key = || TargetQuotaKey::for_http("https", "origin.test", 443, None);
        let other = TargetQuotaKey::for_http("http", "origin.test", 80, None);

        let first = limiter.try_acquire(key()).unwrap();
        let second = limiter.try_acquire(key()).unwrap();
        assert!(limiter.try_acquire(key()).is_none());
        assert_eq!(limiter.active.lock().unwrap().get(&key()).copied(), Some(2));

        let other_permit = limiter.try_acquire(other.clone()).unwrap();
        assert_eq!(limiter.active.lock().unwrap().get(&other).copied(), Some(1));

        drop(first);
        let replacement = limiter.try_acquire(key()).unwrap();
        assert!(limiter.try_acquire(key()).is_none());
        assert_eq!(limiter.active.lock().unwrap().get(&key()).copied(), Some(2));

        drop(second);
        drop(replacement);
        drop(other_permit);
        assert!(limiter.active.lock().unwrap().is_empty());
    }

    #[test]
    fn per_target_quota_rejects_excess_http_without_upstream_io_and_recovers() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let other = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let other_port = other.local_addr().unwrap().port();
        let (received_tx, received_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();

        let origin_thread = thread::spawn(move || {
            let mut requests = Vec::new();
            for (index, body) in ["first", "third"].into_iter().enumerate() {
                let (mut socket, _) = origin.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(8)))
                    .unwrap();
                let request = read_test_origin_head(&mut socket);
                if index == 0 {
                    received_tx.send(()).unwrap();
                    release_rx
                        .recv_timeout(Duration::from_secs(8))
                        .expect("first origin response was not released");
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).unwrap();
                socket.flush().unwrap();
                requests.push(request.lines().next().unwrap_or_default().to_string());
            }
            requests
        });

        let other_thread = thread::spawn(move || {
            let (mut socket, _) = other.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let request = read_test_origin_head(&mut socket);
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nother",
                )
                .unwrap();
            socket.flush().unwrap();
            request.lines().next().unwrap_or_default().to_string()
        });

        let mut config = test_config(vec![
            rule(
                "quota-origin",
                "origin.test",
                ".*",
                Action::RewriteHost {
                    host: "127.0.0.1".into(),
                    port: Some(origin_port),
                    sni: None,
                    insecure: false,
                    request_headers: BTreeMap::new(),
                    response_headers: BTreeMap::new(),
                },
            ),
            rule(
                "quota-other",
                "other.test",
                ".*",
                Action::RewriteHost {
                    host: "127.0.0.1".into(),
                    port: Some(other_port),
                    sni: None,
                    insecure: false,
                    request_headers: BTreeMap::new(),
                    response_headers: BTreeMap::new(),
                },
            ),
        ]);
        config.server.max_concurrent_per_target = 1;
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let proxy_addr = proxy.local_addr();

        let mut first = std::net::TcpStream::connect(proxy_addr).unwrap();
        first
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        first
            .write_all(
                b"GET http://origin.test/first HTTP/1.1\r\nHost: origin.test\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
        first.flush().unwrap();
        received_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first request did not reach the origin and hold the target permit");

        let other_response = raw_http(
            proxy_addr,
            "GET http://other.test/other HTTP/1.1\r\nHost: other.test\r\nConnection: close\r\n\r\n",
        );
        assert!(
            other_response.starts_with("HTTP/1.1 200 OK\r\n"),
            "{other_response}"
        );
        assert!(
            other_response.ends_with("\r\n\r\nother"),
            "{other_response}"
        );

        let excess_response = raw_http(
            proxy_addr,
            "GET http://origin.test/excess HTTP/1.1\r\nHost: origin.test\r\nConnection: close\r\n\r\n",
        );
        assert!(
            excess_response.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
            "{excess_response}"
        );
        let expected_limit =
            format!("目标 127.0.0.1:{origin_port} 的并发连接数已达上限（1），请稍后重试");
        assert!(
            excess_response.contains(&expected_limit),
            "{excess_response}"
        );
        let mut rejected_attempts = 1u64;

        release_tx.send(()).unwrap();
        let mut first_response = Vec::new();
        first.read_to_end(&mut first_response).unwrap();
        let first_response = String::from_utf8(first_response).unwrap();
        assert!(
            first_response.starts_with("HTTP/1.1 200 OK\r\n"),
            "{first_response}"
        );
        assert!(
            first_response.ends_with("\r\n\r\nfirst"),
            "{first_response}"
        );

        let recovery_deadline = Instant::now() + Duration::from_secs(5);
        let third_response = loop {
            let response = raw_http(
                proxy_addr,
                "GET http://origin.test/third HTTP/1.1\r\nHost: origin.test\r\nConnection: close\r\n\r\n",
            );
            if response.starts_with("HTTP/1.1 200 OK\r\n") {
                break response;
            }
            assert!(
                response.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
                "{response}"
            );
            rejected_attempts += 1;
            assert!(
                Instant::now() < recovery_deadline,
                "third request did not recover after the first exchange released: {response}"
            );
            thread::sleep(Duration::from_millis(20));
        };
        assert!(
            third_response.ends_with("\r\n\r\nthird"),
            "{third_response}"
        );

        assert_eq!(
            origin_thread.join().unwrap(),
            vec![
                "GET /first HTTP/1.1".to_string(),
                "GET /third HTTP/1.1".to_string(),
            ]
        );
        assert_eq!(
            other_thread.join().unwrap(),
            "GET /other HTTP/1.1".to_string()
        );

        let expected_total = 3 + rejected_attempts;
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < expected_total && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, expected_total);
        assert_eq!(snapshot.forwarded, 3);
        assert_eq!(snapshot.failed, rejected_attempts);
        proxy.stop();
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn connect_per_target_quota_rejects_excess_until_tunnel_closes() {
        let upstream = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let (first_ready_tx, first_ready_rx) = std::sync::mpsc::channel();
        let upstream_thread = thread::spawn(move || {
            let (mut first, _) = upstream.accept().unwrap();
            first
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            first
                .set_write_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            first_ready_tx.send(()).unwrap();
            let mut ping = [0u8; 4];
            first.read_exact(&mut ping).unwrap();
            assert_eq!(&ping, b"ping");
            first.write_all(b"pong").unwrap();
            first.flush().unwrap();
            let mut eof = [0u8; 1];
            assert_eq!(first.read(&mut eof).unwrap(), 0);
            drop(first);

            let (mut second, _) = upstream.accept().unwrap();
            second
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            second
                .set_write_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let mut next = [0u8; 4];
            second.read_exact(&mut next).unwrap();
            assert_eq!(&next, b"next");
            second.write_all(b"done").unwrap();
            second.flush().unwrap();
            assert_eq!(second.read(&mut eof).unwrap(), 0);
        });

        let mut config = test_config(vec![]);
        config.server.max_concurrent_per_target = 1;
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let proxy_addr = proxy.local_addr();
        let connect_request = format!(
            "CONNECT 127.0.0.1:{upstream_port} HTTP/1.1\r\nHost: 127.0.0.1:{upstream_port}\r\n\r\n"
        );

        let mut first = std::net::TcpStream::connect(proxy_addr).unwrap();
        first
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        first
            .set_write_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        first.write_all(connect_request.as_bytes()).unwrap();
        first.flush().unwrap();
        let first_head = read_test_response_head(&mut first);
        assert!(
            first_head.starts_with("HTTP/1.1 200 Connection Established\r\n"),
            "{first_head}"
        );
        first_ready_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first CONNECT did not reach the upstream listener");
        first.write_all(b"ping").unwrap();
        first.flush().unwrap();
        let mut pong = [0u8; 4];
        first.read_exact(&mut pong).unwrap();
        assert_eq!(&pong, b"pong");

        let mut excess = std::net::TcpStream::connect(proxy_addr).unwrap();
        excess
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        excess.write_all(connect_request.as_bytes()).unwrap();
        excess.flush().unwrap();
        let mut excess_response = Vec::new();
        excess.read_to_end(&mut excess_response).unwrap();
        let excess_response = String::from_utf8(excess_response).unwrap();
        assert!(
            excess_response.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
            "{excess_response}"
        );
        let expected_limit =
            format!("目标 127.0.0.1:{upstream_port} 的并发连接数已达上限（1），请稍后重试");
        assert!(
            excess_response.contains(&expected_limit),
            "{excess_response}"
        );
        let mut rejected_attempts = 1u64;

        let _ = first.shutdown(std::net::Shutdown::Both);
        drop(first);

        let recovery_deadline = Instant::now() + Duration::from_secs(5);
        let mut third = loop {
            let mut candidate = std::net::TcpStream::connect(proxy_addr).unwrap();
            candidate
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            candidate
                .set_write_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            candidate.write_all(connect_request.as_bytes()).unwrap();
            candidate.flush().unwrap();
            let head = read_test_response_head(&mut candidate);
            if head.starts_with("HTTP/1.1 200 Connection Established\r\n") {
                break candidate;
            }
            assert!(
                head.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
                "{head}"
            );
            let mut rest = Vec::new();
            candidate.read_to_end(&mut rest).unwrap();
            rejected_attempts += 1;
            assert!(
                Instant::now() < recovery_deadline,
                "third CONNECT did not recover after the first tunnel closed: {head}"
            );
            thread::sleep(Duration::from_millis(20));
        };
        third.write_all(b"next").unwrap();
        third.flush().unwrap();
        let mut done = [0u8; 4];
        third.read_exact(&mut done).unwrap();
        assert_eq!(&done, b"done");
        let _ = third.shutdown(std::net::Shutdown::Both);
        drop(third);
        upstream_thread.join().unwrap();

        let expected_total = 2 + rejected_attempts;
        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < expected_total && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, expected_total);
        assert_eq!(snapshot.forwarded, 2);
        assert_eq!(snapshot.failed, rejected_attempts);
        proxy.stop();
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn opaque_connect_idle_timeout_resets_on_raw_traffic_and_closes_silent_tunnel() {
        let upstream = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let upstream_thread = thread::spawn(move || {
            let (mut socket, _) = upstream.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            echo_test_tunnel_until_eof(&mut socket)
        });

        let mut config = test_config(vec![]);
        config.server.opaque_connect_idle_timeout_secs = 1;
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let request = format!(
            "CONNECT 127.0.0.1:{upstream_port} HTTP/1.1\r\nHost: 127.0.0.1:{upstream_port}\r\n\r\n"
        );
        client.write_all(request.as_bytes()).unwrap();
        client.flush().unwrap();
        let response_head = read_test_response_head(&mut client);
        assert!(
            response_head.starts_with("HTTP/1.1 200 Connection Established\r\n"),
            "{response_head}"
        );

        let active_started = Instant::now();
        for value in [0x00u8, 0x11, 0x22, 0x33, 0x44] {
            thread::sleep(Duration::from_millis(250));
            client.write_all(&[value]).unwrap();
            client.flush().unwrap();
            let mut echoed = [0u8; 1];
            client.read_exact(&mut echoed).unwrap();
            assert_eq!(echoed, [value]);
        }
        assert!(
            active_started.elapsed() > Duration::from_secs(1),
            "active CONNECT phase must outlast the one-second idle limit"
        );

        let last_activity = Instant::now();
        let mut eof = [0u8; 1];
        let read = client.read(&mut eof).unwrap();
        assert_eq!(read, 0, "idle timeout must close without extra bytes");
        let idle_elapsed = last_activity.elapsed();
        assert!(
            idle_elapsed >= Duration::from_millis(600),
            "CONNECT tunnel closed before the idle deadline: {idle_elapsed:?}"
        );
        assert!(idle_elapsed < Duration::from_secs(4));
        assert_eq!(upstream_thread.join().unwrap(), 5);

        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.forwarded, 0);
        assert_eq!(snapshot.failed, 1);
        assert_eq!(snapshot.recent[0].status, Some(200));
        assert!(
            snapshot.recent[0]
                .error
                .as_deref()
                .is_some_and(|message| message.contains("CONNECT 空闲超时")),
            "{:?}",
            snapshot.recent[0].error
        );
        proxy.stop();
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn opaque_connect_total_lifetime_closes_active_tunnel_without_evicting_route() {
        let upstream = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let upstream_thread = thread::spawn(move || {
            let (mut socket, _) = upstream.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            echo_test_tunnel_until_eof(&mut socket)
        });

        let mut config = test_config(vec![]);
        config.server.tunnel_total_timeout_secs = 1;
        config.dns_routing.enabled = true;
        let router = Arc::new(DnsRouter::new());
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy =
            RunningProxy::start_with_router(&config, &home, stats.clone(), router.clone()).unwrap();
        install_test_route(&router, "github.com", "127.0.0.1".parse().unwrap());

        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let request = format!(
            "CONNECT github.com:{upstream_port} HTTP/1.1\r\nHost: github.com:{upstream_port}\r\n\r\n"
        );
        client.write_all(request.as_bytes()).unwrap();
        client.flush().unwrap();
        let response_head = read_test_response_head(&mut client);
        assert!(
            response_head.starts_with("HTTP/1.1 200 Connection Established\r\n"),
            "{response_head}"
        );

        let tunnel_started = Instant::now();
        let mut exchanges = 0usize;
        let mut closed = false;
        for value in 1u8..=12 {
            thread::sleep(Duration::from_millis(150));
            if client.write_all(&[value]).is_err() || client.flush().is_err() {
                closed = true;
                break;
            }
            let mut echoed = [0u8; 1];
            match client.read_exact(&mut echoed) {
                Ok(()) => {
                    assert_eq!(echoed, [value]);
                    exchanges += 1;
                }
                Err(_) => {
                    closed = true;
                    break;
                }
            }
        }
        assert!(
            closed,
            "total lifetime must close an active opaque CONNECT tunnel"
        );
        let elapsed = tunnel_started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(800),
            "CONNECT tunnel closed before its total lifetime: {elapsed:?}"
        );
        assert!(elapsed < Duration::from_secs(4));
        assert!(
            exchanges >= 2,
            "CONNECT traffic must be active before total expiry: {exchanges}"
        );
        let echoed_bytes = upstream_thread.join().unwrap();
        assert!(
            echoed_bytes >= exchanges,
            "upstream saw {echoed_bytes} echoed bytes, expected at least {exchanges}"
        );
        assert!(
            router.route_for("github.com").is_some(),
            "local tunnel lifetime expiry must not evict a working DNS route"
        );

        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.forwarded, 0);
        assert_eq!(snapshot.failed, 1);
        assert_eq!(snapshot.recent[0].status, Some(200));
        assert!(
            snapshot.recent[0]
                .error
                .as_deref()
                .is_some_and(|message| message.contains("CONNECT 隧道总寿命超时")),
            "{:?}",
            snapshot.recent[0].error
        );
        proxy.stop();
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn websocket_total_lifetime_closes_active_tunnel_and_records_failed_101() {
        let origin = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let origin_port = origin.local_addr().unwrap().port();
        let origin_thread = thread::spawn(move || {
            let (mut socket, _) = origin.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let _request = read_test_origin_head(&mut socket);
            socket
                .write_all(
                    b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: test-accept\r\n\r\n",
                )
                .unwrap();
            socket.flush().unwrap();
            echo_test_tunnel_until_eof(&mut socket)
        });

        let mut config = test_config(vec![rule(
            "websocket-total-origin",
            "origin.test",
            ".*",
            Action::RewriteHost {
                host: "127.0.0.1".into(),
                port: Some(origin_port),
                sni: None,
                insecure: false,
                request_headers: BTreeMap::new(),
                response_headers: BTreeMap::new(),
            },
        )]);
        config.server.tunnel_total_timeout_secs = 1;
        let home = temp_home();
        let stats = Arc::new(Stats::new(None));
        let proxy = RunningProxy::start(&config, &home, stats.clone()).unwrap();
        let mut client = std::net::TcpStream::connect(proxy.local_addr()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client
            .write_all(
                b"GET http://origin.test/socket HTTP/1.1\r\nHost: origin.test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            )
            .unwrap();
        client.flush().unwrap();
        let response_head = read_test_response_head(&mut client);
        assert!(
            response_head.starts_with("HTTP/1.1 101 Switching Protocols\r\n"),
            "{response_head}"
        );

        let tunnel_started = Instant::now();
        let mut exchanges = 0usize;
        let mut closed = false;
        for value in 1u8..=12 {
            thread::sleep(Duration::from_millis(150));
            if client.write_all(&[value]).is_err() || client.flush().is_err() {
                closed = true;
                break;
            }
            let mut echoed = [0u8; 1];
            match client.read_exact(&mut echoed) {
                Ok(()) => {
                    assert_eq!(echoed, [value]);
                    exchanges += 1;
                }
                Err(_) => {
                    closed = true;
                    break;
                }
            }
        }
        assert!(
            closed,
            "total lifetime must close an active WebSocket tunnel"
        );
        let elapsed = tunnel_started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(800),
            "WebSocket tunnel closed before its total lifetime: {elapsed:?}"
        );
        assert!(elapsed < Duration::from_secs(4));
        assert!(
            exchanges >= 2,
            "WebSocket traffic must be active before total expiry: {exchanges}"
        );
        let echoed_bytes = origin_thread.join().unwrap();
        assert!(
            echoed_bytes >= exchanges,
            "origin saw {echoed_bytes} echoed bytes, expected at least {exchanges}"
        );

        let deadline = Instant::now() + Duration::from_secs(3);
        while stats.snapshot().total < 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.total, 1);
        assert_eq!(snapshot.forwarded, 0);
        assert_eq!(snapshot.failed, 1);
        assert_eq!(snapshot.recent[0].status, Some(101));
        assert!(
            snapshot.recent[0]
                .error
                .as_deref()
                .is_some_and(|message| message.contains("WebSocket 隧道总寿命超时")),
            "{:?}",
            snapshot.recent[0].error
        );
        proxy.stop();
        let _ = fs::remove_dir_all(home);
    }
}
