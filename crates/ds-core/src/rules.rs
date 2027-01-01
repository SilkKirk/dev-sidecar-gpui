use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use url::Url;

fn default_true() -> bool {
    true
}

fn default_any_path() -> String {
    ".*".into()
}

fn default_redirect_status() -> u16 {
    302
}

fn default_block_status() -> u16 {
    403
}

fn default_mock_status() -> u16 {
    200
}

fn default_content_type() -> String {
    "text/plain; charset=utf-8".into()
}

/// One interception rule. The first enabled rule matching both host and path wins.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Rule {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Exact host, glob (`*.example.com`) or a regular expression starting with `^`.
    pub host: String,
    /// Regular expression matched against the path plus query string.
    #[serde(default = "default_any_path")]
    pub path: String,
    pub action: Action,
}

impl Rule {
    pub fn action_label(&self) -> &'static str {
        self.action.label()
    }

    pub fn is_host_only(&self) -> bool {
        self.path == ".*" || self.path == "^.*$"
    }
}

/// Actions supported by the native proxy core.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    /// Answer with 302 (or a custom 3xx). `to` is a URL prefix; the original path and query are appended.
    Redirect {
        to: String,
        #[serde(default = "default_redirect_status")]
        status: u16,
        /// Static response headers appended after Location and Content-Type.
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    /// Forward the request to another upstream host. Optional `sni` overrides the outbound TLS server name.
    RewriteHost {
        host: String,
        #[serde(default)]
        port: Option<u16>,
        #[serde(default)]
        sni: Option<String>,
        #[serde(default)]
        insecure: bool,
        /// Static request headers to set (Some) or remove (None) after host rewriting.
        #[serde(default)]
        request_headers: BTreeMap<String, Option<String>>,
        /// Static response headers to set (Some) or remove (None) after the upstream head arrives.
        #[serde(default)]
        response_headers: BTreeMap<String, Option<String>>,
    },
    /// Reject locally.
    Block {
        #[serde(default = "default_block_status")]
        status: u16,
        #[serde(default)]
        body: Option<String>,
        /// Static response headers appended after Content-Type.
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    /// Return a synthetic response without contacting the upstream.
    Mock {
        #[serde(default = "default_mock_status")]
        status: u16,
        #[serde(default = "default_content_type")]
        content_type: String,
        #[serde(default)]
        body: String,
        /// Static response headers sent after Content-Type; framing headers are reserved.
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    /// Explicitly tunnel/forward without modification.
    Pass,
}

/// Stable categories for read-only rule configuration warnings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleAuditKind {
    /// An enabled non-Pass rule can match every host and therefore trigger TLS interception broadly.
    CatchAllInterception,
    /// A `rewrite_host` action explicitly disables upstream certificate verification.
    InsecureUpstream,
    /// Static request header edits explicitly set sensitive authentication material.
    SensitiveRequestHeader,
    /// A redirect target embeds username/password user information in its URL.
    RedirectCredentials,
    /// A later enabled rule has the same match scope as an earlier enabled rule and cannot win.
    Shadowed,
    /// A later rule overlaps an earlier one, but neither fully contains the other.
    PartialOverlap,
    /// Patterns are too complex to prove overlap; shared literal tokens suggest human review.
    NeedsManualReview,
}

impl RuleAuditKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::CatchAllInterception => "全主机拦截",
            Self::InsecureUpstream => "关闭上游校验",
            Self::SensitiveRequestHeader => "静态敏感请求头",
            Self::RedirectCredentials => "重定向含凭据",
            Self::Shadowed => "规则被遮蔽",
            Self::PartialOverlap => "规则部分重叠",
            Self::NeedsManualReview => "需人工审查",
        }
    }

    pub fn is_security(self) -> bool {
        !matches!(
            self,
            Self::Shadowed | Self::PartialOverlap | Self::NeedsManualReview
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleAuditFinding {
    pub rule_id: String,
    pub kind: RuleAuditKind,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleAuditReport {
    pub findings: Vec<RuleAuditFinding>,
    /// Number of enabled rules in the supplied set.
    pub enabled_rules: usize,
    /// Enabled rules included in pairwise overlap analysis (capped by MAX_AUDIT_RULES).
    pub rules_considered: usize,
    /// Ordered rule pairs actually compared (capped by MAX_AUDIT_PAIRS).
    pub pairs_examined: usize,
    pub truncated_by_rules: bool,
    pub truncated_by_pairs: bool,
}

impl RuleAuditReport {
    /// False when the budget stopped before every pairwise comparison. A report
    /// without findings is not proof of safety unless this returns true.
    pub fn is_complete(&self) -> bool {
        !self.truncated_by_rules && !self.truncated_by_pairs
    }
}

impl Action {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Redirect { .. } => "重定向镜像",
            Self::RewriteHost { .. } => "改写上游",
            Self::Block { .. } => "阻断",
            Self::Mock { .. } => "模拟响应",
            Self::Pass => "直连放行",
        }
    }

    pub fn needs_interception(&self) -> bool {
        !matches!(self, Self::Pass)
    }

    pub fn detail(&self) -> String {
        match self {
            Self::Redirect {
                to,
                status,
                headers,
            } => {
                let mut detail = format!("{status} → {to}");
                if !headers.is_empty() {
                    detail.push_str(&format!(" · 自定义响应头 {} 项", headers.len()));
                }
                detail
            }
            Self::RewriteHost {
                host,
                port,
                sni,
                insecure,
                request_headers,
                response_headers,
            } => {
                let mut detail = host.clone();
                if let Some(port) = port {
                    detail.push_str(&format!(":{port}"));
                }
                if let Some(sni) = sni {
                    detail.push_str(&format!(" · SNI {sni}"));
                }
                if *insecure {
                    detail.push_str(" · 跳过证书校验");
                }
                if !request_headers.is_empty() {
                    detail.push_str(&format!(" · 请求头编辑 {} 项", request_headers.len()));
                }
                if !response_headers.is_empty() {
                    detail.push_str(&format!(" · 响应头编辑 {} 项", response_headers.len()));
                }
                detail
            }
            Self::Block {
                status, headers, ..
            } => {
                let mut detail = format!("本地返回 {status}");
                if !headers.is_empty() {
                    detail.push_str(&format!(" · 自定义响应头 {} 项", headers.len()));
                }
                detail
            }
            Self::Mock {
                status,
                content_type,
                body,
                headers,
            } => {
                let mut detail = format!("{status} · {content_type} · {} 字节", body.len());
                if !headers.is_empty() {
                    detail.push_str(&format!(" · 自定义响应头 {} 项", headers.len()));
                }
                detail
            }
            Self::Pass => "原样转发".into(),
        }
    }
}

/// Built-in static rule templates. Templates never perform network requests or
/// execute scripts; adding one always creates a disabled rule for explicit review.
#[derive(Debug, Clone, PartialEq)]
pub struct RuleTemplate {
    pub key: &'static str,
    pub summary: &'static str,
    pub rule: Rule,
}

impl RuleTemplate {
    /// Return an existing rule with the same host, path and action (ignoring id,
    /// display metadata and enabled state), to avoid adding an identical template.
    pub fn existing_rule<'a>(&self, rules: &'a [Rule]) -> Option<&'a Rule> {
        rules.iter().find(|rule| {
            normalize_host_pattern(&rule.host) == normalize_host_pattern(&self.rule.host)
                && rule.path == self.rule.path
                && rule.action == self.rule.action
        })
    }

    /// Create a disabled copy with a unique id that does not collide with `rules`.
    pub fn instantiate(&self, rules: &[Rule]) -> Rule {
        let mut rule = self.rule.clone();
        rule.id = unique_rule_id(&self.rule.id, rules);
        rule.enabled = false;
        rule
    }
}

/// Return `base` if unused, otherwise append `-2`, `-3`, ... until unique.
pub fn unique_rule_id(base: &str, rules: &[Rule]) -> String {
    if !rules.iter().any(|rule| rule.id == base) {
        return base.to_string();
    }
    let mut suffix = 2u64;
    loop {
        let candidate = format!("{base}-{suffix}");
        if !rules.iter().any(|rule| rule.id == candidate) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

/// Static rule templates shown in the rules page. Adding a template is a local
/// configuration edit; it never fetches remote rules, mirrors or scripts.
pub fn rule_templates() -> Vec<RuleTemplate> {
    let redirect = |to: &str| Action::Redirect {
        to: to.to_string(),
        status: 302,
        headers: BTreeMap::new(),
    };
    vec![
        RuleTemplate {
            key: "github-release-mirror",
            summary: "将 GitHub Release 附件请求 302 到 ghfast.top 前缀；第三方镜像不保证可用性，启用前请自行确认镜像。",
            rule: Rule {
                id: "github-release-mirror".into(),
                name: "GitHub Release 下载镜像".into(),
                description: "将 GitHub Release 附件请求 302 到 ghfast.top 前缀；第三方镜像不保证可用性，启用前请自行确认镜像。".into(),
                enabled: false,
                host: "github.com".into(),
                path: r"^/[^/]+/[^/]+/releases/(?:latest/)?download/.+".into(),
                action: redirect("https://ghfast.top/https://github.com"),
            },
        },
        RuleTemplate {
            key: "github-archive-mirror",
            summary: "将仓库 archive（zip / tar.gz）下载重定向到 ghfast.top 前缀；第三方镜像不保证可用性。",
            rule: Rule {
                id: "github-archive-mirror".into(),
                name: "GitHub 源码归档镜像".into(),
                description: "将仓库 archive（zip / tar.gz）下载重定向到 ghfast.top 前缀；第三方镜像不保证可用性。".into(),
                enabled: false,
                host: "github.com".into(),
                path: r"^/[^/]+/[^/]+/archive/.+\.(zip|tar\.gz)$".into(),
                action: redirect("https://ghfast.top/https://github.com"),
            },
        },
        RuleTemplate {
            key: "github-raw-mirror",
            summary: "将 raw.githubusercontent.com 请求重定向到 ghfast.top 前缀；仅适合非敏感公开内容。",
            rule: Rule {
                id: "github-raw-mirror".into(),
                name: "GitHub Raw 文件镜像".into(),
                description: "将 raw.githubusercontent.com 请求重定向到 ghfast.top 前缀；仅适合非敏感公开内容。".into(),
                enabled: false,
                host: "raw.githubusercontent.com".into(),
                path: ".*".into(),
                action: redirect("https://ghfast.top/https://raw.githubusercontent.com"),
            },
        },
        RuleTemplate {
            key: "xget-github-release-example",
            summary: "示例：将 GitHub Release 附件请求 302 到公共 Xget 实例 https://xget.xi-xu.me/gh；第三方服务会看到仓库/文件请求与来源 IP，可用性与隐私不保证，启用前请确认。",
            rule: Rule {
                id: "xget-github-release-example".into(),
                name: "Xget GitHub Release 加速（示例）".into(),
                description: "示例：将 GitHub Release 附件请求 302 到公共 Xget 实例 https://xget.xi-xu.me/gh；第三方服务会看到仓库/文件请求与来源 IP，可用性与隐私不保证，启用前请确认。".into(),
                enabled: false,
                host: "github.com".into(),
                path: r"^/[^/]+/[^/]+/releases/(?:latest/)?download/.+".into(),
                action: redirect("https://xget.xi-xu.me/gh"),
            },
        },
        RuleTemplate {
            key: "xget-github-archive-example",
            summary: "示例：将 GitHub 仓库 archive（zip / tar.gz）请求 302 到公共 Xget 实例 https://xget.xi-xu.me/gh；第三方服务会看到仓库/文件请求与来源 IP，可用性与隐私不保证。",
            rule: Rule {
                id: "xget-github-archive-example".into(),
                name: "Xget GitHub 源码归档加速（示例）".into(),
                description: "示例：将 GitHub 仓库 archive（zip / tar.gz）请求 302 到公共 Xget 实例 https://xget.xi-xu.me/gh；第三方服务会看到仓库/文件请求与来源 IP，可用性与隐私不保证。".into(),
                enabled: false,
                host: "github.com".into(),
                path: r"^/[^/]+/[^/]+/archive/.+\.(zip|tar\.gz)$".into(),
                action: redirect("https://xget.xi-xu.me/gh"),
            },
        },
        RuleTemplate {
            key: "google-fonts-cn",
            summary: "把 fonts.googleapis.com 改写为 fonts.googleapis.cn；TLS 由代理重新发起，目标可用性需自行确认。",
            rule: Rule {
                id: "google-fonts-cn".into(),
                name: "Google Fonts 国内镜像".into(),
                description: "把 fonts.googleapis.com 改写为 fonts.googleapis.cn；TLS 由代理重新发起，目标可用性需自行确认。".into(),
                enabled: false,
                host: "fonts.googleapis.com".into(),
                path: ".*".into(),
                action: rewrite_host("fonts.googleapis.cn"),
            },
        },
        RuleTemplate {
            key: "google-ajax-ustc",
            summary: "把 ajax.googleapis.com 改写为中科大镜像 ajax.proxy.ustclug.org；目标可用性需自行确认。",
            rule: Rule {
                id: "google-ajax-ustc".into(),
                name: "Google AJAX 镜像（中科大）".into(),
                description: "把 ajax.googleapis.com 改写为中科大镜像 ajax.proxy.ustclug.org；目标可用性需自行确认。".into(),
                enabled: false,
                host: "ajax.googleapis.com".into(),
                path: ".*".into(),
                action: rewrite_host("ajax.proxy.ustclug.org"),
            },
        },
        RuleTemplate {
            key: "recaptcha-mirror",
            summary: "仅把 www.gstatic.com 的 /recaptcha/ 路径改写为 www.recaptcha.net。",
            rule: Rule {
                id: "recaptcha-mirror".into(),
                name: "reCAPTCHA 国内镜像".into(),
                description: "仅把 www.gstatic.com 的 /recaptcha/ 路径改写为 www.recaptcha.net。".into(),
                enabled: false,
                host: "www.gstatic.com".into(),
                path: r"^/recaptcha/.*".into(),
                action: rewrite_host("www.recaptcha.net"),
            },
        },
        RuleTemplate {
            key: "github-collector-mock",
            summary: "对 collector.github.com/github/collect 本地返回 204，快速结束遥测请求。",
            rule: Rule {
                id: "github-collector-mock".into(),
                name: "GitHub 遥测快速成功".into(),
                description: "对 collector.github.com/github/collect 本地返回 204，快速结束遥测请求。".into(),
                enabled: false,
                host: "collector.github.com".into(),
                path: r"^/github/collect(\?.*)?$".into(),
                action: Action::Mock {
                    status: 204,
                    content_type: "text/plain".into(),
                    body: String::new(),
                    headers: BTreeMap::new(),
                },
            },
        },
        RuleTemplate {
            key: "block-google-location-history",
            summary: "示例：阻断 *.googleapis.com 的 /v1/locationhistory 路径，返回 403 与说明文本。",
            rule: Rule {
                id: "block-google-location-history".into(),
                name: "阻断位置历史遥测（示例）".into(),
                description: "示例：阻断 *.googleapis.com 的 /v1/locationhistory 路径，返回 403 与说明文本。".into(),
                enabled: false,
                host: "*.googleapis.com".into(),
                path: r"^/v1/locationhistory.*".into(),
                action: Action::Block {
                    status: 403,
                    body: Some("Blocked by dev-sidecar-gpui".into()),
                    headers: BTreeMap::new(),
                },
            },
        },
        RuleTemplate {
            key: "huggingface-mirror-example",
            summary: "示例：将 huggingface.co 改写为 hf-mirror.com；启用前请确认镜像来源可信且目标可用。",
            rule: Rule {
                id: "huggingface-mirror-example".into(),
                name: "Hugging Face 镜像（示例，默认关闭）".into(),
                description: "示例：将 huggingface.co 改写为 hf-mirror.com；启用前请确认镜像来源可信且目标可用。".into(),
                enabled: false,
                host: "huggingface.co".into(),
                path: ".*".into(),
                action: rewrite_host("hf-mirror.com"),
            },
        },
    ]
}

fn rewrite_host(host: &str) -> Action {
    Action::RewriteHost {
        host: host.to_string(),
        port: None,
        sni: None,
        insecure: false,
        request_headers: BTreeMap::new(),
        response_headers: BTreeMap::new(),
    }
}

#[derive(Debug)]
enum HostMatcher {
    Exact(String),
    Regex(Regex),
}

impl HostMatcher {
    fn compile(pattern: &str) -> Result<Self> {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            anyhow::bail!("host 规则不能为空");
        }
        if is_regex_host_pattern(pattern) {
            let regex = RegexBuilder::new(pattern)
                .case_insensitive(true)
                .build()
                .with_context(|| format!("无效的 host 正则 `{pattern}`"))?;
            Ok(Self::Regex(regex))
        } else {
            // Request hosts are normalized before matching; apply the same
            // canonicalization to non-regex rule patterns so trailing FQDN
            // dots or surrounding whitespace cannot silently create a rule
            // that never matches.
            let pattern = normalize_host(pattern);
            if pattern.is_empty() {
                anyhow::bail!("host 规则不能为空");
            }
            if pattern.contains('*') || pattern.contains('?') {
                let mut regex = String::from("^");
                for ch in pattern.chars() {
                    match ch {
                        '*' => regex.push_str(".*"),
                        '?' => regex.push('.'),
                        other => regex.push_str(&regex::escape(&other.to_string())),
                    }
                }
                regex.push('$');
                let regex = RegexBuilder::new(&regex)
                    .case_insensitive(true)
                    .build()
                    .with_context(|| format!("无效的 host 通配模式 `{pattern}`"))?;
                Ok(Self::Regex(regex))
            } else {
                Ok(Self::Exact(pattern))
            }
        }
    }

    fn matches(&self, host: &str) -> bool {
        match self {
            Self::Exact(expected) => expected == host,
            Self::Regex(regex) => regex.is_match(host),
        }
    }
}

#[derive(Debug)]
struct CompiledRule {
    rule: Rule,
    host: HostMatcher,
    path: Regex,
}

/// Immutable compiled rule table. Reloading swaps the whole table atomically.
#[derive(Debug)]
pub struct RuleSet {
    rules: Vec<CompiledRule>,
}

impl RuleSet {
    pub fn compile(rules: &[Rule]) -> Result<Self> {
        let mut compiled = Vec::with_capacity(rules.len());
        for rule in rules {
            let host = HostMatcher::compile(&rule.host)
                .with_context(|| format!("规则 `{}` 的 host 无效", rule.id))?;
            let path = Regex::new(&rule.path)
                .with_context(|| format!("规则 `{}` 的 path 正则无效: {}", rule.id, rule.path))?;
            if let Action::Redirect {
                to,
                status,
                headers,
            } = &rule.action
            {
                if !to.starts_with("http://") && !to.starts_with("https://") {
                    anyhow::bail!("规则 `{}` 的 redirect.to 必须是 http(s) URL 前缀", rule.id);
                }
                if !(300..400).contains(status) {
                    anyhow::bail!("规则 `{}` 的 redirect.status 必须是 3xx", rule.id);
                }
                validate_local_response_headers(
                    headers,
                    "redirect.headers",
                    "本地重定向固定使用 text/plain; charset=utf-8",
                    &["location"],
                )
                .with_context(|| format!("规则 `{}` 的 redirect.headers 无效", rule.id))?;
            }
            if let Action::RewriteHost {
                host,
                request_headers,
                response_headers,
                ..
            } = &rule.action
            {
                if host.trim().is_empty() {
                    anyhow::bail!("规则 `{}` 的 rewrite_host.host 不能为空", rule.id);
                }
                validate_header_edits(
                    request_headers,
                    PROTECTED_REQUEST_HEADERS,
                    "request_headers",
                )
                .with_context(|| format!("规则 `{}` 的 request_headers 无效", rule.id))?;
                validate_header_edits(
                    response_headers,
                    PROTECTED_RESPONSE_HEADERS,
                    "response_headers",
                )
                .with_context(|| format!("规则 `{}` 的 response_headers 无效", rule.id))?;
            }
            if let Action::Mock { headers, .. } = &rule.action {
                validate_local_response_headers(
                    headers,
                    "mock.headers",
                    "请使用 mock.content_type",
                    &[],
                )
                .with_context(|| format!("规则 `{}` 的 mock.headers 无效", rule.id))?;
            }
            if let Action::Block { headers, .. } = &rule.action {
                validate_local_response_headers(
                    headers,
                    "block.headers",
                    "本地阻断固定使用 text/plain; charset=utf-8",
                    &[],
                )
                .with_context(|| format!("规则 `{}` 的 block.headers 无效", rule.id))?;
            }
            compiled.push(CompiledRule {
                rule: rule.clone(),
                host,
                path,
            });
        }
        Ok(Self { rules: compiled })
    }

    /// Return the first enabled rule matching the normalized host and `path?query`.
    pub fn match_request(&self, host: &str, path_and_query: &str) -> Option<&Rule> {
        let host = normalize_host(host);
        self.rules
            .iter()
            .find(|compiled| {
                compiled.rule.enabled
                    && compiled.host.matches(&host)
                    && compiled.path.is_match(path_and_query)
            })
            .map(|compiled| &compiled.rule)
    }

    /// Only hosts with a non-Pass rule need TLS interception. Everything else stays an opaque tunnel.
    pub fn should_intercept(&self, host: &str) -> bool {
        let host = normalize_host(host);
        self.rules.iter().any(|compiled| {
            compiled.rule.enabled
                && compiled.rule.action.needs_interception()
                && compiled.host.matches(&host)
        })
    }

    /// Host patterns that may be decrypted, for display in the certificate centre.
    pub fn intercepted_host_patterns(&self) -> Vec<String> {
        let mut patterns = Vec::new();
        for compiled in &self.rules {
            if compiled.rule.enabled && compiled.rule.action.needs_interception() {
                let pattern = normalize_host_pattern(&compiled.rule.host);
                if !patterns.contains(&pattern) {
                    patterns.push(pattern);
                }
            }
        }
        patterns
    }

    /// Read-only configuration audit over enabled rules in evaluation order.
    ///
    /// This is deliberately conservative: it reports broad interception patterns,
    /// explicitly disabled upstream verification, and rules proven unreachable by an
    /// earlier enabled rule with the same host pattern and path scope. It does not
    /// execute traffic, rewrite rules, or attempt general regex inclusion proofs.
    pub fn audit(&self) -> Vec<RuleAuditFinding> {
        self.audit_report().findings
    }

    /// Audit with explicit work-budget metadata. Callers must surface
    /// `is_complete() == false`; a truncated report is not a clean audit.
    pub fn audit_report(&self) -> RuleAuditReport {
        let enabled_rules = self.rules.iter().filter(|item| item.rule.enabled).count();
        let mut findings = Vec::new();
        let mut pairs = 0usize;
        let mut rules_considered = 0usize;
        let mut truncated_by_pairs = false;
        for (index, compiled) in self.rules.iter().enumerate() {
            let rule = &compiled.rule;
            if !rule.enabled {
                continue;
            }
            let include_pairs =
                !truncated_by_pairs && rules_considered < crate::rule_audit::MAX_AUDIT_RULES;
            if include_pairs {
                rules_considered += 1;
            }

            if rule.action.needs_interception() && is_catch_all_host_pattern(&rule.host) {
                findings.push(RuleAuditFinding {
                    rule_id: rule.id.clone(),
                    kind: RuleAuditKind::CatchAllInterception,
                    message: format!(
                        "host `{}` 会匹配任意主机，而启用动作“{}”需要 TLS 拦截；运行代理后所有 HTTPS 主机都可能被本地 CA 解密。请收窄 host，或停用/改为直连放行。",
                        normalize_host_pattern(&rule.host),
                        rule.action.label()
                    ),
                });
            }

            if matches!(&rule.action, Action::RewriteHost { insecure: true, .. }) {
                findings.push(RuleAuditFinding {
                    rule_id: rule.id.clone(),
                    kind: RuleAuditKind::InsecureUpstream,
                    message: "rewrite_host.insecure = true 关闭了上游 TLS 证书校验；若该规则处理 HTTPS，上游连接无法发现证书异常并可能被篡改。建议仅临时排障，尽快恢复校验并收窄 host。".into(),
                });
            }

            if let Action::RewriteHost {
                request_headers, ..
            } = &rule.action
            {
                let sensitive = request_headers
                    .iter()
                    .filter(|(name, value)| {
                        value.as_deref().is_some_and(|value| !value.is_empty())
                            && matches!(
                                name.to_ascii_lowercase().as_str(),
                                "authorization" | "cookie" | "x-api-key" | "x-auth-token"
                            )
                    })
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>();
                if !sensitive.is_empty() {
                    findings.push(RuleAuditFinding {
                        rule_id: rule.id.clone(),
                        kind: RuleAuditKind::SensitiveRequestHeader,
                        message: format!(
                            "request_headers 为 {} 设置了静态敏感值；这些值会以明文保存在本机配置并发送到改写后的上游，可能泄露认证凭据。建议移除或仅在临时排查时使用，并限制配置文件权限；审计不会显示或记录具体值。",
                            sensitive.join("、")
                        ),
                    });
                }
            }

            if let Action::Redirect { to, .. } = &rule.action
                && Url::parse(to)
                    .is_ok_and(|url| !url.username().is_empty() || url.password().is_some())
            {
                findings.push(RuleAuditFinding {
                    rule_id: rule.id.clone(),
                    kind: RuleAuditKind::RedirectCredentials,
                    message: "redirect.to 在 URL 中内嵌了用户名/密码；生成的 Location 会把凭据发给匹配客户端，并可能进入浏览器历史或访问日志。请移除 URL 中的用户信息，改用不含凭据的镜像地址；审计不会显示具体值。".into(),
                });
            }

            if !include_pairs {
                continue;
            }
            // Conservative overlap/reachability analysis over earlier enabled
            // rules. Bounded by MAX_AUDIT_RULES and MAX_AUDIT_PAIRS to keep the
            // UI responsive; any truncation is reported to the caller.
            for earlier in self.rules[..index].iter().filter(|item| item.rule.enabled) {
                if pairs >= crate::rule_audit::MAX_AUDIT_PAIRS {
                    truncated_by_pairs = true;
                    break;
                }
                pairs += 1;
                use crate::rule_audit::OverlapVerdict::*;
                match crate::rule_audit::compare_rules(&earlier.rule, rule) {
                    Unreachable => {
                        findings.push(RuleAuditFinding {
                            rule_id: rule.id.clone(),
                            kind: RuleAuditKind::Shadowed,
                            message: format!(
                                "与更靠前的启用规则 `{}` 的 host 与 path 匹配范围存在包含关系；因首个同时命中的规则生效，本规则不会命中任何请求。可调整顺序、收窄前一条或停用其中之一。",
                                earlier.rule.id
                            ),
                        });
                        break;
                    }
                    PartialOverlap => findings.push(RuleAuditFinding {
                        rule_id: rule.id.clone(),
                        kind: RuleAuditKind::PartialOverlap,
                        message: format!(
                            "与更靠前的启用规则 `{}` 的 host 和 path 范围部分重叠：存在两者都能匹配的请求，但两者都不完全包含对方。两规则可能按请求不同交替命中，请确认优先级是否符合预期。",
                            earlier.rule.id
                        ),
                    }),
                    NeedsReview => findings.push(RuleAuditFinding {
                        rule_id: rule.id.clone(),
                        kind: RuleAuditKind::NeedsManualReview,
                        message: format!(
                            "与更靠前的启用规则 `{}` 的 host/path 可能重叠，但表达式过于复杂，无法静态证明；两者含相同字面片段。请人工检查 host/path 表达式与优先级，本提示不表示一定冲突。",
                            earlier.rule.id
                        ),
                    }),
                    NoFinding => {}
                }
            }
        }
        RuleAuditReport {
            findings,
            enabled_rules,
            rules_considered,
            pairs_examined: pairs,
            truncated_by_rules: enabled_rules > crate::rule_audit::MAX_AUDIT_RULES,
            truncated_by_pairs,
        }
    }
}

fn is_catch_all_host_pattern(pattern: &str) -> bool {
    let pattern = normalize_host_pattern(pattern);
    let pattern = pattern.as_str();
    if pattern.is_empty() {
        return false;
    }
    let is_glob_only = pattern
        .chars()
        .all(|character| matches!(character, '*' | '?'))
        && pattern.contains('*');
    is_glob_only
        || matches!(
            pattern,
            "^.*$" | "^.*" | "^.+$" | "^.+" | "^(.+)$" | "^(.*)$"
        )
}

const PROTECTED_REQUEST_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "proxy-connection",
    "proxy-authorization",
    "proxy-authenticate",
    "keep-alive",
    "te",
    "trailer",
    "upgrade",
    "expect",
    "http2-settings",
    "content-encoding",
    "sec-websocket-accept",
    "sec-websocket-extensions",
    "sec-websocket-key",
    "sec-websocket-protocol",
    "sec-websocket-version",
];

const PROTECTED_RESPONSE_HEADERS: &[&str] = &[
    "content-length",
    "transfer-encoding",
    "connection",
    "proxy-connection",
    "proxy-authorization",
    "proxy-authenticate",
    "keep-alive",
    "te",
    "trailer",
    "upgrade",
    "http2-settings",
    "content-encoding",
    "sec-websocket-accept",
    "sec-websocket-extensions",
    "sec-websocket-key",
    "sec-websocket-protocol",
    "sec-websocket-version",
];

fn validate_local_response_headers(
    headers: &BTreeMap<String, String>,
    label: &str,
    content_type_hint: &str,
    extra_protected: &[&str],
) -> Result<()> {
    for name in headers.keys() {
        if name.eq_ignore_ascii_case("content-type") {
            bail!("{label} 不允许设置受保护头 `{name}`；{content_type_hint}");
        }
        if extra_protected
            .iter()
            .any(|protected| name.eq_ignore_ascii_case(protected))
        {
            bail!("{label} 不允许设置受保护头 `{name}`");
        }
    }
    let edits = headers
        .iter()
        .map(|(name, value)| (name.clone(), Some(value.clone())))
        .collect::<BTreeMap<_, _>>();
    validate_header_edits(&edits, PROTECTED_RESPONSE_HEADERS, label)
}

fn validate_header_edits(
    edits: &BTreeMap<String, Option<String>>,
    protected: &[&str],
    label: &str,
) -> Result<()> {
    let mut seen = Vec::with_capacity(edits.len());
    for (name, value) in edits {
        if name.is_empty() || !name.bytes().all(is_header_name_byte) {
            anyhow::bail!("{label} 中的头名 `{name}` 不是有效的 HTTP token");
        }
        let lower = name.to_ascii_lowercase();
        if seen.contains(&lower) {
            anyhow::bail!("{label} 中的头名 `{name}` 存在大小写重复");
        }
        if protected.contains(&lower.as_str()) || lower.starts_with("sec-websocket-") {
            anyhow::bail!("{label} 不允许修改受保护头 `{name}`");
        }
        if let Some(value) = value
            && value
                .bytes()
                .any(|byte| byte != b'\t' && !(0x20..=0x7e).contains(&byte))
        {
            anyhow::bail!("{label} 中头 `{name}` 的值只能是可见 ASCII 或制表符，且不能含 CR/LF");
        }
        seen.push(lower);
    }
    Ok(())
}

fn is_header_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

pub(crate) fn is_regex_host_pattern(pattern: &str) -> bool {
    pattern.starts_with('^')
        || pattern.ends_with('$')
        || pattern.contains('(')
        || pattern.contains('[')
        || pattern.contains('|')
        || pattern.contains('\\')
}

/// Canonicalize a rule host pattern for matching, display and semantic
/// comparisons. Regex host patterns keep their original spelling (aside from
/// surrounding whitespace) because lowercasing or stripping dots inside a
/// regex could change its meaning.
pub(crate) fn normalize_host_pattern(pattern: &str) -> String {
    let pattern = pattern.trim();
    if is_regex_host_pattern(pattern) {
        pattern.to_string()
    } else {
        normalize_host(pattern)
    }
}

pub fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_rule(id: &str, host: &str, path: &str, action: Action) -> Rule {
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

    #[test]
    fn glob_host_and_path_regex_match_in_order() {
        let rules = vec![
            sample_rule(
                "release",
                "github.com",
                "^/[^/]+/[^/]+/releases/download/.+",
                Action::Redirect {
                    to: "https://mirror.example/https://github.com".into(),
                    status: 302,
                    headers: BTreeMap::new(),
                },
            ),
            sample_rule("all", "github.com", ".*", Action::Pass),
        ];
        let set = RuleSet::compile(&rules).unwrap();
        let matched = set
            .match_request("GITHUB.com.", "/o/r/releases/download/v1/a.zip?x=1")
            .unwrap();
        assert_eq!(matched.id, "release");
        assert_eq!(set.match_request("github.com", "/o/r").unwrap().id, "all");
        assert!(set.match_request("example.com", "/o/r").is_none());
    }

    #[test]
    fn wildcard_host_does_not_match_bare_domain() {
        let rules = vec![sample_rule("wild", "*.example.com", ".*", Action::Pass)];
        let set = RuleSet::compile(&rules).unwrap();
        assert!(set.match_request("api.example.com", "/").is_some());
        assert!(set.match_request("example.com", "/").is_none());
    }

    #[test]
    fn exact_and_glob_rule_host_patterns_use_request_host_normalization() {
        let rules = vec![
            sample_rule("exact", " Example.COM. ", ".*", Action::Pass),
            sample_rule("wildcard", " *.API.Example.COM. ", ".*", Action::Pass),
        ];
        let set = RuleSet::compile(&rules).unwrap();
        assert_eq!(set.match_request("Example.com.", "/").unwrap().id, "exact");
        assert_eq!(
            set.match_request("Sub.Api.Example.COM.", "/").unwrap().id,
            "wildcard"
        );
        assert!(set.match_request("api.example.com", "/").is_none());
        assert!(set.match_request("bare.example.com", "/").is_none());
        assert!(RuleSet::compile(&[sample_rule("dot-only", ".", ".*", Action::Pass)]).is_err());
    }

    #[test]
    fn normalized_host_patterns_flow_to_audit_display_and_template_deduplication() {
        let block = || Action::Block {
            status: 403,
            body: None,
            headers: BTreeMap::new(),
        };
        let shadowed = RuleSet::compile(&[
            sample_rule("first", "Example.COM.", ".*", Action::Pass),
            sample_rule("duplicate", "example.com", "^.*$", block()),
        ])
        .unwrap();
        let findings = shadowed.audit();
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].rule_id, "duplicate");
        assert_eq!(findings[0].kind, RuleAuditKind::Shadowed);

        let broad = RuleSet::compile(&[sample_rule("broad", "*.", ".*", block())]).unwrap();
        let findings = broad.audit();
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].kind, RuleAuditKind::CatchAllInterception);
        assert!(findings[0].message.contains("host `*`"));
        assert!(!findings[0].message.contains("host `*.`"));

        let display = RuleSet::compile(&[
            sample_rule("exact", "Example.COM.", ".*", block()),
            sample_rule("wild", "*.Example.COM.", ".*", block()),
            sample_rule("wild-duplicate", "*.example.com", ".*", block()),
        ])
        .unwrap();
        assert_eq!(
            display.intercepted_host_patterns(),
            vec!["example.com", "*.example.com"]
        );

        let template = RuleTemplate {
            key: "normalized-template",
            summary: "test",
            rule: sample_rule("template", "github.com", "/only", Action::Pass),
        };
        let existing = [sample_rule(
            "existing",
            "GitHub.COM.",
            "/only",
            Action::Pass,
        )];
        assert_eq!(template.existing_rule(&existing).unwrap().id, "existing");
        let regex = [sample_rule(
            "regex",
            r"^github\.com$",
            "/only",
            Action::Pass,
        )];
        assert!(template.existing_rule(&regex).is_none());
    }

    #[test]
    fn disabled_rules_are_ignored_for_matching_and_interception() {
        let mut rule = sample_rule("mock", "collector.example", ".*", Action::Pass);
        rule.enabled = false;
        let set = RuleSet::compile(&[rule]).unwrap();
        assert!(set.match_request("collector.example", "/").is_none());
        assert!(!set.should_intercept("collector.example"));
    }

    #[test]
    fn invalid_path_regex_is_reported_with_rule_id() {
        let rules = vec![sample_rule("bad", "example.com", "([", Action::Pass)];
        let error = RuleSet::compile(&rules).unwrap_err().to_string();
        assert!(error.contains("bad"));
    }

    fn header_edits(entries: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
        entries
            .iter()
            .map(|(name, value)| ((*name).to_string(), value.map(str::to_string)))
            .collect()
    }

    fn rewrite_action(
        request_headers: BTreeMap<String, Option<String>>,
        response_headers: BTreeMap<String, Option<String>>,
    ) -> Action {
        Action::RewriteHost {
            host: "origin.test".into(),
            port: None,
            sni: None,
            insecure: false,
            request_headers,
            response_headers,
        }
    }

    #[test]
    fn rewrite_host_accepts_safe_header_edits_and_old_config_defaults_empty() {
        let action = rewrite_action(
            header_edits(&[
                ("X-Added", Some("request-value")),
                ("User-Agent", Some("dev-sidecar-test")),
                ("X-Removed", None),
            ]),
            header_edits(&[("X-Frame-Options", Some("DENY")), ("Server", None)]),
        );
        let set = RuleSet::compile(&[sample_rule("headers", "origin.test", ".*", action)]).unwrap();
        let detail = set
            .match_request("origin.test", "/")
            .unwrap()
            .action
            .detail();
        assert!(detail.contains("请求头编辑 3 项"));
        assert!(detail.contains("响应头编辑 2 项"));

        let legacy: Action =
            serde_json::from_str(r#"{"type":"rewrite_host","host":"origin.test"}"#).unwrap();
        let Action::RewriteHost {
            request_headers,
            response_headers,
            ..
        } = legacy
        else {
            panic!("expected RewriteHost");
        };
        assert!(request_headers.is_empty());
        assert!(response_headers.is_empty());
    }

    #[test]
    fn rewrite_host_rejects_protected_request_and_response_headers() {
        for name in [
            "Host",
            "Content-Length",
            "Transfer-Encoding",
            "Connection",
            "Proxy-Connection",
            "Expect",
            "Upgrade",
            "Content-Encoding",
            "Sec-WebSocket-Key",
        ] {
            let action = rewrite_action(header_edits(&[(name, Some("x"))]), BTreeMap::new());
            let error = format!(
                "{:#}",
                RuleSet::compile(&[sample_rule("bad", "origin.test", ".*", action)]).unwrap_err()
            );
            assert!(error.contains("受保护头"), "{name}: {error}");
        }
        for name in [
            "Content-Length",
            "Transfer-Encoding",
            "Connection",
            "Keep-Alive",
            "Trailer",
            "Content-Encoding",
            "Sec-WebSocket-Accept",
        ] {
            let action = rewrite_action(BTreeMap::new(), header_edits(&[(name, None)]));
            let error = format!(
                "{:#}",
                RuleSet::compile(&[sample_rule("bad", "origin.test", ".*", action)]).unwrap_err()
            );
            assert!(error.contains("受保护头"), "{name}: {error}");
        }
    }

    #[test]
    fn rewrite_host_rejects_invalid_header_names_values_and_case_duplicates() {
        for (edits, expected) in [
            (
                header_edits(&[("X Bad", Some("x"))]),
                "不是有效的 HTTP token",
            ),
            (
                header_edits(&[("X-Test\r\nInjected", Some("x"))]),
                "不是有效的 HTTP token",
            ),
            (
                header_edits(&[("X-Test", Some("ok\r\nX-Inject: yes"))]),
                "可见 ASCII",
            ),
            (header_edits(&[("X-Test", Some("中文"))]), "可见 ASCII"),
            (header_edits(&[("", Some("x"))]), "不是有效的 HTTP token"),
            (
                header_edits(&[("X-Test", Some("a")), ("x-test", Some("b"))]),
                "大小写重复",
            ),
        ] {
            let action = rewrite_action(edits, BTreeMap::new());
            let error = format!(
                "{:#}",
                RuleSet::compile(&[sample_rule("bad", "origin.test", ".*", action)]).unwrap_err()
            );
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn audit_reports_no_findings_for_the_builtin_default_rules() {
        let config: crate::config::Config =
            serde_json::from_str(include_str!("../resources/default-config.json")).unwrap();
        let set = RuleSet::compile(&config.rules).unwrap();
        let findings = set.audit();
        assert!(findings.is_empty(), "{findings:?}");
    }

    #[test]
    fn audit_flags_enabled_catch_all_interception_but_not_pass_or_disabled() {
        for host in [
            "*", "**", "?*", "^.*$", "^.*", "^.+$", "^.+", "^(.+)$", "^(.*)$",
        ] {
            let rule = sample_rule(
                "broad",
                host,
                "/only-a-narrow-path",
                Action::Redirect {
                    to: "https://mirror.example".into(),
                    status: 302,
                    headers: BTreeMap::new(),
                },
            );
            let set = RuleSet::compile(&[rule]).unwrap();
            assert!(set.should_intercept("unrelated.example"), "{host}");
            let findings = set.audit();
            assert_eq!(findings.len(), 1, "{host}: {findings:?}");
            assert_eq!(findings[0].rule_id, "broad");
            assert_eq!(findings[0].kind, RuleAuditKind::CatchAllInterception);
            assert!(findings[0].message.contains("所有 HTTPS 主机"));
        }

        let pass = RuleSet::compile(&[sample_rule("allow-all", "*", ".*", Action::Pass)]).unwrap();
        assert!(pass.audit().is_empty());

        let mut disabled = sample_rule(
            "disabled-broad",
            "*",
            ".*",
            Action::Block {
                status: 403,
                body: None,
                headers: BTreeMap::new(),
            },
        );
        disabled.enabled = false;
        let set = RuleSet::compile(&[disabled]).unwrap();
        assert!(!set.should_intercept("unrelated.example"));
        assert!(set.audit().is_empty());

        let scoped = RuleSet::compile(&[sample_rule(
            "subdomains-only",
            "*.example.com",
            ".*",
            Action::Mock {
                status: 200,
                content_type: "text/plain".into(),
                body: "ok".into(),
                headers: BTreeMap::new(),
            },
        )])
        .unwrap();
        assert!(scoped.audit().is_empty());
    }

    #[test]
    fn audit_flags_insecure_upstream_rewrites() {
        let mut action = rewrite_action(BTreeMap::new(), BTreeMap::new());
        if let Action::RewriteHost { insecure, .. } = &mut action {
            *insecure = true;
        }
        let set =
            RuleSet::compile(&[sample_rule("skip-verify", "origin.test", ".*", action)]).unwrap();
        let findings = set.audit();
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].rule_id, "skip-verify");
        assert_eq!(findings[0].kind, RuleAuditKind::InsecureUpstream);
        assert!(findings[0].message.contains("关闭了上游 TLS 证书校验"));
    }

    #[test]
    fn audit_flags_only_later_rules_provably_shadowed_by_an_enabled_rule() {
        let redirect = || Action::Redirect {
            to: "https://mirror.example".into(),
            status: 302,
            headers: BTreeMap::new(),
        };
        let mut disabled_duplicate =
            sample_rule("disabled-duplicate", "example.com", "/api/.*", redirect());
        disabled_duplicate.enabled = false;
        let rules = vec![
            sample_rule("first", "example.com", "/api/.*", Action::Pass),
            sample_rule("duplicate", "example.com", "/api/.*", redirect()),
            sample_rule("different-pattern", "example.com", "^/api/.*$", redirect()),
            disabled_duplicate,
            sample_rule("catch-all-path", "other.test", ".*", Action::Pass),
            sample_rule("catch-all-path-duplicate", "other.test", "^.*$", redirect()),
            {
                let mut rule = sample_rule("disabled-first", "order.test", "/x", Action::Pass);
                rule.enabled = false;
                rule
            },
            sample_rule("enabled-second", "order.test", "/x", redirect()),
        ];
        let set = RuleSet::compile(&rules).unwrap();
        let findings = set.audit();
        assert_eq!(findings.len(), 2, "{findings:?}");
        assert!(
            findings
                .iter()
                .all(|finding| finding.kind == RuleAuditKind::Shadowed)
        );
        assert_eq!(findings[0].rule_id, "duplicate");
        assert!(findings[0].message.contains("`first`"));
        assert_eq!(findings[1].rule_id, "catch-all-path-duplicate");
        assert!(findings[1].message.contains("`catch-all-path`"));

        assert_eq!(
            set.match_request("example.com", "/api/x").unwrap().id,
            "first"
        );
        assert_eq!(
            set.match_request("order.test", "/x").unwrap().id,
            "enabled-second"
        );
        assert_eq!(
            set.match_request("other.test", "/").unwrap().id,
            "catch-all-path"
        );
    }

    #[test]
    fn mock_static_headers_default_empty_and_show_in_detail() {
        let old_config = r#"{
            "id": "old-mock",
            "name": "旧 Mock",
            "host": "mock.test",
            "path": "^/old$",
            "action": { "type": "mock", "status": 200, "body": "ok" }
        }"#;
        let old: Rule = serde_json::from_str(old_config).unwrap();
        let Action::Mock { headers, .. } = &old.action else {
            panic!("expected mock action");
        };
        assert!(headers.is_empty());
        assert!(!old.action.detail().contains("自定义响应头"));

        let headers = BTreeMap::from([
            ("Access-Control-Allow-Origin".into(), "*".into()),
            ("Cache-Control".into(), "no-store".into()),
        ]);
        let rule = sample_rule(
            "cors-mock",
            "mock.test",
            "^/api$",
            Action::Mock {
                status: 200,
                content_type: "application/json".into(),
                body: "{\"ok\":true}".into(),
                headers,
            },
        );
        let set = RuleSet::compile(&[rule]).unwrap();
        let detail = set
            .match_request("mock.test", "/api")
            .unwrap()
            .action
            .detail();
        assert!(
            detail.contains("200 · application/json · 11 字节"),
            "{detail}"
        );
        assert!(detail.contains("自定义响应头 2 项"), "{detail}");
    }

    #[test]
    fn mock_static_headers_reject_protected_headers_injection_and_case_duplicates() {
        let make_headers = |entries: &[(&str, &str)]| {
            entries
                .iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
                .collect::<BTreeMap<_, _>>()
        };
        let compile_error = |headers: BTreeMap<String, String>| {
            let action = Action::Mock {
                status: 200,
                content_type: "text/plain".into(),
                body: "ok".into(),
                headers,
            };
            format!(
                "{:#}",
                RuleSet::compile(&[sample_rule("bad-mock", "mock.test", ".*", action)])
                    .unwrap_err()
            )
        };
        for protected in [
            "Content-Length",
            "Transfer-Encoding",
            "Connection",
            "Proxy-Connection",
            "Keep-Alive",
            "TE",
            "Trailer",
            "Upgrade",
            "HTTP2-Settings",
            "Content-Encoding",
            "Proxy-Authenticate",
            "Sec-WebSocket-Accept",
        ] {
            let error = compile_error(make_headers(&[(protected, "value")]));
            assert!(error.contains("受保护头"), "{protected}: {error}");
            assert!(error.contains("bad-mock"), "{protected}: {error}");
        }
        let content_type = compile_error(make_headers(&[("content-type", "text/html")]));
        assert!(content_type.contains("mock.content_type"), "{content_type}");
        for (headers, expected) in [
            (
                make_headers(&[("X-Test\r\nInjected", "x")]),
                "不是有效的 HTTP token",
            ),
            (
                make_headers(&[("X-Test", "ok\r\nX-Inject: yes")]),
                "可见 ASCII",
            ),
            (make_headers(&[("X-Test", "中文")]), "可见 ASCII"),
            (make_headers(&[("", "x")]), "不是有效的 HTTP token"),
            (
                make_headers(&[("X-Test", "a"), ("x-test", "b")]),
                "大小写重复",
            ),
        ] {
            let error = compile_error(headers);
            assert!(error.contains(expected), "{error}");
            assert!(error.contains("bad-mock"), "{error}");
        }
    }

    #[test]
    fn redirect_and_block_headers_default_empty_and_show_in_detail() {
        let old_redirect: Rule = serde_json::from_str(
            r#"{"id":"old-redirect","name":"旧重定向","host":"example.test","action":{"type":"redirect","to":"https://mirror.example"}}"#,
        )
        .unwrap();
        let old_block: Rule = serde_json::from_str(
            r#"{"id":"old-block","name":"旧阻断","host":"example.test","action":{"type":"block","status":403,"body":"no"}}"#,
        )
        .unwrap();
        for rule in [&old_redirect, &old_block] {
            assert!(!rule.action.detail().contains("自定义响应头"));
        }
        let Action::Redirect { headers, .. } = &old_redirect.action else {
            panic!("expected redirect");
        };
        assert!(headers.is_empty());
        let Action::Block { headers, .. } = &old_block.action else {
            panic!("expected block");
        };
        assert!(headers.is_empty());

        let headers = BTreeMap::from([
            ("Cache-Control".into(), "no-store".into()),
            ("X-Local".into(), "redirect".into()),
        ]);
        let redirect = sample_rule(
            "redirect-headers",
            "example.test",
            ".*",
            Action::Redirect {
                to: "https://mirror.example".into(),
                status: 302,
                headers,
            },
        );
        let set = RuleSet::compile(&[redirect]).unwrap();
        let detail = set
            .match_request("example.test", "/")
            .unwrap()
            .action
            .detail();
        assert!(detail.contains("302 → https://mirror.example"), "{detail}");
        assert!(detail.contains("自定义响应头 2 项"), "{detail}");

        let block = sample_rule(
            "block-headers",
            "example.test",
            ".*",
            Action::Block {
                status: 403,
                body: None,
                headers: BTreeMap::from([("Retry-After".into(), "60".into())]),
            },
        );
        let set = RuleSet::compile(&[block]).unwrap();
        let detail = set
            .match_request("example.test", "/")
            .unwrap()
            .action
            .detail();
        assert!(detail.contains("本地返回 403"), "{detail}");
        assert!(detail.contains("自定义响应头 1 项"), "{detail}");
    }

    #[test]
    fn redirect_and_block_headers_reject_reserved_and_invalid_fields() {
        let headers = |entries: &[(&str, &str)]| {
            entries
                .iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
                .collect::<BTreeMap<String, String>>()
        };
        for (name, expected) in [
            ("Content-Type", "受保护头"),
            ("Location", "受保护头"),
            ("Content-Length", "受保护头"),
            ("Transfer-Encoding", "受保护头"),
            ("Connection", "受保护头"),
            ("Content-Encoding", "受保护头"),
            ("Upgrade", "受保护头"),
            ("Sec-WebSocket-Accept", "受保护头"),
            ("X-Test\r\nInjected", "不是有效的 HTTP token"),
            ("X-Test", "可见 ASCII"),
        ] {
            let value = if name == "X-Test" { "中文" } else { "value" };
            let action = Action::Redirect {
                to: "https://mirror.example".into(),
                status: 302,
                headers: headers(&[(name, value)]),
            };
            let error = format!(
                "{:#}",
                RuleSet::compile(&[sample_rule("bad-redirect", "example.test", ".*", action)])
                    .unwrap_err()
            );
            assert!(error.contains(expected), "{name}: {error}");
            assert!(error.contains("bad-redirect"), "{name}: {error}");
            assert!(error.contains("redirect.headers"), "{name}: {error}");
        }

        for (name, expected) in [
            ("Content-Type", "block.headers"),
            ("Content-Length", "受保护头"),
            ("Transfer-Encoding", "受保护头"),
            ("Connection", "受保护头"),
            ("Upgrade", "受保护头"),
            ("X-Test", "大小写重复"),
        ] {
            let map = if name == "X-Test" {
                headers(&[("X-Test", "a"), ("x-test", "b")])
            } else {
                headers(&[(name, "value")])
            };
            let action = Action::Block {
                status: 403,
                body: None,
                headers: map,
            };
            let error = format!(
                "{:#}",
                RuleSet::compile(&[sample_rule("bad-block", "example.test", ".*", action)])
                    .unwrap_err()
            );
            assert!(error.contains(expected), "{name}: {error}");
            assert!(error.contains("bad-block"), "{name}: {error}");
        }
    }

    #[test]
    fn audit_flags_static_sensitive_request_headers_without_leaking_values() {
        let action = rewrite_action(
            header_edits(&[
                ("Authorization", Some("Bearer TOP-SECRET-TOKEN")),
                ("Cookie", Some("session=COOKIE-SECRET")),
                ("X-API-Key", Some("KEY-SECRET")),
                ("X-Auth-Token", Some("AUTH-SECRET")),
                ("X-Trace", Some("trace-safe")),
                ("X-Removed", None),
            ]),
            BTreeMap::new(),
        );
        let set = RuleSet::compile(&[sample_rule(
            "credential-headers",
            "origin.test",
            ".*",
            action,
        )])
        .unwrap();
        let findings = set.audit();
        assert_eq!(findings.len(), 1, "{findings:?}");
        let finding = &findings[0];
        assert_eq!(finding.kind, RuleAuditKind::SensitiveRequestHeader);
        assert!(finding.kind.is_security());
        assert_eq!(finding.kind.label(), "静态敏感请求头");
        for expected in ["Authorization", "Cookie", "X-API-Key", "X-Auth-Token"] {
            assert!(
                finding.message.contains(expected),
                "{expected}: {}",
                finding.message
            );
        }
        assert!(!finding.message.contains("X-Trace"));
        assert!(!finding.message.contains("X-Removed"));
        for secret in [
            "TOP-SECRET-TOKEN",
            "COOKIE-SECRET",
            "KEY-SECRET",
            "AUTH-SECRET",
            "session=",
            "Bearer ",
            "trace-safe",
        ] {
            assert!(
                !finding.message.contains(secret),
                "{secret}: {}",
                finding.message
            );
        }

        let safe = rewrite_action(
            header_edits(&[("X-Trace", Some("trace-safe")), ("Authorization", None)]),
            BTreeMap::new(),
        );
        let set =
            RuleSet::compile(&[sample_rule("safe-headers", "origin.test", ".*", safe)]).unwrap();
        assert!(set.audit().is_empty());
    }

    #[test]
    fn audit_flags_redirect_userinfo_without_leaking_credentials() {
        let action = Action::Redirect {
            to: "https://mirror-user:MIRROR-PASS-SECRET@mirror.example/github.com".into(),
            status: 302,
            headers: BTreeMap::new(),
        };
        let set = RuleSet::compile(&[sample_rule(
            "credential-redirect",
            "origin.test",
            ".*",
            action,
        )])
        .unwrap();
        let findings = set.audit();
        assert_eq!(findings.len(), 1, "{findings:?}");
        let finding = &findings[0];
        assert_eq!(finding.kind, RuleAuditKind::RedirectCredentials);
        assert!(finding.kind.is_security());
        assert_eq!(finding.kind.label(), "重定向含凭据");
        assert!(finding.message.contains("内嵌了用户名/密码"));
        assert!(finding.message.contains("不会显示具体值"));
        assert!(!finding.message.contains("mirror-user"));
        assert!(!finding.message.contains("MIRROR-PASS-SECRET"));

        let safe = Action::Redirect {
            to: "https://mirror.example/github.com?ref=STATIC-VALUE".into(),
            status: 302,
            headers: BTreeMap::new(),
        };
        let set =
            RuleSet::compile(&[sample_rule("safe-redirect", "origin.test", ".*", safe)]).unwrap();
        assert!(set.audit().is_empty());
    }

    #[test]
    fn rule_templates_are_static_valid_and_instantiate_disabled_unique_rules() {
        let templates = rule_templates();
        assert!(templates.len() >= 9, "expected built-in templates");
        let mut keys = std::collections::BTreeSet::new();
        for template in &templates {
            assert!(keys.insert(template.key), "duplicate key {}", template.key);
            assert_eq!(template.rule.id.as_str(), template.key);
            assert!(!template.rule.enabled);
            assert_eq!(template.rule.description.as_str(), template.summary);
            let mut enabled = template.rule.clone();
            enabled.enabled = true;
            let set = RuleSet::compile(&[enabled]).unwrap_or_else(|error| {
                panic!("template {} must compile: {error:#}", template.key)
            });
            let findings = set.audit();
            assert!(
                findings.is_empty(),
                "template {} unexpectedly flags {:?}",
                template.key,
                findings
            );
        }

        let release = &templates[0];
        assert!(release.existing_rule(&[]).is_none());
        let existing = vec![release.rule.clone()];
        assert_eq!(
            release
                .existing_rule(&existing)
                .map(|rule| rule.id.as_str()),
            Some(release.key)
        );
        let added = release.instantiate(&existing);
        assert_eq!(added.id, "github-release-mirror-2");
        assert!(!added.enabled);
        assert_eq!(added.action, release.rule.action);

        let mut rules = existing;
        rules.push(added);
        assert_eq!(release.instantiate(&rules).id, "github-release-mirror-3");

        let same_id_different_rule = vec![Rule {
            id: "github-release-mirror".into(),
            name: "custom".into(),
            description: String::new(),
            enabled: true,
            host: "other.test".into(),
            path: ".*".into(),
            action: Action::Pass,
        }];
        assert!(release.existing_rule(&same_id_different_rule).is_none());
        assert_eq!(
            release.instantiate(&same_id_different_rule).id,
            "github-release-mirror-2"
        );
    }

    #[test]
    fn xget_templates_are_disabled_static_examples_for_scoped_github_downloads() {
        let templates = rule_templates();
        for (key, expected_path, matched_path) in [
            (
                "xget-github-release-example",
                r"^/[^/]+/[^/]+/releases/(?:latest/)?download/.+",
                "/owner/repo/releases/download/v1/asset.zip",
            ),
            (
                "xget-github-archive-example",
                r"^/[^/]+/[^/]+/archive/.+\.(zip|tar\.gz)$",
                "/owner/repo/archive/refs/heads/main.tar.gz",
            ),
        ] {
            let template = templates
                .iter()
                .find(|template| template.key == key)
                .unwrap_or_else(|| panic!("missing Xget template {key}"));
            assert!(!template.rule.enabled);
            assert_eq!(template.rule.host, "github.com");
            assert_eq!(template.rule.path, expected_path);
            match &template.rule.action {
                Action::Redirect { to, status, .. } => {
                    assert_eq!(to, "https://xget.xi-xu.me/gh");
                    assert_eq!(*status, 302);
                }
                other => panic!("unexpected Xget action: {other:?}"),
            }
            let mut enabled = template.rule.clone();
            enabled.enabled = true;
            let set = RuleSet::compile(&[enabled]).unwrap();
            assert_eq!(
                set.match_request("github.com", matched_path)
                    .map(|rule| rule.id.as_str()),
                Some(key)
            );
            assert!(
                set.match_request("github.com", "/owner/repo/issues")
                    .is_none()
            );
            assert!(
                set.match_request("raw.githubusercontent.com", "/owner/repo/main/README.md")
                    .is_none()
            );
        }
    }

    #[test]
    fn release_templates_also_cover_latest_download_paths() {
        for key in ["github-release-mirror", "xget-github-release-example"] {
            let template = rule_templates()
                .into_iter()
                .find(|template| template.key == key)
                .unwrap_or_else(|| panic!("missing release template {key}"));
            let mut rule = template.rule;
            rule.enabled = true;
            let set = RuleSet::compile(&[rule]).unwrap();
            assert_eq!(
                set.match_request(
                    "github.com",
                    "/owner/repo/releases/latest/download/asset.zip"
                )
                .map(|rule| rule.id.as_str()),
                Some(key)
            );
            assert!(
                set.match_request("github.com", "/owner/repo/releases/latest")
                    .is_none()
            );
        }
    }

    #[test]
    fn audit_report_shows_work_budgets_and_completeness() {
        let small = RuleSet::compile(&[
            sample_rule("one", "one.test", ".*", Action::Pass),
            sample_rule("two", "two.test", ".*", Action::Pass),
        ])
        .unwrap();
        let report = small.audit_report();
        assert_eq!(report.enabled_rules, 2);
        assert_eq!(report.rules_considered, 2);
        assert_eq!(report.pairs_examined, 1);
        assert!(report.is_complete());
        assert!(report.findings.is_empty());

        let rules = (0..=crate::rule_audit::MAX_AUDIT_RULES)
            .map(|index| {
                sample_rule(
                    &format!("rule-{index}"),
                    &format!("host-{index}.test"),
                    ".*",
                    Action::Pass,
                )
            })
            .collect::<Vec<_>>();
        let large = RuleSet::compile(&rules).unwrap();
        let report = large.audit_report();
        assert_eq!(report.enabled_rules, crate::rule_audit::MAX_AUDIT_RULES + 1);
        assert!(report.rules_considered < report.enabled_rules);
        assert!(report.rules_considered > 0);
        assert_eq!(report.pairs_examined, crate::rule_audit::MAX_AUDIT_PAIRS);
        assert!(report.truncated_by_rules);
        assert!(report.truncated_by_pairs);
        assert!(!report.is_complete());
        assert!(report.findings.is_empty());
        assert!(large.audit().is_empty());

        let medium = RuleSet::compile(
            &(0..160)
                .map(|index| {
                    sample_rule(
                        &format!("medium-{index}"),
                        &format!("medium-{index}.test"),
                        ".*",
                        Action::Pass,
                    )
                })
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let report = medium.audit_report();
        assert_eq!(report.pairs_examined, crate::rule_audit::MAX_AUDIT_PAIRS);
        assert!(!report.truncated_by_rules);
        assert!(report.truncated_by_pairs);
        assert!(!report.is_complete());
        assert!(report.rules_considered < report.enabled_rules);
    }
}
