//! Safe, local-only converter from upstream JSON5 "intercepts" rules into the
//! native `Rule` schema. It never fetches remote content and never executes
//! scripts: the only source is text supplied by the caller (a local file or a
//! clipboard paste). Everything that cannot be proven static is rejected with
//! a reason; rejected entries never become rules and never reach the config.

use std::{collections::BTreeMap, thread};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::rules::{Action, Rule, unique_rule_id};

/// Upper bound for imported text, to keep the recursive JSON5 parser bounded.
pub const MAX_IMPORT_BYTES: usize = 512 * 1024;
/// Upper bound for accepted rules from a single import.
pub const MAX_IMPORT_RULES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportFindingKind {
    Accepted,
    Rejected,
    /// A top-level section that is not an intercept rule and was not imported.
    Skipped,
}

impl ImportFindingKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Accepted => "已接受",
            Self::Rejected => "已拒绝",
            Self::Skipped => "已跳过",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportFinding {
    pub kind: ImportFindingKind,
    /// Host pattern from the upstream config, or a section name for `Skipped`.
    pub subject: String,
    /// Path pattern from the upstream config; empty for section-level findings.
    pub path: String,
    /// Native rule id assigned to an accepted rule.
    pub rule_id: Option<String>,
    /// Human-readable reason. Never contains values of rejected/restricted fields.
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImportOutcome {
    /// Native rules ready for user review. All are disabled.
    pub rules: Vec<Rule>,
    pub findings: Vec<ImportFinding>,
}

impl ImportOutcome {
    pub fn accepted_count(&self) -> usize {
        self.rules.len()
    }

    pub fn rejected_count(&self) -> usize {
        self.findings
            .iter()
            .filter(|finding| finding.kind == ImportFindingKind::Rejected)
            .count()
    }
}

/// Parse JSON5 on a dedicated large stack (the pest based parser is recursive
/// and can exhaust the default Windows debug thread stack).
fn parse_json5(text: &str) -> std::result::Result<Value, String> {
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        return Ok(value);
    }
    let owned = text.to_owned();
    let handle = thread::Builder::new()
        .name("ds-rule-import-json5".into())
        .stack_size(64 * 1024 * 1024)
        .spawn(move || json5::from_str::<Value>(&owned).map_err(|error| error.to_string()))
        .map_err(|error| format!("无法创建 JSON5 解析线程: {error}"))?;
    match handle.join() {
        Ok(result) => result,
        Err(_) => Err("JSON5 解析线程异常终止（配置可能过于复杂）".into()),
    }
}

fn reject(findings: &mut Vec<ImportFinding>, subject: &str, path: &str, reason: &str) {
    findings.push(ImportFinding {
        kind: ImportFindingKind::Rejected,
        subject: subject.to_string(),
        path: path.to_string(),
        rule_id: None,
        reason: reason.to_string(),
    });
}

/// Only accept static URL text. Upstream uses `${...}` placeholders, regex
/// replacement and `replace` keys; none of them are expressible natively.
fn static_target(value: &str) -> bool {
    !value.is_empty()
        && !value.contains('$')
        && !value.contains(char::is_whitespace)
        && !value.contains('\r')
        && !value.contains('\n')
}

fn redirect_action(
    subject: &str,
    path: &str,
    raw: &str,
    findings: &mut Vec<ImportFinding>,
) -> Option<Action> {
    if !static_target(raw) {
        reject(
            findings,
            subject,
            path,
            "redirect 含有动态占位符、空白或换行，无法静态转换",
        );
        return None;
    }
    let candidate = if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.to_string()
    } else {
        // Upstream allows scheme-less mirror prefixes; prefix https:// so the
        // result is a fully qualified, statically validated URL.
        format!("https://{raw}")
    };
    let parsed = match url::Url::parse(&candidate) {
        Ok(parsed) => parsed,
        Err(_) => {
            reject(findings, subject, path, "redirect 不是可解析的 http(s) URL");
            return None;
        }
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        reject(
            findings,
            subject,
            path,
            "redirect 内嵌用户名/密码，拒绝导入（请在界面手工检查）",
        );
        return None;
    }
    if parsed.host_str().is_none() {
        reject(findings, subject, path, "redirect 缺少主机名");
        return None;
    }
    Some(Action::Redirect {
        to: candidate,
        status: 302,
        headers: BTreeMap::new(),
    })
}

fn rewrite_action(
    subject: &str,
    path: &str,
    raw: &str,
    findings: &mut Vec<ImportFinding>,
) -> Option<Action> {
    if !static_target(raw) {
        reject(
            findings,
            subject,
            path,
            "proxy 含有动态占位符、空白或换行，无法静态转换",
        );
        return None;
    }
    let candidate = format!("https://{raw}");
    let parsed = match url::Url::parse(&candidate) {
        Ok(parsed) => parsed,
        Err(_) => {
            reject(findings, subject, path, "proxy 不是可解析的主机/端口");
            return None;
        }
    };
    if parsed.path() != "/" || parsed.query().is_some() || parsed.fragment().is_some() {
        reject(
            findings,
            subject,
            path,
            "proxy 只能包含静态主机与可选端口，不能包含路径、查询串或片段",
        );
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        reject(findings, subject, path, "proxy 内嵌用户名/密码，拒绝导入");
        return None;
    }
    let Some(host) = parsed.host_str() else {
        reject(findings, subject, path, "proxy 缺少主机名");
        return None;
    };
    if host.is_empty() {
        reject(findings, subject, path, "proxy 主机名为空");
        return None;
    }
    Some(Action::RewriteHost {
        host: host.to_string(),
        port: parsed.port(),
        sni: None,
        insecure: false,
        request_headers: BTreeMap::new(),
        response_headers: BTreeMap::new(),
    })
}

/// Keys that are explicitly refused. Reasons only mention the key name, never
/// its value, so restricted URLs/scripts cannot leak through the UI preview.
fn refusal_reason(key: &str) -> &'static str {
    match key {
        "script" | "tampermonkeyScript" => "包含脚本字段，本应用不在代理内执行 JS，拒绝导入",
        "sni" => "包含 SNI 改写，可能改变证书身份边界，拒绝导入",
        "unVerifySsl" | "rejectUnauthorized" => "包含关闭上游证书校验的字段，拒绝导入",
        "replace" | "requestReplace" | "responseReplace" => {
            "包含动态头/内容替换，无法静态验证，拒绝导入"
        }
        "exclusions" | "cache" | "success" | "abort" | "reject" => {
            "该动作字段没有可证明等价的静态映射，拒绝导入"
        }
        _ => "未知的拦截字段，拒绝导入（不静默丢弃）",
    }
}

fn convert_entry(
    subject: &str,
    path: &str,
    entry: &Value,
    existing_rules: &[Rule],
    staged_rules: &[Rule],
    findings: &mut Vec<ImportFinding>,
) -> Option<Rule> {
    let table = match entry.as_object() {
        Some(table) => table,
        None => {
            reject(findings, subject, path, "拦截规则不是对象");
            return None;
        }
    };

    // Reject restricted keys first; never echo their values.
    let mut blocked = false;
    for key in table.keys() {
        if matches!(key.as_str(), "desc" | "redirect" | "proxy") {
            continue;
        }
        reject(findings, subject, path, refusal_reason(key));
        blocked = true;
    }
    if blocked {
        return None;
    }

    let has_redirect = table.contains_key("redirect");
    let has_proxy = table.contains_key("proxy");
    if has_redirect && has_proxy {
        reject(
            findings,
            subject,
            path,
            "同时包含 redirect 与 proxy，无法静态确定动作",
        );
        return None;
    }
    if !has_redirect && !has_proxy {
        reject(
            findings,
            subject,
            path,
            "没有可静态映射的 redirect/proxy 动作",
        );
        return None;
    }

    let action = if has_redirect {
        let raw = table["redirect"].as_str().unwrap_or_default();
        redirect_action(subject, path, raw, findings)?
    } else {
        let raw = table["proxy"].as_str().unwrap_or_default();
        rewrite_action(subject, path, raw, findings)?
    };

    let description = table
        .get("desc")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let base_id = format!(
        "import-{}-{}",
        sanitize_id_part(subject),
        sanitize_id_part(path)
    );
    let all_rules: Vec<Rule> = existing_rules
        .iter()
        .chain(staged_rules.iter())
        .cloned()
        .collect();
    let id = unique_rule_id(&base_id, &all_rules);

    let candidate = Rule {
        id: id.clone(),
        name: format!("导入：{subject}"),
        description: if description.is_empty() {
            "由本地 JSON5 配置导入；默认停用，请审查后再启用".to_string()
        } else {
            // desc comes from an untrusted local file; keep it bounded and
            // never allow newlines into configuration text.
            let trimmed: String = description
                .chars()
                .take(200)
                .filter(|ch| *ch != '\r' && *ch != '\n')
                .collect();
            format!("{trimmed}（本地导入，默认停用）")
        },
        enabled: false,
        host: subject.to_string(),
        path: path.to_string(),
        action,
    };

    // Validate the rule in isolation before staging it.
    if let Err(error) = crate::rules::RuleSet::compile(std::slice::from_ref(&candidate)) {
        reject(
            findings,
            subject,
            path,
            &format!("生成的规则无法通过静态校验：{error:#}"),
        );
        return None;
    }

    Some(candidate)
}

fn sanitize_id_part(value: &str) -> String {
    let mut out: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    out.truncate(48);
    if out.is_empty() {
        out.push('x');
    }
    out
}

/// Convert a local JSON5 text into native rules. The returned rules are all
/// disabled and must be reviewed and explicitly enabled by the user.
pub fn convert_rule_text(text: &str, existing_rules: &[Rule]) -> Result<ImportOutcome> {
    if text.len() > MAX_IMPORT_BYTES {
        bail!("导入文本超过 {} 字节上限", MAX_IMPORT_BYTES);
    }
    let value = parse_json5(text)
        .map_err(anyhow::Error::msg)
        .context("导入文本不是有效的 JSON5")?;
    let root = value.as_object().context("导入文本顶层必须是对象")?;

    let mut findings = Vec::new();
    for key in root.keys() {
        if key != "server" {
            findings.push(ImportFinding {
                kind: ImportFindingKind::Skipped,
                subject: key.clone(),
                path: String::new(),
                rule_id: None,
                reason: "非规则配置段，未导入".to_string(),
            });
        }
    }

    let mut rules = Vec::new();
    let server = match root.get("server").and_then(Value::as_object) {
        Some(server) => server,
        None => {
            return Ok(ImportOutcome { rules, findings });
        }
    };
    for key in server.keys() {
        if key != "intercepts" {
            findings.push(ImportFinding {
                kind: ImportFindingKind::Skipped,
                subject: format!("server.{key}"),
                path: String::new(),
                rule_id: None,
                reason: "非规则配置段，未导入".to_string(),
            });
        }
    }
    let intercepts = match server.get("intercepts").and_then(Value::as_object) {
        Some(intercepts) => intercepts,
        None => return Ok(ImportOutcome { rules, findings }),
    };

    for (subject, paths) in intercepts {
        let paths = match paths.as_object() {
            Some(paths) => paths,
            None => {
                reject(&mut findings, subject, "", "host 对应的拦截项不是对象");
                continue;
            }
        };
        for (path, entry) in paths {
            if rules.len() >= MAX_IMPORT_RULES {
                reject(&mut findings, subject, path, "已超过单次导入规则数量上限");
                continue;
            }
            if let Some(rule) =
                convert_entry(subject, path, entry, existing_rules, &rules, &mut findings)
            {
                findings.push(ImportFinding {
                    kind: ImportFindingKind::Accepted,
                    subject: subject.clone(),
                    path: path.clone(),
                    rule_id: Some(rule.id.clone()),
                    reason: "已静态转换为停用规则，请审查后再启用".to_string(),
                });
                rules.push(rule);
            }
        }
    }

    Ok(ImportOutcome { rules, findings })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn import(text: &str) -> ImportOutcome {
        convert_rule_text(text, &[]).unwrap()
    }

    #[test]
    fn static_redirect_and_proxy_are_converted_as_disabled_rules() {
        let text = r#"{
            server: { intercepts: {
                "github.com": {
                    "^/o/r/releases/download/.+": { redirect: "ghfast.top/https://github.com", desc: "镜像" },
                    "^/o/r/archive/.+": { redirect: "https://mirror.example/https://github.com" }
                },
                "www.gstatic.com": {
                    "^/recaptcha/.*": { proxy: "www.recaptcha.net" }
                }
            } }
        }"#;
        let outcome = import(text);
        assert_eq!(outcome.rules.len(), 3);
        assert_eq!(outcome.rejected_count(), 0);
        assert!(outcome.rules.iter().all(|rule| !rule.enabled));
        let release = outcome
            .rules
            .iter()
            .find(|rule| rule.path == "^/o/r/releases/download/.+")
            .expect("release redirect rule");
        assert!(
            matches!(&release.action, Action::Redirect { to, .. } if to == "https://ghfast.top/https://github.com")
        );
        let archive = outcome
            .rules
            .iter()
            .find(|rule| rule.path == "^/o/r/archive/.+")
            .expect("archive redirect rule");
        assert!(
            matches!(&archive.action, Action::Redirect { to, .. } if to == "https://mirror.example/https://github.com")
        );
        let mirror = outcome
            .rules
            .iter()
            .find(|rule| rule.host == "www.gstatic.com")
            .expect("static proxy rule");
        assert!(
            matches!(&mirror.action, Action::RewriteHost { host, port, insecure, .. } if host == "www.recaptcha.net" && port.is_none() && !insecure)
        );
        assert_eq!(
            outcome
                .findings
                .iter()
                .filter(|finding| finding.kind == ImportFindingKind::Accepted)
                .count(),
            3
        );
    }

    #[test]
    fn scripts_sni_insecure_and_dynamic_values_are_rejected_without_echoing_values() {
        const SECRET_SCRIPT: &str = "https://secret.example/SECRET-MARKER.js";
        let text = format!(
            r#"{{
                server: {{ intercepts: {{
                    "github.com": {{
                        "^/script": {{ script: "{SECRET_SCRIPT}" }},
                        "^/tm": {{ tampermonkeyScript: "{SECRET_SCRIPT}" }},
                        "^/sni": {{ proxy: "mirror.example", sni: "baidu.com" }},
                        "^/insecure": {{ proxy: "mirror.example", unVerifySsl: true }},
                        "^/dynamic": {{ redirect: "${{host}}/mirror" }},
                        "^/replace": {{ proxy: "mirror.example", replace: "regex" }},
                        "^/unknown": {{ proxy: "mirror.example", weirdKey: 1 }}
                    }}
                }} }}
            }}"#
        );
        let outcome = import(&text);
        assert!(outcome.rules.is_empty());
        assert_eq!(outcome.rejected_count(), 7);
        let all_reasons = outcome
            .findings
            .iter()
            .map(|finding| finding.reason.as_str())
            .collect::<Vec<_>>()
            .join(" | ");
        assert!(!all_reasons.contains("SECRET-MARKER"));
        assert!(!all_reasons.contains("secret.example"));
        assert!(all_reasons.contains("脚本"));
        assert!(all_reasons.contains("SNI"));
        assert!(all_reasons.contains("证书校验"));
        assert!(all_reasons.contains("动态占位符"));
        assert!(all_reasons.contains("未知"));
    }

    #[test]
    fn malformed_json5_and_oversized_text_fail_without_rules() {
        assert!(convert_rule_text("{ server: { intercepts: ", &[]).is_err());
        let huge = format!(
            "{{ server: {{ intercepts: {{ \"x\": {{ \"a\": {{ desc: \"{}\" }} }} }} }} }}",
            "x".repeat(MAX_IMPORT_BYTES)
        );
        assert!(convert_rule_text(&huge, &[]).is_err());
    }

    #[test]
    fn rule_ids_are_unique_against_existing_rules_and_default_disabled() {
        let text = r#"{ server: { intercepts: { "github.com": { ".*": { redirect: "https://mirror.example/x" } } } } }"#;
        let existing = vec![Rule {
            id: "import-github-com---".into(),
            name: "existing".into(),
            description: String::new(),
            enabled: true,
            host: "other.test".into(),
            path: ".*".into(),
            action: Action::Pass,
        }];
        let outcome = convert_rule_text(text, &existing).unwrap();
        assert_eq!(outcome.rules.len(), 1);
        // sanitize_id_part turns "github.com" into "github-com" and ".*" into
        // "--"; the exact separator count is an implementation detail, so just
        // assert the stable prefix plus the `-2` uniqueness suffix.
        let id = &outcome.rules[0].id;
        assert!(id.starts_with("import-github-com"), "{id}");
        assert!(id.ends_with("-2"), "{id}");
        assert_ne!(outcome.rules[0].id, existing[0].id);
        assert!(!outcome.rules[0].enabled);
    }

    #[test]
    fn non_rule_sections_are_reported_as_skipped_not_silently_dropped() {
        let text = r#"{
            server: { compatible: {}, intercepts: {}, dns: {} },
            proxy: { excludeIpList: {} },
            plugin: { overwall: {} }
        }"#;
        let outcome = import(text);
        assert!(outcome.rules.is_empty());
        let skipped = outcome
            .findings
            .iter()
            .filter(|finding| finding.kind == ImportFindingKind::Skipped)
            .count();
        assert_eq!(skipped, 4);
    }

    #[test]
    fn redirect_with_userinfo_is_rejected() {
        let text = r#"{ server: { intercepts: { "x.test": { ".*": { redirect: "https://user:SECRET-PASS@mirror.example/x" } } } } }"#;
        let outcome = import(text);
        assert!(outcome.rules.is_empty());
        assert_eq!(outcome.rejected_count(), 1);
        assert!(!outcome.findings[0].reason.contains("SECRET-PASS"));
    }
}
