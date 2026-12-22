//! Task context bundles: the focused slice of the lattice an agent needs for
//! one requirement.
//!
//! A bundle holds the requirement, the theses it derives from and their
//! supporting sources, the requirements it depends on, the files bound by
//! implementations that satisfy it, and warnings on that chain. Every
//! relationship is a direct edge (`paths`); the bundle never states a
//! relationship between nodes that are only connected transitively. An
//! optional token budget trims items in a fixed priority order and lists what
//! was left out by ID.
//!
//! Linked requirements: REQ-CLI-032

use crate::graph::build_node_index;
use crate::storage::StorageError;
use crate::types::{EdgeEvidence, LatticeNode, NodeIndex, NodeMeta, NodeType, Status};
use serde::Serialize;
use std::path::Path;

/// One node in a bundle.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct BundleNode {
    pub id: String,
    pub node_type: String,
    pub title: String,
    pub status: String,
    pub version: String,
    pub body: String,
}

/// One direct edge between two nodes in (or referenced by) the bundle.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct BundlePath {
    pub from: String,
    pub edge_type: String,
    pub to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<EdgeEvidence>,
}

/// A file bound by an implementation that satisfies the requirement.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct BundleFile {
    pub path: String,
    pub implementation: String,
}

/// A focused context bundle for one requirement.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ContextBundle {
    pub requirement: BundleNode,
    pub warnings: Vec<String>,
    pub paths: Vec<BundlePath>,
    pub theses: Vec<BundleNode>,
    pub dependencies: Vec<BundleNode>,
    pub sources: Vec<BundleNode>,
    pub files: Vec<BundleFile>,
    /// IDs (and file paths) left out to fit the budget; fetch with `lattice get`.
    pub omitted: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<usize>,
    /// Approximate size of the included content, at ~4 characters per token.
    pub estimated_tokens: usize,
}

/// Errors building a bundle.
#[derive(Debug, thiserror::Error)]
pub enum ContextError {
    #[error("Node not found: {0}")]
    NotFound(String),
    #[error("{0} is a {1}, not a requirement")]
    NotARequirement(String, String),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

fn tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

fn type_name(node: &LatticeNode) -> String {
    format!("{:?}", node.node_type).to_lowercase()
}

fn status_name(node: &LatticeNode) -> String {
    format!("{:?}", node.status).to_lowercase()
}

fn bundle_node(node: &LatticeNode) -> BundleNode {
    BundleNode {
        id: node.id.clone(),
        node_type: type_name(node),
        title: node.title.clone(),
        status: status_name(node),
        version: node.version.clone(),
        body: node.body.clone(),
    }
}

fn node_tokens(n: &BundleNode) -> usize {
    tokens(&n.id) + tokens(&n.title) + tokens(&n.body) + 8
}

fn path_tokens(p: &BundlePath) -> usize {
    tokens(&p.from)
        + tokens(&p.to)
        + tokens(&p.edge_type)
        + p.rationale.as_deref().map_or(0, tokens)
        + p.evidence.as_ref().map_or(0, |e| {
            tokens(&e.excerpt) + e.locator.as_deref().map_or(0, tokens)
        })
        + 2
}

/// Build the context bundle for `req_id`, trimmed to `budget` tokens if given.
pub fn build_context(
    root: &Path,
    req_id: &str,
    budget: Option<usize>,
) -> Result<ContextBundle, ContextError> {
    let index = build_node_index(root)?;
    build_context_from_index(&index, req_id, budget)
}

/// Build a bundle from an already-loaded index.
pub fn build_context_from_index(
    index: &NodeIndex,
    req_id: &str,
    budget: Option<usize>,
) -> Result<ContextBundle, ContextError> {
    let req = index
        .get(req_id)
        .ok_or_else(|| ContextError::NotFound(req_id.to_string()))?;
    if req.node_type != NodeType::Requirement {
        return Err(ContextError::NotARequirement(
            req_id.to_string(),
            type_name(req),
        ));
    }

    let mut warnings = Vec::new();
    let mut paths = Vec::new();

    // Record a direct edge and warn if its binding has drifted.
    let mut add_path = |from: &LatticeNode,
                        edge_type: &str,
                        edge: &crate::types::EdgeReference,
                        warnings: &mut Vec<String>|
     -> Option<LatticeNode> {
        let target = index.get(&edge.target);
        paths.push(BundlePath {
            from: from.id.clone(),
            edge_type: edge_type.to_string(),
            to: edge.target.clone(),
            rationale: edge.rationale.clone(),
            evidence: edge.evidence.clone(),
        });
        match target {
            Some(t) => {
                let bound = edge.version_or_default();
                if bound != t.version {
                    warnings.push(format!(
                        "drift: {} --{}--> {} is bound to v{} but {} is now v{}",
                        from.id, edge_type, t.id, bound, t.id, t.version
                    ));
                }
                Some(t.clone())
            }
            None => {
                warnings.push(format!(
                    "missing: {} --{}--> {} points to a node that does not exist",
                    from.id, edge_type, edge.target
                ));
                None
            }
        }
    };

    let edges_of = |node: &LatticeNode, kind: &str| -> Vec<crate::types::EdgeReference> {
        node.edges
            .as_ref()
            .map(|e| {
                e.typed_edges()
                    .into_iter()
                    .filter(|(t, _)| *t == kind)
                    .flat_map(|(_, refs)| refs.clone())
                    .collect()
            })
            .unwrap_or_default()
    };

    // Theses this requirement derives from, and their sources.
    let mut theses = Vec::new();
    let mut sources: Vec<LatticeNode> = Vec::new();
    for edge in edges_of(req, "derives_from") {
        if let Some(thesis) = add_path(req, "derives_from", &edge, &mut warnings) {
            for s_edge in edges_of(&thesis, "supported_by") {
                if let Some(src) = add_path(&thesis, "supported_by", &s_edge, &mut warnings)
                    && !sources.iter().any(|s| s.id == src.id)
                {
                    sources.push(src);
                }
            }
            theses.push(thesis);
        }
    }

    // Requirements this one depends on (one hop: their own chains are separate bundles).
    let mut dependencies = Vec::new();
    for edge in edges_of(req, "depends_on") {
        if let Some(dep) = add_path(req, "depends_on", &edge, &mut warnings) {
            dependencies.push(dep);
        }
    }

    // Implementations that satisfy this requirement, and their bound files.
    let mut files = Vec::new();
    let mut impls: Vec<&LatticeNode> = index
        .values()
        .filter(|n| n.node_type == NodeType::Implementation)
        .filter(|n| edges_of(n, "satisfies").iter().any(|e| e.target == req.id))
        .collect();
    impls.sort_by(|a, b| a.id.cmp(&b.id));
    for imp in impls {
        for edge in edges_of(imp, "satisfies")
            .into_iter()
            .filter(|e| e.target == req.id)
        {
            add_path(imp, "satisfies", &edge, &mut warnings);
        }
        if let Some(NodeMeta::Implementation(meta)) = &imp.meta {
            for f in meta.files.iter().flatten() {
                files.push(BundleFile {
                    path: f.path.clone(),
                    implementation: imp.id.clone(),
                });
            }
        }
    }

    // Status warnings on the chain.
    for node in std::iter::once(req)
        .chain(theses.iter())
        .chain(dependencies.iter())
        .chain(sources.iter())
    {
        match node.status {
            Status::Contested => {
                warnings.push(format!("contested: {} is under active challenge", node.id))
            }
            Status::Deprecated | Status::Superseded => warnings.push(format!(
                "{}: {} should not be relied on",
                status_name(node),
                node.id
            )),
            _ => {}
        }
    }
    for dep in &dependencies {
        let resolved = dep
            .resolution
            .as_ref()
            .is_some_and(|r| r.status == crate::types::Resolution::Verified);
        if !resolved {
            warnings.push(format!("unresolved dependency: {} is not verified", dep.id));
        }
    }

    let sort = |v: &mut Vec<LatticeNode>| v.sort_by(|a, b| a.id.cmp(&b.id));
    sort(&mut theses);
    sort(&mut dependencies);
    sort(&mut sources);

    // Assemble in priority order, trimming to the budget.
    let requirement = bundle_node(req);
    let mut used = node_tokens(&requirement)
        + warnings.iter().map(|w| tokens(w)).sum::<usize>()
        + paths.iter().map(path_tokens).sum::<usize>();
    let mut omitted = Vec::new();
    let mut over = budget.is_some_and(|b| used > b);

    let mut take_nodes = |nodes: Vec<LatticeNode>, used: &mut usize, over: &mut bool| {
        let mut kept = Vec::new();
        for n in nodes {
            let b = bundle_node(&n);
            let cost = node_tokens(&b);
            if *over || budget.is_some_and(|limit| *used + cost > limit) {
                *over = true;
                omitted.push(n.id.clone());
            } else {
                *used += cost;
                kept.push(b);
            }
        }
        kept
    };
    let theses = take_nodes(theses, &mut used, &mut over);
    let dependencies = take_nodes(dependencies, &mut used, &mut over);
    let sources = take_nodes(sources, &mut used, &mut over);

    let mut kept_files = Vec::new();
    for f in files {
        let cost = tokens(&f.path) + tokens(&f.implementation) + 2;
        if over || budget.is_some_and(|limit| used + cost > limit) {
            over = true;
            omitted.push(format!("file:{}", f.path));
        } else {
            used += cost;
            kept_files.push(f);
        }
    }

    Ok(ContextBundle {
        requirement,
        warnings,
        paths,
        theses,
        dependencies,
        sources,
        files: kept_files,
        omitted,
        budget,
        estimated_tokens: used,
    })
}

/// Render a bundle as text for an agent prompt.
pub fn render_text(bundle: &ContextBundle) -> String {
    let mut out = String::new();
    let r = &bundle.requirement;
    out.push_str(&format!("# Context: {} — {}\n\n", r.id, r.title));
    if !bundle.warnings.is_empty() {
        out.push_str("## Warnings\n");
        for w in &bundle.warnings {
            out.push_str(&format!("- {}\n", w));
        }
        out.push('\n');
    }
    let node = |out: &mut String, n: &BundleNode| {
        out.push_str(&format!(
            "### {} — {} ({}, v{})\n{}\n\n",
            n.id, n.title, n.status, n.version, n.body
        ));
    };
    out.push_str("## Requirement\n");
    node(&mut out, r);
    if !bundle.paths.is_empty() {
        out.push_str("## Paths (direct edges only)\n");
        for p in &bundle.paths {
            out.push_str(&format!("- {} --{}--> {}", p.from, p.edge_type, p.to));
            if let Some(ev) = &p.evidence {
                let how = if ev.inferred {
                    "inferred from"
                } else {
                    "states"
                };
                out.push_str(&format!(": {} \"{}\"", how, ev.excerpt));
                if let Some(loc) = &ev.locator {
                    out.push_str(&format!(" ({})", loc));
                }
            } else if let Some(why) = &p.rationale {
                out.push_str(&format!(": {}", why));
            }
            out.push('\n');
        }
        out.push('\n');
    }
    for (title, nodes) in [
        ("Theses", &bundle.theses),
        ("Dependencies", &bundle.dependencies),
        ("Sources", &bundle.sources),
    ] {
        if !nodes.is_empty() {
            out.push_str(&format!("## {}\n", title));
            for n in nodes {
                node(&mut out, n);
            }
        }
    }
    if !bundle.files.is_empty() {
        out.push_str("## Files\n");
        for f in &bundle.files {
            out.push_str(&format!("- {} ({})\n", f.path, f.implementation));
        }
        out.push('\n');
    }
    if !bundle.omitted.is_empty() {
        out.push_str(&format!(
            "## Omitted to fit budget{}\n{}\nFetch with: lattice get <id>\n",
            bundle
                .budget
                .map(|b| format!(" ({} tokens)", b))
                .unwrap_or_default(),
            bundle.omitted.join(", ")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, dir: &str, name: &str, yaml: &str) {
        let d = root.join(".lattice").join(dir);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(name), yaml).unwrap();
    }

    fn node(id: &str, kind: &str, extra: &str) -> String {
        format!(
            "id: {id}\ntype: {kind}\ntitle: {id} title\nbody: {id} body\nstatus: active\nversion: '1.0.0'\ncreated_at: '2026-01-01'\ncreated_by: test\n{extra}"
        )
    }

    /// REQ-A derives from THX-A (supported by SRC-A) and depends on REQ-B;
    /// IMP-A satisfies REQ-A. THX-X / SRC-X / REQ-C are unrelated, and SRC-T is
    /// only reachable through REQ-B's own chain (transitive, must be excluded).
    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        write(r, "sources", "a.yaml", &node("SRC-A", "source", ""));
        write(r, "sources", "x.yaml", &node("SRC-X", "source", ""));
        write(r, "sources", "t.yaml", &node("SRC-T", "source", ""));
        write(
            r,
            "theses",
            "a.yaml",
            &node(
                "THX-A",
                "thesis",
                "meta:\n  category: technical\nedges:\n  supported_by:\n  - target: SRC-A\n    version: '1.0.0'\n    evidence:\n      excerpt: the quote\n      locator: p. 2\n",
            ),
        );
        write(
            r,
            "theses",
            "x.yaml",
            &node(
                "THX-X",
                "thesis",
                "meta:\n  category: technical\nedges:\n  supported_by:\n  - target: SRC-X\n    version: '1.0.0'\n",
            ),
        );
        write(
            r,
            "theses",
            "t.yaml",
            &node(
                "THX-T",
                "thesis",
                "meta:\n  category: technical\nedges:\n  supported_by:\n  - target: SRC-T\n    version: '1.0.0'\n",
            ),
        );
        write(
            r,
            "requirements",
            "b.yaml",
            &node(
                "REQ-B",
                "requirement",
                "priority: P1\nedges:\n  derives_from:\n  - target: THX-T\n    version: '1.0.0'\n",
            ),
        );
        write(
            r,
            "requirements",
            "a.yaml",
            &node(
                "REQ-A",
                "requirement",
                "priority: P1\nedges:\n  derives_from:\n  - target: THX-A\n    version: '1.0.0'\n  depends_on:\n  - target: REQ-B\n    version: '1.0.0'\n",
            ),
        );
        write(
            r,
            "requirements",
            "c.yaml",
            &node("REQ-C", "requirement", "priority: P2\n"),
        );
        write(
            r,
            "implementations",
            "a.yaml",
            &node(
                "IMP-A",
                "implementation",
                "meta:\n  files:\n  - path: src/a.rs\nedges:\n  satisfies:\n  - target: REQ-A\n    version: '1.0.0'\n",
            ),
        );
        dir
    }

    fn ids(nodes: &[BundleNode]) -> Vec<&str> {
        nodes.iter().map(|n| n.id.as_str()).collect()
    }

    #[test]
    fn bundle_contains_exactly_the_upstream_chain_and_bound_files() {
        let dir = fixture();
        let b = build_context(dir.path(), "REQ-A", None).unwrap();
        assert_eq!(b.requirement.id, "REQ-A");
        assert_eq!(ids(&b.theses), vec!["THX-A"]);
        assert_eq!(ids(&b.sources), vec!["SRC-A"]);
        assert_eq!(ids(&b.dependencies), vec!["REQ-B"]);
        assert_eq!(b.files.len(), 1);
        assert_eq!(b.files[0].path, "src/a.rs");
        assert!(b.omitted.is_empty());
        // REQ-B is not verified, so it is flagged.
        assert!(b.warnings.iter().any(|w| w.contains("REQ-B")));
    }

    #[test]
    fn paths_are_direct_edges_only() {
        let dir = fixture();
        let b = build_context(dir.path(), "REQ-A", None).unwrap();
        let triples: Vec<(&str, &str, &str)> = b
            .paths
            .iter()
            .map(|p| (p.from.as_str(), p.edge_type.as_str(), p.to.as_str()))
            .collect();
        assert!(triples.contains(&("REQ-A", "derives_from", "THX-A")));
        assert!(triples.contains(&("THX-A", "supported_by", "SRC-A")));
        assert!(triples.contains(&("IMP-A", "satisfies", "REQ-A")));
        // No shortcut edge between nodes that are only transitively connected.
        assert!(
            !triples
                .iter()
                .any(|(f, _, t)| *f == "REQ-A" && *t == "SRC-A")
        );
        // The dependency's own upstream is not pulled in.
        assert!(
            !triples
                .iter()
                .any(|(_, _, t)| *t == "THX-T" || *t == "SRC-T")
        );
        let ev = b.paths.iter().find(|p| p.to == "SRC-A").unwrap();
        assert_eq!(ev.evidence.as_ref().unwrap().excerpt, "the quote");
        assert!(render_text(&b).contains("states \"the quote\" (p. 2)"));
    }

    #[test]
    fn small_budget_drops_lower_priority_items_first_and_lists_them() {
        let dir = fixture();
        let full = build_context(dir.path(), "REQ-A", None).unwrap();
        let base = node_tokens(&full.requirement)
            + full.warnings.iter().map(|w| tokens(w)).sum::<usize>()
            + full.paths.iter().map(path_tokens).sum::<usize>();
        // Room for the requirement and the thesis only.
        let budget = base + node_tokens(&full.theses[0]);
        let b = build_context(dir.path(), "REQ-A", Some(budget)).unwrap();
        assert_eq!(ids(&b.theses), vec!["THX-A"]);
        assert!(b.dependencies.is_empty() && b.sources.is_empty() && b.files.is_empty());
        assert_eq!(b.omitted, vec!["REQ-B", "SRC-A", "file:src/a.rs"]);
        assert!(b.estimated_tokens <= budget);
        assert!(render_text(&b).contains("REQ-B, SRC-A, file:src/a.rs"));
    }

    #[test]
    fn drift_and_contested_warnings_on_the_chain() {
        let dir = fixture();
        let r = dir.path();
        write(
            r,
            "theses",
            "a.yaml",
            &node(
                "THX-A",
                "thesis",
                "meta:\n  category: technical\nedges:\n  supported_by:\n  - target: SRC-A\n    version: '1.0.0'\n",
            )
            .replace("status: active", "status: contested")
            .replace("version: '1.0.0'\ncreated_at", "version: '1.1.0'\ncreated_at"),
        );
        let b = build_context(r, "REQ-A", None).unwrap();
        assert!(b.warnings.iter().any(|w| w.starts_with("contested: THX-A")));
        assert!(
            b.warnings
                .iter()
                .any(|w| w.starts_with("drift: REQ-A --derives_from--> THX-A"))
        );
    }

    #[test]
    fn rejects_unknown_and_non_requirement_ids() {
        let dir = fixture();
        assert!(matches!(
            build_context(dir.path(), "REQ-NOPE", None),
            Err(ContextError::NotFound(_))
        ));
        assert!(matches!(
            build_context(dir.path(), "THX-A", None),
            Err(ContextError::NotARequirement(_, _))
        ));
    }
}
