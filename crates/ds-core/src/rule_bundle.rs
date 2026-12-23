//! Local, offline rule-package export and read-only validation/diff preview.
//!
//! This first increment never applies a package and never performs network I/O.
//! Exported text contains complete static rules (possibly including custom
//! headers or mirror URLs), so callers must treat it as sensitive clipboard data.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};

use crate::rules::{Rule, RuleSet};

pub const RULE_BUNDLE_FORMAT: &str = "dev-sidecar-gpui.rules";
pub const RULE_BUNDLE_VERSION: u32 = 1;
pub const RULE_BUNDLE_MAX_RULES: usize = 256;
pub const RULE_BUNDLE_MAX_BYTES: usize = 512 * 1024;

/// Only fixed fields are accepted. Nested unknown fields are also rejected by
/// comparing the input value with the serialized, known-field representation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct RuleBundleWire {
    format: String,
    version: u32,
    rules: Vec<Rule>,
}

/// Read-only comparison against the current in-memory rules. Values and
/// descriptions are deliberately not returned; only stable rule IDs/counts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuleBundlePreview {
    pub rule_count: usize,
    /// Rules exactly equal to a current rule (including ID, enabled state and action).
    pub identical_ids: Vec<String>,
    /// Same ID as a current rule but at least one field differs.
    pub changed_ids: Vec<String>,
    /// IDs not present in the current rules.
    pub added_ids: Vec<String>,
    /// Added IDs whose host+path+action duplicate an existing rule under another ID.
    pub same_semantics_ids: Vec<String>,
}

fn validate_rule_ids(rules: &[Rule]) -> Result<()> {
    if rules.len() > RULE_BUNDLE_MAX_RULES {
        bail!("规则包最多允许 {RULE_BUNDLE_MAX_RULES} 条规则");
    }
    let mut seen = HashSet::new();
    for rule in rules {
        if rule.id.trim().is_empty() {
            bail!("规则包中存在空规则 ID");
        }
        if !seen.insert(rule.id.as_str()) {
            bail!("规则包中存在重复规则 ID：`{}`", rule.id);
        }
    }
    Ok(())
}

fn validate_rules(rules: &[Rule]) -> Result<()> {
    validate_rule_ids(rules)?;
    RuleSet::compile(rules).context("规则包中的规则未通过校验")?;
    Ok(())
}

/// Export all supplied rules as strict, pretty-printed JSON for local copy/backup.
/// No redaction is performed: the caller must warn that rules may contain
/// static credentials, private mirrors or other sensitive configuration.
pub fn export_rule_bundle(rules: &[Rule]) -> Result<String> {
    validate_rules(rules)?;
    let bundle = RuleBundleWire {
        format: RULE_BUNDLE_FORMAT.to_string(),
        version: RULE_BUNDLE_VERSION,
        rules: rules.to_vec(),
    };
    serde_json::to_string_pretty(&bundle).context("无法序列化本地规则包")
}

/// Ensure every object key present in the input survives known-field
/// serialization. This catches unknown nested fields (for example inside an
/// action) without hand-writing a schema for every action variant.
fn reject_unknown_fields(input: &Value, normalized: &Value, path: &str) -> Result<()> {
    match (input, normalized) {
        (Value::Object(input_map), Value::Object(normalized_map)) => {
            for (key, input_value) in input_map {
                let Some(normalized_value) = normalized_map.get(key) else {
                    bail!("规则包在 {path} 包含不支持的字段");
                };
                reject_unknown_fields(input_value, normalized_value, &format!("{path}.{key}"))?;
            }
        }
        (Value::Array(input_items), Value::Array(normalized_items)) => {
            for (index, (input_value, normalized_value)) in
                input_items.iter().zip(normalized_items.iter()).enumerate()
            {
                reject_unknown_fields(input_value, normalized_value, &format!("{path}[{index}]"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn parse_and_validate(text: &str) -> Result<Vec<Rule>> {
    if text.is_empty() {
        bail!("规则包文本为空");
    }
    if text.len() > RULE_BUNDLE_MAX_BYTES {
        bail!("规则包超过 {RULE_BUNDLE_MAX_BYTES} 字节上限");
    }
    let input: Value = serde_json::from_str(text).context("规则包不是合法严格 JSON")?;
    let bundle: RuleBundleWire =
        serde_json::from_value(input.clone()).context("规则包结构不符合当前格式")?;
    if bundle.format != RULE_BUNDLE_FORMAT {
        bail!("不支持的规则包格式标识");
    }
    if bundle.version != RULE_BUNDLE_VERSION {
        bail!(
            "不支持的规则包版本 {}（当前支持 {}）",
            bundle.version,
            RULE_BUNDLE_VERSION
        );
    }
    let normalized = serde_json::to_value(&bundle).context("无法规范化规则包用于字段校验")?;
    reject_unknown_fields(&input, &normalized, "规则包")?;
    validate_rules(&bundle.rules)?;
    Ok(bundle.rules)
}

/// Strictly parse and validate a local rule package, then return a read-only
/// diff preview against `current`. Never mutates current rules or writes config.
pub fn preview_rule_bundle(current: &[Rule], text: &str) -> Result<RuleBundlePreview> {
    let incoming = parse_and_validate(text)?;
    let current_by_id: HashMap<&str, &Rule> = current
        .iter()
        .map(|rule| (rule.id.as_str(), rule))
        .collect();
    let mut preview = RuleBundlePreview {
        rule_count: incoming.len(),
        ..Default::default()
    };
    let mut seen_added = BTreeSet::new();
    for rule in incoming {
        if let Some(existing) = current_by_id.get(rule.id.as_str()) {
            if *existing == &rule {
                preview.identical_ids.push(rule.id);
            } else {
                preview.changed_ids.push(rule.id);
            }
            continue;
        }
        let same_semantics = current.iter().any(|existing| {
            existing.host == rule.host
                && existing.path == rule.path
                && existing.action == rule.action
        });
        if same_semantics && seen_added.insert(rule.id.clone()) {
            preview.same_semantics_ids.push(rule.id.clone());
        }
        preview.added_ids.push(rule.id);
    }
    Ok(preview)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::Action;
    use std::collections::BTreeMap;

    fn rule(id: &str, host: &str, path: &str, action: Action) -> Rule {
        Rule {
            id: id.to_string(),
            name: format!("name-{id}"),
            description: format!("description-{id}"),
            enabled: false,
            host: host.to_string(),
            path: path.to_string(),
            action,
        }
    }

    fn redirect(to: &str) -> Action {
        Action::Redirect {
            to: to.to_string(),
            status: 302,
            headers: BTreeMap::new(),
        }
    }

    #[test]
    fn bundle_roundtrip_is_strict_json_and_reports_identical_rules() {
        let rules = vec![
            rule(
                "one",
                "example.com",
                r"^/a",
                redirect("https://mirror.example"),
            ),
            rule("two", "*.test.example", ".*", Action::Pass),
        ];
        let text = export_rule_bundle(&rules).unwrap();
        assert!(text.contains("\"format\": \"dev-sidecar-gpui.rules\""));
        assert!(text.contains("\"version\": 1"));
        let preview = preview_rule_bundle(&rules, &text).unwrap();
        assert_eq!(
            preview,
            RuleBundlePreview {
                rule_count: 2,
                identical_ids: vec!["one".into(), "two".into()],
                ..Default::default()
            }
        );
    }

    #[test]
    fn bundle_preview_classifies_changed_added_and_same_semantics_by_id() {
        let current = vec![
            rule("same", "same.example", ".*", Action::Pass),
            rule("changed", "old.example", ".*", Action::Pass),
        ];
        let mut changed = current[1].clone();
        changed.name = "new-name".into();
        let bundle_rules = vec![
            current[0].clone(),
            changed,
            rule("alias", "same.example", ".*", Action::Pass),
            rule(
                "new",
                "new.example",
                r"^/only",
                Action::Block {
                    status: 403,
                    body: None,
                    headers: BTreeMap::new(),
                },
            ),
        ];
        let text = serde_json::to_string_pretty(&RuleBundleWire {
            format: RULE_BUNDLE_FORMAT.into(),
            version: RULE_BUNDLE_VERSION,
            rules: bundle_rules,
        })
        .unwrap();
        let preview = preview_rule_bundle(&current, &text).unwrap();
        assert_eq!(preview.rule_count, 4);
        assert_eq!(preview.identical_ids, vec!["same"]);
        assert_eq!(preview.changed_ids, vec!["changed"]);
        assert_eq!(preview.added_ids, vec!["alias", "new"]);
        assert_eq!(preview.same_semantics_ids, vec!["alias"]);
    }

    #[test]
    fn bundle_validation_rejects_unknown_fields_versions_duplicates_and_invalid_rules() {
        let base = rule("one", "example.com", ".*", Action::Pass);
        let single = std::slice::from_ref(&base);
        let valid = export_rule_bundle(single).unwrap();
        let value: Value = serde_json::from_str(&valid).unwrap();

        let mut wrong_format = value.clone();
        wrong_format["format"] = Value::String("other".into());
        assert!(
            preview_rule_bundle(single, &wrong_format.to_string())
                .unwrap_err()
                .to_string()
                .contains("格式")
        );

        let mut wrong_version = value.clone();
        wrong_version["version"] = Value::from(99);
        assert!(
            preview_rule_bundle(single, &wrong_version.to_string())
                .unwrap_err()
                .to_string()
                .contains("版本")
        );

        let mut unknown_top = value.clone();
        unknown_top["extra"] = Value::Bool(true);
        assert!(preview_rule_bundle(single, &unknown_top.to_string()).is_err());

        let mut unknown_rule = value.clone();
        unknown_rule["rules"][0]["unexpected"] = Value::Bool(true);
        assert!(preview_rule_bundle(single, &unknown_rule.to_string()).is_err());

        let mut unknown_action = value.clone();
        unknown_action["rules"][0]["action"]["unexpected"] = Value::Bool(true);
        assert!(preview_rule_bundle(single, &unknown_action.to_string()).is_err());

        let duplicate = vec![base.clone(), base.clone()];
        let duplicate_value = serde_json::to_value(RuleBundleWire {
            format: RULE_BUNDLE_FORMAT.into(),
            version: RULE_BUNDLE_VERSION,
            rules: duplicate,
        })
        .unwrap();
        assert!(
            preview_rule_bundle(single, &duplicate_value.to_string())
                .unwrap_err()
                .to_string()
                .contains("重复规则 ID")
        );

        let mut bad_regex = base.clone();
        bad_regex.path = "[".into();
        let bad_value = serde_json::to_value(RuleBundleWire {
            format: RULE_BUNDLE_FORMAT.into(),
            version: RULE_BUNDLE_VERSION,
            rules: vec![bad_regex],
        })
        .unwrap();
        assert!(preview_rule_bundle(&[], &bad_value.to_string()).is_err());

        let mut empty_id = base.clone();
        empty_id.id = "  ".into();
        assert!(export_rule_bundle(&[empty_id]).is_err());

        for invalid in [
            "",
            "{not json}",
            &format!("{valid} trailing"),
            &" ".repeat(RULE_BUNDLE_MAX_BYTES + 1),
        ] {
            assert!(preview_rule_bundle(&[], invalid).is_err());
        }
        assert!(preview_rule_bundle(&[], &valid).is_ok());
    }
}
