//! Offline extraction of simple GFWList/ABP domain rules for the static PAC
//! preview. This module performs no I/O, no network access and never executes
//! imported content. Callers only pass an explicit local text buffer.

use std::collections::BTreeSet;

use anyhow::{Result, bail};

/// Maximum local text size accepted for one import.
pub const PAC_IMPORT_MAX_BYTES: usize = 1024 * 1024;
/// Maximum deduplicated host patterns produced by one import. A `||domain^`
/// or `||domain` rule expands to two patterns (exact domain and `*.domain`).
pub const PAC_IMPORT_MAX_PATTERNS: usize = 2048;

/// Result of extracting conservative host patterns from a local domain list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PacDomainImport {
    /// Normalized exact domains and `*.domain` wildcard patterns in first-seen
    /// order. No original input or skipped line text is retained.
    pub host_patterns: Vec<String>,
    /// Count of syntactically accepted domain lines, including duplicates.
    pub accepted_lines: usize,
    /// Count of non-empty, non-comment lines skipped as unsupported.
    pub skipped_lines: usize,
    /// Whether the input was decoded as base64 before line parsing.
    pub base64_decoded: bool,
}

/// Parse a local GFWList/ABP-like text buffer using a deliberately small,
/// conservative grammar:
///
/// - `||domain^` or `||domain` contributes the exact domain and `*.domain`
///   (the caret-less form is intentionally a conservative subset of ABP URL
///   prefix matching);
/// - a bare domain contributes only the exact host;
/// - blank lines, `!` comments and `[...]` metadata are ignored;
/// - exceptions (`@@`), paths, query/options, wildcards, regexes and invalid
///   lines are skipped and counted, never interpreted.
///
/// Input can be plain UTF-8 or base64-encoded UTF-8. Error messages contain
/// limits or stable categories only, never fragments of the input.
pub fn parse_pac_domain_import(input: &str) -> Result<PacDomainImport> {
    if input.len() > PAC_IMPORT_MAX_BYTES {
        bail!("PAC 域名导入文本超过 1 MiB 上限");
    }
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    if input.trim().is_empty() {
        bail!("PAC 域名导入文本为空");
    }

    let (text, base64_decoded) = if looks_like_base64(input) {
        let decoded = decode_base64(input)?;
        if decoded.len() > PAC_IMPORT_MAX_BYTES {
            bail!("Base64 解码后的 PAC 域名文本超过 1 MiB 上限");
        }
        let text = String::from_utf8(decoded)
            .map_err(|_| anyhow::anyhow!("Base64 解码结果不是有效的 UTF-8 文本"))?;
        (text, true)
    } else {
        (input.to_string(), false)
    };

    parse_domain_lines(&text, base64_decoded)
}

fn looks_like_base64(input: &str) -> bool {
    let compact: Vec<u8> = input
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    compact.len() >= 8
        && compact
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
}

fn decode_base64(input: &str) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    let mut padding = 0usize;
    let mut padding_started = false;
    for byte in input.bytes().filter(|byte| !byte.is_ascii_whitespace()) {
        if byte == b'=' {
            padding_started = true;
            padding += 1;
            if padding > 2 {
                bail!("Base64 填充无效");
            }
            continue;
        }
        if padding_started {
            bail!("Base64 填充位置无效");
        }
        data.push(byte);
    }
    if data.is_empty() {
        bail!("Base64 正文为空");
    }
    let padding_matches_length = match padding {
        0 => data.len() % 4 != 1,
        1 => data.len() % 4 == 3,
        2 => data.len() % 4 == 2,
        _ => false,
    };
    if !padding_matches_length {
        bail!("Base64 长度或填充无效");
    }

    let mut decoded = Vec::with_capacity(data.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in data {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => bail!("Base64 文本包含无效字符"),
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            decoded.push(((buffer >> bits) & 0xff) as u8);
            buffer &= if bits == 0 { 0 } else { (1u32 << bits) - 1 };
        }
    }
    if bits > 0 && buffer != 0 {
        bail!("Base64 尾部位无效");
    }
    Ok(decoded)
}

fn parse_domain_lines(text: &str, base64_decoded: bool) -> Result<PacDomainImport> {
    let mut host_patterns = Vec::new();
    let mut seen_patterns = BTreeSet::new();
    let mut accepted_lines = 0usize;
    let mut skipped_lines = 0usize;

    for raw_line in text.lines() {
        let line = raw_line
            .trim()
            .strip_prefix('\u{feff}')
            .unwrap_or_else(|| raw_line.trim());
        if line.is_empty()
            || line.starts_with('!')
            || (line.starts_with('[') && line.ends_with(']'))
        {
            continue;
        }
        let (domain_text, include_subdomains) = if let Some(rest) = line.strip_prefix("||") {
            (rest.strip_suffix('^').unwrap_or(rest), true)
        } else {
            (line, false)
        };
        let Some(domain) = normalize_import_domain(domain_text) else {
            skipped_lines += 1;
            continue;
        };
        accepted_lines += 1;

        if seen_patterns.insert(domain.clone()) {
            host_patterns.push(domain.clone());
            if host_patterns.len() > PAC_IMPORT_MAX_PATTERNS {
                bail!("可导入的 PAC host 模式超过 2048 个上限");
            }
        }
        if include_subdomains {
            let wildcard = format!("*.{domain}");
            if seen_patterns.insert(wildcard.clone()) {
                host_patterns.push(wildcard);
                if host_patterns.len() > PAC_IMPORT_MAX_PATTERNS {
                    bail!("可导入的 PAC host 模式超过 2048 个上限");
                }
            }
        }
    }

    if host_patterns.is_empty() {
        bail!("未找到可静态导入的 PAC 域名规则");
    }
    Ok(PacDomainImport {
        host_patterns,
        accepted_lines,
        skipped_lines,
        base64_decoded,
    })
}

fn normalize_import_domain(raw: &str) -> Option<String> {
    let domain = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if domain.is_empty() || domain.len() > 253 || !domain.is_ascii() {
        return None;
    }
    if domain.parse::<std::net::Ipv4Addr>().is_ok() {
        return None;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 {
        return None;
    }
    for label in labels {
        if label.is_empty()
            || label.len() > 63
            || !label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            || label.starts_with('-')
            || label.ends_with('-')
        {
            return None;
        }
    }
    Some(domain)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_base64(input: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut output = String::new();
        for chunk in input.chunks(3) {
            let first = u32::from(chunk[0]);
            let second = chunk.get(1).map_or(0, |byte| u32::from(*byte));
            let third = chunk.get(2).map_or(0, |byte| u32::from(*byte));
            let bits = (first << 16) | (second << 8) | third;
            output.push(TABLE[((bits >> 18) & 63) as usize] as char);
            output.push(TABLE[((bits >> 12) & 63) as usize] as char);
            output.push(if chunk.len() > 1 {
                TABLE[((bits >> 6) & 63) as usize] as char
            } else {
                '='
            });
            output.push(if chunk.len() > 2 {
                TABLE[(bits & 63) as usize] as char
            } else {
                '='
            });
        }
        output
    }

    #[test]
    fn plain_fixture_extracts_only_simple_domains_and_counts_skips() {
        let input = "! GFWList fixture\n[AutoProxy 0.2.9]\n||Example.COM.^\n||example.com^\napi.example.org\n@@||exception.test^\n||path.test/ads^\n||option.test^$third-party\ninvalid\n";
        let report = parse_pac_domain_import(input).unwrap();
        assert!(!report.base64_decoded);
        assert_eq!(
            report.host_patterns,
            vec!["example.com", "*.example.com", "api.example.org"]
        );
        assert_eq!(report.accepted_lines, 3);
        assert_eq!(report.skipped_lines, 4);
    }

    #[test]
    fn domain_anchor_without_caret_is_a_conservative_domain_subset() {
        let input = "||NoCaret.Example\n||WithCaret.Example^\n||Path.Example/ads\n||Option.Example$third-party\n";
        let report = parse_pac_domain_import(input).unwrap();
        assert_eq!(
            report.host_patterns,
            vec![
                "nocaret.example",
                "*.nocaret.example",
                "withcaret.example",
                "*.withcaret.example"
            ]
        );
        assert_eq!(report.accepted_lines, 2);
        assert_eq!(report.skipped_lines, 2);
    }

    #[test]
    fn base64_fixture_decodes_text_and_uses_the_same_line_parser() {
        let plain = "! comment\n||Base64.Example.^\n@@||ignored.example^\n";
        let encoded = encode_base64(plain.as_bytes());
        let report = parse_pac_domain_import(&encoded).unwrap();
        assert!(report.base64_decoded);
        assert_eq!(
            report.host_patterns,
            vec!["base64.example", "*.base64.example"]
        );
        assert_eq!(report.accepted_lines, 1);
        assert_eq!(report.skipped_lines, 1);
    }

    #[test]
    fn limits_padding_and_errors_never_echo_input() {
        let oversized = "a".repeat(PAC_IMPORT_MAX_BYTES + 1);
        assert!(parse_pac_domain_import(&oversized).is_err());

        let invalid_padding = parse_pac_domain_import("AAAA====").unwrap_err().to_string();
        assert!(invalid_padding.contains("Base64 填充无效"));

        let sentinel = "secret.example/private-path";
        let error = parse_pac_domain_import(sentinel).unwrap_err().to_string();
        assert!(error.contains("未找到可静态导入"));
        assert!(!error.contains("secret.example"));
        assert!(!error.contains("private-path"));

        let mut many = String::new();
        for index in 0..(PAC_IMPORT_MAX_PATTERNS / 2 + 1) {
            many.push_str(&format!("||d{index}.test^\n"));
        }
        let error = parse_pac_domain_import(&many).unwrap_err().to_string();
        assert!(error.contains("2048"));
        assert!(!error.contains("d0.test"));
    }

    #[test]
    fn bare_domains_are_exact_while_double_pipe_rules_include_subdomains() {
        let report =
            parse_pac_domain_import("Exact.Example.\n||Sub.Example.^\n1.2.3.4\nlocalhost\n")
                .unwrap();
        assert_eq!(
            report.host_patterns,
            vec!["exact.example", "sub.example", "*.sub.example"]
        );
        assert_eq!(report.accepted_lines, 2);
        assert_eq!(report.skipped_lines, 2);
    }
}
