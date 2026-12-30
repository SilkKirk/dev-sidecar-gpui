//! Self-contained, offline complete configuration backup.
//!
//! Backups contain the full non-machine-local `Config` (including static rule
//! headers which may be sensitive). They never contain CA keys, toolchain
//! original snapshots or system proxy ownership markers. Restore is explicit
//! and only accepts a matching format/version/checksum and validated Config.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::config::Config;

pub const CONFIG_BACKUP_FORMAT: &str = "dev-sidecar-gpui.config-backup";
pub const CONFIG_BACKUP_VERSION: u32 = 1;
/// Keep backups large enough for the largest configuration accepted by the
/// store, including JSON metadata and pretty-printing overhead.
pub const CONFIG_BACKUP_MAX_BYTES: usize = crate::config::MAX_CONFIG_FILE_BYTES * 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigBackupWire {
    format: String,
    version: u32,
    created_unix: u64,
    checksum_sha256: String,
    config: Config,
}

#[derive(Debug, Clone)]
pub struct ParsedConfigBackup {
    pub created_unix: u64,
    pub checksum_sha256: String,
    pub config: Config,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigBackupPreview {
    pub created_unix: u64,
    pub checksum_sha256: String,
    pub rule_count: usize,
    pub identical_to_current: bool,
    /// `autostart` mirrors the OS Run registry entry and is intentionally kept
    /// at the current runtime value rather than restored from serialized data.
    pub autostart_differs: bool,
}

fn checksum_serialized(value: &impl Serialize) -> Result<String> {
    let canonical = serde_json::to_vec(value).context("无法序列化配置以计算校验和")?;
    let digest = Sha256::digest(&canonical);
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn checksum_hex(config: &Config) -> Result<String> {
    checksum_serialized(config)
}

fn reject_unknown_fields(input: &Value, normalized: &Value, path: &str) -> Result<()> {
    match (input, normalized) {
        (Value::Object(input_map), Value::Object(normalized_map)) => {
            for (key, input_value) in input_map {
                let Some(normalized_value) = normalized_map.get(key) else {
                    bail!("配置备份在 {path} 包含不支持的字段");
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

/// Export a complete configuration backup as strict pretty JSON. The caller
/// chooses the timestamp so tests are deterministic; no files are written.
pub fn export_config_backup(config: &Config, created_unix: u64) -> Result<String> {
    config.validate().context("当前配置无效，无法导出备份")?;
    let checksum_sha256 = checksum_hex(config)?;
    let wire = ConfigBackupWire {
        format: CONFIG_BACKUP_FORMAT.to_string(),
        version: CONFIG_BACKUP_VERSION,
        created_unix,
        checksum_sha256,
        config: config.clone(),
    };
    let text = serde_json::to_string_pretty(&wire).context("无法序列化完整配置备份")?;
    if text.len() > CONFIG_BACKUP_MAX_BYTES {
        bail!(
            "配置备份超过 {CONFIG_BACKUP_MAX_BYTES} 字节上限，无法导出；请减少规则正文或描述后再试"
        );
    }
    Ok(text)
}

/// Strictly parse a local backup, rejecting unknown fields, mismatched
/// format/version, checksum mismatch and invalid configuration.
pub fn parse_config_backup(text: &str) -> Result<ParsedConfigBackup> {
    if text.is_empty() {
        bail!("配置备份文本为空");
    }
    if text.len() > CONFIG_BACKUP_MAX_BYTES {
        bail!("配置备份超过 {CONFIG_BACKUP_MAX_BYTES} 字节上限");
    }
    let input: Value = serde_json::from_str(text).context("配置备份不是合法严格 JSON")?;
    let wire: ConfigBackupWire =
        serde_json::from_value(input.clone()).context("配置备份结构不符合当前格式")?;
    if wire.format != CONFIG_BACKUP_FORMAT {
        bail!("不支持的配置备份格式标识");
    }
    if wire.version != CONFIG_BACKUP_VERSION {
        bail!(
            "不支持的配置备份版本 {}（当前支持 {}）",
            wire.version,
            CONFIG_BACKUP_VERSION
        );
    }
    let normalized = serde_json::to_value(&wire).context("无法规范化配置备份用于字段校验")?;
    reject_unknown_fields(&input, &normalized, "配置备份")?;
    // Existing backups checksum the compact Config struct serialization. A
    // backup exported before a later defaulted field was added still carries
    // that exact compact object without the new member, so also verify the
    // preserved-order raw `config` value. Reordering or editing either form
    // breaks the checksum; accepting the normalized form keeps compatibility
    // with backups of the current complete schema.
    let raw_config = input.get("config").context("配置备份缺少 config 对象")?;
    let expected_normalized = checksum_hex(&wire.config)?;
    let expected_raw = checksum_serialized(raw_config)?;
    if wire.checksum_sha256 != expected_normalized && wire.checksum_sha256 != expected_raw {
        bail!("配置备份校验和不匹配，文件可能损坏或被修改");
    }
    wire.config.validate().context("配置备份中的配置无效")?;
    Ok(ParsedConfigBackup {
        created_unix: wire.created_unix,
        checksum_sha256: wire.checksum_sha256,
        config: wire.config,
    })
}

/// Describe a parsed backup without exposing full rule payloads to the UI.
pub fn preview_config_backup(current: &Config, text: &str) -> Result<ConfigBackupPreview> {
    let backup = parse_config_backup(text)?;
    Ok(ConfigBackupPreview {
        created_unix: backup.created_unix,
        checksum_sha256: backup.checksum_sha256,
        rule_count: backup.config.rules.len(),
        identical_to_current: backup.config == *current,
        autostart_differs: backup.config.autostart != current.autostart,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn backup_roundtrip_detects_changes_and_excludes_nothing_but_machine_state_is_previewed() {
        let mut config = Config::default();
        config.server.port = 31234;
        config.autostart = true;
        let text = export_config_backup(&config, 1_700_000_000).unwrap();
        let parsed = parse_config_backup(&text).unwrap();
        assert_eq!(parsed.created_unix, 1_700_000_000);
        assert_eq!(parsed.config, config);
        assert_eq!(parsed.checksum_sha256.len(), 64);
        let preview = preview_config_backup(&config, &text).unwrap();
        assert!(preview.identical_to_current);
        assert!(!preview.autostart_differs);

        let mut current = config.clone();
        current.server.port = 31235;
        current.autostart = false;
        let preview = preview_config_backup(&current, &text).unwrap();
        assert!(!preview.identical_to_current);
        assert!(preview.autostart_differs);
    }

    #[test]
    fn backup_rejects_checksum_unknown_fields_versions_and_invalid_config() {
        let config = Config::default();
        let text = export_config_backup(&config, 42).unwrap();
        let mut value: Value = serde_json::from_str(&text).unwrap();

        let mut bad_checksum = value.clone();
        bad_checksum["config"]["server"]["port"] = Value::from(32000u64);
        assert!(
            parse_config_backup(&bad_checksum.to_string())
                .unwrap_err()
                .to_string()
                .contains("校验和")
        );

        let mut unknown = value.clone();
        unknown["config"]["server"]["unexpected"] = Value::Bool(true);
        assert!(parse_config_backup(&unknown.to_string()).is_err());

        value["version"] = Value::from(99);
        assert!(
            parse_config_backup(&value.to_string())
                .unwrap_err()
                .to_string()
                .contains("版本")
        );

        let mut invalid_value: Value =
            serde_json::from_str(&export_config_backup(&config, 42).unwrap()).unwrap();
        invalid_value["config"]["server"]["port"] = Value::from(0);
        let mut wire: ConfigBackupWire = serde_json::from_value(invalid_value).unwrap();
        wire.checksum_sha256 = checksum_hex(&wire.config).unwrap();
        assert!(parse_config_backup(&serde_json::to_string(&wire).unwrap()).is_err());
        assert!(parse_config_backup("").is_err());
        assert!(parse_config_backup(&" ".repeat(CONFIG_BACKUP_MAX_BYTES + 1)).is_err());
    }

    #[test]
    fn backup_export_rejects_text_over_limit() {
        let mut config = Config::default();
        config.rules[0].description = "x".repeat(CONFIG_BACKUP_MAX_BYTES);
        let error = export_config_backup(&config, 42).unwrap_err();
        assert!(error.to_string().contains("字节上限"));
    }

    #[test]
    fn backup_roundtrips_config_beyond_old_four_mib_limit() {
        let mut config = Config::default();
        config.rules[0].description = "x".repeat(5 * 1024 * 1024);
        let text = export_config_backup(&config, 42).unwrap();
        assert!(text.len() > 4 * 1024 * 1024);
        let parsed = parse_config_backup(&text).unwrap();
        assert_eq!(parsed.config, config);
    }

    #[test]
    fn older_backup_missing_new_defaulted_fields_verifies_its_original_checksum() {
        let text = export_config_backup(&Config::default(), 42).unwrap();
        let mut legacy: Value = serde_json::from_str(&text).unwrap();
        let server = legacy["config"]["server"].as_object_mut().unwrap();
        assert!(server.remove("max_connections").is_some());
        assert!(server.remove("max_concurrent_stream_uploads").is_some());
        legacy["checksum_sha256"] = Value::String(checksum_serialized(&legacy["config"]).unwrap());
        let parsed = parse_config_backup(&legacy.to_string()).unwrap();
        assert_eq!(parsed.config.server.max_connections, 512);
        assert_eq!(parsed.config.server.max_concurrent_stream_uploads, 4);

        legacy["config"]["server"]["port"] = Value::from(32000u64);
        assert!(parse_config_backup(&legacy.to_string()).is_err());
    }
}
