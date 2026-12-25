//! Pure state machine for exit/stop recovery protection.
//!
//! The UI must not silently exit or report success while this application
//! still owns system proxy settings or applied toolchain proxy keys. This
//! module models the ownership/recovery state and the user-facing decisions
//! without touching the registry, config files or the network. All side
//! effects are expressed as [`RecoveryAction`] values that the UI executes
//! through an injectable backend.

/// What kind of owned state still needs to be restored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnedResource {
    /// HKCU system proxy was enabled by this application.
    SystemProxy,
    /// A toolchain (Git/npm/pip) proxy key was applied by this application.
    ToolchainProxy,
}

/// Result of one restore attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryOutcome {
    /// Nothing needed restoring.
    NothingToRestore,
    /// All owned resources were restored successfully.
    Restored,
    /// At least one resource failed to restore; carries readable reasons.
    Failed(Vec<String>),
}

/// The state the UI keeps while a recovery failure is being resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExitGuardState {
    /// Normal operation; no pending exit.
    Idle,
    /// An exit/stop was requested and recovery failed; user must decide.
    Blocked { reasons: Vec<String>, attempts: u32 },
}

/// What the UI should do next, as decided by the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitDecision {
    /// Attempt recovery again (does not exit until it succeeds).
    Retry,
    /// Accept the risk and exit anyway, leaving owned state behind.
    ForceQuit,
    /// Cancel the exit and return to normal operation.
    Cancel,
}

/// Build a human-readable, actionable error message from recovery failures.
/// The message never contains config values, only failure reasons and
/// recovery guidance.
pub fn blocked_message(reasons: &[String]) -> String {
    let mut message = String::from(
        "退出前未能恢复全部本机代理配置，继续退出会留下已修改的系统代理或工具链配置。",
    );
    if !reasons.is_empty() {
        message.push_str(" 失败原因：");
        message.push_str(&reasons.join("；"));
    }
    message.push_str(" 请点击“重试恢复”再次尝试，或到「系统与设置 / 开发工具」页手工恢复；如确认无需恢复，可明确选择“强制退出”。");
    message
}

/// Combine a set of owned resources and their restore results into a single
/// recovery outcome. `restore_results` must contain an explicit result for
/// every owned resource; a missing result is an unknown outcome, not success.
pub fn evaluate_recovery(
    owned: &[OwnedResource],
    restore_results: &[(OwnedResource, Result<(), String>)],
) -> RecoveryOutcome {
    if owned.is_empty() {
        return RecoveryOutcome::NothingToRestore;
    }
    let mut reasons = Vec::new();
    for resource in owned {
        let Some(result) = restore_results
            .iter()
            .find(|(candidate, _)| candidate == resource)
            .map(|(_, result)| result);
        else {
            reasons.push(format!(
                "{resource:?}: 恢复操作未返回结果，无法确认已恢复"
            ));
            continue;
        };
        match result {
            Ok(()) => {}
            Err(error) => reasons.push(format!("{resource:?}: {error}")),
        }
    }
    if reasons.is_empty() {
        RecoveryOutcome::Restored
    } else {
        RecoveryOutcome::Failed(reasons)
    }
}

/// Apply a user decision while in the blocked state.
pub fn apply_decision(state: &ExitGuardState, decision: ExitDecision) -> (ExitGuardState, bool) {
    match (state, decision) {
        (ExitGuardState::Blocked { .. }, ExitDecision::Retry) => {
            let attempts = match state {
                ExitGuardState::Blocked { attempts, .. } => attempts.saturating_add(1),
                _ => 0,
            };
            let reasons = match state {
                ExitGuardState::Blocked { reasons, .. } => reasons.clone(),
                _ => Vec::new(),
            };
            (ExitGuardState::Blocked { reasons, attempts }, false)
        }
        (ExitGuardState::Blocked { .. }, ExitDecision::Cancel) => (ExitGuardState::Idle, false),
        (ExitGuardState::Blocked { .. }, ExitDecision::ForceQuit) => (state.clone(), true),
        (ExitGuardState::Idle, _) => (ExitGuardState::Idle, false),
    }
}

/// Enter the blocked state after a failed recovery.
pub fn block_after_failure(reasons: Vec<String>) -> ExitGuardState {
    ExitGuardState::Blocked {
        reasons,
        attempts: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_owned_means_no_restore_needed() {
        assert_eq!(
            evaluate_recovery(&[], &[]),
            RecoveryOutcome::NothingToRestore
        );
    }

    #[test]
    fn successful_restore_is_reported() {
        let owned = [OwnedResource::SystemProxy, OwnedResource::ToolchainProxy];
        let results = [
            (OwnedResource::SystemProxy, Ok(())),
            (OwnedResource::ToolchainProxy, Ok(())),
        ];
        assert_eq!(
            evaluate_recovery(&owned, &results),
            RecoveryOutcome::Restored
        );
    }

    #[test]
    fn failed_restore_collects_reasons_without_values() {
        let owned = [OwnedResource::SystemProxy, OwnedResource::ToolchainProxy];
        let results = [
            (OwnedResource::SystemProxy, Err("注册表忙".into())),
            (OwnedResource::ToolchainProxy, Ok(())),
        ];
        match evaluate_recovery(&owned, &results) {
            RecoveryOutcome::Failed(reasons) => {
                assert_eq!(reasons.len(), 1);
                assert!(reasons[0].contains("注册表忙"));
                assert!(reasons[0].contains("SystemProxy"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn missing_restore_result_is_unknown_and_blocks_success() {
        let owned = [OwnedResource::SystemProxy];
        match evaluate_recovery(&owned, &[]) {
            RecoveryOutcome::Failed(reasons) => {
                assert_eq!(reasons.len(), 1);
                assert!(reasons[0].contains("SystemProxy"));
                assert!(reasons[0].contains("未返回结果"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn blocked_message_is_actionable_and_uses_only_supplied_reasons() {
        let reasons = vec!["恢复失败：注册表忙".into()];
        let message = blocked_message(&reasons);
        assert!(message.contains("重试恢复"));
        assert!(message.contains("强制退出"));
        assert!(message.contains("注册表忙"));
        assert!(message.contains("手工恢复"));
    }

    #[test]
    fn decisions_control_exit_and_attempt_count() {
        let blocked = block_after_failure(vec!["error".into()]);
        let (retry, should_exit) = apply_decision(&blocked, ExitDecision::Retry);
        assert!(!should_exit);
        assert_eq!(
            retry,
            ExitGuardState::Blocked {
                reasons: vec!["error".into()],
                attempts: 1,
            }
        );
        let (_, should_exit) = apply_decision(&blocked, ExitDecision::ForceQuit);
        assert!(should_exit);
        let (idle, should_exit) = apply_decision(&blocked, ExitDecision::Cancel);
        assert!(!should_exit);
        assert_eq!(idle, ExitGuardState::Idle);
        // Idle state never exits on a decision.
        let (_, should_exit) = apply_decision(&ExitGuardState::Idle, ExitDecision::ForceQuit);
        assert!(!should_exit);
    }
}
