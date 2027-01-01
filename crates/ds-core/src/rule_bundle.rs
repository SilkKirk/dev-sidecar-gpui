//! Local, offline rule-package export, validation/diff preview and explicit
//! transactional merge/replace planning. This module performs no network I/O;
//! callers own the preview/confirmation UI and backup/rollback around apply.
//! Exported text contains complete static rules (possibly including custom
//! headers or mirror URLs), so callers must treat it as sensitive clipboard data.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};

use crate::rules::{Rule, RuleSet, normalize_host_pattern};

pub const RULE_BUNDLE_FORMAT: &str = "dev-sidecar-gpui.rules";
pub const RULE_BUNDLE_VERSION: u32 = 1;
/// Keep bundles aligned with the normal configuration rule limit so a full
/// valid configuration can be exported and read back through the same format.
pub const RULE_BUNDLE_MAX_RULES: usize = crate::config::MAX_CONFIG_RULES;
/// Keep rule bundles large enough for the largest configuration accepted by
/// the store, including JSON metadata and pretty-printing overhead.
pub const RULE_BUNDLE_MAX_BYTES: usize = crate::config::MAX_CONFIG_FILE_BYTES * 2;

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
    /// Current rule IDs absent from the package. Only the replace mode removes
    /// these; merge keeps them unchanged.
    pub removed_ids: Vec<String>,
}

/// Explicit apply strategy chosen by the user after reviewing the preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleBundleMode {
    /// Update matching IDs, append new IDs disabled, keep absent current rules.
    Merge,
    /// Use only package rules; newly added IDs are appended disabled.
    Replace,
}

impl RuleBundleMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Merge => "合并",
            Self::Replace => "替换",
        }
    }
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
    let text = serde_json::to_string_pretty(&bundle).context("无法序列化本地规则包")?;
    if text.len() > RULE_BUNDLE_MAX_BYTES {
        bail!("规则包超过 {RULE_BUNDLE_MAX_BYTES} 字节上限，无法导出");
    }
    Ok(text)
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
    let incoming_ids: HashSet<String> = incoming.iter().map(|rule| rule.id.clone()).collect();
    for existing in current {
        if !incoming_ids.contains(&existing.id) {
            preview.removed_ids.push(existing.id.clone());
        }
    }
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
            normalize_host_pattern(&existing.host) == normalize_host_pattern(&rule.host)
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

/// Parse a local rule package into a validated candidate rule list. The result
/// is still only a candidate: callers must not mutate configuration until the
/// user explicitly confirms an apply strategy.
pub fn parse_rule_bundle(text: &str) -> Result<Vec<Rule>> {
    parse_and_validate(text)
}

/// Plan a merge or replace in memory. No I/O is performed. Existing IDs take
/// the package rule; newly added IDs are always disabled and appended in
/// package order. The final list must satisfy the normal config rule limit and
/// compile as a RuleSet, otherwise no plan is returned.
pub fn plan_rule_bundle_apply(
    current: &[Rule],
    incoming: &[Rule],
    mode: RuleBundleMode,
) -> Result<Vec<Rule>> {
    validate_rules(incoming)?;
    let current_ids: HashSet<&str> = current.iter().map(|rule| rule.id.as_str()).collect();
    let incoming_by_id: HashMap<&str, &Rule> = incoming
        .iter()
        .map(|rule| (rule.id.as_str(), rule))
        .collect();
    let mut planned = Vec::new();
    match mode {
        RuleBundleMode::Merge => {
            for existing in current {
                if let Some(updated) = incoming_by_id.get(existing.id.as_str()) {
                    planned.push((*updated).clone());
                } else {
                    planned.push(existing.clone());
                }
            }
            for rule in incoming {
                if !current_ids.contains(rule.id.as_str()) {
                    let mut added = rule.clone();
                    added.enabled = false;
                    planned.push(added);
                }
            }
        }
        RuleBundleMode::Replace => {
            for rule in incoming {
                let mut replacement = rule.clone();
                if !current_ids.contains(rule.id.as_str()) {
                    replacement.enabled = false;
                }
                planned.push(replacement);
            }
        }
    }
    if planned.len() > crate::config::MAX_CONFIG_RULES {
        bail!(
            "应用后的规则数量 {} 超过配置上限 {}",
            planned.len(),
            crate::config::MAX_CONFIG_RULES
        );
    }
    validate_rules(&planned).context("合并或替换后的规则未通过校验")?;
    Ok(planned)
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
    fn bundle_same_semantics_normalizes_non_regex_host_patterns() {
        let current = vec![rule("current", "Example.COM.", ".*", Action::Pass)];
        let bundle_rules = vec![rule("alias", "example.com", ".*", Action::Pass)];
        let text = serde_json::to_string_pretty(&RuleBundleWire {
            format: RULE_BUNDLE_FORMAT.into(),
            version: RULE_BUNDLE_VERSION,
            rules: bundle_rules,
        })
        .unwrap();
        let preview = preview_rule_bundle(&current, &text).unwrap();
        assert!(preview.identical_ids.is_empty());
        assert!(preview.changed_ids.is_empty());
        assert_eq!(preview.added_ids, vec!["alias"]);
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

    #[test]
    fn bundle_preview_reports_removed_ids_absent_from_package() {
        let current = vec![
            rule("keep", "keep.example", ".*", Action::Pass),
            rule("remove", "remove.example", ".*", Action::Pass),
        ];
        let text = export_rule_bundle(&current[..1]).unwrap();
        let preview = preview_rule_bundle(&current, &text).unwrap();
        assert_eq!(preview.removed_ids, vec!["remove"]);
    }

    #[test]
    fn bundle_apply_merge_and_replace_keep_explicit_semantics_and_disable_new_ids() {
        let current = vec![
            rule("a", "a.example", ".*", Action::Pass),
            rule("b", "b.example", ".*", Action::Pass),
        ];
        let mut changed = current[0].clone();
        changed.name = "updated-a".into();
        changed.enabled = true;
        let mut new_rule = rule("c", "c.example", ".*", Action::Pass);
        new_rule.enabled = true;
        let incoming = vec![changed.clone(), new_rule.clone()];

        let merged = plan_rule_bundle_apply(&current, &incoming, RuleBundleMode::Merge).unwrap();
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0], changed);
        assert_eq!(merged[1], current[1]);
        assert_eq!(merged[2].id, "c");
        assert!(!merged[2].enabled);

        let replaced =
            plan_rule_bundle_apply(&current, &incoming, RuleBundleMode::Replace).unwrap();
        assert_eq!(replaced.len(), 2);
        assert_eq!(replaced[0], changed);
        assert_eq!(replaced[1].id, "c");
        assert!(!replaced[1].enabled);
        assert!(replaced.iter().all(|rule| rule.id != "b"));
    }

    #[test]
    fn bundle_limits_match_config_and_full_1024_rule_config_roundtrips() {
        assert_eq!(RULE_BUNDLE_MAX_RULES, crate::config::MAX_CONFIG_RULES);
        assert_eq!(RULE_BUNDLE_MAX_RULES, 1024);
        assert_eq!(RULE_BUNDLE_MAX_BYTES, 16 * 1024 * 1024);
        let rules = (0..RULE_BUNDLE_MAX_RULES)
            .map(|index| {
                let mut item = rule(
                    &format!("rule-{index}"),
                    &format!("host-{index}.example"),
                    ".*",
                    Action::Pass,
                );
                item.enabled = index % 2 == 0;
                item.description = format!("规则说明-{index}");
                item
            })
            .collect::<Vec<_>>();
        let text = export_rule_bundle(&rules).unwrap();
        assert!(text.len() <= RULE_BUNDLE_MAX_BYTES);
        let parsed = parse_rule_bundle(&text).unwrap();
        assert_eq!(parsed, rules);
        let preview = preview_rule_bundle(&rules, &text).unwrap();
        assert_eq!(preview.rule_count, RULE_BUNDLE_MAX_RULES);
        assert_eq!(preview.identical_ids.len(), RULE_BUNDLE_MAX_RULES);
        assert!(preview.changed_ids.is_empty());
        assert!(preview.added_ids.is_empty());
        assert!(preview.removed_ids.is_empty());
        assert!(preview.same_semantics_ids.is_empty());
        let planned = plan_rule_bundle_apply(&rules, &parsed, RuleBundleMode::Merge).unwrap();
        assert_eq!(planned, rules);
    }

    #[test]
    fn bundle_roundtrips_rule_text_beyond_old_four_mib_limit() {
        let mut large = rule("large", "example.com", ".*", Action::Pass);
        large.description = "x".repeat(5 * 1024 * 1024);
        let text = export_rule_bundle(std::slice::from_ref(&large)).unwrap();
        assert!(text.len() > 4 * 1024 * 1024);
        assert_eq!(parse_rule_bundle(&text).unwrap(), vec![large]);
    }

    #[test]
    fn bundle_rejects_over_config_limit_and_export_over_byte_limit() {
        let rules = (0..=RULE_BUNDLE_MAX_RULES)
            .map(|index| {
                rule(
                    &format!("rule-{index}"),
                    &format!("host-{index}.example"),
                    ".*",
                    Action::Pass,
                )
            })
            .collect::<Vec<_>>();
        let error = export_rule_bundle(&rules).unwrap_err();
        assert!(error.to_string().contains("最多允许 1024"));
        let wire = serde_json::to_string(&RuleBundleWire {
            format: RULE_BUNDLE_FORMAT.into(),
            version: RULE_BUNDLE_VERSION,
            rules,
        })
        .unwrap();
        let error = parse_rule_bundle(&wire).unwrap_err();
        assert!(error.to_string().contains("最多允许 1024"));

        let mut huge = rule("huge", "example.com", ".*", Action::Pass);
        huge.description = "x".repeat(RULE_BUNDLE_MAX_BYTES);
        let error = export_rule_bundle(&[huge]).unwrap_err();
        assert!(error.to_string().contains("字节上限"));
    }

    #[test]
    fn bundle_accepts_exact_byte_limit_and_rejects_one_more_byte() {
        let rules = vec![rule("one", "example.com", ".*", Action::Pass)];
        let valid = export_rule_bundle(&rules).unwrap();
        let mut at_limit = valid.clone();
        at_limit.push_str(&" ".repeat(RULE_BUNDLE_MAX_BYTES - at_limit.len()));
        assert_eq!(at_limit.len(), RULE_BUNDLE_MAX_BYTES);
        assert_eq!(parse_rule_bundle(&at_limit).unwrap(), rules);
        at_limit.push(' ');
        let error = parse_rule_bundle(&at_limit).unwrap_err();
        assert!(error.to_string().contains("字节上限"));
    }

    #[test]
    fn bundle_apply_rejects_result_over_config_rule_limit() {
        let current = (0..crate::config::MAX_CONFIG_RULES)
            .map(|index| {
                rule(
                    &format!("existing-{index}"),
                    &format!("existing-{index}.example"),
                    ".*",
                    Action::Pass,
                )
            })
            .collect::<Vec<_>>();
        let incoming = vec![rule("new", "new.example", ".*", Action::Pass)];
        let current_before = current.clone();
        let incoming_before = incoming.clone();
        let error = plan_rule_bundle_apply(&current, &incoming, RuleBundleMode::Merge).unwrap_err();
        assert!(error.to_string().contains("超过配置上限"));
        assert_eq!(current, current_before);
        assert_eq!(incoming, incoming_before);
        let mut update = current[0].clone();
        update.name = "updated-at-limit".into();
        let merged = plan_rule_bundle_apply(
            &current,
            std::slice::from_ref(&update),
            RuleBundleMode::Merge,
        )
        .unwrap();
        assert_eq!(merged.len(), crate::config::MAX_CONFIG_RULES);
        assert_eq!(merged[0], update);
        let replaced =
            plan_rule_bundle_apply(&current, &incoming, RuleBundleMode::Replace).unwrap();
        assert_eq!(replaced.len(), 1);
        assert!(!replaced[0].enabled);
    }
}
