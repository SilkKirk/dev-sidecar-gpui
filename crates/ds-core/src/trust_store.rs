//! Pure parsers for the Windows `certutil` text used to cross-check a root
//! certificate installation. They never execute commands or touch a store.

/// Extract the certificate SHA-1 line printed by `certutil -hashfile <file> SHA1`.
pub fn parse_certutil_sha1(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let trimmed = line.trim().trim_matches('"');
        if trimmed.len() == 40 && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            Some(trimmed.to_ascii_uppercase())
        } else {
            None
        }
    })
}

/// Check that a `certutil -user -store Root` listing contains the exact
/// 40-hex-character SHA-1 thumbprint as a standalone contiguous token.
pub fn certutil_store_contains_sha1(output: &str, expected_sha1: &str) -> bool {
    if expected_sha1.len() != 40
        || !expected_sha1.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return false;
    }
    output.lines().any(|line| {
        line.split(|ch: char| !ch.is_ascii_hexdigit())
            .any(|token| token.len() == 40 && token.eq_ignore_ascii_case(expected_sha1))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA1: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn hashfile_parser_requires_a_standalone_40_hex_line() {
        let output = format!(
            "SHA1 hash of file C:\\Users\\demo\\root-ca.crt:\n{}\nCertUtil: -hashfile command completed successfully.\n",
            SHA1.to_ascii_uppercase()
        );
        assert_eq!(
            parse_certutil_sha1(&output).as_deref(),
            Some(SHA1.to_ascii_uppercase().as_str())
        );
        assert_eq!(parse_certutil_sha1("not a fingerprint"), None);
        assert_eq!(parse_certutil_sha1("0123456789abcdef"), None);
    }

    #[test]
    fn store_listing_requires_the_exact_thumbprint_not_a_prefix_or_invalid_input() {
        let output = format!(
            "================ Certificate 0 ================\n证书哈希(sha1): {}\nCertUtil: -store command completed successfully.\n",
            SHA1.to_ascii_uppercase()
        );
        assert!(certutil_store_contains_sha1(&output, SHA1));
        assert!(certutil_store_contains_sha1(
            &output,
            &SHA1.to_ascii_uppercase()
        ));
        assert!(!certutil_store_contains_sha1(&output, &SHA1[..39]));
        assert!(!certutil_store_contains_sha1(
            &output,
            "1123456789abcdef0123456789abcdef01234567"
        ));
        assert!(!certutil_store_contains_sha1(
            "证书哈希(sha1): 0123456789abcdef",
            SHA1
        ));
        assert!(!certutil_store_contains_sha1(
            &format!("证书哈希(sha1): {}a", SHA1.to_ascii_uppercase()),
            SHA1
        ));
    }
}
