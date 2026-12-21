use anyhow::{Context, Result};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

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
    },
    /// Reject locally.
    Block {
        #[serde(default = "default_block_status")]
        status: u16,
        #[serde(default)]
        body: Option<String>,
    },
    /// Return a synthetic response without contacting the upstream.
    Mock {
        #[serde(default = "default_mock_status")]
        status: u16,
        #[serde(default = "default_content_type")]
        content_type: String,
        #[serde(default)]
        body: String,
    },
    /// Explicitly tunnel/forward without modification.
    Pass,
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
            Self::Redirect { to, status } => format!("{status} → {to}"),
            Self::RewriteHost {
                host,
                port,
                sni,
                insecure,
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
                detail
            }
            Self::Block { status, .. } => format!("本地返回 {status}"),
            Self::Mock {
                status,
                content_type,
                body,
            } => format!("{status} · {content_type} · {} 字节", body.len()),
            Self::Pass => "原样转发".into(),
        }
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
        let is_regex = pattern.starts_with('^')
            || pattern.ends_with('$')
            || pattern.contains('(')
            || pattern.contains('[')
            || pattern.contains('|')
            || pattern.contains('\\');
        if is_regex {
            let regex = RegexBuilder::new(pattern)
                .case_insensitive(true)
                .build()
                .with_context(|| format!("无效的 host 正则 `{pattern}`"))?;
            Ok(Self::Regex(regex))
        } else if pattern.contains('*') || pattern.contains('?') {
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
            Ok(Self::Exact(pattern.to_ascii_lowercase()))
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
            if let Action::Redirect { to, status } = &rule.action {
                if !to.starts_with("http://") && !to.starts_with("https://") {
                    anyhow::bail!("规则 `{}` 的 redirect.to 必须是 http(s) URL 前缀", rule.id);
                }
                if !(300..400).contains(status) {
                    anyhow::bail!("规则 `{}` 的 redirect.status 必须是 3xx", rule.id);
                }
            }
            if let Action::RewriteHost { host, .. } = &rule.action
                && host.trim().is_empty()
            {
                anyhow::bail!("规则 `{}` 的 rewrite_host.host 不能为空", rule.id);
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
            if compiled.rule.enabled
                && compiled.rule.action.needs_interception()
                && !patterns.contains(&compiled.rule.host)
            {
                patterns.push(compiled.rule.host.clone());
            }
        }
        patterns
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
}
