//! Pure, testable planning for user-confirmed rule audit repairs.
//!
//! This module never mutates configuration on disk, never sends traffic and
//! never performs an action by itself: it only builds a small plan from a
//! read-only audit finding, which the UI must show to the user for explicit
//! confirmation before applying. Applying a plan is a pure in-memory change;
//! the UI remains responsible for compile / hot-reload / save with rollback.

use crate::rules::{Rule, RuleAuditFinding, RuleAuditKind};

/// The only destructive-but-reversible action offered by the audit panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairKind {
    /// Disable a rule that is provably shadowed by an earlier enabled rule.
    DisableShadowed,
}

impl RepairKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::DisableShadowed => "停用被遮蔽规则",
        }
    }
}

/// A user-confirmable repair plan. Holds the previous state so it can be
/// undone by toggling the rule back on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairPlan {
    pub kind: RepairKind,
    /// Rule the action applies to.
    pub rule_id: String,
    /// Human-readable rule name for the confirmation preview.
    pub rule_name: String,
    /// State before the plan is applied (used to describe the undo action).
    pub previous_enabled: bool,
    /// The audit finding that produced this plan.
    pub reason: String,
}

/// Build a repair plan from a read-only audit finding.
///
/// Only `Shadowed` findings are actionable: a later enabled rule that can
/// never match can be disabled without changing any matching behaviour, and
/// the user can re-enable it at any time. Returns `None` for other finding
/// kinds, missing rules, or rules that are already disabled (nothing to do).
pub fn plan_from_finding(finding: &RuleAuditFinding, rules: &[Rule]) -> Option<RepairPlan> {
    if finding.kind != RuleAuditKind::Shadowed {
        return None;
    }
    let rule = rules.iter().find(|rule| rule.id == finding.rule_id)?;
    if !rule.enabled {
        return None;
    }
    Some(RepairPlan {
        kind: RepairKind::DisableShadowed,
        rule_id: rule.id.clone(),
        rule_name: rule.name.clone(),
        previous_enabled: rule.enabled,
        reason: finding.message.clone(),
    })
}

/// Apply a confirmed plan to an in-memory rule list. Pure: no I/O, no network.
/// Returns true when a rule was actually changed.
pub fn apply_plan(plan: &RepairPlan, rules: &mut [Rule]) -> bool {
    if plan.kind != RepairKind::DisableShadowed {
        return false;
    }
    let Some(rule) = rules.iter_mut().find(|rule| rule.id == plan.rule_id) else {
        return false;
    };
    if !rule.enabled {
        return false;
    }
    rule.enabled = false;
    true
}

/// Undo a previously applied plan by restoring the rule's prior enabled state.
pub fn undo_plan(plan: &RepairPlan, rules: &mut [Rule]) -> bool {
    let Some(rule) = rules.iter_mut().find(|rule| rule.id == plan.rule_id) else {
        return false;
    };
    rule.enabled = plan.previous_enabled;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::Action;

    fn rule(id: &str, enabled: bool) -> Rule {
        Rule {
            id: id.into(),
            name: format!("规则 {id}"),
            description: String::new(),
            enabled,
            host: "example.com".into(),
            path: ".*".into(),
            action: Action::Pass,
        }
    }

    fn finding(kind: RuleAuditKind, id: &str) -> RuleAuditFinding {
        RuleAuditFinding {
            rule_id: id.into(),
            kind,
            message: "与更靠前的启用规则 `first` 匹配范围相同".into(),
        }
    }

    #[test]
    fn only_shadowed_enabled_rules_are_planned() {
        let rules = vec![rule("shadowed", true), rule("disabled", false)];
        let plan =
            plan_from_finding(&finding(RuleAuditKind::Shadowed, "shadowed"), &rules).unwrap();
        assert_eq!(plan.kind, RepairKind::DisableShadowed);
        assert_eq!(plan.rule_name, "规则 shadowed");
        assert!(plan.previous_enabled);
        assert!(plan_from_finding(&finding(RuleAuditKind::Shadowed, "disabled"), &rules).is_none());
        assert!(plan_from_finding(&finding(RuleAuditKind::Shadowed, "missing"), &rules).is_none());
        assert!(
            plan_from_finding(&finding(RuleAuditKind::PartialOverlap, "shadowed"), &rules)
                .is_none()
        );
    }

    #[test]
    fn apply_and_undo_are_exact_and_idempotent() {
        let mut rules = vec![rule("shadowed", true), rule("other", true)];
        let plan =
            plan_from_finding(&finding(RuleAuditKind::Shadowed, "shadowed"), &rules).unwrap();
        assert!(apply_plan(&plan, &mut rules));
        assert!(!rules[0].enabled);
        assert!(rules[1].enabled);
        // Second apply is a no-op: nothing left to change.
        assert!(!apply_plan(&plan, &mut rules));
        assert!(undo_plan(&plan, &mut rules));
        assert!(rules[0].enabled);
        assert!(rules[1].enabled);
    }

    #[test]
    fn apply_missing_rule_does_not_touch_others() {
        let plan = RepairPlan {
            kind: RepairKind::DisableShadowed,
            rule_id: "missing".into(),
            rule_name: "missing".into(),
            previous_enabled: true,
            reason: String::new(),
        };
        let mut rules = vec![rule("a", true)];
        assert!(!apply_plan(&plan, &mut rules));
        assert!(rules[0].enabled);
    }
}
