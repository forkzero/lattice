//! MCP Server implementation for Lattice.
//!
//! Exposes lattice tools via the Model Context Protocol for LLM integration.
//! Linked requirement: REQ-API-004

use crate::capture::{
    Nomination, NominationKind, load_inbox, nominate, prefilter, scan_bundle, scan_files,
};
use crate::graph::{build_node_index, find_drift, generate_plan};
use crate::health::{
    DEFAULT_FRESHNESS_THRESHOLD_HOURS, compute_assess, compute_freshness, compute_health,
};
use crate::lint::{LintOptions, lint_lattice_with};
use crate::search::SearchEngine;
use crate::storage::{
    AddEdgeOptions, AddImplementationOptions, AddMessageOptions, AddRequirementOptions,
    AddSourceOptions, AddThesisOptions, EditNodeOptions, GapType, RefineOptions, RemoveEdgeOptions,
    ReplaceEdgeOptions, ResolveOptions, VerifyOptions, add_edge, add_implementation, add_message,
    add_requirement, add_source, add_thesis, edit_node, find_lattice_root, get_git_user,
    load_config, load_nodes_by_type, refine_requirement, remove_edge, replace_edge,
    replace_unique_in_body, resolve_node, verify_implementation,
};
use crate::types::{EdgeConfidence, EdgeEvidence, Priority, Resolution, Status, ThesisCategory};
use rmcp::ServiceExt;
use rmcp::handler::server::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResult, Content, Implementation, InitializeResult,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, Tool,
};
use rmcp::service::{RequestContext, RoleServer};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

/// MCP Server for Lattice
#[derive(Clone)]
pub struct LatticeServer {
    root: PathBuf,
}

impl LatticeServer {
    /// Create a new LatticeServer with the given lattice root directory
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Create a server using the current working directory to find the lattice root
    pub fn from_cwd() -> Result<Self, String> {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        let root = find_lattice_root(&cwd).ok_or("Not in a lattice directory")?;
        Ok(Self::new(root))
    }

    fn resolve_requested_by(&self) -> Option<String> {
        load_config(&self.root).requested_by.or_else(get_git_user)
    }

    /// Get the lattice summary
    fn summary(&self) -> Result<Value, String> {
        let sources = load_nodes_by_type(&self.root, "sources").unwrap_or_default();
        let theses = load_nodes_by_type(&self.root, "theses").unwrap_or_default();
        let requirements = load_nodes_by_type(&self.root, "requirements").unwrap_or_default();
        let implementations = load_nodes_by_type(&self.root, "implementations").unwrap_or_default();

        let mut unresolved = 0;
        let mut verified = 0;
        let mut blocked = 0;
        let mut deferred = 0;
        let mut wontfix = 0;
        let mut p0 = 0;
        let mut p1 = 0;
        let mut p2 = 0;
        let mut orphaned_reqs: Vec<String> = Vec::new();

        for req in &requirements {
            match req.resolution.as_ref().map(|r| &r.status) {
                Some(Resolution::Verified) => verified += 1,
                Some(Resolution::Blocked) => blocked += 1,
                Some(Resolution::Deferred) => deferred += 1,
                Some(Resolution::Wontfix) => wontfix += 1,
                None => unresolved += 1,
            }

            match req.priority {
                Some(Priority::P0) => p0 += 1,
                Some(Priority::P1) => p1 += 1,
                Some(Priority::P2) => p2 += 1,
                None => {}
            }

            let has_derives_from = req
                .edges
                .as_ref()
                .and_then(|e| e.derives_from.as_ref())
                .map(|d| !d.is_empty())
                .unwrap_or(false);
            if !has_derives_from {
                orphaned_reqs.push(req.id.clone());
            }
        }

        let drift_reports = find_drift(&self.root).unwrap_or_default();
        let has_drift = !drift_reports.is_empty();

        let thesis_ids: HashSet<_> = theses.iter().map(|t| t.id.clone()).collect();
        let mut referenced_theses: HashSet<String> = HashSet::new();
        for req in &requirements {
            if let Some(edges) = &req.edges
                && let Some(derives_from) = &edges.derives_from
            {
                for edge in derives_from {
                    referenced_theses.insert(edge.target.clone());
                }
            }
        }
        let orphaned_theses: Vec<_> = thesis_ids.difference(&referenced_theses).cloned().collect();

        Ok(json!({
            "nodes": {
                "sources": sources.len(),
                "theses": theses.len(),
                "requirements": requirements.len(),
                "implementations": implementations.len()
            },
            "requirements": {
                "by_resolution": {
                    "unresolved": unresolved,
                    "verified": verified,
                    "blocked": blocked,
                    "deferred": deferred,
                    "wontfix": wontfix
                },
                "by_priority": {
                    "P0": p0,
                    "P1": p1,
                    "P2": p2
                },
                "orphaned": orphaned_reqs
            },
            "theses": {
                "orphaned": orphaned_theses
            },
            "drift": {
                "has_drift": has_drift,
                "count": drift_reports.len()
            }
        }))
    }

    /// List nodes by type
    fn list(&self, node_type: &str, status_filter: Option<&str>) -> Result<Value, String> {
        let type_name = match node_type {
            "sources" => "sources",
            "theses" => "theses",
            "requirements" => "requirements",
            "implementations" => "implementations",
            _ => return Err(format!("Unknown type: {}", node_type)),
        };

        let nodes = load_nodes_by_type(&self.root, type_name).map_err(|e| e.to_string())?;

        let result: Vec<Value> = nodes
            .iter()
            .filter(|n| {
                if let Some(filter) = status_filter {
                    match filter.to_lowercase().as_str() {
                        "verified" => matches!(
                            n.resolution.as_ref().map(|r| &r.status),
                            Some(Resolution::Verified)
                        ),
                        "blocked" => matches!(
                            n.resolution.as_ref().map(|r| &r.status),
                            Some(Resolution::Blocked)
                        ),
                        "deferred" => matches!(
                            n.resolution.as_ref().map(|r| &r.status),
                            Some(Resolution::Deferred)
                        ),
                        "wontfix" => matches!(
                            n.resolution.as_ref().map(|r| &r.status),
                            Some(Resolution::Wontfix)
                        ),
                        "unresolved" => n.resolution.is_none(),
                        _ => true,
                    }
                } else {
                    true
                }
            })
            .map(|n| {
                json!({
                    "id": n.id,
                    "title": n.title,
                    "version": n.version,
                    "status": format!("{:?}", n.status).to_lowercase(),
                    "resolution": n.resolution.as_ref().map(|r| format!("{:?}", r.status).to_lowercase())
                })
            })
            .collect();

        Ok(json!(result))
    }

    /// Get a specific node by ID
    fn get(&self, id: &str) -> Result<Value, String> {
        let index = build_node_index(&self.root).map_err(|e| e.to_string())?;

        if let Some(node) = index.get(id) {
            Ok(serde_json::to_value(node).map_err(|e| e.to_string())?)
        } else {
            Err(format!("Node not found: {}", id))
        }
    }

    /// Check for drift
    fn drift(&self) -> Result<Value, String> {
        let reports = find_drift(&self.root).map_err(|e| e.to_string())?;

        let result: Vec<Value> = reports
            .iter()
            .map(|r| {
                json!({
                    "node_id": r.node_id,
                    "node_type": r.node_type,
                    "stale_edges": r.drift_items.iter().map(|i| {
                        json!({
                            "target_id": i.target_id,
                            "bound_version": i.bound_version,
                            "current_version": i.current_version,
                            "severity": format!("{:?}", i.severity).to_lowercase(),
                            "confidence": i.confidence
                        })
                    }).collect::<Vec<_>>()
                })
            })
            .collect();

        Ok(json!({
            "has_drift": !reports.is_empty(),
            "reports": result
        }))
    }

    /// Resolve a requirement
    fn resolve_req(&self, id: &str, status: &str, reason: Option<&str>) -> Result<Value, String> {
        let resolution = match status.to_lowercase().as_str() {
            "verified" => Resolution::Verified,
            "blocked" => Resolution::Blocked,
            "deferred" => Resolution::Deferred,
            "wontfix" => Resolution::Wontfix,
            _ => {
                return Err(format!(
                    "Invalid status: {}. Must be verified, blocked, deferred, or wontfix",
                    status
                ));
            }
        };

        let resolved_by = mcp_author();

        let options = ResolveOptions {
            node_id: id.to_string(),
            resolution: resolution.clone(),
            reason: reason.map(|s| s.to_string()),
            resolved_by,
        };

        let path = resolve_node(&self.root, options).map_err(|e| e.to_string())?;

        Ok(json!({
            "success": true,
            "id": id,
            "status": format!("{:?}", resolution).to_lowercase(),
            "file": path.display().to_string()
        }))
    }

    /// Add a requirement
    fn add_req(&self, params: AddRequirementParams) -> Result<Value, String> {
        let priority = parse_priority(&params.priority)?;

        let created_by = mcp_author();

        let options = AddRequirementOptions {
            id: params.id.clone(),
            title: params.title,
            body: params.body,
            priority,
            category: params.category,
            tags: params.tags,
            derives_from: params.derives_from,
            depends_on: params.depends_on,
            status: Status::Active,
            created_by,
            requested_by: self.resolve_requested_by(),
        };

        let path = add_requirement(&self.root, options).map_err(|e| e.to_string())?;

        Ok(json!({
            "success": true,
            "id": params.id,
            "file": path.display().to_string()
        }))
    }

    /// Refine a requirement by creating a sub-requirement from a gap
    fn refine(&self, params: RefineParams) -> Result<Value, String> {
        let gap_type: GapType = params.gap_type.parse().map_err(|e: String| e)?;
        let created_by = mcp_author();

        let options = RefineOptions {
            parent_id: params.parent.clone(),
            gap_type,
            title: params.title,
            description: params.description,
            proposed: params.proposed,
            implementation_id: params.implementation,
            created_by,
            requested_by: self.resolve_requested_by(),
        };

        let result = refine_requirement(&self.root, options).map_err(|e| e.to_string())?;

        Ok(json!({
            "success": true,
            "sub_requirement_id": result.sub_requirement_id,
            "file": result.sub_requirement_path.display().to_string(),
            "parent_updated": result.parent_updated,
            "implementation_updated": result.implementation_updated
        }))
    }

    /// Search across nodes with multiple filter criteria
    fn search(&self, params: McpSearchParams) -> Result<Value, String> {
        let engine = SearchEngine::new(&self.root);

        // Handle hybrid search (semantic + keyword fused via RRF) if requested
        #[cfg(feature = "vector-search")]
        if params.semantic.unwrap_or(false) {
            let search_params = crate::search::SearchParams {
                node_type: params.node_type,
                query: params.query,
                priority: params.priority,
                resolution: params.resolution,
                tag: params.tag,
                tags: params.tags,
                category: params.category,
                id_prefix: params.id_prefix,
                related_to: params.related_to,
            };
            let provider = crate::search::FastEmbedProvider::new()?;
            let mut results = engine.hybrid_search(&search_params, &provider)?;
            // Apply min_score
            if let Some(threshold) = params.min_score {
                results
                    .results
                    .retain(|r| r.score.unwrap_or(0.0) >= threshold);
                results.count = results.results.len();
            }
            // Apply limit
            if let Some(max) = params.limit {
                results.results.truncate(max);
                results.count = results.results.len();
            }
            let json_results: Vec<Value> = results
                .results
                .iter()
                .map(|r| {
                    json!({
                        "id": r.id,
                        "title": r.title,
                        "score": r.score,
                        "body": r.body,
                        "version": r.version,
                        "priority": r.priority,
                        "resolution": r.resolution,
                        "category": r.category,
                        "tags": r.tags
                    })
                })
                .collect();
            return Ok(json!({
                "count": json_results.len(),
                "hybrid": true,
                "results": json_results
            }));
        }

        #[cfg(not(feature = "vector-search"))]
        if params.semantic.unwrap_or(false) {
            return Err("Semantic search requires the 'vector-search' feature. \
                 Rebuild with: cargo build --features vector-search"
                .to_string());
        }

        let search_params = crate::search::SearchParams {
            node_type: params.node_type,
            query: params.query,
            priority: params.priority,
            resolution: params.resolution,
            tag: params.tag,
            tags: params.tags,
            category: params.category,
            id_prefix: params.id_prefix,
            related_to: params.related_to,
        };

        let mut results = engine.search(&search_params)?;

        // Apply min_score if specified
        if let Some(threshold) = params.min_score {
            results
                .results
                .retain(|r| r.score.unwrap_or(0.0) >= threshold);
            results.count = results.results.len();
        }

        // Apply limit if specified
        if let Some(max) = params.limit {
            results.results.truncate(max);
            results.count = results.results.len();
        }

        let json_results: Vec<Value> = results
            .results
            .iter()
            .map(|r| {
                let mut obj = json!({
                    "id": r.id,
                    "title": r.title,
                    "body": r.body,
                    "version": r.version,
                    "priority": r.priority,
                    "resolution": r.resolution,
                    "category": r.category,
                    "tags": r.tags
                });
                if let Some(score) = r.score {
                    obj["score"] = json!(score);
                }
                obj
            })
            .collect();

        Ok(json!({
            "count": json_results.len(),
            "results": json_results
        }))
    }

    /// Add an implementation
    fn add_impl(&self, params: AddImplementationParams) -> Result<Value, String> {
        let created_by = mcp_author();

        let options = AddImplementationOptions {
            id: params.id.clone(),
            title: params.title,
            body: params.body,
            language: params.language,
            files: params.files,
            test_command: params.test_command,
            satisfies: params.satisfies,
            status: Status::Active,
            created_by,
            requested_by: self.resolve_requested_by(),
        };

        let path = add_implementation(&self.root, options).map_err(|e| e.to_string())?;

        Ok(json!({
            "success": true,
            "id": params.id,
            "file": path.display().to_string()
        }))
    }

    // --- REQ-API-012: tools for the rest of the lattice-first workflow ---

    fn add_src(&self, p: AddSourceParams) -> Result<Value, String> {
        let options = AddSourceOptions {
            id: p.id.clone(),
            title: p.title,
            body: p.body,
            url: p.url,
            citations: p.citations,
            reliability: parse_enum(
                "reliability",
                p.reliability.as_deref().unwrap_or("unverified"),
            )?,
            status: parse_status(p.status.as_deref())?,
            created_by: mcp_author(),
            requested_by: self.resolve_requested_by(),
        };
        let path = add_source(&self.root, options).map_err(|e| e.to_string())?;
        Ok(written(&p.id, &path))
    }

    fn add_thx(&self, p: AddThesisParams) -> Result<Value, String> {
        let category: ThesisCategory = parse_enum("category", &p.category)?;
        let options = AddThesisOptions {
            id: p.id.clone(),
            title: p.title,
            body: p.body,
            category,
            // Same default as `lattice add thesis --confidence`.
            confidence: Some(p.confidence.unwrap_or(0.8)),
            supported_by: p.supported_by,
            status: parse_status(p.status.as_deref())?,
            created_by: mcp_author(),
            requested_by: self.resolve_requested_by(),
        };
        let path = add_thesis(&self.root, options).map_err(|e| e.to_string())?;
        Ok(written(&p.id, &path))
    }

    fn add_msg(&self, p: AddMessageParams) -> Result<Value, String> {
        let options = AddMessageOptions {
            id: p.id.clone(),
            title: p.title,
            body: p.body,
            persona: p.persona,
            channel: p.channel,
            grounded_in: p.grounded_in,
            tags: p.tags,
            status: parse_status(p.status.as_deref())?,
            created_by: mcp_author(),
            requested_by: self.resolve_requested_by(),
        };
        let path = add_message(&self.root, options).map_err(|e| e.to_string())?;
        Ok(written(&p.id, &path))
    }

    fn add_edge_tool(&self, p: EdgeParams) -> Result<Value, String> {
        // Agent-created edges default to inferred (REQ-CORE-016).
        let confidence = match p.confidence.as_deref() {
            Some(c) => c.parse::<EdgeConfidence>()?,
            None => EdgeConfidence::Inferred,
        };
        let evidence = p.evidence_excerpt.map(|excerpt| EdgeEvidence {
            excerpt,
            locator: p.evidence_locator,
            inferred: p.inferred,
        });
        let options = AddEdgeOptions {
            from_id: p.from.clone(),
            edge_type: p.edge_type.clone(),
            to_id: p.to.clone(),
            rationale: p.rationale,
            confidence: Some(confidence),
            evidence,
        };
        let path = add_edge(&self.root, options).map_err(|e| e.to_string())?;
        Ok(edge_written(&p.from, &p.edge_type, &p.to, &path))
    }

    fn remove_edge_tool(&self, p: EdgeParams) -> Result<Value, String> {
        let options = RemoveEdgeOptions {
            from_id: p.from.clone(),
            edge_type: p.edge_type.clone(),
            to_id: p.to.clone(),
        };
        let path = remove_edge(&self.root, options).map_err(|e| e.to_string())?;
        Ok(edge_written(&p.from, &p.edge_type, &p.to, &path))
    }

    fn replace_edge_tool(&self, p: ReplaceEdgeParams) -> Result<Value, String> {
        let options = ReplaceEdgeOptions {
            from_id: p.from.clone(),
            edge_type: p.edge_type.clone(),
            old_to_id: p.old_to,
            new_to_id: p.new_to.clone(),
            rationale: p.rationale,
        };
        let path = replace_edge(&self.root, options).map_err(|e| e.to_string())?;
        Ok(edge_written(&p.from, &p.edge_type, &p.new_to, &path))
    }

    fn edit(&self, p: EditParams) -> Result<Value, String> {
        let body = match (p.body, p.replace) {
            (Some(_), Some(_)) => return Err("Pass either body or replace, not both".to_string()),
            (None, Some(r)) => Some(
                replace_unique_in_body(&self.root, &p.id, &r.old, &r.new)
                    .map_err(|e| e.to_string())?,
            ),
            (body, None) => body,
        };
        let options = EditNodeOptions {
            node_id: p.id.clone(),
            title: p.title,
            body,
            status: p
                .status
                .as_deref()
                .map(|s| parse_status(Some(s)))
                .transpose()?,
            priority: p.priority.as_deref().map(parse_priority).transpose()?,
            confidence: p.confidence,
            tags: p.tags,
            category: p.category,
            files: p.files,
            test_command: p.test_command,
            url: p.url,
            reliability: p
                .reliability
                .as_deref()
                .map(|r| parse_enum("reliability", r))
                .transpose()?,
            citations: p.citations,
        };
        let path = edit_node(&self.root, options).map_err(|e| e.to_string())?;
        Ok(written(&p.id, &path))
    }

    fn verify(&self, p: VerifyParams) -> Result<Value, String> {
        let options = VerifyOptions {
            implementation_id: p.implementation.clone(),
            requirement_id: p.requirement.clone(),
            tests_pass: p.tests_pass,
            coverage: p.coverage,
            files: p.files,
            verified_by: mcp_author(),
        };
        let path = verify_implementation(&self.root, options).map_err(|e| e.to_string())?;
        Ok(json!({
            "success": true,
            "implementation": p.implementation,
            "requirement": p.requirement,
            "file": path.display().to_string()
        }))
    }

    fn context(&self, p: ContextParams) -> Result<Value, String> {
        let bundle = crate::context::build_context(&self.root, &p.id, p.budget)
            .map_err(|e| e.to_string())?;
        serde_json::to_value(bundle).map_err(|e| e.to_string())
    }

    fn plan(&self, p: PlanParams) -> Result<Value, String> {
        let index = build_node_index(&self.root).map_err(|e| e.to_string())?;
        let plan = generate_plan(&p.requirements, &index);
        let items: Vec<Value> = plan
            .items
            .iter()
            .map(|i| {
                json!({
                    "order": i.order,
                    "id": i.id,
                    "title": i.title,
                    "resolution": i.resolution,
                    "depends_on": i.depends_on,
                    "blocked_by": i.blocked_by
                })
            })
            .collect();
        Ok(json!({
            "items": items,
            "ready": plan.ready,
            "blocked": plan.blocked,
            "verified": plan.verified
        }))
    }

    fn lint(&self, p: LintParams) -> Result<Value, String> {
        let mut options = LintOptions::from_config(&self.root);
        options.quality |= p.quality;
        options.strict = p.strict;
        Ok(lint_lattice_with(&self.root, options).to_json(&[]))
    }

    fn health(&self, p: HealthParams) -> Result<Value, String> {
        serde_json::to_value(compute_health(&self.root, p.strict)).map_err(|e| e.to_string())
    }

    fn assess(&self) -> Result<Value, String> {
        serde_json::to_value(compute_assess(&self.root)).map_err(|e| e.to_string())
    }

    fn freshness(&self, p: FreshnessParams) -> Result<Value, String> {
        let threshold = p.threshold.unwrap_or(DEFAULT_FRESHNESS_THRESHOLD_HOURS);
        serde_json::to_value(compute_freshness(&self.root, threshold)).map_err(|e| e.to_string())
    }

    fn capture_scan(&self, p: CaptureScanParams) -> Result<Value, String> {
        let changed = scan_files(&self.root, p.staged, p.since.as_deref());
        let index = build_node_index(&self.root).map_err(|e| e.to_string())?;
        let nodes: Vec<_> = index.values().collect();
        Ok(scan_bundle(&index, &prefilter(&nodes, &changed)))
    }

    fn capture_add(&self, p: CaptureAddParams) -> Result<Value, String> {
        let index = build_node_index(&self.root).map_err(|e| e.to_string())?;
        let nom = Nomination {
            id: String::new(),
            kind: NominationKind::parse(&p.kind)?,
            title: p.title,
            body: p.body,
            target: p.target,
            priority: p.priority,
            category: p.category,
            rationale: p.rationale,
            source: p.source.or_else(|| Some("mcp".to_string())),
            possible_duplicates: None,
            created_at: chrono::Utc::now().to_rfc3339(),
            created_by: mcp_author(),
        };
        let stored = nominate(&self.root, &index, nom)?;
        serde_json::to_value(stored).map_err(|e| e.to_string())
    }

    fn capture_list(&self) -> Result<Value, String> {
        let inbox = load_inbox(&self.root)?;
        serde_json::to_value(inbox.nominations).map_err(|e| e.to_string())
    }
}

/// Attribution for nodes and edges written through MCP.
fn mcp_author() -> String {
    format!("agent:mcp-{}", chrono::Utc::now().format("%Y-%m-%d"))
}

/// Deserialize tool arguments into a typed parameter struct.
fn parse_args<T: DeserializeOwned>(arguments: &Map<String, Value>) -> Result<T, String> {
    serde_json::from_value(Value::Object(arguments.clone())).map_err(|e| e.to_string())
}

/// Parse a snake_case enum value (reliability, thesis category) from a string.
fn parse_enum<T: DeserializeOwned>(field: &str, value: &str) -> Result<T, String> {
    serde_json::from_value(json!(value.to_lowercase()))
        .map_err(|_| format!("Invalid {}: {}", field, value))
}

/// Parse a node status, defaulting to active.
fn parse_status(value: Option<&str>) -> Result<Status, String> {
    value.map_or(Ok(Status::Active), |s| s.parse::<Status>())
}

fn parse_priority(value: &str) -> Result<Priority, String> {
    value.parse::<Priority>()
}

fn written(id: &str, path: &std::path::Path) -> Value {
    json!({ "success": true, "id": id, "file": path.display().to_string() })
}

fn edge_written(from: &str, edge_type: &str, to: &str, path: &std::path::Path) -> Value {
    json!({
        "success": true,
        "from": from,
        "edge_type": edge_type,
        "to": to,
        "file": path.display().to_string()
    })
}

#[derive(Debug, Deserialize)]
struct AddRequirementParams {
    id: String,
    title: String,
    body: String,
    priority: String,
    category: String,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    derives_from: Option<Vec<String>>,
    #[serde(default)]
    depends_on: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct AddImplementationParams {
    id: String,
    title: String,
    body: String,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    files: Option<Vec<String>>,
    #[serde(default)]
    test_command: Option<String>,
    #[serde(default)]
    satisfies: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct RefineParams {
    parent: String,
    gap_type: String,
    title: String,
    description: String,
    #[serde(default)]
    proposed: Option<String>,
    #[serde(default)]
    implementation: Option<String>,
}

#[derive(Debug, Deserialize)]
struct McpSearchParams {
    #[serde(default)]
    node_type: Option<String>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    priority: Option<String>,
    #[serde(default)]
    resolution: Option<String>,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    id_prefix: Option<String>,
    #[serde(default)]
    related_to: Option<String>,
    #[serde(default)]
    semantic: Option<bool>,
    #[serde(default)]
    min_score: Option<f32>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct ListParams {
    #[serde(rename = "type")]
    node_type: String,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
struct IdParams {
    id: String,
}

#[derive(Debug, Deserialize)]
struct ResolveParams {
    id: String,
    status: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AddSourceParams {
    id: String,
    title: String,
    body: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    citations: Option<Vec<String>>,
    #[serde(default)]
    reliability: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AddThesisParams {
    id: String,
    title: String,
    body: String,
    category: String,
    #[serde(default)]
    confidence: Option<f64>,
    #[serde(default)]
    supported_by: Option<Vec<String>>,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AddMessageParams {
    id: String,
    title: String,
    body: String,
    persona: String,
    #[serde(default)]
    channel: Option<Vec<String>>,
    #[serde(default)]
    grounded_in: Option<Vec<String>>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
struct EdgeParams {
    from: String,
    edge_type: String,
    to: String,
    #[serde(default)]
    rationale: Option<String>,
    #[serde(default)]
    confidence: Option<String>,
    #[serde(default)]
    evidence_excerpt: Option<String>,
    #[serde(default)]
    evidence_locator: Option<String>,
    #[serde(default)]
    inferred: bool,
}

#[derive(Debug, Deserialize)]
struct ReplaceEdgeParams {
    from: String,
    edge_type: String,
    old_to: String,
    new_to: String,
    #[serde(default)]
    rationale: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BodyReplace {
    old: String,
    new: String,
}

#[derive(Debug, Deserialize, Default)]
struct LintParams {
    #[serde(default)]
    quality: bool,
    #[serde(default)]
    strict: bool,
}

#[derive(Debug, Deserialize)]
struct EditParams {
    id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    replace: Option<BodyReplace>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    priority: Option<String>,
    #[serde(default)]
    confidence: Option<f64>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    files: Option<Vec<String>>,
    #[serde(default)]
    test_command: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    reliability: Option<String>,
    #[serde(default)]
    citations: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct VerifyParams {
    implementation: String,
    requirement: String,
    #[serde(default)]
    tests_pass: bool,
    #[serde(default)]
    coverage: Option<f64>,
    #[serde(default)]
    files: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct PlanParams {
    requirements: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ContextParams {
    id: String,
    #[serde(default)]
    budget: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct HealthParams {
    #[serde(default)]
    strict: bool,
}

#[derive(Debug, Deserialize)]
struct FreshnessParams {
    #[serde(default)]
    threshold: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct CaptureScanParams {
    #[serde(default)]
    staged: bool,
    #[serde(default)]
    since: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CaptureAddParams {
    kind: String,
    title: String,
    body: String,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    priority: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    rationale: Option<String>,
    #[serde(default)]
    source: Option<String>,
}

fn make_schema(properties: Value, required: Vec<&str>) -> Arc<Map<String, Value>> {
    let mut schema = Map::new();
    schema.insert("type".to_string(), json!("object"));
    schema.insert("properties".to_string(), properties);
    if !required.is_empty() {
        schema.insert(
            "required".to_string(),
            json!(required.iter().map(|s| s.to_string()).collect::<Vec<_>>()),
        );
    }
    Arc::new(schema)
}

/// Tool definitions for MCP
fn get_tools() -> Vec<Tool> {
    vec![
        Tool::new(
            "lattice_summary",
            "Get a compact overview of the knowledge graph: node counts by type, \
             requirement resolution status distribution, priority breakdown, drift status, \
             and orphaned nodes. Use this first to understand the current state.",
            make_schema(json!({}), vec![]),
        ),
        Tool::new(
            "lattice_list",
            "List nodes by type (sources, theses, requirements, implementations). \
             Returns ID, title, version, and status for each.",
            make_schema(
                json!({
                    "type": {
                        "type": "string",
                        "description": "Node type: sources, theses, requirements, or implementations",
                        "enum": ["sources", "theses", "requirements", "implementations"]
                    },
                    "status": {
                        "type": "string",
                        "description": "Optional filter: verified, blocked, deferred, wontfix, unresolved",
                        "enum": ["verified", "blocked", "deferred", "wontfix", "unresolved"]
                    }
                }),
                vec!["type"],
            ),
        ),
        Tool::new(
            "lattice_get",
            "Retrieve full details of a specific node by ID. Returns title, body, \
             version, edges, resolution status, and all metadata.",
            make_schema(
                json!({
                    "id": {
                        "type": "string",
                        "description": "Node ID (e.g., REQ-API-004, THX-AGENT-NATIVE-TOOLS)"
                    }
                }),
                vec!["id"],
            ),
        ),
        Tool::new(
            "lattice_drift",
            "Check for version drift in the knowledge graph. Identifies edges where \
             the target node version has changed since the edge was created.",
            make_schema(json!({}), vec![]),
        ),
        Tool::new(
            "lattice_review",
            "Record that a source or thesis was re-read and still holds. Sets reviewed_at \
             only (no version bump) and clears its review-due warning in lattice_health.",
            make_schema(json!({ "id": str_prop("Source or thesis ID") }), vec!["id"]),
        ),
        Tool::new(
            "lattice_resolve",
            "Update the resolution status of a requirement. Statuses: verified \
             (implemented and tested), blocked (waiting on dependency), deferred \
             (future work), wontfix (rejected).",
            make_schema(
                json!({
                    "id": {
                        "type": "string",
                        "description": "Requirement ID (e.g., REQ-API-004)"
                    },
                    "status": {
                        "type": "string",
                        "description": "Resolution status",
                        "enum": ["verified", "blocked", "deferred", "wontfix"]
                    },
                    "reason": {
                        "type": "string",
                        "description": "Optional reason for the resolution"
                    }
                }),
                vec!["id", "status"],
            ),
        ),
        Tool::new(
            "lattice_add_requirement",
            "Create a new requirement node. Links to thesis via derives_from edge.",
            make_schema(
                json!({
                    "id": {
                        "type": "string",
                        "description": "Requirement ID (e.g., REQ-API-005)"
                    },
                    "title": {
                        "type": "string",
                        "description": "Short descriptive title"
                    },
                    "body": {
                        "type": "string",
                        "description": "Detailed description of the requirement"
                    },
                    "priority": {
                        "type": "string",
                        "description": "Priority level",
                        "enum": ["P0", "P1", "P2"]
                    },
                    "category": {
                        "type": "string",
                        "description": "Category (e.g., API, CLI, CORE)"
                    },
                    "tags": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Optional tags"
                    },
                    "derives_from": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Thesis IDs this requirement derives from"
                    },
                    "depends_on": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Other requirement IDs this depends on"
                    }
                }),
                vec!["id", "title", "body", "priority", "category"],
            ),
        ),
        Tool::new(
            "lattice_add_implementation",
            "Create an implementation node tracking code that satisfies requirements.",
            make_schema(
                json!({
                    "id": {
                        "type": "string",
                        "description": "Implementation ID (e.g., IMP-MCP-001)"
                    },
                    "title": {
                        "type": "string",
                        "description": "Short descriptive title"
                    },
                    "body": {
                        "type": "string",
                        "description": "Description of what this implementation does"
                    },
                    "language": {
                        "type": "string",
                        "description": "Programming language (e.g., rust, python)"
                    },
                    "files": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "File paths included in this implementation"
                    },
                    "test_command": {
                        "type": "string",
                        "description": "Command to run tests (e.g., cargo test)"
                    },
                    "satisfies": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Requirement IDs this implementation satisfies"
                    }
                }),
                vec!["id", "title", "body"],
            ),
        ),
        Tool::new(
            "lattice_refine",
            "Create a sub-requirement when you discover an ambiguity, gap, or contradiction \
             during implementation. This captures implicit decisions as explicit, reviewable \
             requirements. Gap types: clarification (low-stakes ambiguity, auto-resolves), \
             design_decision (multiple valid approaches, flagged for review), \
             missing_requirement (new capability needed), contradiction (requirements conflict, \
             escalates to human). Auto-generates sub-requirement ID ({PARENT}-A, -B, etc.), \
             wires depends_on from parent, and optionally adds reveals_gap_in from implementation.",
            make_schema(
                json!({
                    "parent": {
                        "type": "string",
                        "description": "Parent requirement ID (e.g., REQ-CORE-005)"
                    },
                    "gap_type": {
                        "type": "string",
                        "description": "Type of gap discovered",
                        "enum": ["clarification", "design_decision", "missing_requirement", "contradiction"]
                    },
                    "title": {
                        "type": "string",
                        "description": "Brief title for the sub-requirement"
                    },
                    "description": {
                        "type": "string",
                        "description": "What is underspecified and why it matters for implementation"
                    },
                    "proposed": {
                        "type": "string",
                        "description": "Your proposed resolution (always provide one, even for design decisions)"
                    },
                    "implementation": {
                        "type": "string",
                        "description": "Implementation ID that discovered this gap (adds reveals_gap_in edge)"
                    }
                }),
                vec!["parent", "gap_type", "title", "description"],
            ),
        ),
        Tool::new(
            "lattice_search",
            "Search for nodes with flexible filtering. Supports text search, priority/status filtering, \
             tag intersection, ID prefix matching, and graph proximity (find related nodes). \
             All filters are optional and combined with AND.",
            make_schema(
                json!({
                    "node_type": {
                        "type": "string",
                        "description": "Node type to search (default: requirements)",
                        "enum": ["sources", "theses", "requirements", "implementations"]
                    },
                    "query": {
                        "type": "string",
                        "description": "Text to search for in title and body (case-insensitive)"
                    },
                    "priority": {
                        "type": "string",
                        "description": "Filter by priority level",
                        "enum": ["P0", "P1", "P2"]
                    },
                    "resolution": {
                        "type": "string",
                        "description": "Filter by resolution status",
                        "enum": ["verified", "blocked", "deferred", "wontfix", "unresolved", "open"]
                    },
                    "tag": {
                        "type": "string",
                        "description": "Filter by single tag (exact match, case-insensitive)"
                    },
                    "tags": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Filter by multiple tags (intersection - all must match)"
                    },
                    "category": {
                        "type": "string",
                        "description": "Filter by category (e.g., API, CLI, CORE)"
                    },
                    "id_prefix": {
                        "type": "string",
                        "description": "Filter by ID prefix (e.g., 'REQ-API' matches REQ-API-001, REQ-API-002)"
                    },
                    "related_to": {
                        "type": "string",
                        "description": "Find nodes related to this ID via graph proximity (shared edges, dependencies)"
                    },
                    "semantic": {
                        "type": "boolean",
                        "description": "Use hybrid search (keyword + semantic fused via RRF) instead of keyword-only (requires index built with `lattice search --index`)"
                    },
                    "min_score": {
                        "type": "number",
                        "description": "Minimum score threshold — filter out results below this score"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of results to return (default: 20 for semantic/hybrid search)"
                    }
                }),
                vec![],
            ),
        ),
        Tool::new(
            "lattice_add_source",
            "Create a source node: primary research (paper, article, vendor docs) that backs theses.",
            make_schema(
                json!({
                    "id": str_prop("Source ID (e.g., SRC-JSON-RPC)"),
                    "title": str_prop("Short descriptive title"),
                    "body": str_prop("What the source says that matters here"),
                    "url": str_prop("Source URL"),
                    "citations": list_prop("Citations"),
                    "reliability": enum_prop("Reliability (default: unverified)", &["peer_reviewed", "industry", "blog", "unverified"]),
                    "status": enum_prop("Status (default: active)", &["draft", "active"])
                }),
                vec!["id", "title", "body"],
            ),
        ),
        Tool::new(
            "lattice_add_thesis",
            "Create a thesis node: a strategic claim backed by sources via supported_by edges.",
            make_schema(
                json!({
                    "id": str_prop("Thesis ID (e.g., THX-AGENT-PROTOCOL)"),
                    "title": str_prop("The claim, stated as a sentence"),
                    "body": str_prop("Argument for the claim"),
                    "category": enum_prop("Category", &["value_prop", "market", "technical", "risk", "competitive"]),
                    "confidence": {"type": "number", "description": "Confidence 0.0-1.0 (default 0.8)"},
                    "supported_by": list_prop("Source IDs that back this thesis"),
                    "status": enum_prop("Status (default: active)", &["draft", "active"])
                }),
                vec!["id", "title", "body", "category"],
            ),
        ),
        Tool::new(
            "lattice_add_message",
            "Create a message node: persona-specific messaging grounded in theses.",
            make_schema(
                json!({
                    "id": str_prop("Message ID (e.g., MSG-DEV-001)"),
                    "title": str_prop("Short descriptive title"),
                    "body": str_prop("The message text"),
                    "persona": str_prop("Target persona (e.g., developer, investor)"),
                    "channel": list_prop("Channels (e.g., landing-page, email)"),
                    "grounded_in": list_prop("Thesis IDs this message is grounded in"),
                    "tags": list_prop("Optional tags"),
                    "status": enum_prop("Status (default: active)", &["draft", "active"])
                }),
                vec!["id", "title", "body", "persona"],
            ),
        ),
        Tool::new(
            "lattice_add_edge",
            "Add a typed, version-bound edge between two existing nodes. If the same edge \
             exists, its version binding and rationale are updated. Evidence edges can carry a \
             verbatim excerpt and locator.",
            make_schema(
                json!({
                    "from": str_prop("Node ID the edge goes from"),
                    "edge_type": enum_prop("Edge type", crate::storage::EDGE_TYPES),
                    "to": str_prop("Node ID the edge goes to"),
                    "rationale": str_prop("Why this edge exists"),
                    "confidence": enum_prop("Provenance (default for agent-created edges: inferred)", &["asserted", "inferred", "ambiguous"]),
                    "evidence_excerpt": str_prop("Verbatim excerpt from the target backing this edge (supported_by, challenges, validates)"),
                    "evidence_locator": str_prop("Where the excerpt appears: section, page, URL fragment, or file:line"),
                    "inferred": {"type": "boolean", "description": "The claim is inferred from the excerpt rather than stated by it"}
                }),
                vec!["from", "edge_type", "to"],
            ),
        ),
        Tool::new(
            "lattice_remove_edge",
            "Remove an edge between two nodes.",
            make_schema(
                json!({
                    "from": str_prop("Node ID the edge goes from"),
                    "edge_type": enum_prop("Edge type", crate::storage::EDGE_TYPES),
                    "to": str_prop("Node ID the edge goes to")
                }),
                vec!["from", "edge_type", "to"],
            ),
        ),
        Tool::new(
            "lattice_replace_edge",
            "Point an existing edge at a new target, binding it to the new target's current version.",
            make_schema(
                json!({
                    "from": str_prop("Node ID the edge goes from"),
                    "edge_type": enum_prop("Edge type", crate::storage::EDGE_TYPES),
                    "old_to": str_prop("Current target node ID"),
                    "new_to": str_prop("New target node ID"),
                    "rationale": str_prop("Why the edge was retargeted")
                }),
                vec!["from", "edge_type", "old_to", "new_to"],
            ),
        ),
        Tool::new(
            "lattice_edit",
            "Edit fields on an existing node. The patch version is bumped automatically, which \
             flags edges bound to the old version as drift. Use replace for a targeted body \
             change: its old text must occur exactly once.",
            make_schema(
                json!({
                    "id": str_prop("Node ID to edit"),
                    "title": str_prop("New title"),
                    "body": str_prop("New full body (do not combine with replace)"),
                    "replace": {
                        "type": "object",
                        "description": "Replace one unique passage in the body",
                        "properties": {"old": {"type": "string"}, "new": {"type": "string"}},
                        "required": ["old", "new"]
                    },
                    "status": enum_prop("New status", &["draft", "active", "contested", "deprecated", "superseded"]),
                    "priority": enum_prop("New priority (requirements)", &["P0", "P1", "P2"]),
                    "confidence": {"type": "number", "description": "New confidence 0.0-1.0 (theses)"},
                    "tags": list_prop("Replacement tags"),
                    "category": str_prop("New category"),
                    "files": list_prop("Replacement file list (implementations)"),
                    "test_command": str_prop("New test command (implementations)"),
                    "url": str_prop("New URL (sources)"),
                    "reliability": enum_prop("New reliability (sources)", &["peer_reviewed", "industry", "blog", "unverified"]),
                    "citations": list_prop("Replacement citations (sources)")
                }),
                vec!["id"],
            ),
        ),
        Tool::new(
            "lattice_verify",
            "Record that an implementation satisfies a requirement, with test evidence. \
             Creates or updates a satisfies edge bound to the requirement's current version.",
            make_schema(
                json!({
                    "implementation": str_prop("Implementation ID (e.g., IMP-MCP-001)"),
                    "requirement": str_prop("Requirement ID (e.g., REQ-API-004)"),
                    "tests_pass": {"type": "boolean", "description": "Whether the tests pass"},
                    "coverage": {"type": "number", "description": "Test coverage 0.0-1.0"},
                    "files": list_prop("Files that hold the implementation")
                }),
                vec!["implementation", "requirement"],
            ),
        ),
        Tool::new(
            "lattice_plan",
            "Order requirements for implementation by their depends_on edges. Returns each \
             item with what blocks it, plus ready, blocked, and verified lists.",
            make_schema(
                json!({ "requirements": list_prop("Requirement IDs to plan") }),
                vec!["requirements"],
            ),
        ),
        Tool::new(
            "lattice_context",
            "Focused context bundle for one requirement: its theses and their sources, the \
             requirements it depends on, files bound by implementations that satisfy it, and \
             warnings on that chain. Relationships are direct edges with any evidence excerpt. \
             budget (approximate tokens) omits lower-priority items and lists their IDs. Read-only.",
            make_schema(
                json!({
                    "id": str_prop("Requirement ID"),
                    "budget": {"type": "integer", "description": "Approximate token budget"}
                }),
                vec!["id"],
            ),
        ),
        Tool::new(
            "lattice_lint",
            "Check the lattice for structural issues: malformed YAML, broken edge references, \
             orphan nodes, duplicate IDs, PII and credentials (errors). With quality, also flag \
             vague requirement prose and missing acceptance criteria. Read-only.",
            make_schema(
                json!({
                    "quality": {"type": "boolean", "description": "Also run requirement quality checks (prose, acceptance criteria)"},
                    "strict": {"type": "boolean", "description": "With quality, also check draft requirements"}
                }),
                vec![],
            ),
        ),
        Tool::new(
            "lattice_health",
            "Unified health verdict (PASS, WARN, FAIL) from freshness, change pressure \
             (contested theses, drift), and code impact (bound files changed since they were \
             last verified). Strict mode adds lint and fails on stale bindings. Read-only.",
            make_schema(
                json!({ "strict": {"type": "boolean", "description": "Strict mode, as used by the pre-commit gate"} }),
                vec![],
            ),
        ),
        Tool::new(
            "lattice_assess",
            "Change pressure on the graph: contested theses, theses with confidence changes, \
             requirements derived from contested theses, and drift. Read-only.",
            make_schema(json!({}), vec![]),
        ),
        Tool::new(
            "lattice_freshness",
            "Whether the lattice was updated alongside the code, from git history. Read-only.",
            make_schema(
                json!({ "threshold": {"type": "integer", "description": "Allowed gap in hours between code and lattice updates (default 72)"} }),
                vec![],
            ),
        ),
        Tool::new(
            "lattice_capture_scan",
            "Find which requirements a code change touches, using implementation file bindings. \
             Returns the affected requirements and instructions for nominating changes. Read-only.",
            make_schema(
                json!({
                    "staged": {"type": "boolean", "description": "Scan staged files only"},
                    "since": str_prop("Scan files changed since this git ref")
                }),
                vec![],
            ),
        ),
        Tool::new(
            "lattice_capture_add",
            "Stage a nomination (a proposed graph change) in the review inbox. Nothing is \
             written to .lattice/: a human accepts or rejects it with 'lattice capture accept'. \
             Possible duplicates of existing nodes are flagged.",
            make_schema(
                json!({
                    "kind": enum_prop("Proposed change", &["new-requirement", "reveals-gap-in", "challenges", "validates"]),
                    "title": str_prop("Short descriptive title"),
                    "body": str_prop("What changed and why the graph should reflect it"),
                    "target": str_prop("Existing node the edge points to (edge kinds), or the thesis a new requirement derives from"),
                    "priority": enum_prop("Priority for new-requirement", &["P0", "P1", "P2"]),
                    "category": str_prop("Category for new-requirement"),
                    "rationale": str_prop("Why this nomination is warranted"),
                    "source": str_prop("Provenance (default: mcp)")
                }),
                vec!["kind", "title", "body"],
            ),
        ),
        Tool::new(
            "lattice_capture_list",
            "List nominations waiting for human review in the capture inbox. Read-only.",
            make_schema(json!({}), vec![]),
        ),
    ]
}

fn str_prop(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn list_prop(description: &str) -> Value {
    json!({ "type": "array", "items": {"type": "string"}, "description": description })
}

fn enum_prop(description: &str, values: &[&str]) -> Value {
    json!({ "type": "string", "description": description, "enum": values })
}

#[allow(clippy::manual_async_fn)]
impl ServerHandler for LatticeServer {
    fn get_info(&self) -> InitializeResult {
        let capabilities = ServerCapabilities::builder().enable_tools().build();

        InitializeResult {
            protocol_version: rmcp::model::ProtocolVersion::LATEST,
            capabilities,
            server_info: Implementation {
                name: "lattice".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                title: Some("Lattice Knowledge Graph".to_string()),
                website_url: Some("https://github.com/forkzero/lattice".to_string()),
                icons: None,
            },
            instructions: Some(
                "Lattice is a knowledge coordination protocol. Use lattice_summary first \
                 to understand the current state, then lattice_list and lattice_get for \
                 details. Use lattice_drift to check for version inconsistencies."
                    .to_string(),
            ),
        }
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListToolsResult, rmcp::model::ErrorData>> + Send + '_
    {
        async move {
            Ok(ListToolsResult {
                tools: get_tools(),
                next_cursor: None,
                meta: None,
            })
        }
    }

    fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<CallToolResult, rmcp::model::ErrorData>> + Send + '_
    {
        async move {
            let name = request.name.as_ref();
            if !get_tools().iter().any(|t| t.name == name) {
                return Err(rmcp::model::ErrorData::invalid_params(
                    format!("Unknown tool: {}", name),
                    None,
                ));
            }
            let arguments = request.arguments.unwrap_or_default();
            let result = self.call_tool_direct(name, arguments);

            match result {
                Ok(value) => Ok(CallToolResult {
                    content: vec![Content::text(
                        serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()),
                    )],
                    is_error: None,
                    meta: None,
                    structured_content: None,
                }),
                Err(e) => Ok(CallToolResult {
                    content: vec![Content::text(e)],
                    is_error: Some(true),
                    meta: None,
                    structured_content: None,
                }),
            }
        }
    }
}

impl LatticeServer {
    /// Call a tool directly by name and JSON arguments, bypassing the MCP transport.
    /// Uses the same dispatch logic as the `call_tool` handler.
    pub fn call_tool_direct(
        &self,
        name: &str,
        arguments: serde_json::Map<String, serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        let args = &arguments;
        match name {
            "lattice_summary" => self.summary(),
            "lattice_list" => {
                let p: ListParams = parse_args(args)?;
                self.list(&p.node_type, p.status.as_deref())
            }
            "lattice_get" => self.get(&parse_args::<IdParams>(args)?.id),
            "lattice_drift" => self.drift(),
            "lattice_review" => {
                let id = parse_args::<IdParams>(args)?.id;
                let node =
                    crate::storage::review_node(&self.root, &id).map_err(|e| e.to_string())?;
                Ok(json!({"id": node.id, "reviewed_at": node.reviewed_at, "version": node.version}))
            }
            "lattice_resolve" => {
                let p: ResolveParams = parse_args(args)?;
                self.resolve_req(&p.id, &p.status, p.reason.as_deref())
            }
            "lattice_add_requirement" => self.add_req(parse_args(args)?),
            "lattice_add_implementation" => self.add_impl(parse_args(args)?),
            "lattice_refine" => self.refine(parse_args(args)?),
            "lattice_search" => self.search(parse_args(args)?),
            "lattice_add_source" => self.add_src(parse_args(args)?),
            "lattice_add_thesis" => self.add_thx(parse_args(args)?),
            "lattice_add_message" => self.add_msg(parse_args(args)?),
            "lattice_add_edge" => self.add_edge_tool(parse_args(args)?),
            "lattice_remove_edge" => self.remove_edge_tool(parse_args(args)?),
            "lattice_replace_edge" => self.replace_edge_tool(parse_args(args)?),
            "lattice_edit" => self.edit(parse_args(args)?),
            "lattice_verify" => self.verify(parse_args(args)?),
            "lattice_plan" => self.plan(parse_args(args)?),
            "lattice_context" => self.context(parse_args(args)?),
            "lattice_lint" => self.lint(parse_args(args)?),
            "lattice_health" => self.health(parse_args(args)?),
            "lattice_assess" => self.assess(),
            "lattice_freshness" => self.freshness(parse_args(args)?),
            "lattice_capture_scan" => self.capture_scan(parse_args(args)?),
            "lattice_capture_add" => self.capture_add(parse_args(args)?),
            "lattice_capture_list" => self.capture_list(),
            _ => Err(format!("Unknown tool: {}", name)),
        }
    }
}

/// Names of every MCP tool, for parity checks against the CLI command catalog.
pub fn tool_names() -> Vec<String> {
    get_tools()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect()
}

/// Run the MCP server over stdio
pub async fn run_server() -> Result<(), Box<dyn std::error::Error>> {
    let server = LatticeServer::from_cwd()?;

    server
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::init_lattice;
    use tempfile::TempDir;

    fn setup_test_lattice() -> (TempDir, LatticeServer) {
        let temp_dir = TempDir::new().unwrap();
        init_lattice(temp_dir.path(), false).unwrap();
        let server = LatticeServer::new(temp_dir.path().to_path_buf());
        (temp_dir, server)
    }

    #[test]
    fn test_get_tools_returns_all_tools() {
        let names = tool_names();
        assert_eq!(names.len(), 27);
        for expected in [
            "lattice_summary",
            "lattice_list",
            "lattice_get",
            "lattice_drift",
            "lattice_resolve",
            "lattice_review",
            "lattice_context",
            "lattice_add_requirement",
            "lattice_add_implementation",
            "lattice_refine",
            "lattice_search",
            "lattice_add_source",
            "lattice_add_thesis",
            "lattice_add_message",
            "lattice_add_edge",
            "lattice_remove_edge",
            "lattice_replace_edge",
            "lattice_edit",
            "lattice_verify",
            "lattice_plan",
            "lattice_context",
            "lattice_lint",
            "lattice_health",
            "lattice_assess",
            "lattice_freshness",
            "lattice_capture_scan",
            "lattice_capture_add",
            "lattice_capture_list",
        ] {
            assert!(
                names.iter().any(|n| n == expected),
                "missing tool {}",
                expected
            );
        }
    }

    #[test]
    fn test_every_tool_is_dispatched() {
        // A tool listed but not dispatched would answer "Unknown tool".
        let (_temp_dir, server) = setup_test_lattice();
        for name in tool_names() {
            let result = server.call_tool_direct(&name, Map::new());
            if let Err(e) = result {
                assert!(!e.starts_with("Unknown tool"), "{} is not dispatched", name);
            }
        }
    }

    fn args(v: Value) -> Map<String, Value> {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn test_edit_rejects_body_and_replace_together() {
        let (_temp_dir, server) = setup_test_lattice();
        server
            .call_tool_direct(
                "lattice_add_source",
                args(json!({"id": "SRC-T", "title": "T", "body": "alpha beta"})),
            )
            .unwrap();
        let err = server
            .call_tool_direct(
                "lattice_edit",
                args(json!({"id": "SRC-T", "body": "x", "replace": {"old": "alpha", "new": "gamma"}})),
            )
            .unwrap_err();
        assert!(err.contains("not both"));
    }

    #[test]
    fn test_edit_replace_requires_unique_match() {
        let (_temp_dir, server) = setup_test_lattice();
        server
            .call_tool_direct(
                "lattice_add_source",
                args(json!({"id": "SRC-T", "title": "T", "body": "alpha alpha"})),
            )
            .unwrap();
        let err = server
            .call_tool_direct(
                "lattice_edit",
                args(json!({"id": "SRC-T", "replace": {"old": "alpha", "new": "beta"}})),
            )
            .unwrap_err();
        assert!(err.contains("must be unique"));
    }

    #[test]
    fn test_add_thesis_rejects_unknown_category() {
        let (_temp_dir, server) = setup_test_lattice();
        let err = server
            .call_tool_direct(
                "lattice_add_thesis",
                args(json!({"id": "THX-T", "title": "T", "body": "b", "category": "vibes"})),
            )
            .unwrap_err();
        assert!(err.contains("Invalid category"));
    }

    #[test]
    fn test_capture_add_stages_without_touching_graph() {
        // Nominate-not-commit guardrail (REQ-CAPTURE-005) holds over MCP.
        let (temp_dir, server) = setup_test_lattice();
        let before = crate::storage::load_all_nodes(temp_dir.path())
            .unwrap()
            .len();
        let stored = server
            .call_tool_direct(
                "lattice_capture_add",
                args(json!({"kind": "new-requirement", "title": "T", "body": "b"})),
            )
            .unwrap();
        assert_eq!(stored["id"], "NOM-001");
        assert_eq!(stored["source"], "mcp");
        let after = crate::storage::load_all_nodes(temp_dir.path())
            .unwrap()
            .len();
        assert_eq!(before, after);
        let listed = server
            .call_tool_direct("lattice_capture_list", Map::new())
            .unwrap();
        assert_eq!(listed.as_array().unwrap().len(), 1);
    }

    #[test]
    fn test_summary_returns_valid_json() {
        let (_temp_dir, server) = setup_test_lattice();
        let result = server.summary();
        assert!(result.is_ok());

        let value = result.unwrap();
        assert!(value.get("nodes").is_some());
        assert!(value.get("requirements").is_some());
        assert!(value.get("drift").is_some());
    }

    #[test]
    fn test_list_requirements_empty_lattice() {
        let (_temp_dir, server) = setup_test_lattice();
        let result = server.list("requirements", None);
        assert!(result.is_ok());

        let value = result.unwrap();
        assert!(value.is_array());
        assert_eq!(value.as_array().unwrap().len(), 0);
    }

    #[test]
    fn test_list_invalid_type() {
        let (_temp_dir, server) = setup_test_lattice();
        let result = server.list("invalid_type", None);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Unknown type"));
    }

    #[test]
    fn test_get_nonexistent_node() {
        let (_temp_dir, server) = setup_test_lattice();
        let result = server.get("REQ-DOES-NOT-EXIST");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Node not found"));
    }

    #[test]
    fn test_drift_empty_lattice() {
        let (_temp_dir, server) = setup_test_lattice();
        let result = server.drift();
        assert!(result.is_ok());

        let value = result.unwrap();
        assert_eq!(value.get("has_drift").unwrap(), false);
        assert_eq!(value.get("reports").unwrap().as_array().unwrap().len(), 0);
    }

    #[test]
    fn test_resolve_invalid_status() {
        let (_temp_dir, server) = setup_test_lattice();
        let result = server.resolve_req("REQ-TEST", "invalid_status", None);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Invalid status"));
    }

    #[test]
    fn test_add_req_invalid_priority() {
        let (_temp_dir, server) = setup_test_lattice();
        let params = AddRequirementParams {
            id: "REQ-TEST-001".to_string(),
            title: "Test Requirement".to_string(),
            body: "Test body".to_string(),
            priority: "P5".to_string(), // Invalid
            category: "TEST".to_string(),
            tags: None,
            derives_from: None,
            depends_on: None,
        };
        let result = server.add_req(params);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Invalid priority"));
    }

    #[test]
    fn test_add_req_success() {
        let (_temp_dir, server) = setup_test_lattice();
        let params = AddRequirementParams {
            id: "REQ-TEST-001".to_string(),
            title: "Test Requirement".to_string(),
            body: "Test body".to_string(),
            priority: "P1".to_string(),
            category: "TEST".to_string(),
            tags: None,
            derives_from: None,
            depends_on: None,
        };
        let result = server.add_req(params);
        assert!(result.is_ok());

        let value = result.unwrap();
        assert_eq!(value.get("success").unwrap(), true);
        assert_eq!(value.get("id").unwrap(), "REQ-TEST-001");
    }

    #[test]
    fn test_add_impl_success() {
        let (_temp_dir, server) = setup_test_lattice();
        let params = AddImplementationParams {
            id: "IMP-TEST-001".to_string(),
            title: "Test Implementation".to_string(),
            body: "Test body".to_string(),
            language: Some("rust".to_string()),
            files: Some(vec!["src/test.rs".to_string()]),
            test_command: Some("cargo test".to_string()),
            satisfies: None,
        };
        let result = server.add_impl(params);
        assert!(result.is_ok());

        let value = result.unwrap();
        assert_eq!(value.get("success").unwrap(), true);
        assert_eq!(value.get("id").unwrap(), "IMP-TEST-001");
    }

    #[test]
    fn test_search_empty_lattice() {
        let (_temp_dir, server) = setup_test_lattice();
        let params = McpSearchParams {
            node_type: Some("requirements".to_string()),
            query: None,
            priority: None,
            resolution: Some("unresolved".to_string()),
            tag: None,
            tags: None,
            category: None,
            id_prefix: None,
            related_to: None,
            semantic: None,
            min_score: None,
            limit: None,
        };
        let result = server.search(params);
        assert!(result.is_ok());

        let value = result.unwrap();
        assert_eq!(value.get("count").unwrap(), 0);
    }

    #[test]
    fn test_search_with_results() {
        let (_temp_dir, server) = setup_test_lattice();

        // Add a requirement first
        let add_params = AddRequirementParams {
            id: "REQ-SEARCH-001".to_string(),
            title: "Searchable Requirement".to_string(),
            body: "This requirement is for testing search".to_string(),
            priority: "P0".to_string(),
            category: "TEST".to_string(),
            tags: Some(vec!["mvp".to_string(), "core".to_string()]),
            derives_from: None,
            depends_on: None,
        };
        server.add_req(add_params).unwrap();

        // Search by text
        let search_params = McpSearchParams {
            node_type: Some("requirements".to_string()),
            query: Some("searchable".to_string()),
            priority: None,
            resolution: None,
            tag: None,
            tags: None,
            category: None,
            id_prefix: None,
            related_to: None,
            semantic: None,
            min_score: None,
            limit: None,
        };
        let result = server.search(search_params).unwrap();
        assert_eq!(result.get("count").unwrap(), 1);

        // Search by priority
        let search_params = McpSearchParams {
            node_type: Some("requirements".to_string()),
            query: None,
            priority: Some("P0".to_string()),
            resolution: None,
            tag: None,
            tags: None,
            category: None,
            id_prefix: None,
            related_to: None,
            semantic: None,
            min_score: None,
            limit: None,
        };
        let result = server.search(search_params).unwrap();
        assert_eq!(result.get("count").unwrap(), 1);

        // Search by tag
        let search_params = McpSearchParams {
            node_type: Some("requirements".to_string()),
            query: None,
            priority: None,
            resolution: None,
            tag: Some("mvp".to_string()),
            tags: None,
            category: None,
            id_prefix: None,
            related_to: None,
            semantic: None,
            min_score: None,
            limit: None,
        };
        let result = server.search(search_params).unwrap();
        assert_eq!(result.get("count").unwrap(), 1);

        // Search with no matches
        let search_params = McpSearchParams {
            node_type: Some("requirements".to_string()),
            query: Some("nonexistent".to_string()),
            priority: None,
            resolution: None,
            tag: None,
            tags: None,
            category: None,
            id_prefix: None,
            related_to: None,
            semantic: None,
            min_score: None,
            limit: None,
        };
        let result = server.search(search_params).unwrap();
        assert_eq!(result.get("count").unwrap(), 0);
    }

    #[test]
    fn test_search_by_id_prefix() {
        let (_temp_dir, server) = setup_test_lattice();

        // Add requirements with different prefixes
        server
            .add_req(AddRequirementParams {
                id: "REQ-API-001".to_string(),
                title: "API Requirement".to_string(),
                body: "API body".to_string(),
                priority: "P1".to_string(),
                category: "API".to_string(),
                tags: None,
                derives_from: None,
                depends_on: None,
            })
            .unwrap();
        server
            .add_req(AddRequirementParams {
                id: "REQ-CLI-001".to_string(),
                title: "CLI Requirement".to_string(),
                body: "CLI body".to_string(),
                priority: "P1".to_string(),
                category: "CLI".to_string(),
                tags: None,
                derives_from: None,
                depends_on: None,
            })
            .unwrap();

        // Search by ID prefix
        let search_params = McpSearchParams {
            node_type: Some("requirements".to_string()),
            query: None,
            priority: None,
            resolution: None,
            tag: None,
            tags: None,
            category: None,
            id_prefix: Some("REQ-API".to_string()),
            related_to: None,
            semantic: None,
            min_score: None,
            limit: None,
        };
        let result = server.search(search_params).unwrap();
        assert_eq!(result.get("count").unwrap(), 1);

        // Search with broader prefix
        let search_params = McpSearchParams {
            node_type: Some("requirements".to_string()),
            query: None,
            priority: None,
            resolution: None,
            tag: None,
            tags: None,
            category: None,
            id_prefix: Some("REQ".to_string()),
            related_to: None,
            semantic: None,
            min_score: None,
            limit: None,
        };
        let result = server.search(search_params).unwrap();
        assert_eq!(result.get("count").unwrap(), 2);
    }

    #[test]
    fn test_search_by_tags_intersection() {
        let (_temp_dir, server) = setup_test_lattice();

        // Add requirements with different tags
        server
            .add_req(AddRequirementParams {
                id: "REQ-TAGS-001".to_string(),
                title: "Has both tags".to_string(),
                body: "Body".to_string(),
                priority: "P1".to_string(),
                category: "TEST".to_string(),
                tags: Some(vec!["mvp".to_string(), "core".to_string()]),
                derives_from: None,
                depends_on: None,
            })
            .unwrap();
        server
            .add_req(AddRequirementParams {
                id: "REQ-TAGS-002".to_string(),
                title: "Has only mvp".to_string(),
                body: "Body".to_string(),
                priority: "P1".to_string(),
                category: "TEST".to_string(),
                tags: Some(vec!["mvp".to_string()]),
                derives_from: None,
                depends_on: None,
            })
            .unwrap();

        // Search requiring both tags (intersection)
        let search_params = McpSearchParams {
            node_type: Some("requirements".to_string()),
            query: None,
            priority: None,
            resolution: None,
            tag: None,
            tags: Some(vec!["mvp".to_string(), "core".to_string()]),
            category: None,
            id_prefix: None,
            related_to: None,
            semantic: None,
            min_score: None,
            limit: None,
        };
        let result = server.search(search_params).unwrap();
        assert_eq!(result.get("count").unwrap(), 1);

        // Search with single tag in array
        let search_params = McpSearchParams {
            node_type: Some("requirements".to_string()),
            query: None,
            priority: None,
            resolution: None,
            tag: None,
            tags: Some(vec!["mvp".to_string()]),
            category: None,
            id_prefix: None,
            related_to: None,
            semantic: None,
            min_score: None,
            limit: None,
        };
        let result = server.search(search_params).unwrap();
        assert_eq!(result.get("count").unwrap(), 2);
    }

    #[test]
    fn test_refine_creates_sub_requirement() {
        let (_temp_dir, server) = setup_test_lattice();

        // Create parent requirement
        server
            .add_req(AddRequirementParams {
                id: "REQ-REF-001".to_string(),
                title: "Refinable Requirement".to_string(),
                body: "A requirement that needs refinement".to_string(),
                priority: "P0".to_string(),
                category: "TEST".to_string(),
                tags: None,
                derives_from: None,
                depends_on: None,
            })
            .unwrap();

        // Refine it via MCP
        let result = server
            .refine(RefineParams {
                parent: "REQ-REF-001".to_string(),
                gap_type: "design_decision".to_string(),
                title: "Error format".to_string(),
                description: "Need to decide error format".to_string(),
                proposed: Some("Use JSON".to_string()),
                implementation: None,
            })
            .unwrap();

        assert_eq!(result.get("success").unwrap(), true);
        assert_eq!(result.get("sub_requirement_id").unwrap(), "REQ-REF-001-A");
        assert_eq!(result.get("parent_updated").unwrap(), true);
    }

    #[test]
    fn test_refine_invalid_gap_type() {
        let (_temp_dir, server) = setup_test_lattice();

        server
            .add_req(AddRequirementParams {
                id: "REQ-BAD-001".to_string(),
                title: "Bad Gap Type".to_string(),
                body: "Body".to_string(),
                priority: "P0".to_string(),
                category: "TEST".to_string(),
                tags: None,
                derives_from: None,
                depends_on: None,
            })
            .unwrap();

        let result = server.refine(RefineParams {
            parent: "REQ-BAD-001".to_string(),
            gap_type: "invalid_type".to_string(),
            title: "Test".to_string(),
            description: "Test".to_string(),
            proposed: None,
            implementation: None,
        });

        assert!(result.is_err());
    }
}
