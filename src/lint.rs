//! Lint and validation for Lattice files.
//!
//! Linked requirements: REQ-CORE-012, REQ-LINT-002, REQ-LINT-003, REQ-LINT-004, REQ-LINT-005

use crate::storage::{LATTICE_DIR, load_config};
use crate::types::{LatticeNode, NodeType, Status};
use std::fmt;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

/// Severity of a lint issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LintSeverity {
    Error,
    Warning,
}

impl fmt::Display for LintSeverity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LintSeverity::Error => write!(f, "error"),
            LintSeverity::Warning => write!(f, "warning"),
        }
    }
}

/// Whether a lint issue can be auto-fixed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fixable {
    Yes,
    No,
}

/// A single lint issue found in a file.
#[derive(Debug, Clone)]
pub struct LintIssue {
    pub file: PathBuf,
    pub node_id: Option<String>,
    pub severity: LintSeverity,
    pub message: String,
    pub fixable: Fixable,
}

impl fmt::Display for LintIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let file_display = self
            .file
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .unwrap_or_else(|| self.file.display().to_string());
        let node_part = self
            .node_id
            .as_ref()
            .map(|id| format!(" ({})", id))
            .unwrap_or_default();
        write!(
            f,
            "{}: {}{}: {}",
            self.severity, file_display, node_part, self.message
        )
    }
}

/// Result of linting the entire lattice.
#[derive(Debug, Clone)]
pub struct LintReport {
    pub issues: Vec<LintIssue>,
}

impl LintReport {
    pub fn errors(&self) -> Vec<&LintIssue> {
        self.issues
            .iter()
            .filter(|i| i.severity == LintSeverity::Error)
            .collect()
    }

    pub fn warnings(&self) -> Vec<&LintIssue> {
        self.issues
            .iter()
            .filter(|i| i.severity == LintSeverity::Warning)
            .collect()
    }

    pub fn fixable(&self) -> Vec<&LintIssue> {
        self.issues
            .iter()
            .filter(|i| i.fixable == Fixable::Yes)
            .collect()
    }

    pub fn has_errors(&self) -> bool {
        self.issues
            .iter()
            .any(|i| i.severity == LintSeverity::Error)
    }

    /// The machine-readable report shared by `lattice lint --format json` and
    /// the MCP `lattice_lint` tool. `fixed` lists the fixes applied, if any.
    pub fn to_json(&self, fixed: &[String]) -> serde_json::Value {
        let issues: Vec<_> = self
            .issues
            .iter()
            .map(|i| {
                serde_json::json!({
                    "file": i.file.display().to_string(),
                    "node_id": i.node_id,
                    "severity": i.severity.to_string(),
                    "message": i.message,
                    "fixable": i.fixable == Fixable::Yes,
                })
            })
            .collect();
        serde_json::json!({
            "errors": self.errors().len(),
            "warnings": self.warnings().len(),
            "fixable": self.fixable().len(),
            "issues": issues,
            "fixed": fixed,
        })
    }
}

/// Options for a lint run.
#[derive(Debug, Clone, Copy, Default)]
pub struct LintOptions {
    /// Run requirement quality checks (prose and acceptance criteria).
    pub quality: bool,
    /// Also apply quality checks to draft requirements.
    pub strict: bool,
}

impl LintOptions {
    /// Options from `.lattice/config.yaml` (`quality_lint`).
    pub fn from_config(root: &Path) -> Self {
        LintOptions {
            quality: load_config(root).quality_lint.unwrap_or(false),
            strict: false,
        }
    }
}

/// Lint all YAML files in the lattice directory, with options from config.
pub fn lint_lattice(root: &Path) -> LintReport {
    lint_lattice_with(root, LintOptions::from_config(root))
}

/// Lint all YAML files in the lattice directory.
pub fn lint_lattice_with(root: &Path, options: LintOptions) -> LintReport {
    let lattice_dir = root.join(LATTICE_DIR);
    let mut issues = Vec::new();

    if !lattice_dir.exists() {
        issues.push(LintIssue {
            file: lattice_dir,
            node_id: None,
            severity: LintSeverity::Error,
            message: "No .lattice directory found".to_string(),
            fixable: Fixable::No,
        });
        return LintReport { issues };
    }

    // Check config.yaml exists
    let config_path = lattice_dir.join("config.yaml");
    if !config_path.exists() {
        issues.push(LintIssue {
            file: config_path,
            node_id: None,
            severity: LintSeverity::Warning,
            message: "Missing config.yaml".to_string(),
            fixable: Fixable::Yes,
        });
    }

    // Validate all YAML files
    for entry in WalkDir::new(&lattice_dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .map(|ext| ext == "yaml" || ext == "yml")
                .unwrap_or(false)
        })
    {
        let path = entry.path();

        // Skip config.yaml
        if path
            .file_name()
            .map(|f| f == "config.yaml")
            .unwrap_or(false)
            && path.parent() == Some(&lattice_dir)
        {
            continue;
        }

        lint_node_file(path, &lattice_dir, &mut issues);
    }

    // Check for duplicate IDs
    check_duplicate_ids(root, &mut issues);

    // Build node index once for cross-node checks
    if let Ok(index) = crate::graph::build_node_index(root) {
        check_edge_references(&index, &mut issues);
        check_orphan_nodes(&index, &mut issues);
    }

    let config = load_config(root);

    // Credential checks on node content (errors)
    if config.secrets_enabled.unwrap_or(true) {
        let allowlist = config.secrets_allowlist.clone().unwrap_or_default();
        check_secrets(root, &allowlist, &mut issues);
    }

    // Opt-in requirement quality checks
    if options.quality || config.quality_lint.unwrap_or(false) {
        let allowlist = config.quality_allowlist.clone().unwrap_or_default();
        check_quality(root, &allowlist, options.strict, &mut issues);
    }

    // PII checks on node content
    let pii_enabled = config.pii_enabled.unwrap_or(true);
    if pii_enabled {
        let allowlist: Vec<String> = config.pii_allowlist.unwrap_or_default();
        check_pii(root, &allowlist, &mut issues);
    }

    // Check installed skill version
    check_skill_version(root, &mut issues);

    LintReport { issues }
}

/// Lint a single node YAML file.
fn lint_node_file(path: &Path, _lattice_dir: &Path, issues: &mut Vec<LintIssue>) {
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => {
            issues.push(LintIssue {
                file: path.to_path_buf(),
                node_id: None,
                severity: LintSeverity::Error,
                message: "Cannot read file".to_string(),
                fixable: Fixable::No,
            });
            return;
        }
    };

    let node: LatticeNode = match serde_yaml::from_str(&content) {
        Ok(n) => n,
        Err(e) => {
            issues.push(LintIssue {
                file: path.to_path_buf(),
                node_id: None,
                severity: LintSeverity::Error,
                message: format!("Invalid YAML: {}", e),
                fixable: Fixable::No,
            });
            return;
        }
    };

    // Check required fields
    if node.id.is_empty() {
        issues.push(LintIssue {
            file: path.to_path_buf(),
            node_id: None,
            severity: LintSeverity::Error,
            message: "Missing or empty 'id' field".to_string(),
            fixable: Fixable::No,
        });
    }

    if node.title.is_empty() {
        issues.push(LintIssue {
            file: path.to_path_buf(),
            node_id: Some(node.id.clone()),
            severity: LintSeverity::Error,
            message: "Missing or empty 'title' field".to_string(),
            fixable: Fixable::No,
        });
    }

    if node.version.is_empty() {
        issues.push(LintIssue {
            file: path.to_path_buf(),
            node_id: Some(node.id.clone()),
            severity: LintSeverity::Warning,
            message: "Missing 'version' field (default: 1.0.0)".to_string(),
            fixable: Fixable::Yes,
        });
    } else {
        // Validate semver format
        let parts: Vec<&str> = node.version.split('.').collect();
        if parts.len() != 3 || parts.iter().any(|p| p.parse::<u64>().is_err()) {
            issues.push(LintIssue {
                file: path.to_path_buf(),
                node_id: Some(node.id.clone()),
                severity: LintSeverity::Warning,
                message: format!("Invalid semver version: '{}'", node.version),
                fixable: Fixable::No,
            });
        }
    }

    // Check node type matches directory
    let expected_dir = match node.node_type {
        NodeType::Source => "sources",
        NodeType::Thesis => "theses",
        NodeType::Requirement => "requirements",
        NodeType::Implementation => "implementations",
        NodeType::Message => "messages",
    };

    let in_correct_dir = path.components().any(|c| c.as_os_str() == expected_dir);

    if !in_correct_dir {
        issues.push(LintIssue {
            file: path.to_path_buf(),
            node_id: Some(node.id.clone()),
            severity: LintSeverity::Warning,
            message: format!(
                "Node type '{:?}' should be in '{}/' directory",
                node.node_type, expected_dir
            ),
            fixable: Fixable::No,
        });
    }

    // Requirements should have priority
    if node.node_type == NodeType::Requirement && node.priority.is_none() {
        issues.push(LintIssue {
            file: path.to_path_buf(),
            node_id: Some(node.id.clone()),
            severity: LintSeverity::Warning,
            message: "Requirement missing 'priority' field".to_string(),
            fixable: Fixable::No,
        });
    }

    // Check edge version bindings
    if let Some(edges) = &node.edges {
        let check_edges = |refs: &Option<Vec<crate::types::EdgeReference>>,
                           edge_type: &str,
                           issues: &mut Vec<LintIssue>| {
            if let Some(edge_refs) = refs {
                for edge_ref in edge_refs {
                    if edge_ref.target.is_empty() {
                        issues.push(LintIssue {
                            file: path.to_path_buf(),
                            node_id: Some(node.id.clone()),
                            severity: LintSeverity::Error,
                            message: format!("Empty target in '{}' edge", edge_type),
                            fixable: Fixable::No,
                        });
                    }
                    if edge_ref.version.is_none() {
                        issues.push(LintIssue {
                            file: path.to_path_buf(),
                            node_id: Some(node.id.clone()),
                            severity: LintSeverity::Warning,
                            message: format!(
                                "Edge '{}' -> '{}' missing version binding",
                                edge_type, edge_ref.target
                            ),
                            fixable: Fixable::Yes,
                        });
                    }
                }
            }
        };

        check_edges(&edges.supported_by, "supported_by", issues);
        check_edges(&edges.derives_from, "derives_from", issues);
        check_edges(&edges.depends_on, "depends_on", issues);
        check_edges(&edges.satisfies, "satisfies", issues);
        check_edges(&edges.extends, "extends", issues);
        check_edges(&edges.reveals_gap_in, "reveals_gap_in", issues);
        check_edges(&edges.challenges, "challenges", issues);
        check_edges(&edges.validates, "validates", issues);
        check_edges(&edges.conflicts_with, "conflicts_with", issues);
        check_edges(&edges.supersedes, "supersedes", issues);
    }
}

/// Check for duplicate node IDs across all files.
fn check_duplicate_ids(root: &Path, issues: &mut Vec<LintIssue>) {
    let mut seen: std::collections::HashMap<String, PathBuf> = std::collections::HashMap::new();

    let lattice_dir = root.join(LATTICE_DIR);
    for entry in WalkDir::new(&lattice_dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .map(|ext| ext == "yaml" || ext == "yml")
                .unwrap_or(false)
        })
    {
        let path = entry.path();
        if path
            .file_name()
            .map(|f| f == "config.yaml")
            .unwrap_or(false)
            && path.parent() == Some(&lattice_dir)
        {
            continue;
        }

        if let Ok(node) = crate::storage::load_node(path) {
            if let Some(prev_path) = seen.get(&node.id) {
                issues.push(LintIssue {
                    file: path.to_path_buf(),
                    node_id: Some(node.id.clone()),
                    severity: LintSeverity::Error,
                    message: format!(
                        "Duplicate ID '{}' (also in {})",
                        node.id,
                        prev_path.display()
                    ),
                    fixable: Fixable::No,
                });
            } else {
                seen.insert(node.id, path.to_path_buf());
            }
        }
    }
}

/// Check that edge references point to existing node IDs.
fn check_edge_references(index: &crate::types::NodeIndex, issues: &mut Vec<LintIssue>) {
    for node in index.values() {
        for edge_ref in node.all_edges() {
            if !index.contains_key(&edge_ref.target) {
                issues.push(LintIssue {
                    file: PathBuf::from(format!("<{}>", node.id)),
                    node_id: Some(node.id.clone()),
                    severity: LintSeverity::Warning,
                    message: format!("Edge references non-existent node '{}'", edge_ref.target),
                    fixable: Fixable::No,
                });
            }
        }
    }
}

/// Check for orphan nodes that have no edges (no inbound or outbound connections).
///
/// Linked requirements: REQ-LINT-001
fn check_orphan_nodes(index: &crate::types::NodeIndex, issues: &mut Vec<LintIssue>) {
    // Collect all node IDs that participate in any edge (as source or target)
    let mut connected: std::collections::HashSet<&str> = std::collections::HashSet::new();

    for node in index.values() {
        for edge_ref in node.all_edges() {
            connected.insert(&node.id);
            connected.insert(&edge_ref.target);
        }
    }

    // Any node not in the connected set is an orphan
    let mut orphans: Vec<&crate::types::LatticeNode> = index
        .values()
        .filter(|n| !connected.contains(n.id.as_str()))
        .collect();
    orphans.sort_by(|a, b| a.id.cmp(&b.id));

    for node in &orphans {
        issues.push(LintIssue {
            file: PathBuf::from(format!("<{}>", node.id)),
            node_id: Some(node.id.clone()),
            severity: LintSeverity::Warning,
            message: format!(
                "Node has no edges (orphan) — expected at least one connection for {:?}",
                node.node_type
            ),
            fixable: Fixable::No,
        });
    }
}

/// Every parseable node file in the lattice, with its path (config.yaml skipped).
fn node_files(root: &Path) -> Vec<(PathBuf, LatticeNode)> {
    let lattice_dir = root.join(LATTICE_DIR);
    WalkDir::new(&lattice_dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .map(|ext| ext == "yaml" || ext == "yml")
                .unwrap_or(false)
        })
        .filter(|e| {
            !(e.path()
                .file_name()
                .map(|f| f == "config.yaml")
                .unwrap_or(false)
                && e.path().parent() == Some(&lattice_dir))
        })
        .filter_map(|e| {
            let node: LatticeNode = std::fs::read_to_string(e.path())
                .ok()
                .and_then(|c| serde_yaml::from_str(&c).ok())?;
            Some((e.path().to_path_buf(), node))
        })
        .collect()
}

/// Check all node bodies and titles for potential PII.
fn check_pii(root: &Path, allowlist: &[String], issues: &mut Vec<LintIssue>) {
    let git_emails = collect_git_emails(root);
    for (path, node) in node_files(root) {
        let text = format!("{}\n{}", node.title, node.body);
        for finding in scan_pii(&text, allowlist, &git_emails) {
            issues.push(LintIssue {
                file: path.clone(),
                node_id: Some(node.id.clone()),
                severity: LintSeverity::Warning,
                message: format!("Possible PII: {}", finding),
                fixable: Fixable::No,
            });
        }
    }
}

/// The text fields of a node that reach agents: title, body and source URL.
fn agent_visible_fields(node: &LatticeNode) -> Vec<(&'static str, String)> {
    let mut fields = vec![("title", node.title.clone()), ("body", node.body.clone())];
    if let Some(crate::types::NodeMeta::Source(meta)) = &node.meta
        && let Some(url) = &meta.url
    {
        fields.push(("url", url.clone()));
    }
    fields
}

/// Count credential findings across the lattice (used by health). REQ-LINT-005.
pub fn count_secrets(root: &Path) -> usize {
    let config = load_config(root);
    if !config.secrets_enabled.unwrap_or(true) {
        return 0;
    }
    let mut issues = Vec::new();
    check_secrets(
        root,
        &config.secrets_allowlist.unwrap_or_default(),
        &mut issues,
    );
    issues.len()
}

/// Flag credentials in node content as errors. REQ-LINT-005.
fn check_secrets(root: &Path, allowlist: &[String], issues: &mut Vec<LintIssue>) {
    for (path, node) in node_files(root) {
        for (field, text) in agent_visible_fields(&node) {
            for finding in crate::secrets::scan_secrets(&text, allowlist) {
                issues.push(LintIssue {
                    file: path.clone(),
                    node_id: Some(node.id.clone()),
                    severity: LintSeverity::Error,
                    message: format!(
                        "Possible secret ({}) in {}: {}",
                        finding.kind, field, finding.masked
                    ),
                    fixable: Fixable::No,
                });
            }
        }
    }
}

/// Requirement quality checks: prose (REQ-LINT-003) and acceptance criteria
/// (REQ-LINT-004). Drafts are skipped unless `strict`.
fn check_quality(root: &Path, allowlist: &[String], strict: bool, issues: &mut Vec<LintIssue>) {
    for (path, node) in node_files(root) {
        if node.node_type != NodeType::Requirement
            || allowlist.contains(&node.id)
            || matches!(node.status, Status::Deprecated | Status::Superseded)
            || (node.status == Status::Draft && !strict)
        {
            continue;
        }
        let structured = node.acceptance.as_ref().is_some_and(|a| !a.is_empty());
        let report = crate::quality::assess(&node.body, structured);
        if !report.has_acceptance {
            issues.push(LintIssue {
                file: path.clone(),
                node_id: Some(node.id.clone()),
                severity: LintSeverity::Warning,
                message: "No acceptance criteria: add an 'Acceptance:' section, given/when/then \
                          tests, or a must/shall statement with an observable outcome"
                    .to_string(),
                fixable: Fixable::No,
            });
        }
        let findings = report.prose_findings();
        if !findings.is_empty() {
            issues.push(LintIssue {
                file: path.clone(),
                node_id: Some(node.id.clone()),
                severity: LintSeverity::Warning,
                message: format!(
                    "Prose quality {}/100: {}",
                    report.score,
                    findings.join("; ")
                ),
                fixable: Fixable::No,
            });
        }
    }
}

/// Scan text for PII patterns, returning human-readable descriptions of matches.
fn scan_pii(text: &str, allowlist: &[String], git_emails: &[String]) -> Vec<String> {
    let mut findings = Vec::new();

    // Email addresses (simple but effective pattern)
    for word in text.split_whitespace() {
        let clean = word.trim_matches(|c: char| {
            !c.is_alphanumeric() && c != '@' && c != '.' && c != '+' && c != '-' && c != '_'
        });
        if is_email(clean)
            && !is_git_ssh_url(clean)
            && !is_placeholder_email(clean)
            && !allowlist.iter().any(|a| a == clean)
        {
            findings.push(format!("email address '{}'", clean));
        }
    }

    // Git author emails leaked into node content
    let text_lower = text.to_lowercase();
    for email in git_emails {
        let email_lower = email.to_lowercase();
        if text_lower.contains(&email_lower)
            && !allowlist.iter().any(|a| a.eq_ignore_ascii_case(email))
            && !findings
                .iter()
                .any(|f: &String| f.contains("git author") && f.contains(&email_lower))
        {
            findings.push(format!("git author email '{}'", email));
        }
    }

    // Account-like digit patterns: 4+ digits near financial keywords
    let account_keywords = [
        "account",
        "acct",
        "routing",
        "iban",
        "card",
        "chk",
        "ssn",
        "social security",
    ];
    for line in text.lines() {
        let line_lower = line.to_lowercase();
        if account_keywords.iter().any(|kw| line_lower.contains(kw)) {
            for word in line.split_whitespace() {
                let digits: String = word.chars().filter(|c| c.is_ascii_digit()).collect();
                if digits.len() >= 4 && !allowlist.iter().any(|a| a == word) {
                    findings.push(format!(
                        "possible account number '{}' near financial keyword",
                        mask_digits(word)
                    ));
                    break;
                }
            }
        }
    }

    findings
}

fn is_git_ssh_url(word: &str) -> bool {
    word.contains("@") && word.contains(":") && (word.ends_with(".git") || word.contains(":/"))
}

fn is_placeholder_email(email: &str) -> bool {
    let placeholder_domains = [
        "example.com",
        "example.org",
        "example.net",
        "test.com",
        "email.com",
        "localhost",
        "noreply.github.com",
    ];
    if let Some(domain) = email.split('@').nth(1) {
        let domain_lower = domain.to_lowercase();
        return placeholder_domains.iter().any(|d| domain_lower == *d)
            || domain_lower.ends_with(".example.com");
    }
    false
}

fn is_email(s: &str) -> bool {
    let parts: Vec<&str> = s.splitn(2, '@').collect();
    if parts.len() != 2 {
        return false;
    }
    let local = parts[0];
    let domain = parts[1];
    !local.is_empty()
        && domain.contains('.')
        && domain.len() >= 3
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}

fn mask_digits(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let digit_count = chars.iter().filter(|c| c.is_ascii_digit()).count();
    if digit_count <= 4 {
        return s.to_string();
    }
    let mut masked = String::with_capacity(s.len());
    let mut digits_seen = 0;
    for c in &chars {
        if c.is_ascii_digit() {
            digits_seen += 1;
            if digits_seen <= digit_count - 4 {
                masked.push('*');
            } else {
                masked.push(*c);
            }
        } else {
            masked.push(*c);
        }
    }
    masked
}

fn collect_git_emails(root: &Path) -> Vec<String> {
    let output = std::process::Command::new("git")
        .args(["log", "--format=%ae", "--all"])
        .current_dir(root)
        .output()
        .ok();
    match output {
        Some(out) if out.status.success() => {
            let mut emails: Vec<String> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|e| !e.is_empty() && !e.contains("noreply"))
                .collect();
            emails.sort();
            emails.dedup();
            emails
        }
        _ => Vec::new(),
    }
}

fn check_skill_version(root: &Path, issues: &mut Vec<LintIssue>) {
    let skill_path = root
        .join(".claude")
        .join("skills")
        .join("lattice")
        .join("SKILL.md");
    if !skill_path.exists() {
        return;
    }

    let content = match std::fs::read_to_string(&skill_path) {
        Ok(c) => c,
        Err(_) => return,
    };

    let version_line = content.lines().find(|l| l.starts_with("version:"));
    match version_line {
        None => {
            issues.push(LintIssue {
                file: skill_path,
                node_id: None,
                severity: LintSeverity::Warning,
                message: "SKILL.md has no version line — it will not auto-update. Run `lattice init --skill` to refresh.".to_string(),
                fixable: Fixable::No,
            });
        }
        Some(line) => {
            let installed = line.trim_start_matches("version:").trim();
            let current = env!("CARGO_PKG_VERSION");
            if installed != current {
                issues.push(LintIssue {
                    file: skill_path,
                    node_id: None,
                    severity: LintSeverity::Warning,
                    message: format!(
                        "SKILL.md version ({}) differs from lattice binary ({}). Run `lattice init --skill` to refresh.",
                        installed, current
                    ),
                    fixable: Fixable::No,
                });
            }
        }
    }
}

/// Apply auto-fixes for fixable issues.
pub fn fix_issues(root: &Path, report: &LintReport) -> Vec<String> {
    let mut fixed = Vec::new();
    let lattice_dir = root.join(LATTICE_DIR);

    for issue in report.fixable() {
        // Fix missing config.yaml
        if issue.message == "Missing config.yaml" {
            let config_path = lattice_dir.join("config.yaml");
            let default_config = "# Lattice configuration\nversion: \"1.0\"\n";
            if std::fs::write(&config_path, default_config).is_ok() {
                fixed.push(format!("Created {}", config_path.display()));
            }
            continue;
        }

        // Fix missing version on edges
        if issue.message.contains("missing version binding")
            && let Some(node_id) = &issue.node_id
            && let Ok(path) = crate::storage::find_node_path(root, node_id)
            && let Ok(mut node) = crate::storage::load_node(&path)
        {
            let mut modified = false;
            if let Some(edges) = &mut node.edges {
                let fix_refs = |refs: &mut Option<Vec<crate::types::EdgeReference>>| -> bool {
                    let mut changed = false;
                    if let Some(edge_refs) = refs {
                        for edge_ref in edge_refs.iter_mut() {
                            if edge_ref.version.is_none() {
                                edge_ref.version = Some("1.0.0".to_string());
                                changed = true;
                            }
                        }
                    }
                    changed
                };
                modified |= fix_refs(&mut edges.supported_by);
                modified |= fix_refs(&mut edges.derives_from);
                modified |= fix_refs(&mut edges.depends_on);
                modified |= fix_refs(&mut edges.satisfies);
                modified |= fix_refs(&mut edges.extends);
                modified |= fix_refs(&mut edges.reveals_gap_in);
                modified |= fix_refs(&mut edges.challenges);
                modified |= fix_refs(&mut edges.validates);
                modified |= fix_refs(&mut edges.conflicts_with);
                modified |= fix_refs(&mut edges.supersedes);
            }
            if modified && crate::storage::save_node(&path, &node).is_ok() {
                fixed.push(format!("Added version binding to edges in {}", node_id));
            }
        }
    }

    fixed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn test_lint_no_lattice_dir() {
        let dir = TempDir::new().unwrap();
        let report = lint_lattice(dir.path());
        assert!(report.has_errors());
        assert_eq!(report.errors().len(), 1);
        assert!(report.errors()[0].message.contains("No .lattice directory"));
    }

    #[test]
    fn test_lint_valid_lattice() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        crate::storage::init_lattice(root, false).unwrap();

        let req_dir = root.join(LATTICE_DIR).join("requirements");
        fs::write(
            req_dir.join("test.yaml"),
            "id: REQ-001\ntype: requirement\ntitle: Test\nbody: Body\nstatus: active\nversion: '1.0.0'\ncreated_at: '2026-01-01'\ncreated_by: test\npriority: P0\n",
        ).unwrap();

        let report = lint_lattice(root);
        assert!(!report.has_errors());
    }

    #[test]
    fn test_lint_invalid_yaml() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        crate::storage::init_lattice(root, false).unwrap();

        let req_dir = root.join(LATTICE_DIR).join("requirements");
        fs::write(req_dir.join("bad.yaml"), "{{invalid").unwrap();

        let report = lint_lattice(root);
        assert!(report.has_errors());
        assert!(report.errors()[0].message.contains("Invalid YAML"));
    }

    #[test]
    fn test_lint_missing_priority_on_requirement() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        crate::storage::init_lattice(root, false).unwrap();

        let req_dir = root.join(LATTICE_DIR).join("requirements");
        fs::write(
            req_dir.join("nopri.yaml"),
            "id: REQ-NP\ntype: requirement\ntitle: No Priority\nbody: Body\nstatus: active\nversion: '1.0.0'\ncreated_at: '2026-01-01'\ncreated_by: test\n",
        ).unwrap();

        let report = lint_lattice(root);
        let warnings = report.warnings();
        assert!(warnings.iter().any(|w| w.message.contains("priority")));
    }

    fn write_req(root: &Path, id: &str, status: &str, body: &str) {
        let dir = root.join(LATTICE_DIR).join("requirements");
        let yaml = format!(
            "id: {id}\ntype: requirement\ntitle: T\nbody: \"{body}\"\nstatus: {status}\nversion: '1.0.0'\ncreated_at: '2026-01-01'\ncreated_by: test\npriority: P1\n"
        );
        fs::write(dir.join(format!("{}.yaml", id.to_lowercase())), yaml).unwrap();
    }

    fn quality_messages(report: &LintReport, id: &str) -> Vec<String> {
        report
            .issues
            .iter()
            .filter(|i| i.node_id.as_deref() == Some(id))
            .map(|i| i.message.clone())
            .filter(|m| m.starts_with("Prose") || m.starts_with("No acceptance"))
            .collect()
    }

    #[test]
    fn test_quality_checks_are_opt_in() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        crate::storage::init_lattice(root, false).unwrap();
        write_req(root, "REQ-Q-001", "active", "The tool should be fast.");

        let default = lint_lattice(root);
        assert!(quality_messages(&default, "REQ-Q-001").is_empty());

        let opts = LintOptions {
            quality: true,
            strict: false,
        };
        let msgs = quality_messages(&lint_lattice_with(root, opts), "REQ-Q-001");
        assert!(
            msgs.iter().any(|m| m.starts_with("No acceptance")),
            "{:?}",
            msgs
        );
        assert!(
            msgs.iter()
                .any(|m| m.starts_with("Prose quality") && m.contains("'should'")),
            "{:?}",
            msgs
        );
    }

    #[test]
    fn test_quality_acceptance_section_clears_warning_and_drafts_need_strict() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        crate::storage::init_lattice(root, false).unwrap();
        write_req(
            root,
            "REQ-Q-002",
            "active",
            "The CLI must reject duplicate IDs.\n\nAcceptance: adding a duplicate exits with code 1.",
        );
        write_req(root, "REQ-Q-003", "draft", "Vague draft.");
        let opts = LintOptions {
            quality: true,
            strict: false,
        };
        let report = lint_lattice_with(root, opts);
        assert!(quality_messages(&report, "REQ-Q-002").is_empty());
        assert!(quality_messages(&report, "REQ-Q-003").is_empty());

        let strict = LintOptions {
            quality: true,
            strict: true,
        };
        assert!(!quality_messages(&lint_lattice_with(root, strict), "REQ-Q-003").is_empty());
    }

    #[test]
    fn test_quality_allowlist_and_config_toggle() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        crate::storage::init_lattice(root, false).unwrap();
        write_req(root, "REQ-Q-004", "active", "Vague.");
        let config = root.join(LATTICE_DIR).join("config.yaml");
        let base = fs::read_to_string(&config).unwrap();
        fs::write(&config, format!("{}quality_lint: true\n", base)).unwrap();
        assert!(!quality_messages(&lint_lattice(root), "REQ-Q-004").is_empty());
        fs::write(
            &config,
            format!(
                "{}quality_lint: true\nquality_allowlist:\n- REQ-Q-004\n",
                base
            ),
        )
        .unwrap();
        assert!(quality_messages(&lint_lattice(root), "REQ-Q-004").is_empty());
    }

    #[test]
    fn test_secret_in_body_is_error_with_masked_value() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        crate::storage::init_lattice(root, false).unwrap();
        write_req(
            root,
            "REQ-S-001",
            "active",
            "Use token ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789 here.",
        );
        let report = lint_lattice(root);
        let err = report
            .errors()
            .into_iter()
            .find(|e| e.message.starts_with("Possible secret"))
            .expect("secret reported");
        assert_eq!(err.node_id.as_deref(), Some("REQ-S-001"));
        assert!(err.message.contains("in body"));
        assert!(!err.message.contains("aBcDeF"), "{}", err.message);

        let config = root.join(LATTICE_DIR).join("config.yaml");
        let base = fs::read_to_string(&config).unwrap();
        fs::write(
            &config,
            format!("{}secrets_allowlist:\n- ghp_aBcDeF\n", base),
        )
        .unwrap();
        assert!(
            !lint_lattice(root)
                .issues
                .iter()
                .any(|i| i.message.starts_with("Possible secret"))
        );
    }

    #[test]
    fn test_lint_duplicate_ids() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        crate::storage::init_lattice(root, false).unwrap();

        let req_dir = root.join(LATTICE_DIR).join("requirements");
        let yaml = "id: REQ-DUP\ntype: requirement\ntitle: Dup\nbody: Body\nstatus: active\nversion: '1.0.0'\ncreated_at: '2026-01-01'\ncreated_by: test\npriority: P0\n";
        fs::write(req_dir.join("dup1.yaml"), yaml).unwrap();
        fs::write(req_dir.join("dup2.yaml"), yaml).unwrap();

        let report = lint_lattice(root);
        assert!(report.has_errors());
        assert!(
            report
                .errors()
                .iter()
                .any(|e| e.message.contains("Duplicate ID"))
        );
    }

    #[test]
    fn test_lint_dangling_edge_reference() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        crate::storage::init_lattice(root, false).unwrap();

        let req_dir = root.join(LATTICE_DIR).join("requirements");
        fs::write(
            req_dir.join("dangling.yaml"),
            "id: REQ-DANG\ntype: requirement\ntitle: Dangling\nbody: Body\nstatus: active\nversion: '1.0.0'\ncreated_at: '2026-01-01'\ncreated_by: test\npriority: P0\nedges:\n  depends_on:\n    - target: REQ-NONEXISTENT\n      version: '1.0.0'\n",
        ).unwrap();

        let report = lint_lattice(root);
        let warnings = report.warnings();
        assert!(warnings.iter().any(|w| w.message.contains("non-existent")));
    }

    #[test]
    fn test_fix_creates_config() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let lattice_dir = root.join(LATTICE_DIR);
        fs::create_dir_all(lattice_dir.join("requirements")).unwrap();
        // No config.yaml

        let report = lint_lattice(root);
        assert!(
            report
                .warnings()
                .iter()
                .any(|w| w.message.contains("config.yaml"))
        );

        let fixed = fix_issues(root, &report);
        assert!(!fixed.is_empty());
        assert!(lattice_dir.join("config.yaml").exists());
    }

    #[test]
    fn test_lint_orphan_node_warned() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        crate::storage::init_lattice(root, false).unwrap();

        // Create a node with no edges — should be flagged as orphan
        let req_dir = root.join(LATTICE_DIR).join("requirements");
        fs::write(
            req_dir.join("orphan.yaml"),
            "id: REQ-ORPHAN\ntype: requirement\ntitle: Orphan\nbody: Body\nstatus: active\nversion: '1.0.0'\ncreated_at: '2026-01-01'\ncreated_by: test\npriority: P0\n",
        ).unwrap();

        let report = lint_lattice(root);
        let warnings = report.warnings();
        assert!(
            warnings.iter().any(|w| w.message.contains("orphan") && w.node_id.as_deref() == Some("REQ-ORPHAN")),
            "Expected orphan warning for REQ-ORPHAN"
        );
    }

    #[test]
    fn test_lint_connected_node_not_orphan() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        crate::storage::init_lattice(root, false).unwrap();

        // Create two nodes connected by an edge
        let req_dir = root.join(LATTICE_DIR).join("requirements");
        fs::write(
            req_dir.join("parent.yaml"),
            "id: REQ-PARENT\ntype: requirement\ntitle: Parent\nbody: Body\nstatus: active\nversion: '1.0.0'\ncreated_at: '2026-01-01'\ncreated_by: test\npriority: P0\n",
        ).unwrap();
        fs::write(
            req_dir.join("child.yaml"),
            "id: REQ-CHILD\ntype: requirement\ntitle: Child\nbody: Body\nstatus: active\nversion: '1.0.0'\ncreated_at: '2026-01-01'\ncreated_by: test\npriority: P0\nedges:\n  depends_on:\n    - target: REQ-PARENT\n      version: '1.0.0'\n",
        ).unwrap();

        let report = lint_lattice(root);
        let warnings = report.warnings();
        // Neither should be flagged as orphan
        assert!(
            !warnings.iter().any(|w| w.message.contains("orphan")),
            "Connected nodes should not be flagged as orphans"
        );
    }

    #[test]
    fn test_scan_pii_detects_email() {
        let findings = scan_pii("Contact admin@acmecorp.com for help", &[], &[]);
        assert_eq!(findings.len(), 1);
        assert!(findings[0].contains("admin@acmecorp.com"));
    }

    #[test]
    fn test_scan_pii_ignores_allowlisted_email() {
        let findings = scan_pii(
            "Contact admin@acmecorp.com for help",
            &["admin@acmecorp.com".to_string()],
            &[],
        );
        assert!(findings.is_empty());
    }

    #[test]
    fn test_scan_pii_ignores_placeholder_emails() {
        let findings = scan_pii("Send to user@example.com or test@test.com", &[], &[]);
        assert!(findings.is_empty());
    }

    #[test]
    fn test_scan_pii_ignores_git_ssh_urls() {
        let findings = scan_pii("Clone from git@github.com:owner/repo.git", &[], &[]);
        assert!(findings.is_empty());
    }

    #[test]
    fn test_scan_pii_detects_account_number() {
        let findings = scan_pii("Account number 123456789 is active", &[], &[]);
        assert_eq!(findings.len(), 1);
        assert!(findings[0].contains("account number"));
    }

    #[test]
    fn test_scan_pii_no_false_positive_on_short_digits() {
        let findings = scan_pii("Account has 3 items", &[], &[]);
        assert!(findings.is_empty());
    }

    #[test]
    fn test_scan_pii_detects_git_email() {
        let findings = scan_pii(
            "Written by dev@company.io in a rush",
            &[],
            &["dev@company.io".to_string()],
        );
        assert!(findings.iter().any(|f| f.contains("git author")));
    }

    #[test]
    fn test_scan_pii_no_findings_for_clean_text() {
        let findings = scan_pii(
            "This requirement defines the CLI interface for search operations",
            &[],
            &[],
        );
        assert!(findings.is_empty());
    }

    #[test]
    fn test_is_email_valid() {
        assert!(is_email("user@example.com"));
        assert!(is_email("first.last+tag@sub.domain.org"));
    }

    #[test]
    fn test_is_email_invalid() {
        assert!(!is_email("not-an-email"));
        assert!(!is_email("@domain.com"));
        assert!(!is_email("user@"));
        assert!(!is_email("user@.com"));
    }

    #[test]
    fn test_mask_digits() {
        assert_eq!(mask_digits("123456789"), "*****6789");
        assert_eq!(mask_digits("1234"), "1234");
        assert_eq!(mask_digits("acct-12345"), "acct-*2345");
    }

    #[test]
    fn test_lint_report_display() {
        let issue = LintIssue {
            file: PathBuf::from("test.yaml"),
            node_id: Some("REQ-001".to_string()),
            severity: LintSeverity::Error,
            message: "test error".to_string(),
            fixable: Fixable::No,
        };
        let display = format!("{}", issue);
        assert!(display.contains("error"));
        assert!(display.contains("REQ-001"));
    }
}
