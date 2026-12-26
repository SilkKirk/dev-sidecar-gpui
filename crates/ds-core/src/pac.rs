//! Static PAC text generation for explicit preview/copy.
//!
//! This module only formats text. It never writes Windows AutoConfigURL, the
//! registry, files, or network state, and it never executes JavaScript.

use anyhow::{Result, bail};
use std::collections::BTreeSet;

use crate::rules::{Rule, normalize_host};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PacPreview {
    /// Complete JavaScript text suitable for copying into a local PAC file by the user.
    pub script: String,
    /// Deduplicated enabled rule host patterns represented at host granularity.
    pub host_patterns: Vec<String>,
    /// True when an enabled host regex could not be represented conservatively;
    /// the generated script then routes every URL through the proxy.
    pub fallback_all_proxy: bool,
    /// Enabled rule IDs that forced the all-proxy fallback.
    pub unsupported_rule_ids: Vec<String>,
}

/// Generate a static PAC preview from enabled rules.
///
/// The PAC deliberately matches only the host part of each enabled rule and
/// ignores path granularity. This is an over-approximation: a path-specific
/// rule may cause more hosts to use the proxy, but every enabled rule's host
/// remains covered. Rules with regex-style host patterns cannot be converted
/// to JavaScript with proven equivalence; if any enabled rule uses one, the
/// script falls back to returning PROXY for every URL and reports the rule IDs.
///
/// The proxy endpoint is formatted by the caller from the local listener
/// address. It is restricted to ASCII host/port characters so it cannot break
/// the generated JavaScript string or PAC result grammar.
pub fn generate_pac_preview(rules: &[Rule], proxy_endpoint: &str) -> Result<PacPreview> {
    let endpoint = proxy_endpoint;
    if endpoint.is_empty()
        || endpoint.len() > 255
        || endpoint
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        bail!("PAC 代理地址不能为空、不能含空白/控制字符且长度不能超过 255 字节");
    }
    if !endpoint.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'.' | b'[' | b']' | b'-')
    }) {
        bail!("PAC 代理地址包含无法安全写入脚本的字符");
    }

    let mut patterns = Vec::new();
    let mut seen_patterns = BTreeSet::new();
    let mut conditions = Vec::new();
    let mut seen_conditions = BTreeSet::new();
    let mut unsupported = Vec::new();

    for rule in rules.iter().filter(|rule| rule.enabled) {
        let raw_pattern = rule.host.trim();
        let is_regex = raw_pattern.starts_with('^')
            || raw_pattern.ends_with('$')
            || raw_pattern.contains('(')
            || raw_pattern.contains('[')
            || raw_pattern.contains('|')
            || raw_pattern.contains('\\');
        if is_regex {
            unsupported.push(rule.id.clone());
            continue;
        }
        // The generated FindProxyForURL normalizes the browser host before
        // comparing. Normalize non-regex rule patterns the same way as the
        // proxy matcher so trailing dots and surrounding whitespace cannot
        // produce conditions that miss every represented host.
        let pattern = normalize_host(raw_pattern);
        if pattern.is_empty() {
            unsupported.push(rule.id.clone());
            continue;
        }
        let condition = if pattern.contains('*') || pattern.contains('?') {
            let mut regex = String::from("/^");
            let mut supported = true;
            for character in pattern.chars() {
                match character {
                    '*' => regex.push_str(".*"),
                    '?' => regex.push('.'),
                    '.' => regex.push_str("\\."),
                    character
                        if character.is_ascii_lowercase()
                            || character.is_ascii_digit()
                            || character == '_'
                            || character == '-' =>
                    {
                        regex.push(character);
                    }
                    _ => {
                        supported = false;
                        break;
                    }
                }
            }
            if !supported {
                unsupported.push(rule.id.clone());
                continue;
            }
            regex.push_str("$/.test(host)");
            regex
        } else {
            if !pattern.chars().all(|character| {
                character.is_ascii_lowercase()
                    || character.is_ascii_digit()
                    || character == '.'
                    || character == '_'
                    || character == '-'
            })
            {
                unsupported.push(rule.id.clone());
                continue;
            }
            format!("host === \"{pattern}\"")
        };
        if seen_patterns.insert(pattern.clone()) {
            patterns.push(pattern);
        }
        if seen_conditions.insert(condition.clone()) {
            conditions.push(condition);
        }
    }

    if !unsupported.is_empty() {
        let script = format!(
            "// Generated by dev-sidecar-gpui (static preview only).\n\
             // Fallback: enabled host regex/unsupported host pattern(s) cannot be converted safely.\n\
             function FindProxyForURL(url, host) {{\n  return \"PROXY {endpoint}\";\n}}\n"
        );
        return Ok(PacPreview {
            script,
            host_patterns: Vec::new(),
            fallback_all_proxy: true,
            unsupported_rule_ids: unsupported,
        });
    }

    let mut script = String::from(
        "// Generated by dev-sidecar-gpui (static preview only).\n\
         // Host-level routing: enabled rule host patterns use the proxy; unmatched hosts are DIRECT.\n\
         // Path patterns are intentionally ignored here; the proxy still applies full rules.\n\
         function FindProxyForURL(url, host) {\n\
         \x20 host = host.toLowerCase();\n\
         \x20 while (host.length > 0 && host.charAt(host.length - 1) === \".\") {\n\
         \x20   host = host.slice(0, -1);\n\
         \x20 }\n",
    );
    if !conditions.is_empty() {
        script.push_str("  if (\n    ");
        script.push_str(&conditions.join("\n    || "));
        script.push_str(&format!(
            "\n  ) {{\n    return \"PROXY {endpoint}\";\n  }}\n"
        ));
    }
    script.push_str("  return \"DIRECT\";\n}\n");
    Ok(PacPreview {
        script,
        host_patterns: patterns,
        fallback_all_proxy: false,
        unsupported_rule_ids: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::Action;

    fn rule(id: &str, host: &str, path: &str, enabled: bool) -> Rule {
        Rule {
            id: id.to_string(),
            name: id.to_string(),
            description: String::new(),
            enabled,
            host: host.to_string(),
            path: path.to_string(),
            action: Action::Pass,
        }
    }

    #[test]
    fn pac_preview_uses_enabled_host_patterns_and_ignores_path_granularity() {
        let rules = vec![
            rule("exact", "Example.COM", ".*", true),
            rule("wildcard", "*.GitHub.com", "/only-this-path", true),
            rule("disabled", "disabled.example", ".*", false),
            rule("pass-rule", "pass.example", "/x", true),
        ];
        let preview = generate_pac_preview(&rules, "127.0.0.1:31181").unwrap();
        assert!(!preview.fallback_all_proxy);
        assert!(preview.unsupported_rule_ids.is_empty());
        assert_eq!(
            preview.host_patterns,
            vec!["example.com", "*.github.com", "pass.example"]
        );
        assert!(
            preview
                .script
                .starts_with("// Generated by dev-sidecar-gpui")
        );
        assert!(
            preview
                .script
                .contains("function FindProxyForURL(url, host)")
        );
        assert!(preview.script.contains("host === \"example.com\""));
        assert!(preview.script.contains("/^.*\\.github\\.com$/.test(host)"));
        assert!(preview.script.contains("host === \"pass.example\""));
        assert!(!preview.script.contains("disabled.example"));
        assert!(preview.script.contains("return \"PROXY 127.0.0.1:31181\";"));
        assert!(preview.script.contains("return \"DIRECT\";"));
    }

    #[test]
    fn pac_preview_normalizes_fqdn_patterns_and_deduplicates_conditions() {
        let rules = vec![
            rule("exact-fqdn", " Example.COM. ", ".*", true),
            rule("exact-duplicate", "example.com", "/other", true),
            rule("glob-fqdn", "*.API.Example.COM.", ".*", true),
            rule("glob-duplicate", "*.api.example.com", "/other", true),
        ];
        let preview = generate_pac_preview(&rules, "127.0.0.1:31181").unwrap();
        assert!(!preview.fallback_all_proxy);
        assert_eq!(
            preview.host_patterns,
            vec!["example.com", "*.api.example.com"]
        );
        assert_eq!(
            preview.script.matches("host === \"example.com\"").count(),
            1
        );
        assert!(!preview.script.contains("host === \"example.com.\""));
        assert_eq!(
            preview
                .script
                .matches("/^.*\\.api\\.example\\.com$/.test(host)")
                .count(),
            1
        );
    }

    #[test]
    fn pac_preview_keeps_regex_hosts_as_safe_all_proxy_fallback() {
        let rules = vec![
            rule("exact", "example.com", ".*", true),
            rule("regex-fqdn", r"^api\.example\.com\.$", ".*", true),
        ];
        let preview = generate_pac_preview(&rules, "127.0.0.1:31181").unwrap();
        assert!(preview.fallback_all_proxy);
        assert_eq!(preview.unsupported_rule_ids, vec!["regex-fqdn"]);
        assert!(preview.host_patterns.is_empty());
        assert!(preview.script.contains("Fallback:"));
        assert!(preview.script.contains("return \"PROXY 127.0.0.1:31181\";"));
        assert!(!preview.script.contains("api\\.example"));
    }

    #[test]
    fn pac_preview_falls_back_to_all_proxy_for_enabled_host_regex() {
        let rules = vec![
            rule("exact", "example.com", ".*", true),
            rule("regex-rule", "^api\\.example\\.com$", "/v1", true),
            rule("disabled-regex", "^ignored\\.example$", ".*", false),
        ];
        let preview = generate_pac_preview(&rules, "127.0.0.1:31181").unwrap();
        assert!(preview.fallback_all_proxy);
        assert_eq!(preview.unsupported_rule_ids, vec!["regex-rule"]);
        assert!(preview.host_patterns.is_empty());
        assert!(preview.script.contains("Fallback:"));
        assert!(preview.script.contains("return \"PROXY 127.0.0.1:31181\";"));
        assert!(!preview.script.contains("\"DIRECT\""));
    }

    #[test]
    fn pac_preview_without_enabled_rules_is_direct_only_and_endpoint_is_validated() {
        let rules = vec![rule("disabled", "example.com", ".*", false)];
        let preview = generate_pac_preview(&rules, "[::1]:31181").unwrap();
        assert!(!preview.fallback_all_proxy);
        assert!(preview.host_patterns.is_empty());
        assert!(preview.script.contains("return \"DIRECT\";"));
        assert!(!preview.script.contains("PROXY "));
        assert!(!preview.script.contains("PROXY [::1]:31181"));

        for endpoint in [
            "",
            "127.0.0.1:31181\"; return \"DIRECT",
            "127.0.0.1:31181; DIRECT",
            "127.0.0.1:31181\n",
            "127.0.0.1:31181 /path",
        ] {
            assert!(
                generate_pac_preview(&rules, endpoint).is_err(),
                "unsafe PAC endpoint was accepted: {endpoint:?}"
            );
        }

        let ipv6 =
            generate_pac_preview(&[rule("v6", "example.com", ".*", true)], "[::1]:31181").unwrap();
        assert!(ipv6.script.contains("return \"PROXY [::1]:31181\";"));
    }
}
