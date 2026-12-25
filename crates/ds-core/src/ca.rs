use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, bail};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use rustls::{
    ServerConfig,
    crypto::CryptoProvider,
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
};
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};

#[allow(deprecated)] // ring is the crypto backend shared with rcgen; post-quantum key exchange is out of scope for this local CA build.
pub fn crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

#[derive(Debug, Clone)]
pub struct CaPaths {
    pub cert: PathBuf,
    pub key: PathBuf,
}

struct CaInner {
    cert_pem: String,
    key_pem: String,
    issuer: Issuer<'static, KeyPair>,
    paths: CaPaths,
    cache: Mutex<HashMap<String, CachedLeaf>>,
}

/// Upper bound on in-memory leaf server configs. Active TLS connections keep
/// their own Arc clone, so eviction only affects future handshakes.
pub const MAX_LEAF_CACHE_ENTRIES: usize = 256;

struct CachedLeaf {
    config: Arc<ServerConfig>,
    renew_after: OffsetDateTime,
    last_used: OffsetDateTime,
}

/// Locally generated root CA and an in-memory cache of per-host leaf certificates.
///
/// The private key never leaves the dev-sidecar home directory. Leaf certificates
/// are only generated for hostnames that actually reach the MITM acceptor.
#[derive(Clone)]
pub struct CertificateAuthority {
    inner: Arc<CaInner>,
}

impl CertificateAuthority {
    /// Load the existing CA or create a new ECDSA P-256 root on first use.
    pub fn ensure(home: &Path) -> Result<Self> {
        let ca_dir = home.join("ca");
        let paths = CaPaths {
            cert: ca_dir.join("root-ca.crt"),
            key: ca_dir.join("root-ca.key"),
        };
        match (paths.cert.exists(), paths.key.exists()) {
            (true, true) => {
                let cert_pem = fs::read_to_string(&paths.cert)
                    .with_context(|| format!("无法读取根证书 {}", paths.cert.display()))?;
                let key_pem = fs::read_to_string(&paths.key)
                    .with_context(|| format!("无法读取根证书私钥 {}", paths.key.display()))?;
                Self::from_pem(cert_pem, key_pem, paths)
            }
            (false, false) => Self::generate(home),
            _ => bail!(
                "根证书文件不完整（{} / {}），请在证书中心重新生成",
                paths.cert.display(),
                paths.key.display()
            ),
        }
    }

    /// Discard the current local CA and create a new one. Installed copies must be reinstalled.
    pub fn reset(home: &Path) -> Result<Self> {
        // Generate and validate the replacement before replacing either file;
        // generate() restores the previous key if committing the new pair fails.
        Self::generate(home)
    }

    fn generate(home: &Path) -> Result<Self> {
        let ca_dir = home.join("ca");
        fs::create_dir_all(&ca_dir)
            .with_context(|| format!("无法创建证书目录 {}", ca_dir.display()))?;
        let paths = CaPaths {
            cert: ca_dir.join("root-ca.crt"),
            key: ca_dir.join("root-ca.key"),
        };

        let now = OffsetDateTime::now_utc();
        let mut params = CertificateParams::new(Vec::<String>::new())?;
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(DnType::CommonName, "DevSidecar Rust Local Root CA");
        params
            .distinguished_name
            .push(DnType::OrganizationName, "dev-sidecar-gpui");
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::CrlSign,
        ];
        params.not_before = now - Duration::days(1);
        params.not_after = now + Duration::days(3650);

        let key_pair = KeyPair::generate()?;
        let cert = params.self_signed(&key_pair).context("生成根证书失败")?;
        let cert_pem = cert.pem();
        let key_pem = key_pair.serialize_pem();
        let parsed = Self::from_pem(cert_pem.clone(), key_pem.clone(), paths.clone())
            .context("生成的新根证书无法加载，未修改现有证书")?;
        let old_key = read_optional_private(&paths.key)?;
        if let Err(error) = crate::state_file::write_private_atomic(&paths.key, key_pem.as_bytes())
        {
            return Err(error).context("无法写入根证书私钥；原证书未修改");
        }
        if let Err(error) =
            crate::state_file::write_private_atomic(&paths.cert, cert_pem.as_bytes())
        {
            let rollback =
                restore_optional_private(&paths.key, old_key.as_deref()).with_context(|| {
                    format!("提交新根证书失败，且无法恢复原私钥 {}", paths.key.display())
                });
            return match rollback {
                Ok(()) => Err(error).context("无法写入根证书；已恢复原私钥"),
                Err(rollback_error) => Err(error).context(format!(
                    "无法写入根证书，且恢复原私钥失败：{rollback_error:#}"
                )),
            };
        }
        Ok(parsed)
    }

    fn from_pem(cert_pem: String, key_pem: String, paths: CaPaths) -> Result<Self> {
        let key_pair =
            KeyPair::from_pem(&key_pem).context("无法解析根证书私钥，请重新生成根证书")?;
        let issuer = Issuer::from_ca_cert_pem(&cert_pem, key_pair)
            .context("无法解析根证书，请重新生成根证书")?;
        Ok(Self {
            inner: Arc::new(CaInner {
                cert_pem,
                key_pem,
                issuer,
                paths,
                cache: Mutex::new(HashMap::new()),
            }),
        })
    }

    pub fn paths(&self) -> &CaPaths {
        &self.inner.paths
    }

    pub fn cert_pem(&self) -> &str {
        &self.inner.cert_pem
    }

    #[allow(dead_code)]
    pub fn key_pem(&self) -> &str {
        &self.inner.key_pem
    }

    /// SHA-256 of the certificate PEM, used only as a human-checkable fingerprint in the UI.
    pub fn fingerprint(&self) -> String {
        let digest = Sha256::digest(self.inner.cert_pem.as_bytes());
        let hex = digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        hex[..32].to_string()
    }

    /// Return a cached rustls server config whose leaf certificate is signed for `host`.
    pub fn server_config(&self, host: &str) -> Result<Arc<ServerConfig>> {
        self.server_config_at(host, OffsetDateTime::now_utc())
    }

    /// Deterministic variant used by fake-clock tests. A leaf is re-signed once
    /// it enters the final day before its 365-day validity ends.
    fn server_config_at(&self, host: &str, now: OffsetDateTime) -> Result<Arc<ServerConfig>> {
        let host = host
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if host.is_empty() {
            bail!("无法为空主机名签发证书");
        }

        {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = cache.get_mut(&host)
                && now < entry.renew_after
            {
                entry.last_used = now;
                return Ok(entry.config.clone());
            }
            cache.remove(&host);
        }

        let mut params = CertificateParams::new(vec![host.clone()])
            .with_context(|| format!("主机名 `{host}` 不能用于证书 SAN"))?;
        params.distinguished_name.push(DnType::CommonName, &host);
        params.use_authority_key_identifier_extension = true;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.not_before = now - Duration::days(1);
        let not_after = now + Duration::days(365);
        let renew_after = not_after - Duration::days(1);
        params.not_after = not_after;

        let leaf_key = KeyPair::generate()?;
        let leaf_cert = params
            .signed_by(&leaf_key, &self.inner.issuer)
            .with_context(|| format!("为 {host} 签发叶证书失败"))?;
        let cert_der = leaf_cert.der().clone();
        let key_der = PrivatePkcs8KeyDer::from(leaf_key.serialize_der());
        let config = ServerConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], PrivateKeyDer::Pkcs8(key_der))
            .with_context(|| format!("为 {host} 构建 TLS 服务配置失败"))?;
        let config = Arc::new(config);

        let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cache.get_mut(&host)
            && now < entry.renew_after
        {
            entry.last_used = now;
            return Ok(entry.config.clone());
        }
        cache.remove(&host);
        if cache.len() >= MAX_LEAF_CACHE_ENTRIES
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(
            host,
            CachedLeaf {
                config: config.clone(),
                renew_after,
                last_used: now,
            },
        );
        Ok(config)
    }
}

fn read_optional_private(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => {
            Err(error).with_context(|| format!("无法读取现有 CA 文件 {}", path.display()))
        }
    }
}

fn restore_optional_private(path: &Path, previous: Option<&[u8]>) -> Result<()> {
    match previous {
        Some(bytes) => crate::state_file::write_private_atomic(path, bytes),
        None => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => {
                Err(error).with_context(|| format!("无法移除新建的 CA 文件 {}", path.display()))
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_home() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("ds-core-ca-{}-{nonce}", std::process::id()))
    }

    #[test]
    fn ca_is_persisted_loaded_and_reused() {
        let home = temp_home();
        let ca = CertificateAuthority::ensure(&home).unwrap();
        assert!(ca.paths().cert.exists());
        assert!(ca.paths().key.exists());
        assert!(ca.cert_pem().contains("BEGIN CERTIFICATE"));
        let first = ca.server_config("example.test").unwrap();
        let second = ca.server_config("EXAMPLE.test.").unwrap();
        assert!(Arc::ptr_eq(&first, &second));

        let loaded = CertificateAuthority::ensure(&home).unwrap();
        assert_eq!(ca.fingerprint(), loaded.fingerprint());
        assert!(loaded.server_config("example.test").is_ok());
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn reset_replaces_the_root() {
        let home = temp_home();
        let first = CertificateAuthority::ensure(&home).unwrap();
        let second = CertificateAuthority::reset(&home).unwrap();
        assert_ne!(first.fingerprint(), second.fingerprint());
        let _ = fs::remove_dir_all(home);
    }

    #[cfg(unix)]
    #[test]
    fn ca_certificate_and_private_key_are_private_from_the_start() {
        use std::os::unix::fs::PermissionsExt;

        let home = temp_home();
        let ca = CertificateAuthority::ensure(&home).unwrap();
        let paths = ca.paths();
        assert_eq!(
            fs::metadata(&paths.cert).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&paths.key).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn failed_generation_restores_the_previous_private_key() {
        let home = temp_home();
        let ca_dir = home.join("ca");
        fs::create_dir_all(&ca_dir).unwrap();
        let old_key = b"previous-key-marker";
        fs::write(ca_dir.join("root-ca.key"), old_key).unwrap();
        // Renaming the new certificate over an existing directory fails after
        // the key was written, exercising the compensation path.
        fs::create_dir(ca_dir.join("root-ca.crt")).unwrap();
        assert!(CertificateAuthority::generate(&home).is_err());
        assert_eq!(fs::read(ca_dir.join("root-ca.key")).unwrap(), old_key);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn leaf_cache_reuses_until_renewal_window_and_resigns() {
        let home = temp_home();
        let ca = CertificateAuthority::ensure(&home).unwrap();
        let now = OffsetDateTime::now_utc();
        let first = ca.server_config_at("renew.test", now).unwrap();
        let same = ca
            .server_config_at("renew.test", now + Duration::days(1))
            .unwrap();
        assert!(Arc::ptr_eq(&first, &same));
        let renewed = ca
            .server_config_at("renew.test", now + Duration::days(365))
            .unwrap();
        assert!(!Arc::ptr_eq(&first, &renewed));
        let same_again = ca
            .server_config_at("renew.test", now + Duration::days(365))
            .unwrap();
        assert!(Arc::ptr_eq(&renewed, &same_again));
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn leaf_cache_is_bounded_and_evicts_least_recently_used() {
        let home = temp_home();
        let ca = CertificateAuthority::ensure(&home).unwrap();
        let now = OffsetDateTime::now_utc();
        for index in 0..MAX_LEAF_CACHE_ENTRIES {
            let _ = ca
                .server_config_at(
                    &format!("host-{index}.test"),
                    now + Duration::seconds(index as i64),
                )
                .unwrap();
        }
        assert_eq!(ca.inner.cache.lock().unwrap().len(), MAX_LEAF_CACHE_ENTRIES);
        // Refresh the oldest entry so it is no longer the LRU victim.
        let _ = ca
            .server_config_at("host-0.test", now + Duration::seconds(1_000))
            .unwrap();
        let _ = ca
            .server_config_at("new.test", now + Duration::seconds(1_001))
            .unwrap();
        let cache = ca.inner.cache.lock().unwrap();
        assert_eq!(cache.len(), MAX_LEAF_CACHE_ENTRIES);
        assert!(cache.contains_key("host-0.test"));
        assert!(cache.contains_key("new.test"));
        assert!(!cache.contains_key("host-1.test"));
        drop(cache);
        let _ = fs::remove_dir_all(home);
    }
}
