//! Embed the original application icon and version metadata into the Windows
//! executable.
//!
//! The resource compiler (`rc.exe`, from the Windows SDK) is only invoked for
//! Windows targets; other platforms build without these resources. The version
//! numbers come from the workspace package version (`CARGO_PKG_VERSION`), so
//! they stay in sync with `Cargo.toml`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/app.ico");

    // `target_os` in a build script is the host OS; the target OS is only
    // available through CARGO_CFG_TARGET_OS.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    #[cfg(windows)]
    {
        let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
        let quad = version_quad(&version);
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/app.ico");
        resource.set("FileDescription", "DevSidecar GPUI");
        resource.set("ProductName", "DevSidecar GPUI");
        resource.set("OriginalFilename", "dev-sidecar-gpui.exe");
        resource.set("LegalCopyright", "MPL-2.0 dev-sidecar-gpui contributors");
        resource.set_version_info(winresource::VersionInfo::FILEVERSION, quad);
        resource.set_version_info(winresource::VersionInfo::PRODUCTVERSION, quad);
        // VOS_NT_WINDOWS32 and VFT_APP.
        resource.set_version_info(winresource::VersionInfo::FILEOS, 0x0004_0004);
        resource.set_version_info(winresource::VersionInfo::FILETYPE, 0x0000_0001);
        if let Err(error) = resource.compile() {
            panic!("failed to embed Windows icon/version resources: {error}");
        }
    }
}

/// Encode a dotted version (`0.4.0`) as the four 16-bit words expected by
/// VERSIONINFO. Non-numeric suffixes (for example `-rc.1`) are ignored.
#[cfg(windows)]
fn version_quad(version: &str) -> u64 {
    let mut parts = version.split('.');
    let mut next = || {
        parts
            .next()
            .map(|part| {
                part.chars()
                    .take_while(|character| character.is_ascii_digit())
                    .collect::<String>()
                    .parse::<u64>()
                    .unwrap_or(0)
                    .min(0xFFFF)
            })
            .unwrap_or(0)
    };
    let major = next();
    let minor = next();
    let patch = next();
    let build = next();
    (major << 48) | (minor << 32) | (patch << 16) | build
}
