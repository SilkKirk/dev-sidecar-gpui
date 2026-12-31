//! Non-Windows system proxy command backends.
//!
//! These backends never use a shell: every command is an argument array through
//! `CommandRunner`. Unit tests use an in-memory fake runner only. The real
//! runner is compiled only for macOS/Linux and is not exercised by CI.

use anyhow::{Context, Result, bail};
use std::{
    cell::Cell,
    io::Read,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[cfg(any(test, target_os = "linux"))]
use super::GnomeOriginalProxy;
#[cfg(any(test, target_os = "macos"))]
use super::{
    MacOsOriginalProxy, MacOsProxyEndpoint, MacOsServiceProxy, format_macos_endpoint,
    validate_macos_original,
};
use super::{
    ObservedSystemProxy, SystemProxyProtocols, SystemProxyStatus, proxy_host_port, validate_bypass,
};

#[derive(Debug, Clone)]
pub(super) struct CommandOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

pub(super) trait CommandRunner {
    fn run(&self, program: &str, args: &[&str], timeout: Duration) -> Result<CommandOutput>;
}

const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
const OPERATION_TIMEOUT: Duration = Duration::from_secs(60);
const COMMAND_POLL_INTERVAL: Duration = Duration::from_millis(20);
const COMMAND_OUTPUT_LIMIT: u64 = 64 * 1024;

/// Wall-clock budget shared by every command of one system-proxy operation.
#[derive(Debug, Clone, Copy)]
struct OperationBudget {
    deadline: Instant,
}

impl OperationBudget {
    fn starting_now() -> Self {
        Self {
            deadline: Instant::now() + OPERATION_TIMEOUT,
        }
    }

    #[cfg(test)]
    fn from_remaining(remaining: Duration) -> Self {
        Self {
            deadline: Instant::now() + remaining,
        }
    }

    fn remaining(&self) -> Result<Duration> {
        super::ensure_operation_not_cancelled()?;
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .unwrap_or(Duration::ZERO);
        if remaining.is_zero() {
            bail!("系统代理操作超过总时限，已停止执行后续命令");
        }
        Ok(remaining)
    }

    fn command_timeout(&self, per_command: Duration) -> Result<Duration> {
        Ok(per_command.min(self.remaining()?))
    }
}

thread_local! {
    static OPERATION_DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Restores the previous operation deadline when a scoped operation ends.
pub(super) struct OperationBudgetGuard {
    previous: Option<Instant>,
}

impl Drop for OperationBudgetGuard {
    fn drop(&mut self) {
        OPERATION_DEADLINE.with(|slot| slot.set(self.previous));
    }
}

/// Begin (or join) the shared budget for one user-visible operation. Nested
/// entry points reuse the outer deadline instead of restarting it.
pub(super) fn begin_operation_budget() -> OperationBudgetGuard {
    OPERATION_DEADLINE.with(|slot| {
        let previous = slot.get();
        if previous.is_none() {
            slot.set(Some(Instant::now() + OPERATION_TIMEOUT));
        }
        OperationBudgetGuard { previous }
    })
}

fn current_operation_budget() -> OperationBudget {
    OPERATION_DEADLINE.with(|slot| match slot.get() {
        Some(deadline) => OperationBudget { deadline },
        None => OperationBudget::starting_now(),
    })
}

/// Run one argument-array command without inheriting stdio. Both pipes are
/// drained on dedicated threads so a child cannot deadlock on a full pipe;
/// only bounded prefixes are retained for error reporting.
#[cfg(any(test, target_os = "macos", target_os = "linux"))]
fn run_command_with_timeout(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<CommandOutput> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("无法启动 {program}"))?;
    let stdout = child.stdout.take().context("命令标准输出管道未创建")?;
    let stderr = child.stderr.take().context("命令标准错误管道未创建")?;
    let stdout_reader = thread::spawn(move || read_bounded(stdout));
    let stderr_reader = thread::spawn(move || read_bounded(stderr));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                // A descendant can inherit the pipes and keep them open after
                // the direct child is gone. Do not let timeout reporting wait
                // for those detached readers; they finish once handles close.
                bail!(
                    "命令 {program} 在 {} ms 内未完成，已终止",
                    timeout.as_millis()
                );
            }
            Ok(None) => thread::sleep(COMMAND_POLL_INTERVAL.min(timeout / 4)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error).with_context(|| format!("无法等待命令 {program} 完成"));
            }
        }
    };
    let stdout = stdout_reader
        .join()
        .map_err(|_| anyhow::anyhow!("读取 {program} 标准输出的线程异常退出"))??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| anyhow::anyhow!("读取 {program} 标准错误的线程异常退出"))??;
    Ok(CommandOutput {
        success: status.success(),
        stdout,
        stderr,
    })
}

#[cfg(any(test, target_os = "macos", target_os = "linux"))]
fn read_bounded(mut reader: impl Read) -> Result<String> {
    let mut retained = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let read = reader.read(&mut chunk).context("读取命令输出失败")?;
        if read == 0 {
            break;
        }
        let remaining = COMMAND_OUTPUT_LIMIT.saturating_sub(retained.len() as u64) as usize;
        retained.extend_from_slice(&chunk[..read.min(remaining)]);
    }
    Ok(String::from_utf8_lossy(&retained).into_owned())
}

fn run_ok<R: CommandRunner>(
    runner: &R,
    budget: &OperationBudget,
    program: &str,
    args: &[&str],
) -> Result<CommandOutput> {
    let timeout = budget.command_timeout(COMMAND_TIMEOUT)?;
    let output = runner
        .run(program, args, timeout)
        .with_context(|| format!("无法启动 {program}"))?;
    if !output.success {
        let detail = output.stderr.trim();
        let detail: String = if detail.is_empty() {
            "未知错误".to_string()
        } else {
            detail.chars().take(400).collect()
        };
        bail!("命令 {program} 执行失败：{detail}");
    }
    Ok(output)
}

fn display_server(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[cfg(any(test, target_os = "linux"))]
mod gnome {
    use anyhow::{Context, Result, bail};

    use super::{
        CommandOutput, CommandRunner, GnomeOriginalProxy, ObservedSystemProxy, OperationBudget,
        SystemProxyProtocols, SystemProxyStatus, current_operation_budget, display_server,
        proxy_host_port, run_ok, validate_bypass,
    };

    const PROXY_SCHEMA: &str = "org.gnome.system.proxy";
    const HTTP_SCHEMA: &str = "org.gnome.system.proxy.http";
    const HTTPS_SCHEMA: &str = "org.gnome.system.proxy.https";

    pub(super) struct GnomeProxy<R> {
        pub(super) runner: R,
        budget: OperationBudget,
    }

    impl<R: CommandRunner> GnomeProxy<R> {
        pub(super) fn new(runner: R) -> Self {
            Self {
                runner,
                budget: current_operation_budget(),
            }
        }

        #[cfg(test)]
        pub(super) fn with_remaining_budget(runner: R, remaining: std::time::Duration) -> Self {
            Self {
                runner,
                budget: OperationBudget::from_remaining(remaining),
            }
        }

        fn gsettings(&self, args: &[&str]) -> Result<CommandOutput> {
            run_ok(&self.runner, &self.budget, "gsettings", args)
        }

        fn get(&self, schema: &str, key: &str) -> Result<String> {
            let output = self.gsettings(&["get", schema, key])?;
            Ok(output.stdout.trim().to_string())
        }

        fn set(&self, schema: &str, key: &str, value: &str) -> Result<()> {
            self.gsettings(&["set", schema, key, value])?;
            Ok(())
        }

        pub(super) fn read_status(&self) -> Result<SystemProxyStatus> {
            let mode = parse_gvariant_string(&self.get(PROXY_SCHEMA, "mode")?)?;
            let http_host = parse_gvariant_string(&self.get(HTTP_SCHEMA, "host")?)
                .context("无法解析 GNOME 系统代理 HTTP 主机")?;
            let http_port = parse_gvariant_u16(&self.get(HTTP_SCHEMA, "port")?)
                .context("无法解析 GNOME 系统代理 HTTP 端口")?;
            let https_host = parse_gvariant_string(&self.get(HTTPS_SCHEMA, "host")?)
                .context("无法解析 GNOME 系统代理 HTTPS 主机")?;
            let https_port = parse_gvariant_u16(&self.get(HTTPS_SCHEMA, "port")?)
                .context("无法解析 GNOME 系统代理 HTTPS 端口")?;
            let ignore_hosts =
                parse_gvariant_string_array(&self.get(PROXY_SCHEMA, "ignore-hosts")?)?;
            let observed = GnomeOriginalProxy {
                mode,
                http_host,
                http_port,
                https_host,
                https_port,
                ignore_hosts,
            };
            validate_gnome_original(&observed)?;
            let manual = observed.mode == "manual";
            let server = if !manual {
                None
            } else if !observed.http_host.is_empty() {
                Some(display_server(&observed.http_host, observed.http_port))
            } else if !observed.https_host.is_empty() {
                Some(display_server(&observed.https_host, observed.https_port))
            } else {
                None
            };
            Ok(SystemProxyStatus {
                supported: true,
                enabled: manual,
                server,
                observed: Some(ObservedSystemProxy::Gnome(observed)),
            })
        }

        #[cfg(target_os = "linux")]
        pub(super) fn status(&self) -> Result<SystemProxyStatus> {
            self.read_status()
        }

        pub(super) fn enable(
            &self,
            address: &str,
            bypass: &[String],
            protocols: SystemProxyProtocols,
        ) -> Result<()> {
            let (host, port) = proxy_host_port(address)?;
            let bypass = validate_bypass(bypass)?;
            if !bypass.is_empty() {
                let array = gvariant_string_array(&bypass)?;
                self.set(PROXY_SCHEMA, "ignore-hosts", &array)?;
            }
            let host_value = gvariant_string(&host)?;
            let port_value = port.to_string();
            if protocols.includes_http() {
                self.set(HTTP_SCHEMA, "host", &host_value)?;
                self.set(HTTP_SCHEMA, "port", &port_value)?;
            } else {
                // GNOME keeps HTTP active in manual mode whenever its host is
                // non-empty. Clear the HTTP endpoint so HTTPS-only does not
                // silently keep routing HTTP through an old proxy.
                let empty = gvariant_string("")?;
                self.set(HTTP_SCHEMA, "host", &empty)?;
                self.set(HTTP_SCHEMA, "port", "0")?;
            }
            self.set(HTTPS_SCHEMA, "host", &host_value)?;
            self.set(HTTPS_SCHEMA, "port", &port_value)?;
            // Set manual mode last so an earlier command failure does not
            // activate a partially written proxy endpoint.
            self.set(PROXY_SCHEMA, "mode", "'manual'")?;
            Ok(())
        }

        pub(super) fn disable(&self) -> Result<()> {
            self.set(PROXY_SCHEMA, "mode", "'none'")
        }

        pub(super) fn capture_original(&self) -> Result<GnomeOriginalProxy> {
            let mode = parse_gvariant_string(&self.get(PROXY_SCHEMA, "mode")?)?;
            let http_host = parse_gvariant_string(&self.get(HTTP_SCHEMA, "host")?)?;
            let http_port = parse_gvariant_u16(&self.get(HTTP_SCHEMA, "port")?)?;
            let https_host = parse_gvariant_string(&self.get(HTTPS_SCHEMA, "host")?)?;
            let https_port = parse_gvariant_u16(&self.get(HTTPS_SCHEMA, "port")?)?;
            let ignore_hosts =
                parse_gvariant_string_array(&self.get(PROXY_SCHEMA, "ignore-hosts")?)?;
            let original = GnomeOriginalProxy {
                mode,
                http_host,
                http_port,
                https_host,
                https_port,
                ignore_hosts,
            };
            validate_gnome_original(&original)?;
            Ok(original)
        }

        pub(super) fn restore_original(&self, original: &GnomeOriginalProxy) -> Result<()> {
            validate_gnome_original(original)?;
            let ignore_hosts = gvariant_string_array(&original.ignore_hosts)?;
            self.set(PROXY_SCHEMA, "ignore-hosts", &ignore_hosts)?;
            let http_host = gvariant_string(&original.http_host)?;
            let https_host = gvariant_string(&original.https_host)?;
            self.set(HTTP_SCHEMA, "host", &http_host)?;
            self.set(HTTP_SCHEMA, "port", &original.http_port.to_string())?;
            self.set(HTTPS_SCHEMA, "host", &https_host)?;
            self.set(HTTPS_SCHEMA, "port", &original.https_port.to_string())?;
            let mode = gvariant_string(&original.mode)?;
            // Restore mode last so partially restored endpoints are not
            // activated while the old manual mode is already in effect.
            self.set(PROXY_SCHEMA, "mode", &mode)
        }
    }

    pub(super) fn validate_gnome_original(original: &GnomeOriginalProxy) -> Result<()> {
        if !matches!(original.mode.as_str(), "none" | "manual" | "auto") {
            bail!("GNOME 系统代理原 mode 无效");
        }
        if original.ignore_hosts.len() > 512 {
            bail!("GNOME 系统代理原绕过列表过长");
        }
        for value in [&original.http_host, &original.https_host]
            .into_iter()
            .chain(original.ignore_hosts.iter())
        {
            if value.len() > 4096 || value.chars().any(char::is_control) {
                bail!("GNOME 系统代理原配置字符串无效");
            }
        }
        Ok(())
    }

    fn gvariant_string(value: &str) -> Result<String> {
        if value.chars().any(char::is_control) {
            bail!("系统代理值包含控制字符");
        }
        let mut output = String::with_capacity(value.len() + 2);
        output.push('\'');
        for character in value.chars() {
            match character {
                '\\' => output.push_str("\\\\"),
                '\'' => output.push_str("\\'"),
                other => output.push(other),
            }
        }
        output.push('\'');
        Ok(output)
    }

    fn gvariant_string_array(values: &[String]) -> Result<String> {
        if values.is_empty() {
            return Ok("@as []".to_string());
        }
        let mut items = Vec::with_capacity(values.len());
        for value in values {
            items.push(gvariant_string(value)?);
        }
        Ok(format!("[{}]", items.join(", ")))
    }

    fn parse_gvariant_string(raw: &str) -> Result<String> {
        let raw = raw.trim();
        let Some(inner) = raw
            .strip_prefix('\'')
            .and_then(|rest| rest.strip_suffix('\''))
        else {
            bail!("gsettings 字符串输出格式无效");
        };
        let mut output = String::with_capacity(inner.len());
        let mut characters = inner.chars();
        while let Some(character) = characters.next() {
            if character == '\\' {
                let escaped = characters.next().context("gsettings 字符串转义不完整")?;
                match escaped {
                    '\\' | '\'' => output.push(escaped),
                    _ => bail!("gsettings 字符串包含不支持的转义"),
                }
            } else {
                output.push(character);
            }
        }
        Ok(output)
    }

    fn parse_gvariant_u16(raw: &str) -> Result<u16> {
        let raw = raw.trim();
        let raw = raw.strip_prefix("uint32 ").unwrap_or(raw).trim();
        raw.parse::<u16>().context("gsettings 端口输出无效")
    }

    pub(super) fn parse_gvariant_string_array(raw: &str) -> Result<Vec<String>> {
        let raw = raw.trim();
        let raw = raw.strip_prefix("@as").unwrap_or(raw).trim();
        let inner = raw
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .context("gsettings 字符串数组输出格式无效")?
            .trim();
        if inner.is_empty() {
            return Ok(Vec::new());
        }
        let mut values = Vec::new();
        let mut characters = inner.chars().peekable();
        loop {
            while characters.peek().is_some_and(|ch| ch.is_whitespace()) {
                characters.next();
            }
            if characters.next() != Some('\'') {
                bail!("gsettings 字符串数组元素缺少引号");
            }
            let mut value = String::new();
            loop {
                let Some(character) = characters.next() else {
                    bail!("gsettings 字符串数组元素未闭合");
                };
                match character {
                    '\\' => {
                        let Some(escaped) = characters.next() else {
                            bail!("gsettings 字符串数组转义不完整");
                        };
                        if !matches!(escaped, '\\' | '\'') {
                            bail!("gsettings 字符串数组包含不支持的转义");
                        }
                        value.push(escaped);
                    }
                    '\'' => break,
                    other => value.push(other),
                }
            }
            values.push(value);
            if values.len() > 512 {
                bail!("gsettings 字符串数组元素过多");
            }
            while characters.peek().is_some_and(|ch| ch.is_whitespace()) {
                characters.next();
            }
            match characters.next() {
                None => break,
                Some(',') => continue,
                Some(_) => bail!("gsettings 字符串数组元素分隔符无效"),
            }
        }
        Ok(values)
    }
}

#[cfg(any(test, target_os = "macos"))]
mod macos {
    use anyhow::{Context, Result, bail};

    use super::{
        CommandOutput, CommandRunner, MacOsOriginalProxy, MacOsProxyEndpoint, MacOsServiceProxy,
        ObservedSystemProxy, OperationBudget, SystemProxyProtocols, SystemProxyStatus,
        current_operation_budget, format_macos_endpoint, proxy_host_port, run_ok, validate_bypass,
        validate_macos_original,
    };

    const NETWORKSETUP: &str = "networksetup";

    #[derive(Debug, Default, PartialEq, Eq)]
    struct ProxyOutput {
        enabled: bool,
        server: Option<String>,
        port: Option<u16>,
    }

    pub(super) struct MacOsProxy<R> {
        pub(super) runner: R,
        budget: OperationBudget,
    }

    impl<R: CommandRunner> MacOsProxy<R> {
        pub(super) fn new(runner: R) -> Self {
            Self {
                runner,
                budget: current_operation_budget(),
            }
        }

        #[cfg(test)]
        pub(super) fn with_remaining_budget(runner: R, remaining: std::time::Duration) -> Self {
            Self {
                runner,
                budget: OperationBudget::from_remaining(remaining),
            }
        }

        fn run(&self, args: &[&str]) -> Result<CommandOutput> {
            run_ok(&self.runner, &self.budget, NETWORKSETUP, args)
        }

        fn services(&self) -> Result<Vec<String>> {
            let output = self.run(&["-listallnetworkservices"])?;
            let mut lines = output.stdout.lines();
            let first = lines.next().context("networksetup 未返回网络服务列表")?;
            if !first.trim().is_empty() && !first.to_ascii_lowercase().contains("asterisk") {
                // Some wrappers omit the documented header; treat this line as data.
                let service = first.trim();
                if !service.is_empty() && !service.starts_with('*') {
                    let mut services = vec![service.to_string()];
                    services.extend(parse_service_lines(lines));
                    return non_empty_services(services);
                }
            }
            non_empty_services(parse_service_lines(lines))
        }

        fn read_snapshot(&self) -> Result<MacOsOriginalProxy> {
            let services = self.services()?;
            let mut snapshots = Vec::with_capacity(services.len());
            for service in services {
                let web = self.run(&["-getwebproxy", &service])?;
                let secure = self.run(&["-getsecurewebproxy", &service])?;
                let bypass = self.run(&["-getproxybypassdomains", &service])?;
                let web = parse_proxy_output(&web.stdout).with_context(|| {
                    format!("无法解析 macOS 网络服务 {service} 的 HTTP 代理状态")
                })?;
                let secure = parse_proxy_output(&secure.stdout).with_context(|| {
                    format!("无法解析 macOS 网络服务 {service} 的 HTTPS 代理状态")
                })?;
                let bypass_domains = parse_bypass_output(&bypass.stdout)
                    .with_context(|| format!("无法解析 macOS 网络服务 {service} 的代理绕过列表"))?;
                snapshots.push(MacOsServiceProxy {
                    service,
                    web: web.into_endpoint(),
                    secure: secure.into_endpoint(),
                    bypass_domains,
                });
            }
            let snapshot = MacOsOriginalProxy {
                services: snapshots,
            };
            validate_macos_original(&snapshot)?;
            Ok(snapshot)
        }

        pub(super) fn capture_original(&self) -> Result<MacOsOriginalProxy> {
            self.read_snapshot()
        }

        pub(super) fn read_status(&self) -> Result<SystemProxyStatus> {
            let snapshot = self.read_snapshot()?;
            let mut server = None;
            for service in &snapshot.services {
                for endpoint in [&service.web, &service.secure] {
                    if endpoint.enabled
                        && server.is_none()
                        && let (Some(host), Some(port)) =
                            (endpoint.server.as_deref(), endpoint.port)
                    {
                        server = Some(format_macos_endpoint(host, port));
                    }
                }
            }
            let enabled = server.is_some();
            Ok(SystemProxyStatus {
                supported: true,
                enabled,
                server,
                observed: Some(ObservedSystemProxy::Macos(snapshot)),
            })
        }

        #[cfg(target_os = "macos")]
        pub(super) fn status(&self) -> Result<SystemProxyStatus> {
            self.read_status()
        }

        pub(super) fn enable(
            &self,
            address: &str,
            bypass: &[String],
            protocols: SystemProxyProtocols,
        ) -> Result<()> {
            let (host, port) = proxy_host_port(address)?;
            let bypass = validate_bypass(bypass)?;
            let services = self.services()?;
            let port = port.to_string();
            // Write every service's inactive endpoint and bypass data first;
            // enabling any state before all endpoint writes succeed would
            // activate a partially updated proxy.
            for service in &services {
                if protocols.includes_http() {
                    self.run(&["-setwebproxy", service, &host, &port])?;
                }
                self.run(&["-setsecurewebproxy", service, &host, &port])?;
                if !bypass.is_empty() {
                    let mut args = vec!["-setproxybypassdomains", service.as_str()];
                    args.extend(bypass.iter().map(String::as_str));
                    self.run(&args)?;
                }
            }
            for service in &services {
                self.run(&[
                    "-setwebproxystate",
                    service,
                    if protocols.includes_http() {
                        "on"
                    } else {
                        "off"
                    },
                ])?;
                self.run(&["-setsecurewebproxystate", service, "on"])?;
            }
            Ok(())
        }

        pub(super) fn disable(&self) -> Result<()> {
            let services = self.services()?;
            let mut first_error = None;
            for service in &services {
                for state_command in ["-setwebproxystate", "-setsecurewebproxystate"] {
                    if let Err(error) = self.run(&[state_command, service, "off"])
                        && first_error.is_none()
                    {
                        first_error = Some(error);
                    }
                }
            }
            if let Some(error) = first_error {
                return Err(error).context("未能关闭全部 macOS 网络服务的系统代理");
            }
            Ok(())
        }

        pub(super) fn restore_original(&self, original: &MacOsOriginalProxy) -> Result<()> {
            validate_macos_original(original)?;
            let live_services = self.services()?;
            let services_unchanged = live_services.len() == original.services.len()
                && original
                    .services
                    .iter()
                    .all(|saved| live_services.iter().any(|live| live == &saved.service));
            if !services_unchanged {
                bail!(
                    "macOS 网络服务列表已变化，未恢复原配置且保留归属记录；请手动检查系统代理设置"
                );
            }
            for service in &original.services {
                if service.bypass_domains.is_empty() {
                    self.run(&["-setproxybypassdomains", &service.service, "Empty"])?;
                } else {
                    let mut args = vec!["-setproxybypassdomains", service.service.as_str()];
                    args.extend(service.bypass_domains.iter().map(String::as_str));
                    self.run(&args)?;
                }
            }
            // Restore saved endpoints before any state switch, matching enable:
            // a failure partway through leaves active states unchanged until
            // the endpoint data is complete.
            for service in &original.services {
                self.write_enabled_endpoint(&service.service, &service.web, false)?;
                self.write_enabled_endpoint(&service.service, &service.secure, true)?;
            }
            for service in &original.services {
                self.run(&[
                    "-setwebproxystate",
                    service.service.as_str(),
                    if service.web.enabled { "on" } else { "off" },
                ])?;
                self.run(&[
                    "-setsecurewebproxystate",
                    service.service.as_str(),
                    if service.secure.enabled { "on" } else { "off" },
                ])?;
            }
            Ok(())
        }

        fn write_enabled_endpoint(
            &self,
            service: &str,
            endpoint: &MacOsProxyEndpoint,
            secure: bool,
        ) -> Result<()> {
            if !endpoint.enabled {
                return Ok(());
            }
            let set_command = if secure {
                "-setsecurewebproxy"
            } else {
                "-setwebproxy"
            };
            let server = endpoint
                .server
                .as_deref()
                .context("macOS 系统代理原配置缺少已启用端点服务器")?;
            let port = endpoint
                .port
                .context("macOS 系统代理原配置缺少已启用端点端口")?
                .to_string();
            self.run(&[set_command, service, server, port.as_str()])?;
            Ok(())
        }
    }

    fn parse_service_lines<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<String> {
        lines
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('*'))
            .map(str::to_string)
            .collect()
    }

    fn non_empty_services(services: Vec<String>) -> Result<Vec<String>> {
        if services.is_empty() {
            bail!("networksetup 未返回启用的网络服务");
        }
        Ok(services)
    }

    fn parse_proxy_output(stdout: &str) -> Result<ProxyOutput> {
        let mut enabled = None;
        let mut authenticated = None;
        let mut server = None;
        let mut port = None;
        for line in stdout.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim();
            match key.as_str() {
                "enabled" => {
                    enabled = Some(if value.eq_ignore_ascii_case("yes") {
                        true
                    } else if value.eq_ignore_ascii_case("no") {
                        false
                    } else {
                        bail!("系统代理 Enabled 字段不是 Yes/No");
                    });
                }
                "server" if !value.is_empty() => server = Some(value.to_string()),
                "authenticated proxy enabled" => {
                    authenticated = Some(match value {
                        "0" => false,
                        "1" => true,
                        _ => bail!("系统代理 Authenticated Proxy Enabled 字段不是 0/1"),
                    });
                }
                "port" if !value.is_empty() => {
                    port = Some(
                        value
                            .parse::<u16>()
                            .context("系统代理 Port 字段不是有效端口")?,
                    );
                }
                _ => {}
            }
        }
        let enabled = enabled.context("系统代理输出缺少 Enabled 字段")?;
        if !enabled {
            return Ok(ProxyOutput {
                enabled: false,
                server: None,
                port: None,
            });
        }
        let server = server.context("系统代理已启用但输出缺少 Server 字段")?;
        let port = port.context("系统代理已启用但输出缺少 Port 字段")?;
        if port == 0 {
            bail!("系统代理已启用但 Port 字段为 0");
        }
        if authenticated == Some(true) {
            bail!("macOS 已启用需要认证的代理，无法安全捕获或恢复；未修改系统代理");
        }
        Ok(ProxyOutput {
            enabled: true,
            server: Some(server),
            port: Some(port),
        })
    }

    pub(super) fn parse_bypass_output(stdout: &str) -> Result<Vec<String>> {
        let mut domains = Vec::new();
        for line in stdout.lines() {
            let domain = line.trim();
            if domain.is_empty() {
                continue;
            }
            if domain
                .to_ascii_lowercase()
                .starts_with("there aren't any bypass domains set on ")
            {
                if domains.is_empty() {
                    return Ok(domains);
                }
                bail!("macOS 绕过列表输出同时包含提示和域名");
            }
            if domain.len() > 1024 || domain.chars().any(char::is_control) {
                bail!("macOS 绕过列表输出包含无效域名");
            }
            domains.push(domain.to_string());
            if domains.len() > 128 {
                bail!("macOS 绕过列表超过 128 项");
            }
        }
        Ok(domains)
    }

    impl ProxyOutput {
        fn into_endpoint(self) -> MacOsProxyEndpoint {
            MacOsProxyEndpoint {
                enabled: self.enabled,
                server: self.server,
                port: self.port,
            }
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
struct SystemCommandRunner;

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl CommandRunner for SystemCommandRunner {
    fn run(&self, program: &str, args: &[&str], timeout: Duration) -> Result<CommandOutput> {
        run_command_with_timeout(program, args, timeout)
    }
}

#[cfg(target_os = "macos")]
pub(super) fn native_status() -> Result<SystemProxyStatus> {
    macos::MacOsProxy::new(SystemCommandRunner).status()
}

#[cfg(target_os = "macos")]
    pub(super) fn native_enable(
        address: &str,
        bypass: &[String],
        protocols: SystemProxyProtocols,
    ) -> Result<()> {
        macos::MacOsProxy::new(SystemCommandRunner).enable(address, bypass, protocols)
}

#[cfg(target_os = "macos")]
pub(super) fn native_disable() -> Result<()> {
    macos::MacOsProxy::new(SystemCommandRunner).disable()
}

#[cfg(target_os = "macos")]
pub(super) fn native_capture_original() -> Result<MacOsOriginalProxy> {
    macos::MacOsProxy::new(SystemCommandRunner).capture_original()
}

#[cfg(target_os = "macos")]
pub(super) fn native_restore_original(original: &MacOsOriginalProxy) -> Result<()> {
    macos::MacOsProxy::new(SystemCommandRunner).restore_original(original)
}

#[cfg(target_os = "linux")]
pub(super) fn native_status() -> Result<SystemProxyStatus> {
    gnome::GnomeProxy::new(SystemCommandRunner).status()
}

#[cfg(target_os = "linux")]
    pub(super) fn native_enable(
        address: &str,
        bypass: &[String],
        protocols: SystemProxyProtocols,
    ) -> Result<()> {
        gnome::GnomeProxy::new(SystemCommandRunner).enable(address, bypass, protocols)
}

#[cfg(target_os = "linux")]
pub(super) fn native_disable() -> Result<()> {
    gnome::GnomeProxy::new(SystemCommandRunner).disable()
}

#[cfg(target_os = "linux")]
pub(super) fn native_capture_original() -> Result<super::GnomeOriginalProxy> {
    gnome::GnomeProxy::new(SystemCommandRunner).capture_original()
}

#[cfg(target_os = "linux")]
pub(super) fn native_restore_original(original: &super::GnomeOriginalProxy) -> Result<()> {
    gnome::GnomeProxy::new(SystemCommandRunner).restore_original(original)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    #[derive(Default)]
    struct FakeRunner {
        outputs: RefCell<VecDeque<Result<CommandOutput, String>>>,
        calls: RefCell<Vec<(String, Vec<String>)>>,
        timeouts: RefCell<Vec<Duration>>,
    }

    impl FakeRunner {
        fn with(outputs: Vec<CommandOutput>) -> Self {
            Self {
                outputs: RefCell::new(outputs.into_iter().map(Ok).collect()),
                calls: RefCell::new(Vec::new()),
                timeouts: RefCell::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<(String, Vec<String>)> {
            self.calls.borrow().clone()
        }

        fn timeouts(&self) -> Vec<Duration> {
            self.timeouts.borrow().clone()
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, program: &str, args: &[&str], timeout: Duration) -> Result<CommandOutput> {
            self.calls.borrow_mut().push((
                program.to_string(),
                args.iter().map(|arg| arg.to_string()).collect(),
            ));
            self.timeouts.borrow_mut().push(timeout);
            match self.outputs.borrow_mut().pop_front() {
                Some(Ok(output)) => Ok(output),
                Some(Err(error)) => bail!(error),
                None => bail!("fake runner output exhausted"),
            }
        }
    }

    fn ok(stdout: &str) -> CommandOutput {
        CommandOutput {
            success: true,
            stdout: stdout.to_string(),
            stderr: String::new(),
        }
    }

    fn fail(stderr: &str) -> CommandOutput {
        CommandOutput {
            success: false,
            stdout: String::new(),
            stderr: stderr.to_string(),
        }
    }

    fn call(program: &str, args: &[&str]) -> (String, Vec<String>) {
        (
            program.to_string(),
            args.iter().map(|arg| arg.to_string()).collect(),
        )
    }

    fn mac_proxy_output(enabled: bool, server: &str, port: u16) -> CommandOutput {
        ok(&format!(
            "Enabled: {}\nServer: {server}\nPort: {port}\nAuthenticated Proxy Enabled: 0\n",
            if enabled { "Yes" } else { "No" }
        ))
    }

    fn mac_service(
        service: &str,
        web: (bool, &str, u16),
        secure: (bool, &str, u16),
        bypass: &[&str],
    ) -> MacOsServiceProxy {
        let endpoint = |(enabled, server, port): (bool, &str, u16)| {
            if enabled {
                MacOsProxyEndpoint {
                    enabled: true,
                    server: Some(server.to_string()),
                    port: Some(port),
                }
            } else {
                MacOsProxyEndpoint::default()
            }
        };
        MacOsServiceProxy {
            service: service.to_string(),
            web: endpoint(web),
            secure: endpoint(secure),
            bypass_domains: bypass.iter().map(|domain| (*domain).to_string()).collect(),
        }
    }

    #[test]
    fn gnome_enable_uses_argument_arrays_and_sets_mode_last() {
        let runner = FakeRunner::with(vec![ok(""), ok(""), ok(""), ok(""), ok(""), ok("")]);
        let proxy = gnome::GnomeProxy::new(runner);
        proxy
            .enable(
                "127.0.0.1:31181",
                &["localhost".into(), "127.*".into(), "it's\\local".into()],
                SystemProxyProtocols::HttpAndHttps,
            )
            .unwrap();
        let calls = proxy.runner.calls();
        assert_eq!(
            calls[0],
            call(
                "gsettings",
                &[
                    "set",
                    "org.gnome.system.proxy",
                    "ignore-hosts",
                    "['localhost', '127.*', 'it\\'s\\\\local']",
                ]
            )
        );
        assert_eq!(
            calls[1],
            call(
                "gsettings",
                &["set", "org.gnome.system.proxy.http", "host", "'127.0.0.1'",]
            )
        );
        assert_eq!(
            calls[2],
            call(
                "gsettings",
                &["set", "org.gnome.system.proxy.http", "port", "31181"]
            )
        );
        assert_eq!(
            calls[4],
            call(
                "gsettings",
                &["set", "org.gnome.system.proxy.https", "port", "31181",]
            )
        );
        assert_eq!(
            calls[5],
            call(
                "gsettings",
                &["set", "org.gnome.system.proxy", "mode", "'manual'"]
            )
        );
        assert!(calls.iter().all(|(program, _)| program == "gsettings"));
    }

    #[test]
    fn gnome_https_only_clears_http_and_keeps_mode_last() {
        let runner = FakeRunner::with(vec![ok(""); 6]);
        let proxy = gnome::GnomeProxy::new(runner);
        proxy
            .enable(
                "127.0.0.1:31181",
                &["localhost".into()],
                SystemProxyProtocols::HttpsOnly,
            )
            .unwrap();
        let calls = proxy.runner.calls();
        assert_eq!(
            calls[0],
            call(
                "gsettings",
                &[
                    "set",
                    "org.gnome.system.proxy",
                    "ignore-hosts",
                    "['localhost']"
                ]
            )
        );
        assert_eq!(
            calls[1],
            call(
                "gsettings",
                &["set", "org.gnome.system.proxy.http", "host", "''"]
            )
        );
        assert_eq!(
            calls[2],
            call(
                "gsettings",
                &["set", "org.gnome.system.proxy.http", "port", "0"]
            )
        );
        assert_eq!(
            calls[3],
            call(
                "gsettings",
                &["set", "org.gnome.system.proxy.https", "host", "'127.0.0.1'"]
            )
        );
        assert_eq!(
            calls[4],
            call(
                "gsettings",
                &["set", "org.gnome.system.proxy.https", "port", "31181"]
            )
        );
        assert_eq!(
            calls[5],
            call(
                "gsettings",
                &["set", "org.gnome.system.proxy", "mode", "'manual'"]
            )
        );
    }

    #[test]
    fn gnome_status_parses_gvariant_and_disable_only_sets_mode_none() {
        let runner = FakeRunner::with(vec![
            ok("'manual'\n"),
            ok("'127.0.0.1'\n"),
            ok("uint32 31181\n"),
            ok("'127.0.0.1'\n"),
            ok("uint32 31181\n"),
            ok("@as []\n"),
        ]);
        let proxy = gnome::GnomeProxy::new(runner);
        let status = proxy.read_status().unwrap();
        assert!(status.supported && status.enabled);
        assert_eq!(status.server.as_deref(), Some("127.0.0.1:31181"));
        assert_eq!(
            status.observed,
            Some(ObservedSystemProxy::Gnome(GnomeOriginalProxy {
                mode: "manual".into(),
                http_host: "127.0.0.1".into(),
                http_port: 31181,
                https_host: "127.0.0.1".into(),
                https_port: 31181,
                ignore_hosts: Vec::new(),
            }))
        );

        let runner = FakeRunner::with(vec![
            ok("'none'\n"),
            ok("''\n"),
            ok("uint32 0\n"),
            ok("''\n"),
            ok("uint32 0\n"),
            ok("@as []\n"),
        ]);
        let proxy = gnome::GnomeProxy::new(runner);
        let status = proxy.read_status().unwrap();
        assert!(status.supported && !status.enabled);
        assert_eq!(status.server, None);
        assert_eq!(
            status.observed,
            Some(ObservedSystemProxy::Gnome(GnomeOriginalProxy {
                mode: "none".into(),
                ..Default::default()
            }))
        );

        let runner = FakeRunner::with(vec![ok("")]);
        let proxy = gnome::GnomeProxy::new(runner);
        proxy.disable().unwrap();
        assert_eq!(
            proxy.runner.calls(),
            vec![call(
                "gsettings",
                &["set", "org.gnome.system.proxy", "mode", "'none'"]
            )]
        );
    }

    #[test]
    fn gnome_https_only_status_reports_the_https_endpoint() {
        let runner = FakeRunner::with(vec![
            ok("'manual'\n"),
            ok("''\n"),
            ok("uint32 0\n"),
            ok("'127.0.0.1'\n"),
            ok("uint32 31181\n"),
            ok("@as []\n"),
        ]);
        let proxy = gnome::GnomeProxy::new(runner);
        let status = proxy.read_status().unwrap();
        assert!(status.supported && status.enabled);
        assert_eq!(status.server.as_deref(), Some("127.0.0.1:31181"));
    }

    #[test]
    fn gnome_status_parse_failures_are_errors_not_disabled() {
        let runner = FakeRunner::with(vec![
            ok("'manual'\n"),
            ok("'127.0.0.1'\n"),
            ok("not-a-port\n"),
        ]);
        let proxy = gnome::GnomeProxy::new(runner);
        let error = format!("{:#}", proxy.read_status().unwrap_err());
        assert!(error.contains("HTTP 端口"));
        assert!(error.contains("gsettings 端口输出无效"));
    }

    #[test]
    fn gnome_non_manual_status_observes_all_six_fields_without_enabling() {
        for mode in ["none", "auto"] {
            let runner = FakeRunner::with(vec![
                ok(&format!("'{mode}'\n")),
                ok("'proxy.corp'\n"),
                ok("uint32 8080\n"),
                ok("'secure.corp'\n"),
                ok("uint32 8443\n"),
                ok("['localhost', '*.local']\n"),
            ]);
            let proxy = gnome::GnomeProxy::new(runner);
            let status = proxy.read_status().unwrap();
            assert!(status.supported && !status.enabled);
            assert_eq!(status.server, None);
            assert_eq!(
                status.observed,
                Some(ObservedSystemProxy::Gnome(GnomeOriginalProxy {
                    mode: mode.into(),
                    http_host: "proxy.corp".into(),
                    http_port: 8080,
                    https_host: "secure.corp".into(),
                    https_port: 8443,
                    ignore_hosts: vec!["localhost".into(), "*.local".into()],
                }))
            );
            assert_eq!(proxy.runner.calls().len(), 6);
        }

        let runner = FakeRunner::with(vec![
            ok("'auto'\n"),
            ok("'proxy.corp'\n"),
            ok("uint32 8080\n"),
            ok("'secure.corp'\n"),
            ok("not-a-port\n"),
            ok("['localhost']\n"),
        ]);
        let proxy = gnome::GnomeProxy::new(runner);
        let error = format!("{:#}", proxy.read_status().unwrap_err());
        assert!(error.contains("HTTPS 端口"));
        assert_eq!(proxy.runner.calls().len(), 5);
    }

    #[test]
    fn gnome_failure_does_not_enable_partial_proxy_and_reports_stderr() {
        let runner = FakeRunner::with(vec![ok(""), ok(""), fail("dconf is read-only")]);
        let proxy = gnome::GnomeProxy::new(runner);
        let error = proxy
            .enable(
                "127.0.0.1:31181",
                &[],
                SystemProxyProtocols::HttpAndHttps,
            )
            .unwrap_err();
        assert!(format!("{error:#}").contains("dconf is read-only"));
        assert!(
            proxy
                .runner
                .calls()
                .iter()
                .all(|(_, args)| !args.contains(&"'manual'".to_string()))
        );
    }

    #[test]
    fn gnome_capture_reads_all_original_keys_and_parses_escaped_array() {
        let runner = FakeRunner::with(vec![
            ok("'manual'\n"),
            ok("'proxy.corp'\n"),
            ok("uint32 8080\n"),
            ok("'secure.corp'\n"),
            ok("uint32 8443\n"),
            ok(r#"['localhost', '*.local', 'it\'s']"#),
        ]);
        let proxy = gnome::GnomeProxy::new(runner);
        let original = proxy.capture_original().unwrap();
        assert_eq!(original.mode, "manual");
        assert_eq!(original.http_host, "proxy.corp");
        assert_eq!(original.http_port, 8080);
        assert_eq!(original.https_host, "secure.corp");
        assert_eq!(original.https_port, 8443);
        assert_eq!(original.ignore_hosts, ["localhost", "*.local", "it's"]);
        let calls = proxy.runner.calls();
        assert_eq!(calls.len(), 6);
        assert_eq!(
            calls[0],
            call("gsettings", &["get", "org.gnome.system.proxy", "mode"])
        );
        assert_eq!(
            calls[5],
            call(
                "gsettings",
                &["get", "org.gnome.system.proxy", "ignore-hosts"]
            )
        );
        assert!(calls.iter().all(|(program, _)| program == "gsettings"));
    }

    #[test]
    fn gnome_capture_accepts_empty_array_and_rejects_malformed_values() {
        let runner = FakeRunner::with(vec![
            ok("'none'\n"),
            ok("''\n"),
            ok("uint32 0\n"),
            ok("''\n"),
            ok("uint32 0\n"),
            ok("@as []\n"),
        ]);
        let proxy = gnome::GnomeProxy::new(runner);
        let original = proxy.capture_original().unwrap();
        assert_eq!(original.mode, "none");
        assert!(original.ignore_hosts.is_empty());

        assert!(gnome::parse_gvariant_string_array("['unterminated]").is_err());
        assert!(gnome::parse_gvariant_string_array("['ok' 'missing-comma']").is_err());
        assert!(gnome::parse_gvariant_string_array("[\"wrong-quote\"]").is_err());
        assert!(gnome::parse_gvariant_string_array("not-an-array").is_err());
    }

    #[test]
    fn gnome_restore_writes_original_values_with_mode_last() {
        let original = GnomeOriginalProxy {
            mode: "manual".into(),
            http_host: "proxy.corp".into(),
            http_port: 8080,
            https_host: "secure.corp".into(),
            https_port: 8443,
            ignore_hosts: vec!["localhost".into(), "*.local".into()],
        };
        let runner = FakeRunner::with(vec![ok(""); 6]);
        let proxy = gnome::GnomeProxy::new(runner);
        proxy.restore_original(&original).unwrap();
        let calls = proxy.runner.calls();
        assert_eq!(
            calls[0],
            call(
                "gsettings",
                &[
                    "set",
                    "org.gnome.system.proxy",
                    "ignore-hosts",
                    "['localhost', '*.local']",
                ]
            )
        );
        assert_eq!(
            calls[1],
            call(
                "gsettings",
                &["set", "org.gnome.system.proxy.http", "host", "'proxy.corp'"]
            )
        );
        assert_eq!(
            calls[2],
            call(
                "gsettings",
                &["set", "org.gnome.system.proxy.http", "port", "8080"]
            )
        );
        assert_eq!(
            calls[4],
            call(
                "gsettings",
                &["set", "org.gnome.system.proxy.https", "port", "8443"]
            )
        );
        assert_eq!(
            calls[5],
            call(
                "gsettings",
                &["set", "org.gnome.system.proxy", "mode", "'manual'"]
            )
        );
    }

    #[test]
    fn gnome_original_snapshot_rejects_unknown_mode_and_oversized_values() {
        let mut original = GnomeOriginalProxy {
            mode: "unknown".into(),
            ..Default::default()
        };
        assert!(gnome::validate_gnome_original(&original).is_err());
        original.mode = "manual".into();
        original.ignore_hosts = vec!["a".repeat(4097)];
        assert!(gnome::validate_gnome_original(&original).is_err());
        original.ignore_hosts = vec!["ok\nvalue".into()];
        assert!(gnome::validate_gnome_original(&original).is_err());
    }

    #[test]
    fn macos_enable_targets_enabled_services_with_domain_bypass() {
        let runner = FakeRunner::with(vec![
            ok(
                "An asterisk (*) denotes that a network service is disabled.\nWi-Fi\n*Thunderbolt Bridge\nUSB LAN\n",
            ),
            ok(""),
            ok(""),
            ok(""),
            ok(""),
            ok(""),
            ok(""),
            ok(""),
            ok(""),
            ok(""),
            ok(""),
            ok(""),
        ]);
        let proxy = macos::MacOsProxy::new(runner);
        proxy
            .enable(
                "127.0.0.1:31181",
                &["localhost".into(), "*.local".into()],
                SystemProxyProtocols::HttpAndHttps,
            )
            .unwrap();
        let calls = proxy.runner.calls();
        assert_eq!(calls[0], call("networksetup", &["-listallnetworkservices"]));
        assert_eq!(
            calls[1],
            call(
                "networksetup",
                &["-setwebproxy", "Wi-Fi", "127.0.0.1", "31181"]
            )
        );
        assert_eq!(
            calls[3],
            call(
                "networksetup",
                &["-setproxybypassdomains", "Wi-Fi", "localhost", "*.local"]
            )
        );
        assert_eq!(
            calls[4],
            call(
                "networksetup",
                &["-setwebproxy", "USB LAN", "127.0.0.1", "31181"]
            )
        );
        assert_eq!(
            calls[5],
            call(
                "networksetup",
                &["-setsecurewebproxy", "USB LAN", "127.0.0.1", "31181"]
            )
        );
        assert_eq!(
            calls[6],
            call(
                "networksetup",
                &["-setproxybypassdomains", "USB LAN", "localhost", "*.local"]
            )
        );
        assert_eq!(
            calls[7],
            call("networksetup", &["-setwebproxystate", "Wi-Fi", "on"])
        );
        assert_eq!(
            calls[8],
            call("networksetup", &["-setsecurewebproxystate", "Wi-Fi", "on"])
        );
        assert_eq!(
            calls[9],
            call("networksetup", &["-setwebproxystate", "USB LAN", "on"])
        );
        assert_eq!(
            calls[10],
            call(
                "networksetup",
                &["-setsecurewebproxystate", "USB LAN", "on"]
            )
        );
        assert!(
            calls[1..7]
                .iter()
                .all(|(_, args)| args[0].contains("proxy") && !args[0].contains("state"))
        );
        assert!(calls.iter().all(|(program, args)| {
            program == "networksetup" && !args.iter().any(|arg| arg.contains("Thunderbolt"))
        }));
        assert!(
            calls
                .iter()
                .any(|(_, args)| args.iter().any(|arg| arg == "USB LAN"))
        );
    }

    #[test]
    fn macos_https_only_disables_web_proxy_and_keeps_secure_proxy_on() {
        let mut outputs = vec![ok(
            "An asterisk (*) denotes that a network service is disabled.\nWi-Fi\nUSB LAN\n",
        )];
        outputs.extend((0..8).map(|_| ok("")));
        let runner = FakeRunner::with(outputs);
        let proxy = macos::MacOsProxy::new(runner);
        proxy
            .enable(
                "127.0.0.1:31181",
                &["localhost".into(), "*.local".into()],
                SystemProxyProtocols::HttpsOnly,
            )
            .unwrap();
        let calls = proxy.runner.calls();
        assert_eq!(calls[0], call("networksetup", &["-listallnetworkservices"]));
        assert_eq!(
            calls[1],
            call(
                "networksetup",
                &["-setsecurewebproxy", "Wi-Fi", "127.0.0.1", "31181"]
            )
        );
        assert_eq!(
            calls[2],
            call(
                "networksetup",
                &["-setproxybypassdomains", "Wi-Fi", "localhost", "*.local"]
            )
        );
        assert_eq!(
            calls[3],
            call(
                "networksetup",
                &["-setsecurewebproxy", "USB LAN", "127.0.0.1", "31181"]
            )
        );
        assert_eq!(
            calls[4],
            call(
                "networksetup",
                &["-setproxybypassdomains", "USB LAN", "localhost", "*.local"]
            )
        );
        assert_eq!(
            calls[5],
            call("networksetup", &["-setwebproxystate", "Wi-Fi", "off"])
        );
        assert_eq!(
            calls[6],
            call(
                "networksetup",
                &["-setsecurewebproxystate", "Wi-Fi", "on"]
            )
        );
        assert_eq!(
            calls[7],
            call("networksetup", &["-setwebproxystate", "USB LAN", "off"])
        );
        assert_eq!(
            calls[8],
            call(
                "networksetup",
                &["-setsecurewebproxystate", "USB LAN", "on"]
            )
        );
        assert!(
            calls
                .iter()
                .all(|(_, args)| !args.iter().any(|arg| arg == "-setwebproxy"))
        );
    }

    #[test]
    fn macos_status_exposes_complete_snapshot_and_disable_continues_after_failure() {
        let runner = FakeRunner::with(vec![
            ok("An asterisk (*) denotes that a network service is disabled.\nWi-Fi\nUSB LAN\n"),
            mac_proxy_output(false, "", 0),
            mac_proxy_output(true, "127.0.0.1", 31181),
            ok("There aren't any bypass domains set on Wi-Fi.\n"),
            mac_proxy_output(true, "127.0.0.1", 31181),
            mac_proxy_output(false, "", 0),
            ok("localhost\n*.local\n"),
        ]);
        let proxy = macos::MacOsProxy::new(runner);
        let status = proxy.read_status().unwrap();
        assert!(status.supported && status.enabled);
        assert_eq!(status.server.as_deref(), Some("127.0.0.1:31181"));
        assert_eq!(
            status.observed,
            Some(ObservedSystemProxy::Macos(MacOsOriginalProxy {
                services: vec![
                    mac_service("Wi-Fi", (false, "", 0), (true, "127.0.0.1", 31181), &[]),
                    mac_service(
                        "USB LAN",
                        (true, "127.0.0.1", 31181),
                        (false, "", 0),
                        &["localhost", "*.local"]
                    ),
                ],
            }))
        );
        let calls = proxy.runner.calls();
        assert_eq!(calls.len(), 7);
        assert_eq!(calls[0], call("networksetup", &["-listallnetworkservices"]));
        assert_eq!(
            calls[6],
            call("networksetup", &["-getproxybypassdomains", "USB LAN"])
        );

        let runner = FakeRunner::with(vec![
            ok("An asterisk (*) denotes that a network service is disabled.\nWi-Fi\nUSB LAN\n"),
            fail("Wi-Fi denied"),
            ok(""),
            ok(""),
            ok(""),
        ]);
        let proxy = macos::MacOsProxy::new(runner);
        let error = proxy.disable().unwrap_err();
        assert!(format!("{error:#}").contains("Wi-Fi denied"));
        assert_eq!(proxy.runner.calls().len(), 5);
        assert!(
            proxy
                .runner
                .calls()
                .iter()
                .any(|(_, args)| args.iter().any(|arg| arg == "USB LAN"))
        );
    }

    #[test]
    fn macos_capture_reads_all_enabled_services_and_skips_disabled_ones() {
        let runner = FakeRunner::with(vec![
            ok(
                "An asterisk (*) denotes that a network service is disabled.\nWi-Fi\n*Thunderbolt Bridge\nUSB LAN\n",
            ),
            mac_proxy_output(true, "proxy.corp", 8080),
            mac_proxy_output(false, "", 0),
            ok("localhost\n*.local\n"),
            mac_proxy_output(false, "", 0),
            mac_proxy_output(true, "secure.corp", 8443),
            ok("There aren't any bypass domains set on USB LAN.\n"),
        ]);
        let proxy = macos::MacOsProxy::new(runner);
        let snapshot = proxy.capture_original().unwrap();
        assert_eq!(
            snapshot,
            MacOsOriginalProxy {
                services: vec![
                    mac_service(
                        "Wi-Fi",
                        (true, "proxy.corp", 8080),
                        (false, "", 0),
                        &["localhost", "*.local"]
                    ),
                    mac_service("USB LAN", (false, "", 0), (true, "secure.corp", 8443), &[]),
                ],
            }
        );
        let calls = proxy.runner.calls();
        assert_eq!(calls.len(), 7);
        assert!(calls.iter().all(|(program, _)| program == "networksetup"));
        assert!(
            calls
                .iter()
                .all(|(_, args)| { !args.iter().any(|argument| argument.contains("Thunderbolt")) })
        );
        assert_eq!(calls[1], call("networksetup", &["-getwebproxy", "Wi-Fi"]));
        assert_eq!(
            calls[5],
            call("networksetup", &["-getsecurewebproxy", "USB LAN"])
        );
        assert_eq!(
            calls[6],
            call("networksetup", &["-getproxybypassdomains", "USB LAN"])
        );
    }

    #[test]
    fn macos_restore_writes_saved_states_and_clears_empty_bypass() {
        let original = MacOsOriginalProxy {
            services: vec![
                mac_service(
                    "Wi-Fi",
                    (true, "proxy.corp", 8080),
                    (false, "", 0),
                    &["localhost", "*.local"],
                ),
                mac_service("USB LAN", (false, "", 0), (true, "secure.corp", 8443), &[]),
            ],
        };
        let runner = FakeRunner::with(vec![
            ok(
                "An asterisk (*) denotes that a network service is disabled.\nWi-Fi\n*Thunderbolt Bridge\nUSB LAN\n",
            ),
            ok(""),
            ok(""),
            ok(""),
            ok(""),
            ok(""),
            ok(""),
            ok(""),
            ok(""),
        ]);
        let proxy = macos::MacOsProxy::new(runner);
        proxy.restore_original(&original).unwrap();
        let calls = proxy.runner.calls();
        assert_eq!(calls.len(), 9);
        assert_eq!(calls[0], call("networksetup", &["-listallnetworkservices"]));
        assert_eq!(
            calls[1],
            call(
                "networksetup",
                &["-setproxybypassdomains", "Wi-Fi", "localhost", "*.local"]
            )
        );
        assert_eq!(
            calls[2],
            call(
                "networksetup",
                &["-setproxybypassdomains", "USB LAN", "Empty"]
            )
        );
        assert_eq!(
            calls[3],
            call(
                "networksetup",
                &["-setwebproxy", "Wi-Fi", "proxy.corp", "8080"]
            )
        );
        assert_eq!(
            calls[4],
            call(
                "networksetup",
                &["-setsecurewebproxy", "USB LAN", "secure.corp", "8443"]
            )
        );
        assert_eq!(
            calls[5],
            call("networksetup", &["-setwebproxystate", "Wi-Fi", "on"])
        );
        assert_eq!(
            calls[6],
            call("networksetup", &["-setsecurewebproxystate", "Wi-Fi", "off"])
        );
        assert_eq!(
            calls[7],
            call("networksetup", &["-setwebproxystate", "USB LAN", "off"])
        );
        assert_eq!(
            calls[8],
            call(
                "networksetup",
                &["-setsecurewebproxystate", "USB LAN", "on"]
            )
        );
        assert!(
            calls[1..5]
                .iter()
                .all(|(_, args)| !args[0].contains("state"))
        );
        assert!(calls.iter().all(|(program, _)| program == "networksetup"));
    }

    #[test]
    fn macos_enable_failure_before_any_state_switch_leaves_state_commands_unused() {
        let runner = FakeRunner::with(vec![
            ok("An asterisk (*) denotes that a network service is disabled.\nWi-Fi\nUSB LAN\n"),
            ok(""),
            ok(""),
            ok(""),
            fail("USB LAN endpoint write denied"),
        ]);
        let proxy = macos::MacOsProxy::new(runner);
        let error = proxy
            .enable(
                "127.0.0.1:31181",
                &["localhost".into()],
                SystemProxyProtocols::HttpAndHttps,
            )
            .unwrap_err();
        assert!(format!("{error:#}").contains("USB LAN endpoint write denied"));
        let calls = proxy.runner.calls();
        assert_eq!(calls.len(), 5);
        assert!(calls.iter().all(|(_, args)| !args[0].contains("state")));
    }

    #[test]
    fn macos_restore_refuses_service_changes_and_snapshot_validation_rejects_bad_fields() {
        let original = MacOsOriginalProxy {
            services: vec![mac_service("Wi-Fi", (false, "", 0), (false, "", 0), &[])],
        };
        let runner = FakeRunner::with(vec![ok(
            "An asterisk (*) denotes that a network service is disabled.\nWi-Fi\nUSB LAN\n",
        )]);
        let proxy = macos::MacOsProxy::new(runner);
        let error = format!("{:#}", proxy.restore_original(&original).unwrap_err());
        assert!(error.contains("网络服务列表已变化"));
        assert_eq!(proxy.runner.calls().len(), 1);

        let mut invalid = original.clone();
        invalid.services[0].web = MacOsProxyEndpoint {
            enabled: false,
            server: Some("proxy.corp".into()),
            port: Some(8080),
        };
        assert!(validate_macos_original(&invalid).is_err());
        invalid.services[0].web = MacOsProxyEndpoint {
            enabled: true,
            server: Some("proxy.corp".into()),
            port: Some(0),
        };
        assert!(validate_macos_original(&invalid).is_err());
        invalid.services[0].web = MacOsProxyEndpoint {
            enabled: true,
            server: Some("proxy.corp".into()),
            port: Some(8080),
        };
        invalid.services[0].bypass_domains = vec!["*.local".into(); 129];
        assert!(validate_macos_original(&invalid).is_err());
        assert!(macos::parse_bypass_output("ok\n").is_ok());
        assert!(macos::parse_bypass_output("ok\0bad\n").is_err());
        assert!(macos::parse_bypass_output(&format!("{}\n", "a".repeat(1025))).is_err());
    }

    #[test]
    fn macos_status_parse_failures_are_errors_not_disabled() {
        for output in [
            "Enabled: perhaps\nServer: 127.0.0.1\nPort: 31181\n",
            "Enabled: Yes\nServer: 127.0.0.1\nPort: not-a-port\n",
            "Enabled: Yes\nServer: \nPort: 31181\n",
            "Enabled: Yes\nServer: 127.0.0.1\nPort: 0\n",
            "Server: 127.0.0.1\nPort: 31181\n",
        ] {
            let runner = FakeRunner::with(vec![
                ok("An asterisk (*) denotes that a network service is disabled.\nWi-Fi\n"),
                ok(output),
                ok(output),
            ]);
            let proxy = macos::MacOsProxy::new(runner);
            assert!(
                proxy.read_status().is_err(),
                "malformed networksetup output must not become Disabled: {output:?}"
            );
        }

        let runner = FakeRunner::with(vec![
            ok("An asterisk (*) denotes that a network service is disabled.\nWi-Fi\n"),
            ok("Enabled: Yes\nServer: 127.0.0.1\nPort: 31181\nAuthenticated Proxy Enabled: 1\n"),
            ok(""),
            ok(""),
        ]);
        let proxy = macos::MacOsProxy::new(runner);
        let error = format!("{:#}", proxy.read_status().unwrap_err());
        assert!(error.contains("需要认证的代理"));
        assert_eq!(proxy.runner.calls().len(), 4);
    }

    #[test]
    fn backend_address_and_bypass_validation_rejects_injection_shapes() {
        for address in [
            "",
            "127.0.0.1",
            "127.0.0.1:0",
            "127.0.0.1:abc",
            "127.0.0.1:31181; id",
            "127.0.0.1:31181\n",
            "[::1:31181",
            "[not-ipv6]:31181",
            "::1:31181",
        ] {
            assert!(proxy_host_port(address).is_err(), "accepted {address:?}");
        }
        assert_eq!(
            proxy_host_port("[::1]:31181").unwrap(),
            ("::1".to_string(), 31181)
        );
        assert_eq!(
            proxy_host_port("proxy.local:8080").unwrap(),
            ("proxy.local".to_string(), 8080)
        );
        assert!(validate_bypass(&["ok".into(), "bad\nvalue".into()]).is_err());
        assert!(validate_bypass(&["ok".into(), "  ".into()]).unwrap().len() == 1);
    }

    #[cfg(windows)]
    #[test]
    fn bounded_runner_preserves_exit_status_and_captures_each_output_stream() {
        let output = run_command_with_timeout(
            "cmd",
            &["/D", "/C", "echo hello & echo oops 1>&2 & exit /b 7"],
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(!output.success);
        assert!(output.stdout.contains("hello"), "{output:?}");
        assert!(output.stderr.contains("oops"), "{output:?}");

        let normalized = run_command_with_timeout(
            "cmd",
            &["/D", "/C", "echo normalized"],
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(normalized.success);
        assert!(normalized.stdout.contains("normalized"));
    }

    #[cfg(windows)]
    #[test]
    fn bounded_runner_returns_after_timeout_without_waiting_for_inherited_pipes() {
        let started = Instant::now();
        let error = run_command_with_timeout(
            "cmd",
            &["/D", "/C", "ping -n 10 127.0.0.1 >nul"],
            Duration::from_millis(150),
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("在 150 ms 内未完成，已终止"),
            "{error:#}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn bounded_command_output_is_truncated_but_fully_drained() {
        let input = vec![b'x'; COMMAND_OUTPUT_LIMIT as usize + 4096];
        let output = read_bounded(std::io::Cursor::new(input)).unwrap();
        assert_eq!(output.len(), COMMAND_OUTPUT_LIMIT as usize);
        assert!(output.bytes().all(|byte| byte == b'x'));
    }

    #[test]
    fn shared_operation_budget_bounds_every_command_timeout() {
        let runner = FakeRunner::with(vec![
            ok("'manual'\n"),
            ok("'127.0.0.1'\n"),
            ok("uint32 31181\n"),
            ok("'127.0.0.1'\n"),
            ok("uint32 31181\n"),
            ok("@as []\n"),
        ]);
        let proxy = gnome::GnomeProxy::with_remaining_budget(runner, Duration::from_secs(5));
        proxy.read_status().unwrap();
        let timeouts = proxy.runner.timeouts();
        assert_eq!(timeouts.len(), 6);
        assert!(
            timeouts
                .iter()
                .all(|timeout| *timeout <= Duration::from_secs(5)),
            "each command must use at most the remaining shared budget: {timeouts:?}"
        );
        assert!(timeouts.iter().all(|timeout| !timeout.is_zero()));
    }

    #[test]
    fn expired_operation_budget_blocks_commands_before_start() {
        let runner = FakeRunner::with(vec![ok("'manual'\n")]);
        let proxy = gnome::GnomeProxy::with_remaining_budget(runner, Duration::ZERO);
        let error = format!("{:#}", proxy.read_status().unwrap_err());
        assert!(error.contains("总时限"), "{error}");
        assert!(proxy.runner.calls().is_empty());
        assert!(proxy.runner.timeouts().is_empty());
    }

    #[test]
    fn cancelled_operation_blocks_commands_before_start() {
        let runner = FakeRunner::with(vec![ok("'manual'\n")]);
        let proxy = gnome::GnomeProxy::with_remaining_budget(runner, Duration::from_secs(5));
        let control = super::super::SystemProxyOperationControl::new();
        let guard = super::super::begin_operation_control(&control);
        control.cancel();
        let error = format!("{:#}", proxy.read_status().unwrap_err());
        assert!(error.contains("已取消"), "{error}");
        assert!(proxy.runner.calls().is_empty());
        assert!(proxy.runner.timeouts().is_empty());
        drop(guard);
        assert!(OperationBudget::starting_now().remaining().is_ok());
    }

    #[test]
    fn cancellation_between_commands_stops_the_next_write_but_preserves_command_errors() {
        use crate::system_proxy::{
            OperationCancelled, SystemProxyOperationControl, begin_operation_control,
        };
        struct CancelOnFirstCall {
            control: SystemProxyOperationControl,
            fail: bool,
        }
        impl CommandRunner for CancelOnFirstCall {
            fn run(&self, _: &str, args: &[&str], _: Duration) -> Result<CommandOutput> {
                assert_eq!(args[2], "host");
                assert!(!self.control.is_cancelled(), "unexpected second command");
                self.control.cancel();
                Ok(if self.fail {
                    fail("拒绝访问")
                } else {
                    ok("")
                })
            }
        }
        for fail in [false, true] {
            let control = SystemProxyOperationControl::new();
            let _guard = begin_operation_control(&control);
            let proxy = gnome::GnomeProxy::new(CancelOnFirstCall { control, fail });
            let error = proxy
                .enable(
                    "127.0.0.1:31181",
                    &[],
                    SystemProxyProtocols::HttpAndHttps,
                )
                .unwrap_err();
            assert_eq!(error.is::<OperationCancelled>(), !fail);
            assert_eq!(format!("{error:#}").contains("拒绝访问"), fail);
        }
    }

    #[test]
    fn macos_commands_share_remaining_operation_budget() {
        let runner = FakeRunner::with(vec![
            ok("An asterisk (*) denotes that a network service is disabled.\nWi-Fi\n"),
            mac_proxy_output(true, "127.0.0.1", 31181),
            mac_proxy_output(true, "127.0.0.1", 31181),
            ok(""),
        ]);
        let proxy = macos::MacOsProxy::with_remaining_budget(runner, Duration::from_secs(5));
        proxy.read_status().unwrap();
        let timeouts = proxy.runner.timeouts();
        assert_eq!(timeouts.len(), 4);
        assert!(
            timeouts
                .iter()
                .all(|timeout| *timeout <= Duration::from_secs(5)),
            "each networksetup command must use at most the remaining shared budget: {timeouts:?}"
        );
        assert!(timeouts.iter().all(|timeout| !timeout.is_zero()));
    }

    #[test]
    fn operation_budget_guard_reuses_outer_deadline_and_restores_it() {
        assert!(OPERATION_DEADLINE.with(|slot| slot.get().is_none()));
        let outer = begin_operation_budget();
        let outer_deadline = current_operation_budget().deadline;
        {
            let inner = begin_operation_budget();
            assert_eq!(current_operation_budget().deadline, outer_deadline);
            drop(inner);
        }
        assert_eq!(current_operation_budget().deadline, outer_deadline);
        drop(outer);
        assert!(OPERATION_DEADLINE.with(|slot| slot.get().is_none()));
    }
}
