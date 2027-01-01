//! Native core for dev-sidecar-gpui.
//!
//! The crate deliberately contains no GPUI code: rules, certificate handling,
//! proxying and traffic statistics can be tested headlessly.

pub mod autostart;
pub mod ca;
pub mod certutil;
pub mod config;
pub mod config_backup;
pub mod diagnostics;
pub mod dns_routing;
pub mod exit_guard;
pub mod pac;
pub mod pac_import;
pub mod proxy;
pub mod rule_audit;
pub mod rule_bundle;
pub mod rule_import;
pub mod rule_repair;
pub mod rules;
mod state_file;
pub mod stats;
pub mod system_proxy;
pub mod toolchain;
pub mod trust_store;

pub use autostart::{
    AutostartPlan, AutostartRegistry, AutostartState, apply as apply_autostart, classify,
    command_line, is_supported as autostart_supported, plan as plan_autostart,
    registry as autostart_registry, state as autostart_state,
};
pub use ca::{CaPaths, CertificateAuthority, MAX_LEAF_CACHE_ENTRIES};
pub use certutil::{
    CERTUTIL_HELPER_TIMEOUT, CERTUTIL_MUTATION_TIMEOUT, CERTUTIL_OUTPUT_LIMIT, CertutilOutput,
    CertutilRunner, SystemCertutilRunner, certutil_root_contains, certutil_sha1,
    install_certutil_root, prepare_certutil_removal, remove_certutil_root, verify_certutil_install,
};
pub use config::{
    CONFIG_VERSION, Config, ConfigStore, DnsRoutingConfig, LoggingConfig, MAX_CONFIG_FILE_BYTES,
    MAX_CONFIG_RULES, MAX_DNS_ROUTING_TARGETS, ServerConfig, SystemProxyConfig, default_home,
};
pub use config_backup::{
    CONFIG_BACKUP_FORMAT, CONFIG_BACKUP_MAX_BYTES, CONFIG_BACKUP_VERSION, ConfigBackupPreview,
    ParsedConfigBackup, export_config_backup, parse_config_backup, preview_config_backup,
};
pub use diagnostics::{
    CandidateCheck, CheckStatus, DIAGNOSTIC_PORT, DIAGNOSTIC_TARGET, DiagnosticReport,
    DiagnosticStage, DiagnosticStageKind, DiagnosticsOptions, TcpCandidate, run_github_diagnostics,
    run_github_diagnostics_blocking,
};
pub use dns_routing::{
    AppliedRoute, ApplyOutcome, CandidateProbe, DnsRouter, DnsRoutingSnapshot, PROBE_CACHE_TTL,
    ROUTING_PORT, ROUTING_TARGETS, RouteFallback, SkippedRoute, TargetProbeReport,
    canonical_routing_target, is_routing_target, normalize_routing_target, probe_routing_targets,
    probe_target, run_routing_probes_blocking,
};
pub use exit_guard::{
    ExitDecision, ExitGuardState, OwnedResource, RecoveryOutcome, apply_decision,
    block_after_failure, blocked_message, evaluate_recovery,
};
pub use pac::{PacPreview, generate_pac_preview, generate_pac_preview_with_extra_patterns};
pub use pac_import::{
    PAC_IMPORT_MAX_BYTES, PAC_IMPORT_MAX_PATTERNS, PacDomainImport, parse_pac_domain_import,
};
pub use proxy::RunningProxy;
pub use rule_bundle::{
    RULE_BUNDLE_FORMAT, RULE_BUNDLE_MAX_BYTES, RULE_BUNDLE_MAX_RULES, RULE_BUNDLE_VERSION,
    RuleBundleMode, RuleBundlePreview, export_rule_bundle, parse_rule_bundle,
    plan_rule_bundle_apply, preview_rule_bundle,
};
pub use rule_import::{
    ImportFinding, ImportFindingKind, ImportOutcome, MAX_IMPORT_BYTES, MAX_IMPORT_RULES,
    convert_rule_text,
};
pub use rule_repair::{RepairKind, RepairPlan, apply_plan, plan_from_finding, undo_plan};
pub use rules::{
    Action, Rule, RuleAuditFinding, RuleAuditKind, RuleAuditReport, RuleSet, RuleTemplate,
    rule_templates,
};
pub use stats::{Outcome, Stats, StatsSnapshot, TrafficRecord};
pub use toolchain::{
    NPM_SOURCE_PRESETS, PIP_SOURCE_PRESETS, PackageSourcePreset, ShellFlavor, Tool,
    ToolchainManager, ToolchainState, ToolchainStatus, package_source_environment_snippet,
    package_source_presets,
};
pub use trust_store::{certutil_store_contains_sha1, parse_certutil_sha1};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
