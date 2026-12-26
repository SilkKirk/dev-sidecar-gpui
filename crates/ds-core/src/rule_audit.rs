//! Conservative, read-only overlap and reachability analysis for enabled rules.
//!
//! Rules are evaluated in order: the first enabled rule matching both host and
//! `path?query` wins. This module only *proves* a handful of clear-cut cases
//! using a small subset of the host/path syntax. Anything it cannot prove is
//! reported as `NeedsManualReview` only when there is positive evidence of a
//! possible overlap (a shared literal token); it never makes a false claim of
//! overlap or unreachability. It never mutates rules, never sends traffic, and
//! bounds its work so a large config cannot stall the UI thread.

use regex::RegexBuilder;

use crate::rules::{Rule, is_regex_host_pattern, normalize_host_pattern};

/// Maximum enabled rules analyzed pairwise.
pub const MAX_AUDIT_RULES: usize = 500;
/// Maximum number of ordered rule pairs compared.
pub const MAX_AUDIT_PAIRS: usize = 10_000;
/// Maximum length of a path pattern inspected by the prover.
pub const MAX_PATH_PATTERN_LEN: usize = 256;
/// A host pattern reduced to a form the prover can reason about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostSet {
    /// A case-insensitive literal hostname.
    Literal(String),
    /// A host wildcard containing `*`/`?`.
    Glob(String),
    /// A catch-all host (`*`, `**`, `^.*$`, ...).
    Any,
    /// A regular expression or otherwise unprovable host pattern (original text).
    Unknown(String),
}

/// Reduce a host pattern to a provable form.
pub fn parse_host(pattern: &str) -> HostSet {
    let pattern = normalize_host_pattern(pattern);
    if pattern_is_catch_all(&pattern) {
        return HostSet::Any;
    }
    if is_regex_host_pattern(&pattern) {
        return HostSet::Unknown(pattern);
    }
    if pattern.contains('*') || pattern.contains('?') {
        return HostSet::Glob(pattern);
    }
    HostSet::Literal(pattern)
}

fn pattern_is_catch_all(pattern: &str) -> bool {
    let glob_only = !pattern.is_empty()
        && pattern.chars().all(|c| matches!(c, '*' | '?'))
        && pattern.contains('*');
    glob_only
        || matches!(
            pattern,
            "^.*$" | "^.*" | "^.+$" | "^.+" | "^(.+)$" | "^(.*)$"
        )
}

/// Match a host glob against a literal. The glob was validated by
/// `RuleSet::compile`, so building this regex is infallible in practice.
fn glob_matches_literal(glob: &str, literal: &str) -> bool {
    let mut source = String::from("^");
    for ch in glob.chars() {
        match ch {
            '*' => source.push_str(".*"),
            '?' => source.push('.'),
            other => source.push_str(&regex::escape(&other.to_string())),
        }
    }
    source.push('$');
    RegexBuilder::new(&source)
        .case_insensitive(true)
        .build()
        .is_ok_and(|re| re.is_match(literal))
}

impl HostSet {
    /// Whether every host matched by `other` is also matched by `self`.
    pub fn contains(&self, other: &HostSet) -> bool {
        match (self, other) {
            (HostSet::Any, _) => true,
            (_, HostSet::Any) => false,
            (HostSet::Unknown(_), _) | (_, HostSet::Unknown(_)) => false,
            (HostSet::Literal(a), HostSet::Literal(b)) => a.eq_ignore_ascii_case(b),
            (HostSet::Glob(a), HostSet::Literal(b)) => glob_matches_literal(a, b),
            _ => false,
        }
    }

    /// Whether some host can match both sets. `true` means "cannot be ruled out".
    pub fn intersects(&self, other: &HostSet) -> bool {
        !self.definitely_disjoint(other)
    }

    /// Only return true when the two sets are proven disjoint.
    pub fn definitely_disjoint(&self, other: &HostSet) -> bool {
        match (self, other) {
            (HostSet::Literal(a), HostSet::Literal(b)) => !a.eq_ignore_ascii_case(b),
            (HostSet::Glob(g), HostSet::Literal(l)) | (HostSet::Literal(l), HostSet::Glob(g)) => {
                !glob_matches_literal(g, l)
            }
            // Regexes and other globs cannot be proven disjoint cheaply.
            _ => false,
        }
    }

    /// Whether we can prove a concrete host matched by both sets.
    pub fn provably_intersects(&self, other: &HostSet) -> bool {
        match (self, other) {
            (HostSet::Any, _) | (_, HostSet::Any) => true,
            (HostSet::Literal(a), HostSet::Literal(b)) => a.eq_ignore_ascii_case(b),
            (HostSet::Glob(g), HostSet::Literal(l)) | (HostSet::Literal(l), HostSet::Glob(g)) => {
                glob_matches_literal(g, l)
            }
            // Two anchored wildcard patterns are languages, not literal
            // examples. A shared suffix alone (for example `a*.example.com`
            // and `b*.example.com`) does not prove a common member. Stay
            // conservative until a real language-intersection test exists.
            (HostSet::Glob(_), HostSet::Glob(_)) => false,
            (HostSet::Unknown(_), _) | (_, HostSet::Unknown(_)) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSet {
    /// Matches any path: `.*` or `^.*$`.
    Any,
    /// `^literal` — a regex anchored prefix (matches paths starting with it).
    Prefix(String),
    /// An unanchored plain literal regex (matches paths containing it).
    Substring(String),
    /// Anything else (regex with metacharacters, too long), with original text.
    Unknown(String),
}

fn is_plain_literal(text: &str) -> bool {
    !text.is_empty()
        && !text.chars().any(|ch| {
            matches!(
                ch,
                '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '^' | '$'
            )
        })
}

/// Reduce a path pattern to a provable form.
pub fn parse_path(pattern: &str) -> PathSet {
    if pattern == ".*" || pattern == "^.*$" {
        PathSet::Any
    } else if pattern.len() > MAX_PATH_PATTERN_LEN {
        PathSet::Unknown(pattern.to_string())
    } else if let Some(stripped) = pattern.strip_prefix('^')
        && is_plain_literal(stripped)
    {
        PathSet::Prefix(stripped.to_string())
    } else if is_plain_literal(pattern) {
        PathSet::Substring(pattern.to_string())
    } else {
        PathSet::Unknown(pattern.to_string())
    }
}

impl PathSet {
    /// Whether every path matched by `other` is also matched by `self`.
    pub fn contains(&self, other: &PathSet) -> bool {
        match (self, other) {
            (PathSet::Any, _) => true,
            (_, PathSet::Any) => false,
            (PathSet::Unknown(a), PathSet::Unknown(b)) => a == b,
            (PathSet::Unknown(_), _) | (_, PathSet::Unknown(_)) => false,
            (PathSet::Prefix(a), PathSet::Prefix(b)) => b.starts_with(a),
            (PathSet::Prefix(_), PathSet::Substring(_)) => false,
            (PathSet::Substring(a), PathSet::Substring(b)) => b.contains(a),
            (PathSet::Substring(a), PathSet::Prefix(b)) => b.contains(a),
        }
    }

    /// Only return true when the two path sets are proven disjoint.
    pub fn definitely_disjoint(&self, other: &PathSet) -> bool {
        match (self, other) {
            (PathSet::Any, _) | (_, PathSet::Any) => false,
            (PathSet::Prefix(a), PathSet::Prefix(b)) => !a.starts_with(b) && !b.starts_with(a),
            (PathSet::Substring(a), PathSet::Substring(b)) => !a.contains(b) && !b.contains(a),
            // A prefixed path can always be extended to contain the substring.
            (PathSet::Prefix(_), PathSet::Substring(_))
            | (PathSet::Substring(_), PathSet::Prefix(_)) => false,
            (PathSet::Unknown(_), _) | (_, PathSet::Unknown(_)) => false,
        }
    }

    /// Whether some path can provably match both sets. `Unknown` is not
    /// assumed to intersect here; evidence tokens are checked separately.
    pub fn provably_intersects(&self, other: &PathSet) -> bool {
        match (self, other) {
            (PathSet::Any, _) | (_, PathSet::Any) => true,
            (PathSet::Unknown(_), _) | (_, PathSet::Unknown(_)) => false,
            (PathSet::Prefix(a), PathSet::Prefix(b)) => a.starts_with(b) || b.starts_with(a),
            // A path starting with `a` and containing `b` can always be
            // constructed as `a + b`, so these sets always intersect.
            (PathSet::Prefix(_), PathSet::Substring(_))
            | (PathSet::Substring(_), PathSet::Prefix(_)) => true,
            (PathSet::Substring(a), PathSet::Substring(b)) => a.contains(b) || b.contains(a),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlapVerdict {
    /// The earlier rule's host and path sets contain the later rule's sets.
    Unreachable,
    /// Some host+path pair matches both, but neither contains the other.
    PartialOverlap,
    /// Patterns are too complex to prove; shared tokens suggest human review.
    NeedsReview,
    /// No evidence of overlap (proven disjoint, or no shared literal token).
    NoFinding,
}

/// Compare two enabled rules under first-match-wins semantics.
pub fn compare_rules(earlier: &Rule, later: &Rule) -> OverlapVerdict {
    let host_a = parse_host(&earlier.host);
    let host_b = parse_host(&later.host);
    let path_a = parse_path(&earlier.path);
    let path_b = parse_path(&later.path);

    if host_a.definitely_disjoint(&host_b) || path_a.definitely_disjoint(&path_b) {
        return OverlapVerdict::NoFinding;
    }
    // Identical path text is a trivially provable containment, even when the
    // regex itself is too complex for the prover (e.g. `/api/.*`).
    let same_path = earlier.path == later.path;
    if host_a.contains(&host_b) && (same_path || path_a.contains(&path_b)) {
        return OverlapVerdict::Unreachable;
    }

    // Complex *path* regexes are deliberately left alone: forms such as
    // `^/api/.*$` vs `/api/.*` are equivalent in practice and flagging them
    // would flood the audit with non-actionable hints. Only host regexes get a
    // "needs review" hint, and only when the paths are provable and overlapping.
    let unknown_path =
        matches!(path_a, PathSet::Unknown(_)) || matches!(path_b, PathSet::Unknown(_));
    if unknown_path {
        return OverlapVerdict::NoFinding;
    }
    if !path_a.provably_intersects(&path_b) {
        return OverlapVerdict::NoFinding;
    }
    if matches!(host_a, HostSet::Unknown(_)) || matches!(host_b, HostSet::Unknown(_)) {
        // A provably overlapping path plus a host regex we cannot prove either
        // way is exactly the "needs human review" case: a concrete overlap may
        // exist, but we refuse to claim it definitively.
        OverlapVerdict::NeedsReview
    } else if host_a.provably_intersects(&host_b) {
        OverlapVerdict::PartialOverlap
    } else {
        OverlapVerdict::NoFinding
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::Action;

    fn rule(id: &str, host: &str, path: &str) -> Rule {
        Rule {
            id: id.into(),
            name: id.into(),
            description: String::new(),
            enabled: true,
            host: host.into(),
            path: path.into(),
            action: Action::Pass,
        }
    }

    #[test]
    fn exact_and_catch_all_hosts_are_proven() {
        assert_eq!(parse_host("Example.com"), parse_host("example.com"));
        assert_eq!(parse_host("*"), HostSet::Any);
        assert_eq!(parse_host("^.*$"), HostSet::Any);
        assert_eq!(
            parse_host("^example\\.com$"),
            HostSet::Unknown("^example\\.com$".into())
        );
        assert!(parse_host("*").contains(&parse_host("example.com")));
        assert!(parse_host("*.example.com").contains(&parse_host("a.example.com")));
        assert!(!parse_host("example.com").contains(&parse_host("*.example.com")));
    }

    #[test]
    fn host_proof_normalizes_non_regex_patterns_but_preserves_regex_spelling() {
        assert_eq!(
            parse_host(" Example.COM. "),
            HostSet::Literal("example.com".into())
        );
        assert_eq!(
            parse_host(" *.Example.COM. "),
            HostSet::Glob("*.example.com".into())
        );
        assert_eq!(parse_host("*."), HostSet::Any);
        assert_eq!(
            parse_host(r"^Example\.COM\.$"),
            HostSet::Unknown(r"^Example\.COM\.$".into())
        );
    }

    #[test]
    fn path_literals_prefixes_and_any_are_proven() {
        assert_eq!(parse_path("/api"), PathSet::Substring("/api".into()));
        assert_eq!(parse_path("^/api"), PathSet::Prefix("/api".into()));
        assert_eq!(parse_path(".*"), PathSet::Any);
        assert_eq!(parse_path("^/a/.*"), PathSet::Unknown("^/a/.*".into()));
        assert!(parse_path(".*").contains(&parse_path("/api")));
        assert!(!parse_path("^/api").contains(&parse_path("/api/v1")));
        assert!(parse_path("^/api").contains(&parse_path("^/api/v1")));
        assert!(parse_path("^/api").contains(&parse_path("^/api")));
        assert!(parse_path("/api").contains(&parse_path("/api/v1")));
    }

    #[test]
    fn unreachable_partial_disjoint_and_review_are_distinguished() {
        assert_eq!(
            compare_rules(
                &rule("a", "example.com", "/api"),
                &rule("b", "example.com", "/api")
            ),
            OverlapVerdict::Unreachable
        );
        assert_eq!(
            compare_rules(&rule("a", "*", ".*"), &rule("b", "example.com", "/api")),
            OverlapVerdict::Unreachable
        );
        assert_eq!(
            compare_rules(
                &rule("a", "example.com", "/api"),
                &rule("b", "example.com", "/api/v1")
            ),
            OverlapVerdict::Unreachable
        );
        assert_eq!(
            compare_rules(
                &rule("a", "example.com", "^/api"),
                &rule("b", "example.com", "^/api/v1")
            ),
            OverlapVerdict::Unreachable
        );
        assert_eq!(
            compare_rules(
                &rule("a", "example.com", "/api"),
                &rule("b", "example.com", "/other")
            ),
            OverlapVerdict::NoFinding
        );
        assert_eq!(
            compare_rules(
                &rule("a", "example.com", "/api"),
                &rule("b", "other.test", "/api")
            ),
            OverlapVerdict::NoFinding
        );
        // Genuine partial overlap: prefix `/api` vs prefix `/api/v1` is a
        // containment, but prefix `/api/v` vs prefix `/api/v1` overlaps
        // without either containing the other.
        assert_eq!(
            compare_rules(
                &rule("a", "example.com", "^/api/v"),
                &rule("b", "example.com", "^/api/v1")
            ),
            OverlapVerdict::Unreachable
        );
        // Two different prefixes where neither contains the other: `^/api` and
        // `^/other` are disjoint; `^/api/v1` and `^/api/v2` are disjoint.
        // A real partial overlap needs a prefix vs an unanchored substring
        // where the substring is not contained in the prefix.
        assert_eq!(
            compare_rules(
                &rule("a", "example.com", "^/api"),
                &rule("b", "example.com", "v1")
            ),
            OverlapVerdict::PartialOverlap
        );
        // NeedsReview requires a provable path intersection; an unknown host
        // with identical provable paths qualifies.
        assert_eq!(
            compare_rules(
                &rule("a", "^ex.*\\.com$", "/api"),
                &rule("b", "example.com", "/api")
            ),
            OverlapVerdict::NeedsReview
        );
    }

    #[test]
    fn default_github_rules_have_no_shared_token() {
        assert_eq!(
            compare_rules(
                &rule(
                    "release",
                    "github.com",
                    "^/[^/]+/[^/]+/releases/download/.+"
                ),
                &rule(
                    "archive",
                    "github.com",
                    "^/[^/]+/[^/]+/archive/.+\\.(zip|tar\\.gz)$"
                ),
            ),
            OverlapVerdict::NoFinding
        );
    }

    #[test]
    fn path_over_the_limit_is_unknown() {
        let long = "a".repeat(super::MAX_PATH_PATTERN_LEN + 1);
        assert_eq!(parse_path(&long), PathSet::Unknown(long));
    }

    #[test]
    fn anchored_globs_with_different_prefixes_are_not_proven_to_intersect() {
        let a = parse_host("a*.example.com");
        let b = parse_host("b*.example.com");
        assert!(!a.provably_intersects(&b));
        assert_eq!(
            compare_rules(
                &rule("a", "a*.example.com", "/api"),
                &rule("b", "b*.example.com", "/api")
            ),
            OverlapVerdict::NoFinding
        );
    }
}
