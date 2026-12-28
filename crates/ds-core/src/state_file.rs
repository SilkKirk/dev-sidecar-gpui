//! Atomic, private replacement for application-owned state files.
//!
//! These files can contain a root CA private key, original tool configuration,
//! or a previous system proxy address. They must never be exposed as a
//! partially written file or created with broad permissions first.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Write `bytes` to a temporary file in the destination directory, sync it,
/// then replace `path` atomically. A failed commit leaves the old file intact.
pub(crate) fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_private_atomic_with(path, bytes, |temp, destination| {
        fs::rename(temp, destination)
    })
}

/// Open an application-owned log for appending without ever exposing a newly
/// created file with broader permissions. Existing files are tightened before
/// the caller can write to them. Callers must serialize rotation and writes.
pub(crate) fn open_private_append(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(path)
        .with_context(|| format!("无法打开私有追加文件 {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .with_context(|| format!("无法收紧私有追加文件权限 {}", path.display()))?;
    }
    #[cfg(windows)]
    apply_private_permissions(path)?;
    Ok(file)
}

/// Open an application-owned lock file for read/write without exposing a
/// newly created empty file with broader permissions. The caller holds the OS
/// lock only through the returned handle; dropping the handle releases it.
pub(crate) fn open_private_lock(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(path)
        .with_context(|| format!("无法打开私有锁文件 {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .with_context(|| format!("无法收紧私有锁文件权限 {}", path.display()))?;
    }
    #[cfg(windows)]
    apply_private_permissions(path)?;
    Ok(file)
}

fn write_private_atomic_with(
    path: &Path,
    bytes: &[u8],
    commit: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("状态文件路径没有父目录 {}", path.display()))?;
    fs::create_dir_all(parent)
        .with_context(|| format!("无法创建状态文件目录 {}", parent.display()))?;
    let (temp, mut file) = create_private_temp(parent, path)?;
    let result = (|| -> Result<()> {
        file.write_all(bytes)
            .with_context(|| format!("无法写入临时状态文件 {}", temp.display()))?;
        file.sync_all()
            .with_context(|| format!("无法同步临时状态文件 {}", temp.display()))?;
        drop(file);
        commit(&temp, path).with_context(|| format!("无法原子替换状态文件 {}", path.display()))?;
        sync_parent_directory(parent);
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn create_private_temp(parent: &Path, path: &Path) -> Result<(PathBuf, File)> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("state");
    let mut collision = None;
    for _ in 0..16 {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!(
            ".{file_name}.tmp-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&temp) {
            Ok(file) => {
                #[cfg(windows)]
                {
                    if let Err(error) = apply_private_permissions(&temp) {
                        drop(file);
                        let _ = fs::remove_file(&temp);
                        return Err(error);
                    }
                }
                return Ok((temp, file));
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => collision = Some(error),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("无法创建临时状态文件 {}", temp.display()));
            }
        }
    }
    Err(collision.unwrap_or_else(|| io::Error::other("临时状态文件名持续冲突")))
        .with_context(|| format!("无法为状态文件 {} 分配临时文件", path.display()))
}

#[cfg(windows)]
fn apply_private_permissions(path: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SetFileSecurityW,
    };

    // Protected DACL: full access only for LocalSystem and the object owner
    // (this user). No inherited Administrators/Users ACE remains.
    let sddl: Vec<u16> = "D:P(A;;FA;;;SY)(A;;FA;;;OW)\0".encode_utf16().collect();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let converted = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    if converted == 0 {
        return Err(io::Error::last_os_error()).context("无法构造私有文件 ACL");
    }
    let wide_path: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let applied =
        unsafe { SetFileSecurityW(wide_path.as_ptr(), DACL_SECURITY_INFORMATION, descriptor) };
    let error = (applied == 0).then(io::Error::last_os_error);
    let _ = unsafe { LocalFree(descriptor) };
    if let Some(error) = error {
        return Err(error).context(format!("无法收紧私有文件 ACL {}", path.display()));
    }
    Ok(())
}

#[cfg(unix)]
fn sync_parent_directory(parent: &Path) {
    // Best effort: the file replacement is already committed. A directory
    // fsync failure must not make callers report that the write itself failed.
    if let Ok(directory) = File::open(parent) {
        let _ = directory.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_directory(_parent: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    static TEMP_DIR_SEQUENCE: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = TEMP_DIR_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "ds-core-{label}-{}-{nonce}-{sequence}",
            std::process::id()
        ))
    }

    #[test]
    fn replaces_the_complete_file_and_removes_temporary_files() {
        let dir = temp_dir("state-atomic");
        let path = dir.join("state.json");
        write_private_atomic(&path, b"first").unwrap();
        write_private_atomic(&path, b"second").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn private_state_is_created_without_group_or_other_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("state-mode");
        let path = dir.join("state.json");
        write_private_atomic(&path, b"secret").unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn private_append_creates_0600_and_keeps_prior_bytes() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("state-append");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("traffic.jsonl");
        let mut first = open_private_append(&path).unwrap();
        first.write_all(b"one\n").unwrap();
        drop(first);
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let mut second = open_private_append(&path).unwrap();
        second.write_all(b"two\n").unwrap();
        drop(second);
        assert_eq!(fs::read(&path).unwrap(), b"one\ntwo\n");
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_commit_preserves_the_old_file_and_cleans_the_temp_file() {
        let dir = temp_dir("state-rollback");
        let path = dir.join("state.json");
        write_private_atomic(&path, b"old").unwrap();
        let result = write_private_atomic_with(&path, b"new", |_, _| {
            Err(io::Error::other("injected commit failure"))
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }
}
