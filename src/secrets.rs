//! Credential detection in lattice content.
//!
//! Lattice content is injected into agents through MCP, hooks and context
//! bundles, so a credential pasted into a node body leaks into every agent that
//! reads it. This scanner flags common key and token formats plus high-entropy
//! strings. Findings carry only a masked prefix, never the full value.
//!
//! Linked requirements: REQ-LINT-005

/// One suspected credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretFinding {
    /// What it looks like, e.g. "GitHub token".
    pub kind: &'static str,
    /// The first characters of the value and its length.
    pub masked: String,
}

/// Minimum length for the high-entropy heuristic.
const ENTROPY_MIN_LEN: usize = 32;
/// Shannon entropy (bits per char) above which a token looks random. Hex
/// strings (git SHAs, sha256 digests) top out at 4.0, so they stay below it.
const ENTROPY_THRESHOLD: f64 = 4.3;

/// Scan text for credentials. Values containing any allowlist entry are skipped.
pub fn scan_secrets(text: &str, allowlist: &[String]) -> Vec<SecretFinding> {
    let mut findings = Vec::new();
    let allowed = |v: &str| {
        allowlist
            .iter()
            .any(|a| !a.is_empty() && v.contains(a.as_str()))
    };

    if let Some(start) = text.find("-----BEGIN ") {
        let rest = &text[start..];
        if let Some(end) = rest.find("-----\n").or_else(|| rest.find("-----")) {
            let header = &rest[..end.min(80)];
            if header.contains("PRIVATE KEY") && !allowed(header) {
                findings.push(SecretFinding {
                    kind: "private key",
                    masked: "-----BEGIN …PRIVATE KEY-----".to_string(),
                });
            }
        }
    }

    let tokens: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || "\"'`()<>[]{},".contains(c))
        .map(|t| t.trim_end_matches(['.', ';', ':']))
        .filter(|t| !t.is_empty())
        .collect();

    for (i, token) in tokens.iter().enumerate() {
        if allowed(token) {
            continue;
        }
        let after_bearer = i > 0 && tokens[i - 1].eq_ignore_ascii_case("bearer");
        if let Some(kind) = classify(token, after_bearer) {
            findings.push(SecretFinding {
                kind,
                masked: mask(token),
            });
        }
    }
    findings
}

fn classify(token: &str, after_bearer: bool) -> Option<&'static str> {
    let charset = |s: &str, extra: &str| {
        s.chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    let prefixed = |prefix: &str, min: usize, extra: &str| {
        token
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.len() >= min && charset(rest, extra))
    };

    if (token.starts_with("AKIA") || token.starts_with("ASIA"))
        && token.len() == 20
        && token[4..]
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    {
        return Some("AWS access key");
    }
    if ["ghp_", "gho_", "ghu_", "ghs_", "ghr_"]
        .iter()
        .any(|p| prefixed(p, 36, ""))
    {
        return Some("GitHub token");
    }
    if prefixed("github_pat_", 22, "_") {
        return Some("GitHub token");
    }
    if ["xoxb-", "xoxa-", "xoxp-", "xoxr-", "xoxs-"]
        .iter()
        .any(|p| prefixed(p, 10, "-"))
    {
        return Some("Slack token");
    }
    if prefixed("sk-ant-", 20, "-_") {
        return Some("Anthropic API key");
    }
    if prefixed("sk_live_", 16, "") || prefixed("rk_live_", 16, "") {
        return Some("Stripe key");
    }
    if prefixed("sk-", 32, "-_") {
        return Some("API secret key");
    }
    if prefixed("AIza", 35, "-_") {
        return Some("Google API key");
    }
    if after_bearer && token.len() >= 20 && charset(token, "-._~+/=") && !is_placeholder(token) {
        return Some("bearer token");
    }
    if let Some(kind) = connection_string_password(token) {
        return Some(kind);
    }
    if looks_random(token) {
        return Some("high-entropy string");
    }
    None
}

/// `scheme://user:password@host` with a real-looking password.
fn connection_string_password(token: &str) -> Option<&'static str> {
    let (_, rest) = token.split_once("://")?;
    let authority = rest.split('/').next().unwrap_or("");
    let (userinfo, _) = authority.rsplit_once('@')?;
    let (_, password) = userinfo.split_once(':')?;
    (!password.is_empty() && !is_placeholder(password)).then_some("password in connection string")
}

fn is_placeholder(value: &str) -> bool {
    let v = value.to_lowercase();
    v.starts_with('$')
        || v.starts_with('<')
        || v.starts_with('{')
        || v.chars().all(|c| c == '*' || c == 'x' || c == '.')
        || [
            "password", "pass", "passwd", "pwd", "secret", "token", "changeme", "example",
            "redacted",
        ]
        .contains(&v.as_str())
        || v.contains("your")
        || v.contains("example")
}

fn looks_random(token: &str) -> bool {
    if token.len() < ENTROPY_MIN_LEN
        || token.contains("://")
        || !token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+/=_-".contains(c))
    {
        return false;
    }
    let classes = [
        token.chars().any(|c| c.is_ascii_lowercase()),
        token.chars().any(|c| c.is_ascii_uppercase()),
        token.chars().any(|c| c.is_ascii_digit()),
    ]
    .iter()
    .filter(|b| **b)
    .count();
    classes >= 2 && shannon_entropy(token) >= ENTROPY_THRESHOLD
}

fn shannon_entropy(s: &str) -> f64 {
    let mut counts = std::collections::HashMap::new();
    for c in s.chars() {
        *counts.entry(c).or_insert(0usize) += 1;
    }
    let len = s.chars().count() as f64;
    counts
        .values()
        .map(|&n| {
            let p = n as f64 / len;
            -p * p.log2()
        })
        .sum()
}

fn mask(token: &str) -> String {
    let prefix: String = token.chars().take(4).collect();
    format!("{}… ({} chars)", prefix, token.chars().count())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<&'static str> {
        scan_secrets(text, &[])
            .into_iter()
            .map(|f| f.kind)
            .collect()
    }

    #[test]
    fn detects_each_supported_format() {
        let cases = [
            ("key AKIAIOSFODNN7EXAMPLQ here", "AWS access key"),
            (
                "token ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789",
                "GitHub token",
            ),
            (
                "github_pat_11ABCDEFG0123456789_abcdefghijklmnop",
                "GitHub token",
            ),
            ("xoxb-1234567890-abcdefghij", "Slack token"),
            (
                "sk-ant-api03-abcdefghijklmnopqrstuvwxyz",
                "Anthropic API key",
            ),
            ("sk_live_abcdefghijklmnop1234", "Stripe key"),
            ("AIzaSyA1234567890abcdefghijklmnopqrstuv", "Google API key"),
            (
                "Authorization: Bearer abcDEF123456ghiJKL789mno",
                "bearer token",
            ),
            (
                "postgres://admin:s3cr3tP4ss@db.internal:5432/app",
                "password in connection string",
            ),
            (
                "-----BEGIN RSA PRIVATE KEY-----\nMIIE...\n-----END RSA PRIVATE KEY-----",
                "private key",
            ),
            (
                "value Zk9vQmFyQmF6UXV4MTIzNDU2Nzg5MGFiY2RlZg",
                "high-entropy string",
            ),
        ];
        for (text, kind) in cases {
            assert!(
                kinds(text).contains(&kind),
                "{:?} not found in {:?}",
                kind,
                text
            );
        }
    }

    #[test]
    fn masks_values() {
        let f = &scan_secrets("ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789", &[])[0];
        assert_eq!(f.masked, "ghp_… (40 chars)");
        assert!(!f.masked.contains("aBcDeF"));
    }

    #[test]
    fn allowlist_and_placeholders_skip() {
        let text = "ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789";
        assert!(scan_secrets(text, &["ghp_aBcDeF".to_string()]).is_empty());
        assert!(kinds("postgres://user:password@localhost/db").is_empty());
        assert!(kinds("postgres://user:${DB_PASSWORD}@localhost/db").is_empty());
        assert!(kinds("Bearer <your-token-here>").is_empty());
    }

    #[test]
    fn ordinary_lattice_text_is_clean() {
        let text = "REQ-CAPTURE-003-A derives from THX-MILESTONE-NOMINATION. \
                    sha256 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08 \
                    commit c4632395eff9deda40ae16894c6e8a5b7a286c30 \
                    test_mcp_tools_cover_cli_catalog https://github.com/forkzero/lattice/pull/77 \
                    git@github.com:forkzero/lattice.git";
        assert!(kinds(text).is_empty(), "{:?}", kinds(text));
    }
}
