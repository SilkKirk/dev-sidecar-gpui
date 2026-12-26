//! Bounded `certutil` orchestration for the Windows current-user Root store.
//!
//! The command runner is injectable so the install/preview/remove state
//! transitions can be tested without touching a real certificate store. Only
//! the current-user Root list membership is checked; this is not a full chain,
//! policy or browser trust verification.

use std::{
    ffi::OsString,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};

use crate::trust_store::{certutil_store_contains_sha1, parse_certutil_sha1};

/// Bounded timeout for read-only hash/list helper commands.
pub const CERTUTIL_HELPER_TIMEOUT: Duration = Duration::from_secs(15);
/// Bounded timeout for add/delete commands that may show a system prompt.
pub const CERTUTIL_MUTATION_TIMEOUT: Duration = Duration::from_secs(300);
/// Bound for retained stdout/stderr. The Root store listing is rejected as
/// unconfirmed if it exceeds this, rather than returning a false negative.
pub const CERTUTIL_OUTPUT_LIMIT: usize = 4 * 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(20);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertutilOutput {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
}

pub trait CertutilRunner {
    fn run(&self, args: &[OsString], timeout: Duration) -> Result<CertutilOutput>;
}

/// Real runner. It is only called from the Windows certificate UI path, but
/// stays compiled cross-platform for the shared orchestration API.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemCertutilRunner;

impl CertutilRunner for SystemCertutilRunner {
    fn run(&self, args: &[OsString], timeout: Duration) -> Result<CertutilOutput> {
        run_bounded("certutil", args, timeout)
    }
}

fn run_bounded(program: &str, args: &[OsString], timeout: Duration) -> Result<CertutilOutput> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("无法启动 {program}"))?;
    let stdout = child.stdout.take().context("certutil 标准输出管道未创建")?;
    let stderr = child.stderr.take().context("certutil 标准错误管道未创建")?;
    let stdout_reader = thread::spawn(move || read_bounded(stdout));
    let stderr_reader = thread::spawn(move || read_bounded(stderr));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                // A descendant can keep inherited pipes open after the direct
                // child is gone. Do not block timeout reporting on detached
                // readers; they finish when the handles close.
                bail!(
                    "{program} 在 {} ms 内未完成，已终止",
                    timeout.as_millis()
                );
            }
            Ok(None) => thread::sleep(POLL_INTERVAL.min(timeout / 4).max(Duration::from_millis(1))),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error).with_context(|| format!("无法等待 {program} 完成"));
            }
        }
    };
    let (stdout, stdout_truncated) = stdout_reader
        .join()
        .map_err(|_| anyhow!("读取 {program} 标准输出的线程异常退出"))??;
    let (stderr, _) = stderr_reader
        .join()
        .map_err(|_| anyhow!("读取 {program} 标准错误的线程异常退出"))??;
    Ok(CertutilOutput {
        success: status.success(),
        code: status.code(),
        stdout,
        stderr,
        stdout_truncated,
    })
}

fn read_bounded(mut reader: impl Read) -> Result<(String, bool)> {
    let mut retained = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; 4096];
    loop {
        let read = reader.read(&mut chunk).context("读取 certutil 输出失败")?;
        if read == 0 {
            break;
        }
        let remaining = CERTUTIL_OUTPUT_LIMIT.saturating_sub(retained.len());
        if read > remaining {
            retained.extend_from_slice(&chunk[..remaining]);
            truncated = true;
        } else {
            retained.extend_from_slice(&chunk[..read]);
        }
    }
    Ok((String::from_utf8_lossy(&retained).into_owned(), truncated))
}

fn checked_output(output: CertutilOutput, label: &str) -> Result<CertutilOutput> {
    if !output.success {
        let detail = output.stderr.trim();
        let detail: String = if detail.is_empty() {
            "无错误输出".to_string()
        } else {
            detail.chars().take(400).collect()
        };
        let code = output
            .code
            .map_or_else(|| "unknown".to_string(), |code| code.to_string());
        bail!("{label} 失败（退出码 {code}）：{detail}");
    }
    Ok(output)
}

pub fn certutil_sha1(runner: &dyn CertutilRunner, cert_path: &Path) -> Result<String> {
    let args = vec![
        OsString::from("-hashfile"),
        cert_path.as_os_str().to_os_string(),
        OsString::from("SHA1"),
    ];
    let output = runner
        .run(&args, CERTUTIL_HELPER_TIMEOUT)
        .context("无法运行 certutil -hashfile")?;
    let output = checked_output(output, "certutil -hashfile")?;
    parse_certutil_sha1(&output.stdout)
        .ok_or_else(|| anyhow!("无法从 certutil -hashfile 输出解析证书 SHA-1 指纹"))
}

pub fn certutil_root_contains(runner: &dyn CertutilRunner, sha1: &str) -> Result<bool> {
    let args = vec![
        OsString::from("-user"),
        OsString::from("-store"),
        OsString::from("Root"),
    ];
    let output = runner
        .run(&args, CERTUTIL_HELPER_TIMEOUT)
        .context("无法运行 certutil -user -store Root")?;
    let output = checked_output(output, "certutil -user -store Root")?;
    if output.stdout_truncated {
        bail!(
            "certutil -user -store Root 输出超过 {CERTUTIL_OUTPUT_LIMIT} 字节上限，无法确认指纹"
        );
    }
    Ok(certutil_store_contains_sha1(&output.stdout, sha1))
}

pub fn verify_certutil_install(runner: &dyn CertutilRunner, cert_path: &Path) -> Result<bool> {
    let sha1 = certutil_sha1(runner, cert_path)?;
    certutil_root_contains(runner, &sha1)
}

pub fn install_certutil_root(runner: &dyn CertutilRunner, cert_path: &Path) -> Result<bool> {
    let args = vec![
        OsString::from("-user"),
        OsString::from("-addstore"),
        OsString::from("Root"),
        cert_path.as_os_str().to_os_string(),
    ];
    let output = runner
        .run(&args, CERTUTIL_MUTATION_TIMEOUT)
        .context("无法运行 certutil 安装根证书")?;
    checked_output(output, "certutil -addstore Root")?;
    verify_certutil_install(runner, cert_path)
}

pub fn prepare_certutil_removal(
    runner: &dyn CertutilRunner,
    cert_path: &Path,
) -> Result<(String, bool)> {
    let sha1 = certutil_sha1(runner, cert_path)?;
    let present = certutil_root_contains(runner, &sha1)?;
    Ok((sha1, present))
}

pub fn remove_certutil_root(
    runner: &dyn CertutilRunner,
    sha1: &str,
    cert_path: &Path,
) -> Result<bool> {
    let current_sha1 = certutil_sha1(runner, cert_path)?;
    if current_sha1 != sha1 {
        bail!("当前根证书指纹已变化，未执行移除；请重新准备移除");
    }
    if !certutil_root_contains(runner, sha1)? {
        return Ok(true);
    }
    let args = vec![
        OsString::from("-user"),
        OsString::from("-delstore"),
        OsString::from("Root"),
        OsString::from(sha1),
    ];
    let output = runner
        .run(&args, CERTUTIL_MUTATION_TIMEOUT)
        .context("无法运行 certutil 移除证书")?;
    checked_output(output, "certutil -delstore Root")?;
    Ok(!certutil_root_contains(runner, sha1)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::VecDeque};

    const SHA1: &str = "0123456789ABCDEF0123456789ABCDEF01234567";
    const OTHER_SHA1: &str = "1123456789ABCDEF0123456789ABCDEF01234567";

    fn ok(stdout: &str) -> Result<CertutilOutput> {
        Ok(CertutilOutput {
            success: true,
            code: Some(0),
            stdout: stdout.to_string(),
            stderr: String::new(),
            stdout_truncated: false,
        })
    }

    fn fail(stderr: &str) -> Result<CertutilOutput> {
        Ok(CertutilOutput {
            success: false,
            code: Some(5),
            stdout: String::new(),
            stderr: stderr.to_string(),
            stdout_truncated: false,
        })
    }

    fn hash_output(sha1: &str) -> String {
        format!("SHA1 hash of file root-ca.crt:\n{sha1}\nCertUtil: -hashfile command completed successfully.\n")
    }

    fn store_output(sha1: &str) -> String {
        format!("================ Certificate 0 ================\n证书哈希(sha1): {sha1}\nCertUtil: -store command completed successfully.\n")
    }

    struct FakeRunner {
        responses: RefCell<VecDeque<Result<CertutilOutput>>>,
        calls: RefCell<Vec<(Vec<String>, Duration)>>,
    }

    impl FakeRunner {
        fn new(responses: Vec<Result<CertutilOutput>>) -> Self {
            Self {
                responses: RefCell::new(responses.into_iter().collect()),
                calls: RefCell::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<(Vec<String>, Duration)> {
            self.calls.borrow().clone()
        }
    }

    impl CertutilRunner for FakeRunner {
        fn run(&self, args: &[OsString], timeout: Duration) -> Result<CertutilOutput> {
            self.calls.borrow_mut().push((
                args.iter()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect(),
                timeout,
            ));
            self.responses
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Err(anyhow!("unexpected certutil call")))
        }
    }

    #[test]
    fn install_verifies_exact_store_membership_with_bounded_helper_timeouts() {
        let cert = Path::new("C:/Users/demo/root-ca.crt");
        let hash = hash_output(SHA1);
        let store = store_output(SHA1);
        let runner = FakeRunner::new(vec![ok(""), ok(&hash), ok(&store)]);
        assert!(install_certutil_root(&runner, cert).unwrap());
        let calls = runner.calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(
            calls[0].0,
            vec!["-user", "-addstore", "Root", "C:/Users/demo/root-ca.crt"]
        );
        assert_eq!(calls[0].1, CERTUTIL_MUTATION_TIMEOUT);
        assert_eq!(
            calls[1].0,
            vec!["-hashfile", "C:/Users/demo/root-ca.crt", "SHA1"]
        );
        assert_eq!(calls[1].1, CERTUTIL_HELPER_TIMEOUT);
        assert_eq!(calls[2].0, vec!["-user", "-store", "Root"]);
        assert_eq!(calls[2].1, CERTUTIL_HELPER_TIMEOUT);

        let absent = FakeRunner::new(vec![ok(""), ok(&hash), ok(&store_output(OTHER_SHA1))]);
        assert!(!install_certutil_root(&absent, cert).unwrap());
    }

    #[test]
    fn helper_failures_and_truncated_store_are_errors_not_false_success() {
        let cert = Path::new("C:/Users/demo/root-ca.crt");
        let denied = FakeRunner::new(vec![fail("access denied")]);
        let error = install_certutil_root(&denied, cert).unwrap_err();
        assert!(format!("{error:#}").contains("退出码 5"));
        assert!(format!("{error:#}").contains("access denied"));
        assert_eq!(denied.calls().len(), 1);

        let store_failed = FakeRunner::new(vec![ok(&hash_output(SHA1)), fail("store failed")]);
        let error = prepare_certutil_removal(&store_failed, cert).unwrap_err();
        assert!(format!("{error:#}").contains("store failed"));
        assert_eq!(store_failed.calls().len(), 2);

        let bad_hash = FakeRunner::new(vec![ok("not a fingerprint")]);
        assert!(format!("{:#}", prepare_certutil_removal(&bad_hash, cert).unwrap_err())
            .contains("解析"));

        let truncated_store = CertutilOutput {
            success: true,
            code: Some(0),
            stdout: store_output(SHA1),
            stderr: String::new(),
            stdout_truncated: true,
        };
        let truncated = FakeRunner::new(vec![
            ok(""),
            ok(&hash_output(SHA1)),
            Ok(truncated_store),
        ]);
        let error = install_certutil_root(&truncated, cert).unwrap_err();
        assert!(format!("{error:#}").contains("无法确认指纹"));
        assert!(format!("{error:#}").contains("字节上限"));

        let timeout = FakeRunner::new(vec![Err(anyhow!("certutil 在 150 ms 内未完成，已终止"))]);
        let error = install_certutil_root(&timeout, cert).unwrap_err();
        assert!(format!("{error:#}").contains("已终止"));
    }

    #[test]
    fn removal_requires_unchanged_fingerprint_and_exact_delete_then_recheck() {
        let cert = Path::new("C:/Users/demo/root-ca.crt");
        let changed = FakeRunner::new(vec![ok(&hash_output(OTHER_SHA1))]);
        let error = remove_certutil_root(&changed, SHA1, cert).unwrap_err();
        assert!(format!("{error:#}").contains("指纹已变化"));
        assert_eq!(changed.calls().len(), 1);

        let not_present = FakeRunner::new(vec![
            ok(&hash_output(SHA1)),
            ok(&store_output(OTHER_SHA1)),
        ]);
        assert!(remove_certutil_root(&not_present, SHA1, cert).unwrap());
        assert_eq!(not_present.calls().len(), 2);

        let removed = FakeRunner::new(vec![
            ok(&hash_output(SHA1)),
            ok(&store_output(SHA1)),
            ok(""),
            ok(&store_output(OTHER_SHA1)),
        ]);
        assert!(remove_certutil_root(&removed, SHA1, cert).unwrap());
        let calls = removed.calls();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[2].0, vec!["-user", "-delstore", "Root", SHA1]);
        assert_eq!(calls[2].1, CERTUTIL_MUTATION_TIMEOUT);
        assert_eq!(calls[3].0, vec!["-user", "-store", "Root"]);
        assert_eq!(calls[3].1, CERTUTIL_HELPER_TIMEOUT);

        let still_present = FakeRunner::new(vec![
            ok(&hash_output(SHA1)),
            ok(&store_output(SHA1)),
            ok(""),
            ok(&store_output(SHA1)),
        ]);
        assert!(!remove_certutil_root(&still_present, SHA1, cert).unwrap());

        let delete_failed = FakeRunner::new(vec![
            ok(&hash_output(SHA1)),
            ok(&store_output(SHA1)),
            fail("delete denied"),
        ]);
        let error = remove_certutil_root(&delete_failed, SHA1, cert).unwrap_err();
        assert!(format!("{error:#}").contains("delete denied"));
        assert_eq!(delete_failed.calls().len(), 3);

        let delete_timeout = FakeRunner::new(vec![
            ok(&hash_output(SHA1)),
            ok(&store_output(SHA1)),
            Err(anyhow!("certutil 在 300000 ms 内未完成，已终止")),
        ]);
        let error = remove_certutil_root(&delete_timeout, SHA1, cert).unwrap_err();
        assert!(format!("{error:#}").contains("已终止"));
        assert_eq!(delete_timeout.calls().len(), 3);
    }

    #[test]
    fn bounded_output_truncates_but_drains() {
        let input = vec![b'x'; CERTUTIL_OUTPUT_LIMIT + 4096];
        let (output, truncated) = read_bounded(std::io::Cursor::new(input)).unwrap();
        assert_eq!(output.len(), CERTUTIL_OUTPUT_LIMIT);
        assert!(truncated);
        assert!(output.bytes().all(|byte| byte == b'x'));
    }

    #[cfg(windows)]
    #[test]
    fn bounded_runner_captures_streams_and_times_out() {
        let args = vec![
            OsString::from("/D"),
            OsString::from("/C"),
            OsString::from("echo hello & echo oops 1>&2 & exit /b 7"),
        ];
        let output = run_bounded("cmd", &args, Duration::from_secs(5)).unwrap();
        assert!(!output.success);
        assert_eq!(output.code, Some(7));
        assert!(output.stdout.contains("hello"));
        assert!(output.stderr.contains("oops"));

        let started = Instant::now();
        let args = vec![
            OsString::from("/D"),
            OsString::from("/C"),
            OsString::from("ping -n 10 127.0.0.1 >nul"),
        ];
        let error = run_bounded("cmd", &args, Duration::from_millis(150)).unwrap_err();
        assert!(format!("{error:#}").contains("150 ms 内未完成，已终止"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[test]
    fn bounded_runner_captures_streams_and_times_out() {
        let args = vec![
            OsString::from("-c"),
            OsString::from("printf 'hello\\n'; printf 'oops\\n' >&2; exit 7"),
        ];
        let output = run_bounded("sh", &args, Duration::from_secs(5)).unwrap();
        assert!(!output.success);
        assert_eq!(output.code, Some(7));
        assert!(output.stdout.contains("hello"));
        assert!(output.stderr.contains("oops"));

        let started = Instant::now();
        let args = vec![OsString::from("-c"), OsString::from("sleep 5")];
        let error = run_bounded("sh", &args, Duration::from_millis(150)).unwrap_err();
        assert!(format!("{error:#}").contains("150 ms 内未完成，已终止"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
