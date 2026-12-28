use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration as StdDuration, Instant},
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
use serde::{Deserialize, Serialize};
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

const CA_PAIR_INTENT_VERSION: u32 = 1;
const CA_PAIR_INTENT_FILE: &str = "root-ca-pair.intent.json";
const MAX_CA_PAIR_INTENT_BYTES: u64 = 256 * 1024;
const MAX_CA_PEM_FILE_BYTES: u64 = 1024 * 1024;
const CA_OPERATION_LOCK_FILE: &str = ".operations.lock";
const CA_OPERATION_LOCK_WAIT: StdDuration = StdDuration::from_secs(5);
const CA_OPERATION_LOCK_RETRY: StdDuration = StdDuration::from_millis(10);

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CaPairCommitIntent {
    version: u32,
    previous_cert_sha256: Option<String>,
    previous_key_sha256: Option<String>,
    next_cert_pem: String,
    next_key_pem: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaPairCommitStage {
    IntentSaved,
    KeyWritten,
    CertWritten,
    IntentRemoved,
}

#[cfg(test)]
thread_local! {
    static CA_PAIR_FAULT: std::cell::Cell<Option<CaPairCommitStage>> =
        const { std::cell::Cell::new(None) };
    static CA_PAIR_ERROR: std::cell::Cell<Option<CaPairCommitStage>> =
        const { std::cell::Cell::new(None) };
}

fn ca_pair_fault(stage: CaPairCommitStage) -> Result<()> {
    #[cfg(test)]
    if CA_PAIR_FAULT.with(|fault| fault.get()) == Some(stage) {
        panic!("注入 CA 证书对提交中断: {stage:?}");
    }
    #[cfg(test)]
    if CA_PAIR_ERROR.with(|fault| fault.get()) == Some(stage) {
        bail!("注入 CA 证书对提交错误: {stage:?}");
    }
    let _ = stage;
    Ok(())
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
    fn ca_paths(home: &Path) -> CaPaths {
        let ca_dir = home.join("ca");
        CaPaths {
            cert: ca_dir.join("root-ca.crt"),
            key: ca_dir.join("root-ca.key"),
        }
    }

    fn pair_intent_path(home: &Path) -> PathBuf {
        home.join("ca").join(CA_PAIR_INTENT_FILE)
    }

    fn operation_lock_path(home: &Path) -> PathBuf {
        home.join("ca").join(CA_OPERATION_LOCK_FILE)
    }

    /// Load the existing CA or create a new ECDSA P-256 root on first use.
    pub fn ensure(home: &Path) -> Result<Self> {
        Self::ensure_with_lock_wait(home, CA_OPERATION_LOCK_WAIT)
    }

    fn ensure_with_lock_wait(home: &Path, wait: StdDuration) -> Result<Self> {
        let _operation_lock = acquire_ca_operation_lock(home, wait, CA_OPERATION_LOCK_RETRY)?;
        let paths = Self::ca_paths(home);
        let intent_path = Self::pair_intent_path(home);
        if let Some(intent) = read_pair_intent(&intent_path)? {
            return recover_pair_commit(paths, &intent_path, intent);
        }
        match (paths.cert.exists(), paths.key.exists()) {
            (true, true) => {
                let cert_pem = read_ca_pem(&paths.cert, "根证书")?;
                let key_pem = read_ca_pem(&paths.key, "根证书私钥")?;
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
        Self::reset_with_lock_wait(home, CA_OPERATION_LOCK_WAIT)
    }

    fn reset_with_lock_wait(home: &Path, wait: StdDuration) -> Result<Self> {
        // Generate and validate the replacement before replacing either file;
        // generate() restores the previous key if committing the new pair fails.
        let _operation_lock = acquire_ca_operation_lock(home, wait, CA_OPERATION_LOCK_RETRY)?;
        let intent_path = Self::pair_intent_path(home);
        if let Some(intent) = read_pair_intent(&intent_path)? {
            recover_pair_commit(Self::ca_paths(home), &intent_path, intent)
                .context("无法恢复上次未完成的根证书提交，未生成新根证书")?;
        }
        Self::generate(home)
    }

    fn generate(home: &Path) -> Result<Self> {
        let ca_dir = home.join("ca");
        fs::create_dir_all(&ca_dir)
            .with_context(|| format!("无法创建证书目录 {}", ca_dir.display()))?;
        let paths = Self::ca_paths(home);
        let intent_path = ca_dir.join(CA_PAIR_INTENT_FILE);
        if intent_path.exists() {
            bail!(
                "检测到未完成的根证书提交意图 {}，请重新加载根证书以恢复",
                intent_path.display()
            );
        }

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
        let old_cert = read_optional_private(&paths.cert)?;
        let old_key = read_optional_private(&paths.key)?;
        let intent = CaPairCommitIntent {
            version: CA_PAIR_INTENT_VERSION,
            previous_cert_sha256: old_cert.as_deref().map(sha256_hex),
            previous_key_sha256: old_key.as_deref().map(sha256_hex),
            next_cert_pem: cert_pem.clone(),
            next_key_pem: key_pem.clone(),
        };
        let intent_bytes = serde_json::to_vec(&intent).context("无法编码根证书提交意图")?;
        crate::state_file::write_private_atomic(&intent_path, &intent_bytes)
            .context("无法保存根证书提交意图；原证书文件未修改")?;

        let commit = (|| -> Result<()> {
            ca_pair_fault(CaPairCommitStage::IntentSaved)?;
            crate::state_file::write_private_atomic(&paths.key, key_pem.as_bytes())
                .context("无法写入根证书私钥")?;
            ca_pair_fault(CaPairCommitStage::KeyWritten)?;
            crate::state_file::write_private_atomic(&paths.cert, cert_pem.as_bytes())
                .context("无法写入根证书")?;
            ca_pair_fault(CaPairCommitStage::CertWritten)?;
            Ok(())
        })();
        if let Err(error) = commit {
            return Err(rollback_pair_commit_error(
                &intent_path,
                &paths,
                old_cert.as_deref(),
                old_key.as_deref(),
                error,
            ));
        }
        remove_pair_intent(&intent_path)
            .context("新根证书对已写入，但无法清理提交意图；下次加载将复核并恢复")?;
        ca_pair_fault(CaPairCommitStage::IntentRemoved)?;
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

fn acquire_ca_operation_lock(
    home: &Path,
    wait: StdDuration,
    retry: StdDuration,
) -> Result<fs::File> {
    let ca_dir = home.join("ca");
    fs::create_dir_all(&ca_dir)
        .with_context(|| format!("无法创建证书目录 {}", ca_dir.display()))?;
    let path = CertificateAuthority::operation_lock_path(home);
    let file = crate::state_file::open_private_lock(&path)
        .with_context(|| format!("无法打开根证书操作锁 {}", path.display()))?;
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    bail!(
                        "等待另一实例释放根证书操作锁超时（{} ms）：{}",
                        wait.as_millis(),
                        path.display()
                    );
                }
                std::thread::sleep(retry);
            }
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(error)
                    .with_context(|| format!("无法锁定根证书操作锁 {}", path.display()));
            }
        }
    }
}

fn read_bounded_from_file(file: fs::File, path: &Path, limit: u64, label: &str) -> Result<Vec<u8>> {
    let metadata = file
        .metadata()
        .with_context(|| format!("无法读取{label}信息 {}", path.display()))?;
    if !metadata.is_file() {
        bail!("{label} {} 不是普通文件", path.display());
    }
    if metadata.len() > limit {
        bail!("{label} {} 超过 {limit} 字节上限", path.display());
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("无法读取{label} {}", path.display()))?;
    if bytes.len() as u64 > limit {
        bail!("{label} {} 超过 {limit} 字节上限", path.display());
    }
    Ok(bytes)
}

fn read_optional_private(path: &Path) -> Result<Option<Vec<u8>>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("无法读取现有 CA 文件 {}", path.display()));
        }
    };
    read_bounded_from_file(file, path, MAX_CA_PEM_FILE_BYTES, "现有 CA 文件").map(Some)
}

fn read_ca_pem(path: &Path, label: &str) -> Result<String> {
    let file =
        fs::File::open(path).with_context(|| format!("无法读取{label} {}", path.display()))?;
    let bytes = read_bounded_from_file(file, path, MAX_CA_PEM_FILE_BYTES, label)?;
    String::from_utf8(bytes)
        .map_err(|_| anyhow::anyhow!("{label}不是有效的 UTF-8 文本: {}", path.display()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn matches_previous_target(current: Option<&[u8]>, previous_sha256: Option<&str>) -> bool {
    match (current, previous_sha256) {
        (None, None) => true,
        (Some(bytes), Some(expected)) => sha256_hex(bytes) == expected,
        _ => false,
    }
}

fn read_pair_intent(path: &Path) -> Result<Option<CaPairCommitIntent>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("无法读取根证书提交意图元数据 {}", path.display()));
        }
    };
    if !metadata.is_file() {
        bail!(
            "根证书提交意图 {} 不是普通文件，无法确认根证书状态",
            path.display()
        );
    }
    if metadata.len() > MAX_CA_PAIR_INTENT_BYTES {
        bail!(
            "根证书提交意图 {} 超过 {MAX_CA_PAIR_INTENT_BYTES} 字节上限，无法确认根证书状态",
            path.display()
        );
    }
    let file = fs::File::open(path)
        .with_context(|| format!("无法打开根证书提交意图 {}", path.display()))?;
    let bytes = read_bounded_from_file(file, path, MAX_CA_PAIR_INTENT_BYTES, "根证书提交意图")?;
    let intent: CaPairCommitIntent = serde_json::from_slice(&bytes).with_context(|| {
        format!(
            "无法解析根证书提交意图 {}，现有根证书文件保持不变",
            path.display()
        )
    })?;
    if intent.version != CA_PAIR_INTENT_VERSION {
        bail!(
            "不支持的根证书提交意图版本 {}；现有根证书文件保持不变",
            intent.version
        );
    }
    Ok(Some(intent))
}

fn remove_pair_intent(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("无法删除根证书提交意图 {}", path.display()))
        }
    }
}

fn recover_pair_commit(
    paths: CaPaths,
    intent_path: &Path,
    intent: CaPairCommitIntent,
) -> Result<CertificateAuthority> {
    let next = CertificateAuthority::from_pem(
        intent.next_cert_pem.clone(),
        intent.next_key_pem.clone(),
        paths.clone(),
    )
    .context("根证书提交意图中的新证书对无法加载；原文件保持不变")?;
    let current_cert = read_optional_private(&paths.cert)?;
    let current_key = read_optional_private(&paths.key)?;
    let cert_is_next = current_cert.as_deref() == Some(intent.next_cert_pem.as_bytes());
    let key_is_next = current_key.as_deref() == Some(intent.next_key_pem.as_bytes());
    let cert_is_previous = matches_previous_target(
        current_cert.as_deref(),
        intent.previous_cert_sha256.as_deref(),
    );
    let key_is_previous = matches_previous_target(
        current_key.as_deref(),
        intent.previous_key_sha256.as_deref(),
    );
    if !(cert_is_next || cert_is_previous) || !(key_is_next || key_is_previous) {
        bail!(
            "检测到未完成的根证书提交，但现有证书或私钥已被外部修改；已保留提交意图 {} 与原文件，请恢复原文件后重试",
            intent_path.display()
        );
    }
    if !key_is_next {
        crate::state_file::write_private_atomic(&paths.key, next.key_pem().as_bytes())
            .context("恢复未完成的根证书提交时无法写入新私钥")?;
    }
    if !cert_is_next {
        crate::state_file::write_private_atomic(&paths.cert, next.cert_pem().as_bytes())
            .context("恢复未完成的根证书提交时无法写入新证书")?;
    }
    remove_pair_intent(intent_path)?;
    Ok(next)
}

fn rollback_pair_commit_error(
    intent_path: &Path,
    paths: &CaPaths,
    old_cert: Option<&[u8]>,
    old_key: Option<&[u8]>,
    error: anyhow::Error,
) -> anyhow::Error {
    let key_restore = restore_optional_private(&paths.key, old_key);
    let cert_restore = restore_optional_private(&paths.cert, old_cert);
    match (key_restore, cert_restore) {
        (Ok(()), Ok(())) => match remove_pair_intent(intent_path) {
            Ok(()) => error.context("提交新根证书对失败；已恢复原根证书对"),
            Err(remove_error) => error.context(format!(
                "提交新根证书对失败；已恢复原根证书对，但无法清理提交意图：{remove_error:#}"
            )),
        },
        (key_restore, cert_restore) => {
            let mut failures = Vec::new();
            if let Err(key_error) = key_restore {
                failures.push(format!("恢复原私钥失败：{key_error:#}"));
            }
            if let Err(cert_error) = cert_restore {
                failures.push(format!("恢复原根证书失败：{cert_error:#}"));
            }
            error.context(format!(
                "提交新根证书对失败，回滚不完整（{}）；已保留提交意图 {} 供下次恢复",
                failures.join("；"),
                intent_path.display()
            ))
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

    static TEMP_HOME_SEQUENCE: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);

    fn temp_home() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = TEMP_HOME_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "ds-core-ca-{}-{nonce}-{sequence}",
            std::process::id()
        ))
    }

    fn interrupt_pair_commit(
        stage: CaPairCommitStage,
        action: impl FnOnce() + std::panic::UnwindSafe,
    ) {
        CA_PAIR_FAULT.with(|fault| fault.set(Some(stage)));
        let result = std::panic::catch_unwind(action);
        CA_PAIR_FAULT.with(|fault| fault.set(None));
        assert!(
            result.is_err(),
            "expected the injected interruption at stage {stage:?}"
        );
    }

    fn inject_pair_commit_error<T>(
        stage: CaPairCommitStage,
        action: impl FnOnce() -> Result<T>,
    ) -> anyhow::Error {
        CA_PAIR_ERROR.with(|fault| fault.set(Some(stage)));
        let result = action();
        CA_PAIR_ERROR.with(|fault| fault.set(None));
        match result {
            Ok(_) => panic!("expected the injected error at stage {stage:?}"),
            Err(error) => error,
        }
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
        let lock = CertificateAuthority::operation_lock_path(&home);
        assert_eq!(
            fs::metadata(&lock).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn concurrent_ensure_on_empty_home_returns_the_same_root() {
        let home = temp_home();
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let results = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for _ in 0..2 {
                let home = home.clone();
                let barrier = barrier.clone();
                handles.push(scope.spawn(move || {
                    barrier.wait();
                    CertificateAuthority::ensure(&home).map(|ca| ca.fingerprint())
                }));
            }
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect::<Vec<_>>()
        });
        let first = results[0].as_ref().unwrap();
        let second = results[1].as_ref().unwrap();
        assert_eq!(first, second, "both instances must load/create one root");
        let loaded = CertificateAuthority::ensure(&home).unwrap();
        assert_eq!(&loaded.fingerprint(), first);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn held_operation_lock_blocks_ensure_and_reset_before_modifying_files() {
        let home = temp_home();
        let old = CertificateAuthority::ensure(&home).unwrap();
        let old_fingerprint = old.fingerprint();
        let paths = CertificateAuthority::ca_paths(&home);
        let old_cert = fs::read(&paths.cert).unwrap();
        let old_key = fs::read(&paths.key).unwrap();
        let lock_path = CertificateAuthority::operation_lock_path(&home);
        let held = acquire_ca_operation_lock(
            &home,
            StdDuration::from_secs(1),
            StdDuration::from_millis(5),
        )
        .unwrap();

        for label in ["ensure", "reset"] {
            let started = Instant::now();
            let result = if label == "ensure" {
                CertificateAuthority::ensure_with_lock_wait(&home, StdDuration::from_millis(80))
                    .map(|_| ())
            } else {
                CertificateAuthority::reset_with_lock_wait(&home, StdDuration::from_millis(80))
                    .map(|_| ())
            };
            let elapsed = started.elapsed();
            let error = result.expect_err("held CA lock must cause a bounded error");
            let rendered = format!("{error:#}");
            assert!(
                rendered.contains("等待另一实例释放根证书操作锁超时"),
                "{label}: {rendered}"
            );
            assert!(
                elapsed >= StdDuration::from_millis(40) && elapsed < StdDuration::from_secs(2),
                "{label}: bounded wait was {elapsed:?}"
            );
            assert_eq!(fs::read(&paths.cert).unwrap(), old_cert);
            assert_eq!(fs::read(&paths.key).unwrap(), old_key);
            assert!(!CertificateAuthority::pair_intent_path(&home).exists());
        }

        drop(held);
        let loaded = CertificateAuthority::ensure(&home).unwrap();
        assert_eq!(loaded.fingerprint(), old_fingerprint);
        assert!(lock_path.exists(), "operation lock file is not deleted");
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn invalid_existing_certificate_target_leaves_previous_private_key_untouched() {
        let home = temp_home();
        let ca_dir = home.join("ca");
        fs::create_dir_all(&ca_dir).unwrap();
        let old_key = b"previous-key-marker";
        fs::write(ca_dir.join("root-ca.key"), old_key).unwrap();
        // Reading the old certificate target fails before an intent or a new
        // private key is written, so the existing key must remain untouched.
        fs::create_dir(ca_dir.join("root-ca.crt")).unwrap();
        assert!(CertificateAuthority::generate(&home).is_err());
        assert_eq!(fs::read(ca_dir.join("root-ca.key")).unwrap(), old_key);
        assert!(
            !CertificateAuthority::pair_intent_path(&home).exists(),
            "the preflight failure must not leave a commit intent"
        );
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn synchronous_pair_commit_failure_restores_previous_pair_and_clears_intent() {
        for stage in [
            CaPairCommitStage::IntentSaved,
            CaPairCommitStage::KeyWritten,
            CaPairCommitStage::CertWritten,
        ] {
            let home = temp_home();
            let old = CertificateAuthority::ensure(&home).unwrap();
            let old_fingerprint = old.fingerprint();
            let intent_path = CertificateAuthority::pair_intent_path(&home);
            let paths = old.paths();
            let old_cert_bytes = fs::read(&paths.cert).unwrap();
            let old_key_bytes = fs::read(&paths.key).unwrap();

            let error = inject_pair_commit_error(stage, || CertificateAuthority::reset(&home));
            let rendered = format!("{error:#}");
            assert!(
                rendered.contains("已恢复原根证书对"),
                "{stage:?}: {rendered}"
            );
            assert!(!intent_path.exists(), "intent must be cleared at {stage:?}");
            assert_eq!(fs::read(&paths.cert).unwrap(), old_cert_bytes);
            assert_eq!(fs::read(&paths.key).unwrap(), old_key_bytes);

            let reloaded = CertificateAuthority::ensure(&home).unwrap();
            assert_eq!(reloaded.fingerprint(), old_fingerprint);
            let _ = fs::remove_dir_all(home);
        }
    }

    #[test]
    fn interrupted_reset_pair_commit_is_completed_by_next_ensure_at_each_stage() {
        for stage in [
            CaPairCommitStage::IntentSaved,
            CaPairCommitStage::KeyWritten,
            CaPairCommitStage::CertWritten,
            CaPairCommitStage::IntentRemoved,
        ] {
            let home = temp_home();
            let old = CertificateAuthority::ensure(&home).unwrap();
            let old_fingerprint = old.fingerprint();
            let intent_path = CertificateAuthority::pair_intent_path(&home);

            interrupt_pair_commit(stage, || {
                let _ = CertificateAuthority::reset(&home);
            });
            let pending = read_pair_intent(&intent_path).unwrap();
            assert_eq!(pending.is_some(), stage != CaPairCommitStage::IntentRemoved);

            let recovered = CertificateAuthority::ensure(&home).unwrap();
            assert_ne!(
                recovered.fingerprint(),
                old_fingerprint,
                "reset must complete its candidate pair at stage {stage:?}"
            );
            if let Some(intent) = pending {
                assert_eq!(recovered.cert_pem(), intent.next_cert_pem);
                assert_eq!(recovered.key_pem(), intent.next_key_pem);
            }
            assert!(!intent_path.exists());
            let paths = recovered.paths();
            assert_eq!(
                fs::read(&paths.cert).unwrap(),
                recovered.cert_pem().as_bytes()
            );
            assert_eq!(
                fs::read(&paths.key).unwrap(),
                recovered.key_pem().as_bytes()
            );
            assert!(recovered.server_config("recovered.test").is_ok());

            let reloaded = CertificateAuthority::ensure(&home).unwrap();
            assert_eq!(reloaded.fingerprint(), recovered.fingerprint());
            let _ = fs::remove_dir_all(home);
        }
    }

    #[test]
    fn interrupted_initial_pair_commit_recovers_a_valid_root() {
        let home = temp_home();
        let intent_path = CertificateAuthority::pair_intent_path(&home);
        interrupt_pair_commit(CaPairCommitStage::KeyWritten, || {
            let _ = CertificateAuthority::ensure(&home);
        });
        assert!(intent_path.exists());
        let paths = CertificateAuthority::ca_paths(&home);
        assert!(paths.key.exists());
        assert!(!paths.cert.exists());
        let pending = read_pair_intent(&intent_path).unwrap().unwrap();

        let recovered = CertificateAuthority::ensure(&home).unwrap();
        assert_eq!(recovered.cert_pem(), pending.next_cert_pem);
        assert_eq!(recovered.key_pem(), pending.next_key_pem);
        assert_eq!(
            fs::read(&paths.cert).unwrap(),
            pending.next_cert_pem.as_bytes()
        );
        assert_eq!(
            fs::read(&paths.key).unwrap(),
            pending.next_key_pem.as_bytes()
        );
        assert!(!intent_path.exists());
        assert!(recovered.server_config("first-root.test").is_ok());
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn pending_pair_intent_refuses_to_overwrite_an_externally_modified_target() {
        let home = temp_home();
        let old = CertificateAuthority::ensure(&home).unwrap();
        let intent_path = CertificateAuthority::pair_intent_path(&home);
        interrupt_pair_commit(CaPairCommitStage::IntentSaved, || {
            let _ = CertificateAuthority::reset(&home);
        });
        let pending_intent_bytes = fs::read(&intent_path).unwrap();
        let paths = old.paths();
        let external_cert = b"externally-replaced-certificate";
        fs::write(&paths.cert, external_cert).unwrap();

        let error = match CertificateAuthority::ensure(&home) {
            Ok(_) => panic!("ensure must not overwrite an external certificate change"),
            Err(error) => error,
        };
        let rendered = format!("{error:#}");
        assert!(rendered.contains("已被外部修改"), "{rendered}");
        assert_eq!(fs::read(&paths.cert).unwrap(), external_cert);
        assert_eq!(fs::read(&paths.key).unwrap(), old.key_pem().as_bytes());
        assert_eq!(fs::read(&intent_path).unwrap(), pending_intent_bytes);

        fs::write(&paths.cert, old.cert_pem().as_bytes()).unwrap();
        let recovered = CertificateAuthority::ensure(&home).unwrap();
        assert_ne!(recovered.fingerprint(), old.fingerprint());
        assert!(!intent_path.exists());
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn corrupt_or_oversized_pair_intent_preserves_files_for_manual_recovery() {
        let home = temp_home();
        let old = CertificateAuthority::ensure(&home).unwrap();
        let intent_path = CertificateAuthority::pair_intent_path(&home);
        interrupt_pair_commit(CaPairCommitStage::IntentSaved, || {
            let _ = CertificateAuthority::reset(&home);
        });
        let paths = old.paths();
        let original_cert = fs::read(&paths.cert).unwrap();
        let original_key = fs::read(&paths.key).unwrap();

        let corrupt = b"{not-valid-root-pair-intent";
        fs::write(&intent_path, corrupt).unwrap();
        let error = match CertificateAuthority::ensure(&home) {
            Ok(_) => panic!("corrupt intent must not be ignored"),
            Err(error) => error,
        };
        let rendered = format!("{error:#}");
        assert!(rendered.contains("无法解析根证书提交意图"), "{rendered}");
        assert_eq!(fs::read(&intent_path).unwrap(), corrupt);
        assert_eq!(fs::read(&paths.cert).unwrap(), original_cert);
        assert_eq!(fs::read(&paths.key).unwrap(), original_key);

        let oversized = vec![b' '; (MAX_CA_PAIR_INTENT_BYTES + 1) as usize];
        fs::write(&intent_path, oversized.as_slice()).unwrap();
        let error = match CertificateAuthority::ensure(&home) {
            Ok(_) => panic!("oversized intent must be rejected"),
            Err(error) => error,
        };
        let rendered = format!("{error:#}");
        assert!(rendered.contains("超过"), "{rendered}");
        assert_eq!(fs::read(&intent_path).unwrap(), oversized);
        assert_eq!(fs::read(&paths.cert).unwrap(), original_cert);
        assert_eq!(fs::read(&paths.key).unwrap(), original_key);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn ca_pem_read_is_bounded_and_requires_regular_utf8_file() {
        let home = temp_home();
        let ca_dir = home.join("ca");
        fs::create_dir_all(&ca_dir).unwrap();
        let cert = ca_dir.join("root-ca.crt");
        fs::write(&cert, vec![b'a'; (MAX_CA_PEM_FILE_BYTES + 1) as usize]).unwrap();
        let error = format!("{:#}", read_ca_pem(&cert, "根证书").unwrap_err());
        assert!(error.contains("字节上限"), "{error}");
        assert!(cert.exists());

        fs::write(&cert, [0xff, 0xfe]).unwrap();
        let error = format!("{:#}", read_ca_pem(&cert, "根证书").unwrap_err());
        assert!(error.contains("UTF-8"), "{error}");

        fs::remove_file(&cert).unwrap();
        fs::create_dir(&cert).unwrap();
        assert!(read_ca_pem(&cert, "根证书").is_err());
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
