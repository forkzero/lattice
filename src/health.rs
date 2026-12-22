//! Health, change-pressure, and freshness analysis.
//!
//! These checks used to live inline in the CLI's match arms, which meant the
//! MCP server could not call them. Each returns a serializable report; the CLI
//! renders text and exit codes, MCP returns the report as JSON.
//!
//! Linked requirements: REQ-API-012-A (library extraction for MCP parity),
//! REQ-CORE-019 (review staleness).

use crate::diff::run_git_lines;
use crate::graph::build_node_index;
use crate::lint::{count_secrets, lint_lattice};
use crate::storage::{compute_file_sha256, load_config};
use crate::types::{NodeIndex, NodeMeta, NodeType, Status};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Command;

/// Paths that do not count as "code" when judging whether the lattice kept up.
const NON_CODE_PATHSPECS: &[&str] = &[
    ":!.lattice/",
    ":!.claude/",
    ":!docs/",
    ":!README.md",
    ":!CLAUDE.md",
    ":!LICENSE",
];

/// Default freshness threshold when neither a flag nor config sets one.
pub const DEFAULT_FRESHNESS_THRESHOLD_HOURS: u64 = 72;

/// When the lattice and the code last changed, according to git.
struct GitActivity {
    /// `.lattice/` has staged changes: this commit is the catch-up (#31).
    lattice_staged: bool,
    /// Last commit touching `.lattice/`, if any.
    lattice_commit: Option<String>,
    lattice_ts: Option<i64>,
    code_ts: Option<i64>,
}

fn git_activity(root: &Path) -> GitActivity {
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .ok()
    };

    // `git diff --quiet` exits 1 when there are differences. Any other failure
    // (129 outside a repository) means "unknown", not "staged".
    let lattice_staged = git(&["diff", "--cached", "--quiet", "--", ".lattice/"])
        .is_some_and(|o| o.status.code() == Some(1));

    let lattice_log = git(&["log", "-1", "--format=%H %ct", "--", ".lattice/"])
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let (lattice_commit, lattice_ts) = match lattice_log.split_once(' ') {
        Some((hash, ts)) => (Some(hash.to_string()), ts.parse::<i64>().ok()),
        None => (None, None),
    };

    let mut code_args = vec!["log", "-1", "--format=%ct", "--", "."];
    code_args.extend_from_slice(NON_CODE_PATHSPECS);
    let code_ts = git(&code_args).and_then(|o| {
        String::from_utf8_lossy(&o.stdout)
            .trim()
            .parse::<i64>()
            .ok()
    });

    GitActivity {
        lattice_staged,
        lattice_commit,
        lattice_ts,
        code_ts,
    }
}

/// Number of edges whose bound version differs from the target's current version.
pub fn count_drifted_edges(index: &NodeIndex) -> usize {
    index
        .values()
        .flat_map(|node| node.all_edges())
        .filter(|edge| {
            index
                .get(&edge.target)
                .is_some_and(|target| edge.version_or_default() != target.version)
        })
        .count()
}

fn format_ts(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|d| d.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

// --- freshness -------------------------------------------------------------

/// Whether the lattice was updated alongside the code (`lattice freshness`).
#[derive(Debug, Clone, Serialize)]
pub struct FreshnessReport {
    pub stale: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lattice_staged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lattice_last_updated: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code_last_updated: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gap_hours: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threshold_hours: Option<u64>,
    /// Set when git history is missing for the lattice or for everything.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub fn compute_freshness(root: &Path, threshold_hours: u64) -> FreshnessReport {
    let git = git_activity(root);
    let mut report = FreshnessReport {
        stale: false,
        lattice_staged: false,
        lattice_last_updated: None,
        code_last_updated: None,
        gap_hours: None,
        threshold_hours: None,
        error: None,
    };

    if git.lattice_staged {
        report.lattice_staged = true;
        report.gap_hours = Some(0);
        report.threshold_hours = Some(threshold_hours);
        return report;
    }

    match (git.lattice_ts, git.code_ts) {
        (Some(lattice), Some(code)) => {
            let gap = (code - lattice).max(0) as u64 / 3600;
            report.stale = code > lattice && gap >= threshold_hours;
            report.lattice_last_updated = Some(format_ts(lattice));
            report.code_last_updated = Some(format_ts(code));
            report.gap_hours = Some(gap);
            report.threshold_hours = Some(threshold_hours);
        }
        (None, Some(_)) => {
            report.stale = true;
            report.error =
                Some("No lattice commits found — lattice has never been updated".to_string());
        }
        (Some(lattice), None) => {
            report.lattice_last_updated = Some(format_ts(lattice));
        }
        (None, None) => {
            report.error = Some("No git history found".to_string());
        }
    }
    report
}

// --- assess ----------------------------------------------------------------

/// Change pressure on the graph (`lattice assess`).
#[derive(Debug, Clone, Serialize)]
pub struct AssessReport {
    pub contested_theses: usize,
    pub theses_with_confidence_changes: usize,
    /// Requirements deriving from a contested thesis.
    pub affected_requirements: usize,
    pub drift_items: usize,
    pub messages: usize,
    /// Sum of contested, confidence-changed, affected, and drift counts.
    pub change_pressure: usize,
}

pub fn compute_assess(root: &Path) -> AssessReport {
    let index = build_node_index(root).unwrap_or_default();
    let nodes: Vec<_> = index.values().collect();

    let contested: HashSet<&str> = nodes
        .iter()
        .filter(|n| n.node_type == NodeType::Thesis && n.status == Status::Contested)
        .map(|n| n.id.as_str())
        .collect();

    let theses_with_confidence_changes = nodes
        .iter()
        .filter(
            |n| matches!(&n.meta, Some(NodeMeta::Thesis(m)) if !m.confidence_history.is_empty()),
        )
        .count();

    let affected_requirements = nodes
        .iter()
        .filter(|n| {
            n.node_type == NodeType::Requirement
                && n.edges
                    .as_ref()
                    .and_then(|e| e.derives_from.as_ref())
                    .is_some_and(|refs| refs.iter().any(|r| contested.contains(r.target.as_str())))
        })
        .count();

    let drift_items = count_drifted_edges(&index);
    let messages = nodes
        .iter()
        .filter(|n| n.node_type == NodeType::Message)
        .count();

    AssessReport {
        contested_theses: contested.len(),
        theses_with_confidence_changes,
        affected_requirements,
        drift_items,
        messages,
        change_pressure: contested.len()
            + theses_with_confidence_changes
            + affected_requirements
            + drift_items,
    }
}

// --- health ----------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Verdict {
    Pass,
    Warn,
    Fail,
}

impl std::fmt::Display for Verdict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Verdict::Pass => "PASS",
            Verdict::Warn => "WARN",
            Verdict::Fail => "FAIL",
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct HealthFreshness {
    pub gap_hours: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChangePressure {
    pub contested_theses: usize,
    pub drift_items: usize,
    pub total: usize,
}

/// Default review window for sources and theses (REQ-CORE-019).
pub const DEFAULT_REVIEW_WINDOW_DAYS: i64 = 180;

/// Theses that need a fresh look. Never more than a WARN, and computed only
/// from timestamps and edges: stored confidence and status are untouched.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Staleness {
    pub window_days: i64,
    /// Not reviewed within the window (falls back to created_at).
    pub unreviewed: Vec<String>,
    /// Every supporting source is older than the window.
    pub stale_sources: Vec<String>,
    /// A challenges edge was added after the last review or validates edge.
    pub challenged_since_review: Vec<String>,
    pub total: usize,
}

/// Parse an RFC 3339 timestamp or a bare YYYY-MM-DD date.
fn parse_ts(ts: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .map(|d| d.with_timezone(&chrono::Utc))
        .ok()
        .or_else(|| {
            chrono::NaiveDate::parse_from_str(ts, "%Y-%m-%d")
                .ok()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
                .map(|d| d.and_utc())
        })
}

fn last_reviewed(node: &crate::types::LatticeNode) -> Option<chrono::DateTime<chrono::Utc>> {
    node.reviewed_at
        .as_deref()
        .and_then(parse_ts)
        .or_else(|| parse_ts(&node.created_at))
}

/// Compute review staleness for all live theses as of `now`.
pub fn compute_staleness(
    index: &NodeIndex,
    window_days: i64,
    now: chrono::DateTime<chrono::Utc>,
) -> Staleness {
    let cutoff = now - chrono::Duration::days(window_days);
    // Latest incoming challenges / validates timestamps per thesis.
    let mut challenged: HashMap<&str, chrono::DateTime<chrono::Utc>> = HashMap::new();
    let mut validated: HashMap<&str, chrono::DateTime<chrono::Utc>> = HashMap::new();
    for node in index.values() {
        let Some(edges) = &node.edges else { continue };
        for (kind, map) in [
            (&edges.challenges, &mut challenged),
            (&edges.validates, &mut validated),
        ] {
            for e in kind.iter().flatten() {
                if let Some(t) = e.created_at.as_deref().and_then(parse_ts) {
                    let slot = map.entry(e.target.as_str()).or_insert(t);
                    if t > *slot {
                        *slot = t;
                    }
                }
            }
        }
    }

    let mut st = Staleness {
        window_days,
        ..Default::default()
    };
    let mut theses: Vec<_> = index
        .values()
        .filter(|n| n.node_type == NodeType::Thesis)
        .filter(|n| !matches!(n.status, Status::Deprecated | Status::Superseded))
        .collect();
    theses.sort_by(|a, b| a.id.cmp(&b.id));
    for thesis in theses {
        let reviewed = last_reviewed(thesis);
        if reviewed.is_none_or(|r| r < cutoff) {
            st.unreviewed.push(thesis.id.clone());
        }
        let sources: Vec<_> = thesis
            .edges
            .as_ref()
            .and_then(|e| e.supported_by.as_ref())
            .into_iter()
            .flatten()
            .filter_map(|e| index.get(&e.target))
            .collect();
        if !sources.is_empty()
            && sources.iter().all(|s| {
                let fresh = [
                    s.reviewed_at.as_deref(),
                    retrieved_at(s),
                    Some(&s.created_at),
                ]
                .into_iter()
                .flatten()
                .filter_map(parse_ts)
                .max();
                fresh.is_none_or(|t| t < cutoff)
            })
        {
            st.stale_sources.push(thesis.id.clone());
        }
        if let Some(c) = challenged.get(thesis.id.as_str()) {
            let settled = [reviewed, validated.get(thesis.id.as_str()).copied()]
                .into_iter()
                .flatten()
                .max();
            if settled.is_none_or(|s| *c > s) {
                st.challenged_since_review.push(thesis.id.clone());
            }
        }
    }
    let mut all: HashSet<&String> = HashSet::new();
    all.extend(&st.unreviewed);
    all.extend(&st.stale_sources);
    all.extend(&st.challenged_since_review);
    st.total = all.len();
    st
}

fn retrieved_at(node: &crate::types::LatticeNode) -> Option<&str> {
    match &node.meta {
        Some(NodeMeta::Source(m)) => m.retrieved_at.as_deref(),
        _ => None,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CodeImpact {
    pub total_files_changed: usize,
    /// Changed files bound to an implementation whose stored hash is stale.
    pub tracked_files_changed: usize,
    pub bound_files_count: usize,
    pub affected_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LintSummary {
    pub issues: usize,
}

/// Unified health verdict (`lattice health`).
#[derive(Debug, Clone, Serialize)]
pub struct HealthReport {
    pub verdict: Verdict,
    pub freshness: HealthFreshness,
    pub change_pressure: ChangePressure,
    pub code_impact: CodeImpact,
    pub lattice_staged: bool,
    /// Credentials found in node content (REQ-LINT-005). Any finding is a FAIL.
    pub secrets: usize,
    /// Theses due for review (REQ-CORE-019). At most a WARN.
    pub staleness: Staleness,
    /// Present only in strict mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lint: Option<LintSummary>,
}

impl HealthReport {
    /// Staged lattice changes clear diff coupling only when no bound file is still stale.
    pub fn staged_credit(&self) -> bool {
        self.lattice_staged && self.code_impact.tracked_files_changed == 0
    }
}

/// Map each implementation-bound file to every sha256 recorded for it. A file
/// can be bound by several implementations; it is affected if any binding is stale.
fn bound_file_hashes(index: &NodeIndex) -> HashMap<String, Vec<Option<String>>> {
    let mut map: HashMap<String, Vec<Option<String>>> = HashMap::new();
    for node in index.values() {
        if let Some(NodeMeta::Implementation(meta)) = &node.meta
            && let Some(files) = &meta.files
        {
            for f in files {
                map.entry(f.path.clone())
                    .or_default()
                    .push(f.sha256.clone());
            }
        }
    }
    map
}

/// Compute the health verdict. Strict mode adds lint and fails on bound files
/// changed without re-verification (#54, #55).
pub fn compute_health(root: &Path, strict: bool) -> HealthReport {
    let git = git_activity(root);
    let freshness_gap_hours = if git.lattice_staged {
        0
    } else {
        match (git.lattice_ts, git.code_ts) {
            (Some(l), Some(c)) if c > l => (c - l) as u64 / 3600,
            _ => 0,
        }
    };

    let index = build_node_index(root).unwrap_or_default();
    let contested_theses = index
        .values()
        .filter(|n| n.node_type == NodeType::Thesis && n.status == Status::Contested)
        .count();
    let drift_items = count_drifted_edges(&index);
    let pressure = contested_theses + drift_items;

    let hashes = bound_file_hashes(&index);
    let (total_files_changed, affected_files) = match &git.lattice_commit {
        Some(commit) => {
            let changed = run_git_lines(
                root,
                &["diff", "--name-only", commit, "--", ".", ":!.lattice/"],
            );
            let affected: Vec<String> = changed
                .iter()
                .filter(|f| {
                    hashes.get(f.as_str()).is_some_and(|stored| {
                        let current = compute_file_sha256(&root.join(f));
                        stored.iter().any(|h| match h {
                            Some(hash) => current.as_deref() != Some(hash.as_str()),
                            None => true,
                        })
                    })
                })
                .cloned()
                .collect();
            (changed.len(), affected)
        }
        None => (0, Vec::new()),
    };
    let tracked = affected_files.len();

    let lint = strict.then(|| LintSummary {
        issues: lint_lattice(root).issues.len(),
    });
    let lint_issues = lint.as_ref().map_or(0, |l| l.issues);
    let secrets = count_secrets(root);
    let config = load_config(root);
    let staleness = compute_staleness(
        &index,
        config
            .review_window_days
            .unwrap_or(DEFAULT_REVIEW_WINDOW_DAYS),
        chrono::Utc::now(),
    );

    let threshold = config
        .freshness_threshold_hours
        .unwrap_or(DEFAULT_FRESHNESS_THRESHOLD_HOURS);

    // Strict: FAIL on diff-coupled staleness or lint issues; wall-clock staleness alone is WARN.
    // Normal: FAIL when pressure combines with another signal, or pressure is high.
    // Any credential in node content is a FAIL in both modes (REQ-LINT-005).
    let verdict = if secrets > 0
        || (strict && (lint_issues > 0 || tracked > 0))
        || (pressure > 0 && (tracked > 0 || freshness_gap_hours > threshold))
        || pressure > 3
    {
        Verdict::Fail
    } else if tracked > 0 || freshness_gap_hours > threshold || pressure > 0 || staleness.total > 0
    {
        Verdict::Warn
    } else {
        Verdict::Pass
    };

    HealthReport {
        verdict,
        freshness: HealthFreshness {
            gap_hours: freshness_gap_hours,
        },
        change_pressure: ChangePressure {
            contested_theses,
            drift_items,
            total: pressure,
        },
        code_impact: CodeImpact {
            total_files_changed,
            tracked_files_changed: tracked,
            bound_files_count: hashes.len(),
            affected_files,
        },
        lattice_staged: git.lattice_staged,
        staleness,
        secrets,
        lint,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::init_lattice;
    use tempfile::TempDir;

    #[test]
    fn test_assess_empty_lattice_has_no_pressure() {
        let dir = TempDir::new().unwrap();
        init_lattice(dir.path(), false).unwrap();
        let report = compute_assess(dir.path());
        assert_eq!(report.change_pressure, 0);
        assert_eq!(report.drift_items, 0);
    }

    #[test]
    fn test_health_outside_git_passes_with_no_code_impact() {
        let dir = TempDir::new().unwrap();
        init_lattice(dir.path(), false).unwrap();
        let report = compute_health(dir.path(), true);
        assert_eq!(report.verdict, Verdict::Pass);
        assert_eq!(report.code_impact.total_files_changed, 0);
        assert!(report.lint.is_some());
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["verdict"], "PASS");
    }

    #[test]
    fn test_health_fails_on_secret_in_node_body() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();
        crate::storage::add_source(
            root,
            crate::storage::AddSourceOptions {
                id: "SRC-LEAK".to_string(),
                title: "Leaky".to_string(),
                body: "token ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789".to_string(),
                url: None,
                citations: None,
                reliability: crate::types::Reliability::Unverified,
                status: Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();
        let report = compute_health(root, false);
        assert_eq!(report.secrets, 1);
        assert_eq!(report.verdict, Verdict::Fail);
    }

    fn ts(s: &str) -> chrono::DateTime<chrono::Utc> {
        parse_ts(s).unwrap()
    }

    fn write_node(root: &Path, dir: &str, yaml: &str) {
        let d = root.join(".lattice").join(dir);
        std::fs::create_dir_all(&d).unwrap();
        let id = yaml.lines().next().unwrap().trim_start_matches("id: ");
        std::fs::write(d.join(format!("{id}.yaml")), yaml).unwrap();
    }

    const THX_OLD: &str = "id: THX-OLD\ntype: thesis\ntitle: T\nbody: b\nstatus: active\nversion: 1.0.0\ncreated_at: '2026-01-01'\ncreated_by: test\nmeta:\n  category: technical\nedges:\n  supported_by:\n  - target: SRC-OLD\n    version: 1.0.0\n";
    const SRC_OLD: &str = "id: SRC-OLD\ntype: source\ntitle: S\nbody: b\nstatus: active\nversion: 1.0.0\ncreated_at: '2026-01-01'\ncreated_by: test\nmeta:\n  reliability: blog\n";

    #[test]
    fn test_staleness_rules() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        write_node(root, "theses", THX_OLD);
        write_node(root, "sources", SRC_OLD);
        let index = build_node_index(root).unwrap();
        let now = ts("2026-12-01T00:00:00Z");

        let st = compute_staleness(&index, 180, now);
        assert_eq!(st.unreviewed, vec!["THX-OLD"]);
        assert_eq!(st.stale_sources, vec!["THX-OLD"]);
        assert!(st.challenged_since_review.is_empty());
        assert_eq!(st.total, 1);
        // A wider window clears both.
        assert_eq!(compute_staleness(&index, 400, now).total, 0);

        // A recent review clears (a) but not (b); a challenge after the review
        // trips (c); a later validates edge resets it.
        let reviewed = THX_OLD.replace(
            "created_by: test\n",
            "created_by: test\nreviewed_at: '2026-11-01T00:00:00Z'\n",
        );
        write_node(root, "theses", &reviewed);
        write_node(
            root,
            "implementations",
            "id: IMP-X\ntype: implementation\ntitle: I\nbody: b\nstatus: active\nversion: 1.0.0\ncreated_at: '2026-01-01'\ncreated_by: test\nedges:\n  challenges:\n  - target: THX-OLD\n    version: 1.0.0\n    created_at: '2026-11-15T00:00:00Z'\n",
        );
        let index = build_node_index(root).unwrap();
        let st = compute_staleness(&index, 180, now);
        assert!(st.unreviewed.is_empty());
        assert_eq!(st.stale_sources, vec!["THX-OLD"]);
        assert_eq!(st.challenged_since_review, vec!["THX-OLD"]);

        write_node(
            root,
            "implementations",
            "id: IMP-Y\ntype: implementation\ntitle: I\nbody: b\nstatus: active\nversion: 1.0.0\ncreated_at: '2026-01-01'\ncreated_by: test\nedges:\n  validates:\n  - target: THX-OLD\n    version: 1.0.0\n    created_at: '2026-11-20T00:00:00Z'\n",
        );
        let index = build_node_index(root).unwrap();
        assert!(
            compute_staleness(&index, 180, now)
                .challenged_since_review
                .is_empty()
        );
    }

    #[test]
    fn test_staleness_warns_and_review_clears_it_without_other_changes() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();
        write_node(root, "theses", THX_OLD);
        let fresh_src = SRC_OLD.replace(
            "'2026-01-01'",
            &format!("'{}'", chrono::Utc::now().format("%Y-%m-%d")),
        );
        write_node(root, "sources", &fresh_src);

        let report = compute_health(root, false);
        assert_eq!(report.staleness.unreviewed, vec!["THX-OLD"]);
        assert_eq!(report.verdict, Verdict::Warn);
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["staleness"]["unreviewed"][0], "THX-OLD");

        let path = crate::storage::find_node_path(root, "THX-OLD").unwrap();
        let before: serde_yaml::Value =
            serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        crate::storage::review_node(root, "THX-OLD").unwrap();
        let mut after: serde_yaml::Value =
            serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(after.get("reviewed_at").is_some());
        after.as_mapping_mut().unwrap().remove("reviewed_at");
        assert_eq!(before, after, "review must only add reviewed_at");

        let report = compute_health(root, false);
        assert_eq!(report.staleness.total, 0);
        assert!(crate::storage::review_node(root, "REQ-NOPE").is_err());
    }

    #[test]
    fn test_health_lint_section_only_in_strict_mode() {
        let dir = TempDir::new().unwrap();
        init_lattice(dir.path(), false).unwrap();
        let json = serde_json::to_value(compute_health(dir.path(), false)).unwrap();
        assert!(json.get("lint").is_none());
    }

    #[test]
    fn test_freshness_without_git_history() {
        let dir = TempDir::new().unwrap();
        init_lattice(dir.path(), false).unwrap();
        let report = compute_freshness(dir.path(), 72);
        assert!(!report.stale);
        assert_eq!(report.error.as_deref(), Some("No git history found"));
    }
}
