//! File-based storage for Lattice nodes.
//!
//! Linked requirements: REQ-CORE-004, REQ-CLI-002, REQ-AGENT-002

use crate::types::{
    ConfidenceEntry, EdgeReference, Edges, LatticeNode, MessageMeta, NodeMeta, NodeType, Priority,
    Reliability, Resolution, ResolutionInfo, SourceMeta, Status, ThesisCategory, ThesisMeta,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use thiserror::Error;
use walkdir::WalkDir;

pub const LATTICE_DIR: &str = ".lattice";

/// Git remote info (owner/repo name and description).
pub struct GitRepoInfo {
    pub name: String,
    pub description: String,
}

/// Get the git remote origin URL.
pub fn get_git_remote_url() -> Option<String> {
    let output = Command::new("git")
        .args(["remote", "get-url", "origin"])
        .output()
        .ok()?;
    let url = String::from_utf8(output.stdout).ok()?.trim().to_string();
    if url.is_empty() { None } else { Some(url) }
}

/// Parse owner/repo from a git remote URL.
/// Handles both HTTPS and SSH formats:
/// - "https://github.com/forkzero/lattice.git" → ("forkzero", "lattice")
/// - "git@github.com:forkzero/lattice.git" → ("forkzero", "lattice")
fn parse_owner_repo(url: &str) -> Option<(String, String)> {
    let cleaned = url.trim_end_matches('/').trim_end_matches(".git");
    // Try HTTPS format: https://github.com/owner/repo
    if let Some(path) = cleaned.strip_prefix("https://github.com/") {
        let parts: Vec<&str> = path.splitn(2, '/').collect();
        if parts.len() == 2 {
            return Some((parts[0].to_string(), parts[1].to_string()));
        }
    }
    // Try SSH format: git@github.com:owner/repo
    if let Some(path) = cleaned.strip_prefix("git@github.com:") {
        let parts: Vec<&str> = path.splitn(2, '/').collect();
        if parts.len() == 2 {
            return Some((parts[0].to_string(), parts[1].to_string()));
        }
    }
    None
}

/// Get repo name from git remote URL.
fn get_git_repo_name() -> Option<String> {
    let url = get_git_remote_url()?;
    parse_owner_repo(&url).map(|(_, repo)| repo).or_else(|| {
        // Fallback: last path segment
        url.trim_end_matches('/')
            .trim_end_matches(".git")
            .rsplit('/')
            .next()
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
    })
}

/// Derive the GitHub Pages base URL from git remote.
/// e.g. "https://github.com/forkzero/lattice" → "https://forkzero.github.io/lattice"
pub fn get_github_pages_url() -> Option<String> {
    let url = get_git_remote_url()?;
    let (owner, repo) = parse_owner_repo(&url)?;
    Some(format!("https://{}.github.io/{}", owner, repo))
}

/// Try to get repo description from GitHub API via `gh`.
fn get_gh_repo_description() -> Option<String> {
    let output = Command::new("gh")
        .args([
            "repo",
            "view",
            "--json",
            "description",
            "--jq",
            ".description",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let desc = String::from_utf8(output.stdout).ok()?.trim().to_string();
    if desc.is_empty() { None } else { Some(desc) }
}

/// Get repo info from git remote and GitHub API.
pub fn get_git_repo_info() -> GitRepoInfo {
    let name = get_git_repo_name()
        .or_else(|| {
            // Fallback: use current directory name
            std::env::current_dir()
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        })
        .unwrap_or_else(|| "my-project".to_string());
    let description = get_gh_repo_description().unwrap_or_default();
    GitRepoInfo { name, description }
}

/// Lattice project configuration read from config.yaml.
#[derive(Debug, serde::Deserialize, serde::Serialize, Default)]
pub struct LatticeConfig {
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freshness_threshold_hours: Option<u64>,
    /// Days before a thesis or source is due for review (default 180). REQ-CORE-019.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_window_days: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pii_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pii_allowlist: Option<Vec<String>>,
    /// Scan node content for credentials (default true). REQ-LINT-005.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets_enabled: Option<bool>,
    /// Values (or substrings) the secret scan ignores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets_allowlist: Option<Vec<String>>,
    /// Include requirement quality checks in every lint run (default false).
    /// REQ-LINT-003, REQ-LINT-004.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_lint: Option<bool>,
    /// Node IDs the quality checks skip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_allowlist: Option<Vec<String>>,
}

/// The current schema version. Bump when .lattice/ format changes.
pub const CURRENT_SCHEMA_VERSION: &str = "0.2.0";

/// Schema version comparison result.
pub enum SchemaCheck {
    /// Schema is current — no action needed.
    Current,
    /// Lattice files are older than the binary — migration available.
    NeedsMigration(String),
    /// Lattice files are newer than the binary — binary is too old.
    BinaryTooOld(String),
}

/// Check if the lattice schema matches the binary version.
/// Compares major.minor only — patch differences are considered compatible.
pub fn check_schema_version(root: &Path) -> SchemaCheck {
    let config = load_config(root);
    let repo_version = config.schema_version.unwrap_or_default();

    // Missing or empty schema_version means pre-0.2.0
    if repo_version.is_empty() {
        return SchemaCheck::NeedsMigration(repo_version);
    }

    // Parse major.minor from both versions
    let parse_major_minor = |v: &str| -> Option<(u32, u32)> {
        let parts: Vec<&str> = v.split('.').collect();
        if parts.len() >= 2 {
            Some((parts[0].parse().ok()?, parts[1].parse().ok()?))
        } else {
            None
        }
    };

    let repo_mm = parse_major_minor(&repo_version);
    let bin_mm = parse_major_minor(CURRENT_SCHEMA_VERSION);

    match (repo_mm, bin_mm) {
        (Some((r_maj, r_min)), Some((b_maj, b_min))) => {
            if (r_maj, r_min) == (b_maj, b_min) {
                SchemaCheck::Current
            } else if (r_maj, r_min) > (b_maj, b_min) {
                SchemaCheck::BinaryTooOld(repo_version)
            } else {
                SchemaCheck::NeedsMigration(repo_version)
            }
        }
        _ => SchemaCheck::NeedsMigration(repo_version),
    }
}

/// Read config.yaml from a lattice root.
pub fn load_config(root: &Path) -> LatticeConfig {
    let config_path = root.join(LATTICE_DIR).join("config.yaml");
    fs::read_to_string(&config_path)
        .ok()
        .and_then(|content| serde_yaml::from_str(&content).ok())
        .unwrap_or_default()
}

fn build_config_yaml(info: &GitRepoInfo) -> String {
    let mut config = String::from("# Lattice configuration\nversion: \"1.0\"\n");
    config.push_str(&format!("schema_version: \"{}\"\n", CURRENT_SCHEMA_VERSION));
    config.push_str(&format!("project: \"{}\"\n", info.name));
    if !info.description.is_empty() {
        config.push_str(&format!("description: \"{}\"\n", info.description));
    }
    config
}

/// Get the git user name and email from git config.
pub fn get_git_user() -> Option<String> {
    let name = Command::new("git")
        .args(["config", "user.name"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let email = Command::new("git")
        .args(["config", "user.email"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    match (name, email) {
        (Some(n), Some(e)) => Some(format!("{} <{}>", n, e)),
        (Some(n), None) => Some(n),
        (None, Some(e)) => Some(e),
        (None, None) => None,
    }
}

#[derive(Error, Debug)]
pub enum StorageError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("YAML error: {0}")]
    Yaml(#[from] serde_yaml::Error),
    #[error("Not in a lattice directory")]
    NotInLattice,
    #[error("Node not found: {0}")]
    NodeNotFound(String),
    #[error("Invalid node type: {0}")]
    InvalidNodeType(String),
    #[error("{0}")]
    AlreadyExists(String),
    #[error("Invalid field value: {0}")]
    InvalidField(String),
    #[error("Edge not found: {0}")]
    EdgeNotFound(String),
}

/// Find the lattice root by searching upward for .lattice directory.
pub fn find_lattice_root(start: &Path) -> Option<PathBuf> {
    let mut current = start.to_path_buf();
    loop {
        let lattice_dir = current.join(LATTICE_DIR);
        if lattice_dir.is_dir() {
            return Some(current);
        }
        if !current.pop() {
            return None;
        }
    }
}

/// Initialize a new lattice in the given directory.
pub fn init_lattice(root: &Path, force: bool) -> Result<Vec<PathBuf>, StorageError> {
    let lattice_dir = root.join(LATTICE_DIR);

    // Check if already exists
    if lattice_dir.exists() && !force {
        return Err(StorageError::AlreadyExists(
            "Lattice already initialized. Use --force to overwrite.".to_string(),
        ));
    }

    // Remove existing if force
    if lattice_dir.exists() && force {
        fs::remove_dir_all(&lattice_dir)?;
    }

    let mut created = Vec::new();

    // Create directories
    let dirs = [
        "sources",
        "theses",
        "requirements",
        "implementations",
        "messages",
    ];
    for dir in &dirs {
        let path = lattice_dir.join(dir);
        fs::create_dir_all(&path)?;
        created.push(path);
    }

    // Create config.yaml with repo info
    let config_path = lattice_dir.join("config.yaml");
    let repo_info = get_git_repo_info();
    let config_content = build_config_yaml(&repo_info);
    fs::write(&config_path, config_content)?;
    created.push(config_path);

    Ok(created)
}

/// Load a single node from a YAML file.
pub fn load_node(path: &Path) -> Result<LatticeNode, StorageError> {
    let content = fs::read_to_string(path)?;
    let node: LatticeNode = serde_yaml::from_str(&content)?;
    Ok(node)
}

/// Save a node to a YAML file.
pub fn save_node(path: &Path, node: &LatticeNode) -> Result<(), StorageError> {
    let content = serde_yaml::to_string(node)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)?;
    Ok(())
}

/// Load all nodes of a specific type from the lattice.
pub fn load_nodes_by_type(root: &Path, node_type: &str) -> Result<Vec<LatticeNode>, StorageError> {
    let type_dir = root.join(LATTICE_DIR).join(node_type);
    if !type_dir.exists() {
        return Ok(Vec::new());
    }

    let mut nodes = Vec::new();
    for entry in WalkDir::new(&type_dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .map(|ext| ext == "yaml" || ext == "yml")
                .unwrap_or(false)
        })
    {
        match load_node(entry.path()) {
            Ok(node) => nodes.push(node),
            Err(e) => eprintln!("Warning: failed to load {}: {}", entry.path().display(), e),
        }
    }

    Ok(nodes)
}

/// Load all nodes from the lattice.
pub fn load_all_nodes(root: &Path) -> Result<Vec<LatticeNode>, StorageError> {
    let mut all_nodes = Vec::new();
    for type_name in &[
        "sources",
        "theses",
        "requirements",
        "implementations",
        "messages",
    ] {
        let nodes = load_nodes_by_type(root, type_name)?;
        all_nodes.extend(nodes);
    }
    Ok(all_nodes)
}

/// Options for adding a requirement.
pub struct AddRequirementOptions {
    pub id: String,
    pub title: String,
    pub body: String,
    pub priority: Priority,
    pub category: String,
    pub tags: Option<Vec<String>>,
    pub derives_from: Option<Vec<String>>,
    pub depends_on: Option<Vec<String>>,
    pub status: Status,
    pub created_by: String,
    pub requested_by: Option<String>,
}

/// Options for adding a thesis.
pub struct AddThesisOptions {
    pub id: String,
    pub title: String,
    pub body: String,
    pub category: ThesisCategory,
    pub confidence: Option<f64>,
    pub supported_by: Option<Vec<String>>,
    pub status: Status,
    pub created_by: String,
    pub requested_by: Option<String>,
}

/// Options for adding an implementation.
pub struct AddImplementationOptions {
    pub id: String,
    pub title: String,
    pub body: String,
    pub language: Option<String>,
    pub files: Option<Vec<String>>,
    pub test_command: Option<String>,
    pub satisfies: Option<Vec<String>>,
    pub status: Status,
    pub created_by: String,
    pub requested_by: Option<String>,
}

/// Options for adding a source.
pub struct AddSourceOptions {
    pub id: String,
    pub title: String,
    pub body: String,
    pub url: Option<String>,
    pub citations: Option<Vec<String>>,
    pub reliability: Reliability,
    pub status: Status,
    pub created_by: String,
    pub requested_by: Option<String>,
}

/// Check that a node ID doesn't already exist in the lattice. Returns an error if it does.
fn check_duplicate_id(root: &Path, id: &str) -> Result<(), StorageError> {
    if find_node_path(root, id).is_ok() {
        return Err(StorageError::AlreadyExists(format!(
            "Node with ID '{}' already exists",
            id
        )));
    }
    Ok(())
}

fn make_edge_refs(root: &Path, targets: Option<Vec<String>>) -> Option<Vec<EdgeReference>> {
    targets.map(|t| {
        t.into_iter()
            .map(|target| {
                let version = find_node_path(root, &target)
                    .ok()
                    .and_then(|p| load_node(&p).ok())
                    .map(|n| n.version)
                    .unwrap_or_else(|| "1.0.0".to_string());
                EdgeReference {
                    target,
                    version: Some(version),
                    rationale: None,
                    ..Default::default()
                }
            })
            .collect()
    })
}

fn slugify(s: &str, max_len: usize) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .chars()
        .take(max_len)
        .collect()
}

/// Add a requirement to the lattice.
pub fn add_requirement(
    root: &Path,
    options: AddRequirementOptions,
) -> Result<PathBuf, StorageError> {
    check_duplicate_id(root, &options.id)?;
    let now = chrono::Utc::now().to_rfc3339();

    let edges = Edges {
        derives_from: make_edge_refs(root, options.derives_from),
        depends_on: make_edge_refs(root, options.depends_on),
        ..Default::default()
    };

    let node = LatticeNode {
        reviewed_at: None,
        id: options.id.clone(),
        node_type: NodeType::Requirement,
        title: options.title.clone(),
        body: options.body,
        status: options.status,
        version: "1.0.0".to_string(),
        created_at: now,
        created_by: options.created_by,
        requested_by: options.requested_by,
        priority: Some(options.priority),
        category: Some(options.category.clone()),
        tags: options.tags,
        acceptance: None,
        visibility: None,
        resolution: None,
        meta: None,
        edges: Some(edges),
    };

    let category_dir = options.category.to_lowercase();
    let id_number = options.id.split('-').next_back().unwrap_or("000");
    let slug = slugify(&options.title, 40);
    let file_name = format!("{}-{}.yaml", id_number, slug);
    let file_path = root
        .join(LATTICE_DIR)
        .join("requirements")
        .join(&category_dir)
        .join(&file_name);

    save_node(&file_path, &node)?;
    Ok(file_path)
}

/// Add a thesis to the lattice.
pub fn add_thesis(root: &Path, options: AddThesisOptions) -> Result<PathBuf, StorageError> {
    check_duplicate_id(root, &options.id)?;
    let now = chrono::Utc::now().to_rfc3339();

    let edges = Edges {
        supported_by: make_edge_refs(root, options.supported_by),
        ..Default::default()
    };

    let node = LatticeNode {
        reviewed_at: Some(now.clone()),
        id: options.id.clone(),
        node_type: NodeType::Thesis,
        title: options.title,
        body: options.body,
        status: options.status,
        version: "1.0.0".to_string(),
        created_at: now,
        created_by: options.created_by,
        requested_by: options.requested_by,
        priority: None,
        category: None,
        tags: None,
        acceptance: None,
        visibility: None,
        resolution: None,
        meta: Some(NodeMeta::Thesis(ThesisMeta {
            category: options.category,
            confidence: options.confidence,
            confidence_history: Vec::new(),
            last_researched: None,
            research_scope: None,
            agent_directive: None,
        })),
        edges: Some(edges),
    };

    let slug = options
        .id
        .to_lowercase()
        .trim_start_matches("thx-")
        .to_string();
    let file_name = format!("{}.yaml", slug);
    let file_path = root.join(LATTICE_DIR).join("theses").join(&file_name);

    save_node(&file_path, &node)?;
    Ok(file_path)
}

/// Add a source to the lattice.
pub fn add_source(root: &Path, options: AddSourceOptions) -> Result<PathBuf, StorageError> {
    check_duplicate_id(root, &options.id)?;
    let now = chrono::Utc::now().to_rfc3339();
    let today = now.split('T').next().unwrap_or(&now).to_string();

    let node = LatticeNode {
        reviewed_at: Some(now.clone()),
        id: options.id.clone(),
        node_type: NodeType::Source,
        title: options.title,
        body: options.body,
        status: options.status,
        version: "1.0.0".to_string(),
        created_at: now,
        created_by: options.created_by,
        requested_by: options.requested_by,
        priority: None,
        category: None,
        tags: None,
        acceptance: None,
        visibility: None,
        resolution: None,
        meta: Some(NodeMeta::Source(SourceMeta {
            url: options.url,
            citations: options.citations,
            reliability: Some(options.reliability),
            retrieved_at: Some(today),
        })),
        edges: None,
    };

    let slug = options
        .id
        .to_lowercase()
        .trim_start_matches("src-")
        .to_string();
    let file_name = format!("{}.yaml", slug);
    let file_path = root.join(LATTICE_DIR).join("sources").join(&file_name);

    save_node(&file_path, &node)?;
    Ok(file_path)
}

/// Add an implementation to the lattice.
pub fn add_implementation(
    root: &Path,
    options: AddImplementationOptions,
) -> Result<PathBuf, StorageError> {
    check_duplicate_id(root, &options.id)?;
    let now = chrono::Utc::now().to_rfc3339();

    let edges = Edges {
        satisfies: make_edge_refs(root, options.satisfies),
        ..Default::default()
    };

    let files = options.files.map(|paths| {
        paths
            .into_iter()
            .map(|p| crate::types::FileRef {
                path: p,
                functions: None,
                sha256: None,
            })
            .collect()
    });

    let node = LatticeNode {
        reviewed_at: None,
        id: options.id.clone(),
        node_type: NodeType::Implementation,
        title: options.title,
        body: options.body,
        status: options.status,
        version: "1.0.0".to_string(),
        created_at: now,
        created_by: options.created_by,
        requested_by: options.requested_by,
        priority: None,
        category: None,
        tags: None,
        acceptance: None,
        visibility: None,
        resolution: None,
        meta: Some(NodeMeta::Implementation(crate::types::ImplementationMeta {
            language: options.language,
            files,
            test_command: options.test_command,
            verified_at: None,
        })),
        edges: Some(edges),
    };

    let slug = options
        .id
        .to_lowercase()
        .trim_start_matches("imp-")
        .to_string();
    let file_name = format!("{}.yaml", slug);
    let file_path = root
        .join(LATTICE_DIR)
        .join("implementations")
        .join(&file_name);

    save_node(&file_path, &node)?;
    Ok(file_path)
}

/// Options for adding a message node.
pub struct AddMessageOptions {
    pub id: String,
    pub title: String,
    pub body: String,
    pub persona: String,
    pub channel: Option<Vec<String>>,
    pub grounded_in: Option<Vec<String>>,
    pub tags: Option<Vec<String>>,
    pub status: Status,
    pub created_by: String,
    pub requested_by: Option<String>,
}

/// Add a message node to the lattice.
pub fn add_message(root: &Path, options: AddMessageOptions) -> Result<PathBuf, StorageError> {
    check_duplicate_id(root, &options.id)?;
    let now = chrono::Utc::now().to_rfc3339();

    let edges = Edges {
        grounded_in: make_edge_refs(root, options.grounded_in),
        ..Default::default()
    };

    let node = LatticeNode {
        reviewed_at: None,
        id: options.id.clone(),
        node_type: NodeType::Message,
        title: options.title,
        body: options.body,
        status: options.status,
        version: "1.0.0".to_string(),
        created_at: now,
        created_by: options.created_by,
        requested_by: options.requested_by,
        priority: None,
        category: None,
        tags: options.tags,
        acceptance: None,
        visibility: None,
        resolution: None,
        meta: Some(NodeMeta::Message(MessageMeta {
            persona: options.persona,
            channel: options.channel,
        })),
        edges: Some(edges),
    };

    let slug = options
        .id
        .to_lowercase()
        .trim_start_matches("msg-")
        .to_string();
    let file_name = format!("{}.yaml", slugify(&slug, 40));
    let file_path = root.join(LATTICE_DIR).join("messages").join(&file_name);

    save_node(&file_path, &node)?;
    Ok(file_path)
}

/// Find the file path for a node by ID.
pub fn find_node_path(root: &Path, node_id: &str) -> Result<PathBuf, StorageError> {
    let lattice_dir = root.join(LATTICE_DIR);

    for type_name in &[
        "sources",
        "theses",
        "requirements",
        "implementations",
        "messages",
    ] {
        let type_dir = lattice_dir.join(type_name);
        if !type_dir.exists() {
            continue;
        }

        for entry in WalkDir::new(&type_dir)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.path()
                    .extension()
                    .map(|ext| ext == "yaml" || ext == "yml")
                    .unwrap_or(false)
            })
        {
            if load_node(entry.path()).is_ok_and(|node| node.id == node_id) {
                return Ok(entry.path().to_path_buf());
            }
        }
    }

    Err(StorageError::NodeNotFound(node_id.to_string()))
}

/// Options for resolving a node.
pub struct ResolveOptions {
    pub node_id: String,
    pub resolution: Resolution,
    pub reason: Option<String>,
    pub resolved_by: String,
}

/// Resolve a node with a status.
pub fn resolve_node(root: &Path, options: ResolveOptions) -> Result<PathBuf, StorageError> {
    let path = find_node_path(root, &options.node_id)?;
    let mut node = load_node(&path)?;

    let now = chrono::Utc::now().to_rfc3339();

    node.resolution = Some(ResolutionInfo {
        status: options.resolution,
        reason: options.reason,
        resolved_at: now,
        resolved_by: options.resolved_by,
    });

    save_node(&path, &node)?;
    Ok(path)
}

/// Options for editing an existing node.
#[derive(Default)]
pub struct EditNodeOptions {
    pub node_id: String,
    pub title: Option<String>,
    pub body: Option<String>,
    pub status: Option<Status>,
    pub priority: Option<Priority>,
    pub confidence: Option<f64>,
    pub tags: Option<Vec<String>>,
    pub category: Option<String>,
    pub files: Option<Vec<String>>,
    pub test_command: Option<String>,
    /// Source URL (sources only).
    pub url: Option<String>,
    /// Source reliability (sources only).
    pub reliability: Option<crate::types::Reliability>,
    /// Source citations, replacing existing ones (sources only).
    pub citations: Option<Vec<String>>,
}

/// Bump the patch component of a semver version string.
fn bump_patch_version(version: &str) -> String {
    match semver::Version::parse(version) {
        Ok(mut v) => {
            v.patch += 1;
            v.to_string()
        }
        Err(_) => "1.0.1".to_string(),
    }
}

/// Edit fields on an existing node, auto-bumping the patch version.
/// Return a node's body with `old_text` replaced by `new_text`.
///
/// `old_text` must occur exactly once, so an edit cannot hit the wrong
/// passage. The node is not written; pass the result to [`edit_node`].
/// Shared by `lattice edit --replace` and the MCP `lattice_edit` tool (REQ-API-012).
pub fn replace_unique_in_body(
    root: &Path,
    node_id: &str,
    old_text: &str,
    new_text: &str,
) -> Result<String, StorageError> {
    let node = load_node(&find_node_path(root, node_id)?)?;
    match node.body.matches(old_text).count() {
        1 => Ok(node.body.replacen(old_text, new_text, 1)),
        0 => Err(StorageError::InvalidField(format!(
            "'{}' not found in body of {}",
            old_text, node_id
        ))),
        n => Err(StorageError::InvalidField(format!(
            "'{}' occurs {} times in body of {} (must be unique)",
            old_text, n, node_id
        ))),
    }
}

pub fn edit_node(root: &Path, options: EditNodeOptions) -> Result<PathBuf, StorageError> {
    let path = find_node_path(root, &options.node_id)?;
    let mut node = load_node(&path)?;

    let mut changed = false;

    if let Some(title) = options.title
        && title != node.title
    {
        node.title = title;
        changed = true;
    }
    if let Some(body) = options.body
        && body != node.body
    {
        node.body = body;
        changed = true;
    }
    if let Some(new_status) = options.status
        && new_status != node.status
    {
        node.status = new_status;
        changed = true;
    }
    if let Some(new_priority) = options.priority {
        if node.node_type != NodeType::Requirement {
            return Err(StorageError::InvalidField(
                "Priority can only be set on requirement nodes".to_string(),
            ));
        }
        if node.priority.as_ref() != Some(&new_priority) {
            node.priority = Some(new_priority);
            changed = true;
        }
    }
    if let Some(new_confidence) = options.confidence {
        if node.node_type != NodeType::Thesis {
            return Err(StorageError::InvalidField(
                "Confidence can only be set on thesis nodes".to_string(),
            ));
        }
        if let Some(NodeMeta::Thesis(ref mut meta)) = node.meta {
            let old_confidence = meta.confidence_value();
            if (new_confidence - old_confidence).abs() > f64::EPSILON {
                // Record history entry before updating
                meta.confidence_history.push(ConfidenceEntry {
                    value: new_confidence,
                    reason: None,
                    updated_by: get_git_user().unwrap_or_else(|| "unknown".to_string()),
                    updated_at: chrono::Utc::now().to_rfc3339(),
                });
                meta.confidence = Some(new_confidence);
                changed = true;
            }
        }
    }
    if let Some(tags) = options.tags
        && node.tags.as_ref() != Some(&tags)
    {
        node.tags = Some(tags);
        changed = true;
    }
    if let Some(category) = options.category
        && node.category.as_ref() != Some(&category)
    {
        node.category = Some(category);
        changed = true;
    }
    if options.files.is_some() || options.test_command.is_some() {
        if node.node_type != NodeType::Implementation {
            let field = if options.files.is_some() {
                "Files"
            } else {
                "Test command"
            };
            return Err(StorageError::InvalidField(format!(
                "{} can only be set on implementation nodes",
                field
            )));
        }

        let mut impl_meta = match &node.meta {
            Some(NodeMeta::Implementation(im)) => im.clone(),
            _ => crate::types::ImplementationMeta {
                language: None,
                files: None,
                test_command: None,
                verified_at: None,
            },
        };

        if let Some(file_paths) = options.files {
            let existing: std::collections::HashMap<&str, &crate::types::FileRef> = impl_meta
                .files
                .as_ref()
                .map(|fs| fs.iter().map(|f| (f.path.as_str(), f)).collect())
                .unwrap_or_default();
            let new_files: Vec<crate::types::FileRef> = file_paths
                .into_iter()
                .map(|p| {
                    let prev = existing.get(p.as_str());
                    crate::types::FileRef {
                        functions: prev.and_then(|f| f.functions.clone()),
                        sha256: prev.and_then(|f| f.sha256.clone()),
                        path: p,
                    }
                })
                .collect();
            if impl_meta.files.as_ref() != Some(&new_files) {
                impl_meta.files = Some(new_files);
                changed = true;
            }
        }
        if let Some(test_cmd) = options.test_command
            && impl_meta.test_command.as_deref() != Some(&test_cmd)
        {
            impl_meta.test_command = Some(test_cmd);
            changed = true;
        }

        node.meta = Some(NodeMeta::Implementation(impl_meta));
    }
    if options.url.is_some() || options.reliability.is_some() || options.citations.is_some() {
        if node.node_type != NodeType::Source {
            return Err(StorageError::InvalidField(
                "URL, reliability and citations can only be set on source nodes".to_string(),
            ));
        }
        let mut src_meta = match &node.meta {
            Some(NodeMeta::Source(sm)) => sm.clone(),
            _ => crate::types::SourceMeta {
                url: None,
                citations: None,
                reliability: None,
                retrieved_at: None,
            },
        };
        if let Some(url) = options.url
            && src_meta.url.as_deref() != Some(&url)
        {
            src_meta.url = Some(url);
            changed = true;
        }
        if let Some(reliability) = options.reliability
            && src_meta.reliability.as_ref() != Some(&reliability)
        {
            src_meta.reliability = Some(reliability);
            changed = true;
        }
        if let Some(citations) = options.citations
            && src_meta.citations.as_ref() != Some(&citations)
        {
            src_meta.citations = Some(citations);
            changed = true;
        }
        node.meta = Some(NodeMeta::Source(src_meta));
    }

    if !changed {
        return Ok(path);
    }

    node.version = bump_patch_version(&node.version);
    if is_reviewable(&node) {
        node.reviewed_at = Some(chrono::Utc::now().to_rfc3339());
    }
    // Re-snapshot edge target versions when content changes
    re_snapshot_edges(root, &mut node);
    save_node(&path, &node)?;
    Ok(path)
}

/// Sources and theses carry a review timestamp (REQ-CORE-019).
pub fn is_reviewable(node: &LatticeNode) -> bool {
    matches!(node.node_type, NodeType::Source | NodeType::Thesis)
}

/// Record that a source or thesis was reviewed and still holds. Only
/// `reviewed_at` changes: no version bump, no edge re-snapshot (REQ-CORE-019).
pub fn review_node(root: &Path, node_id: &str) -> Result<LatticeNode, StorageError> {
    let path = find_node_path(root, node_id)?;
    let mut node = load_node(&path)?;
    if !is_reviewable(&node) {
        return Err(StorageError::InvalidField(format!(
            "{} is a {:?}; only sources and theses are reviewed",
            node_id, node.node_type
        )));
    }
    node.reviewed_at = Some(chrono::Utc::now().to_rfc3339());
    save_node(&path, &node)?;
    Ok(node)
}

/// Re-snapshot all edge target versions to their current values.
///
/// Iterates every edge on the node and updates the pinned version
/// to the target node's current version. Edges pointing to missing
/// nodes are left unchanged.
fn re_snapshot_edges(root: &Path, node: &mut LatticeNode) {
    let edges = match &mut node.edges {
        Some(e) => e,
        None => return,
    };

    macro_rules! update_versions {
        ($field:ident) => {
            if let Some(vec) = &mut edges.$field {
                for edge in vec.iter_mut() {
                    if let Ok(target_path) = find_node_path(root, &edge.target) {
                        if let Ok(target_node) = load_node(&target_path) {
                            edge.version = Some(target_node.version.clone());
                        }
                    }
                }
            }
        };
    }

    update_versions!(supported_by);
    update_versions!(derives_from);
    update_versions!(depends_on);
    update_versions!(satisfies);
    update_versions!(extends);
    update_versions!(reveals_gap_in);
    update_versions!(challenges);
    update_versions!(validates);
    update_versions!(conflicts_with);
    update_versions!(supersedes);
    update_versions!(rebuts);
    update_versions!(concedes);
    update_versions!(grounded_in);
}

/// Acknowledge drift on a node by re-snapshotting all edge target versions.
///
/// Does not change any node content or bump the version — only updates
/// the pinned versions on edges to match current target versions.
pub fn acknowledge_drift(root: &Path, node_id: &str) -> Result<PathBuf, StorageError> {
    let path = find_node_path(root, node_id)?;
    let mut node = load_node(&path)?;

    let has_edges = node.edges.as_ref().is_some_and(|e| *e != Edges::default());
    if !has_edges {
        return Err(StorageError::EdgeNotFound(format!(
            "Node '{}' has no edges",
            node_id
        )));
    }

    // Check if any edges are actually drifted before acknowledging
    let drifted = has_drifted_edges(root, &node);
    if !drifted {
        return Err(StorageError::EdgeNotFound(format!(
            "Node '{}' has no drifted edges. Run `lattice drift` to see which nodes have drift.",
            node_id
        )));
    }

    re_snapshot_edges(root, &mut node);
    save_node(&path, &node)?;
    Ok(path)
}

/// Check whether a node has any edges whose pinned version differs from the target's current version.
fn has_drifted_edges(root: &Path, node: &LatticeNode) -> bool {
    node.all_edges().iter().any(|edge| {
        find_node_path(root, &edge.target)
            .ok()
            .and_then(|p| load_node(&p).ok())
            .is_some_and(|t| edge.version_or_default() != t.version)
    })
}

/// Gap type for requirement refinement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GapType {
    Clarification,
    DesignDecision,
    MissingRequirement,
    Contradiction,
}

impl std::fmt::Display for GapType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GapType::Clarification => write!(f, "clarification"),
            GapType::DesignDecision => write!(f, "design_decision"),
            GapType::MissingRequirement => write!(f, "missing_requirement"),
            GapType::Contradiction => write!(f, "contradiction"),
        }
    }
}

impl std::str::FromStr for GapType {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "clarification" => Ok(GapType::Clarification),
            "design_decision" => Ok(GapType::DesignDecision),
            "missing_requirement" => Ok(GapType::MissingRequirement),
            "contradiction" => Ok(GapType::Contradiction),
            _ => Err(format!(
                "Invalid gap type: {}. Expected: clarification, design_decision, missing_requirement, contradiction",
                s
            )),
        }
    }
}

/// Options for refining a requirement (creating a sub-requirement from a gap).
pub struct RefineOptions {
    pub parent_id: String,
    pub gap_type: GapType,
    pub title: String,
    pub description: String,
    pub proposed: Option<String>,
    pub implementation_id: Option<String>,
    pub created_by: String,
    pub requested_by: Option<String>,
}

/// Result of a refinement operation.
pub struct RefineResult {
    pub sub_requirement_path: PathBuf,
    pub sub_requirement_id: String,
    pub parent_updated: bool,
    pub implementation_updated: bool,
}

/// Refine a requirement by creating a sub-requirement that captures a gap.
///
/// This creates a sub-requirement with ID `{PARENT}-A`, `{PARENT}-B`, etc.,
/// wires `depends_on` from parent to sub-req, and optionally adds a
/// `reveals_gap_in` edge from the implementation to the parent.
pub fn refine_requirement(
    root: &Path,
    options: RefineOptions,
) -> Result<RefineResult, StorageError> {
    // Load the parent requirement
    let parent_path = find_node_path(root, &options.parent_id)?;
    let mut parent_node = load_node(&parent_path)?;

    // Determine the next suffix letter by scanning existing sub-requirements
    let suffix = next_suffix(root, &options.parent_id)?;
    let sub_id = format!("{}-{}", options.parent_id, suffix);

    // Build body with gap metadata
    let mut body = options.description.clone();
    if let Some(ref proposed) = options.proposed {
        body.push_str(&format!("\n\n## Proposed Resolution\n\n{}", proposed));
    }
    body.push_str(&format!("\n\n---\n_Gap type: {}_", options.gap_type));

    // Determine status: clarifications with a proposal auto-resolve, others are draft
    let status = if options.gap_type == GapType::Clarification && options.proposed.is_some() {
        Status::Active
    } else {
        Status::Draft
    };

    // Inherit derives_from from parent
    let parent_derives = parent_node
        .edges
        .as_ref()
        .and_then(|e| e.derives_from.clone());

    // Inherit category and priority from parent
    let category = parent_node
        .category
        .clone()
        .unwrap_or_else(|| "AGENT".to_string());
    let priority = parent_node.priority.clone().unwrap_or(Priority::P1);

    let edges = Edges {
        derives_from: parent_derives,
        ..Default::default()
    };

    let now = chrono::Utc::now().to_rfc3339();
    let sub_node = LatticeNode {
        reviewed_at: None,
        id: sub_id.clone(),
        node_type: NodeType::Requirement,
        title: options.title.clone(),
        body,
        status,
        version: "1.0.0".to_string(),
        created_at: now,
        created_by: options.created_by,
        requested_by: options.requested_by,
        priority: Some(priority),
        category: Some(category.clone()),
        tags: Some(vec!["refinement".to_string(), options.gap_type.to_string()]),
        acceptance: None,
        visibility: None,
        resolution: None,
        meta: None,
        edges: Some(edges),
    };

    // Save the sub-requirement
    let category_dir = category.to_lowercase();
    let slug = slugify(&options.title, 40);
    let file_name = format!("{}-{}.yaml", suffix.to_lowercase(), slug);
    let sub_path = root
        .join(LATTICE_DIR)
        .join("requirements")
        .join(&category_dir)
        .join(&file_name);
    save_node(&sub_path, &sub_node)?;

    // Add depends_on edge from parent to sub-requirement
    let parent_edges = parent_node.edges.get_or_insert_with(Edges::default);
    let dep_edge = EdgeReference {
        target: sub_id.clone(),
        version: Some("1.0.0".to_string()),
        rationale: Some(format!("Refinement: {}", options.gap_type)),
        ..Default::default()
    };
    if let Some(deps) = &mut parent_edges.depends_on {
        deps.push(dep_edge);
    } else {
        parent_edges.depends_on = Some(vec![dep_edge]);
    }
    save_node(&parent_path, &parent_node)?;

    // If implementation provided, add reveals_gap_in edge
    let mut impl_updated = false;
    if let Some(ref impl_id) = options.implementation_id
        && let Ok(impl_path) = find_node_path(root, impl_id)
    {
        let mut impl_node = load_node(&impl_path)?;
        let impl_edges = impl_node.edges.get_or_insert_with(Edges::default);
        let gap_edge = EdgeReference {
            target: options.parent_id.clone(),
            version: Some(parent_node.version.clone()),
            rationale: Some(format!("{}: {}", options.gap_type, options.title)),
            ..Default::default()
        };
        if let Some(gaps) = &mut impl_edges.reveals_gap_in {
            gaps.push(gap_edge);
        } else {
            impl_edges.reveals_gap_in = Some(vec![gap_edge]);
        }
        save_node(&impl_path, &impl_node)?;
        impl_updated = true;
    }

    Ok(RefineResult {
        sub_requirement_path: sub_path,
        sub_requirement_id: sub_id,
        parent_updated: true,
        implementation_updated: impl_updated,
    })
}

/// Determine the next suffix letter (A, B, C, ...) for sub-requirements.
fn next_suffix(root: &Path, parent_id: &str) -> Result<String, StorageError> {
    let all_nodes = load_all_nodes(root)?;
    let prefix = format!("{}-", parent_id);
    let mut max_suffix: u8 = b'A' - 1; // Start before 'A'

    for node in &all_nodes {
        if let Some(rest) = node.id.strip_prefix(&prefix) {
            // Only match single-letter suffixes (A, B, C, ...)
            if rest.len() == 1
                && let Some(ch) = rest.chars().next()
                && ch.is_ascii_uppercase()
                && ch as u8 > max_suffix
            {
                max_suffix = ch as u8;
            }
        }
    }

    if max_suffix < b'A' {
        Ok("A".to_string())
    } else if max_suffix < b'Z' {
        Ok(((max_suffix + 1) as char).to_string())
    } else {
        Err(StorageError::AlreadyExists(
            "Too many sub-requirements (max 26)".to_string(),
        ))
    }
}

/// Valid edge type names.
pub const EDGE_TYPES: &[&str] = &[
    "supported_by",
    "derives_from",
    "depends_on",
    "satisfies",
    "extends",
    "reveals_gap_in",
    "challenges",
    "validates",
    "conflicts_with",
    "supersedes",
    "rebuts",
    "concedes",
    "grounded_in",
];

/// Options for adding a standalone edge between two existing nodes.
#[derive(Default)]
pub struct AddEdgeOptions {
    pub from_id: String,
    pub edge_type: String,
    pub to_id: String,
    pub rationale: Option<String>,
    /// Provenance; None leaves an existing value (or the asserted default).
    pub confidence: Option<crate::types::EdgeConfidence>,
    /// Evidence record; only for supported_by, challenges and validates.
    pub evidence: Option<crate::types::EdgeEvidence>,
}

/// Add an edge from one node to another.
///
/// Loads the source node, looks up the target node's current version,
/// creates or updates the edge, and saves. If an edge of the same type
/// to the same target already exists, it is updated (version + rationale).
pub fn add_edge(root: &Path, options: AddEdgeOptions) -> Result<PathBuf, StorageError> {
    if !EDGE_TYPES.contains(&options.edge_type.as_str()) {
        return Err(StorageError::InvalidNodeType(format!(
            "Unknown edge type '{}'. Valid types: {}",
            options.edge_type,
            EDGE_TYPES.join(", ")
        )));
    }

    if options.evidence.is_some()
        && !crate::types::EVIDENCE_EDGE_TYPES.contains(&options.edge_type.as_str())
    {
        return Err(StorageError::InvalidField(format!(
            "Evidence can only be attached to {} edges",
            crate::types::EVIDENCE_EDGE_TYPES.join(", ")
        )));
    }
    if let Some(ev) = &options.evidence
        && ev.excerpt.trim().is_empty()
    {
        return Err(StorageError::InvalidField(
            "Evidence excerpt must not be empty".to_string(),
        ));
    }

    // Load target node to capture its current version
    let target_path = find_node_path(root, &options.to_id)?;
    let target_node = load_node(&target_path)?;

    // Load source node
    let from_path = find_node_path(root, &options.from_id)?;
    let mut from_node = load_node(&from_path)?;

    let new_edge = EdgeReference {
        created_at: Some(chrono::Utc::now().to_rfc3339()),
        target: options.to_id.clone(),
        version: Some(target_node.version.clone()),
        rationale: options.rationale,
        confidence: options.confidence,
        evidence: options.evidence,
    };

    let edges = from_node.edges.get_or_insert_with(Edges::default);

    // Get the correct edge vector by type and upsert
    macro_rules! upsert_edge {
        ($field:ident) => {{
            if let Some(vec) = &mut edges.$field {
                if let Some(existing) = vec.iter_mut().find(|e| e.target == options.to_id) {
                    existing.version = Some(target_node.version.clone());
                    existing.rationale = new_edge.rationale;
                    if new_edge.confidence.is_some() {
                        existing.confidence = new_edge.confidence;
                    }
                    if new_edge.evidence.is_some() {
                        existing.evidence = new_edge.evidence;
                    }
                } else {
                    vec.push(new_edge);
                }
            } else {
                edges.$field = Some(vec![new_edge]);
            }
        }};
    }

    match options.edge_type.as_str() {
        "supported_by" => upsert_edge!(supported_by),
        "derives_from" => upsert_edge!(derives_from),
        "depends_on" => upsert_edge!(depends_on),
        "satisfies" => upsert_edge!(satisfies),
        "extends" => upsert_edge!(extends),
        "reveals_gap_in" => upsert_edge!(reveals_gap_in),
        "challenges" => upsert_edge!(challenges),
        "validates" => upsert_edge!(validates),
        "conflicts_with" => upsert_edge!(conflicts_with),
        "supersedes" => upsert_edge!(supersedes),
        "rebuts" => upsert_edge!(rebuts),
        "concedes" => upsert_edge!(concedes),
        "grounded_in" => upsert_edge!(grounded_in),
        _ => unreachable!(),
    }

    save_node(&from_path, &from_node)?;
    Ok(from_path)
}

/// Options for removing an edge between two nodes.
pub struct RemoveEdgeOptions {
    pub from_id: String,
    pub edge_type: String,
    pub to_id: String,
}

/// Remove an edge from one node to another.
pub fn remove_edge(root: &Path, options: RemoveEdgeOptions) -> Result<PathBuf, StorageError> {
    if !EDGE_TYPES.contains(&options.edge_type.as_str()) {
        return Err(StorageError::InvalidNodeType(format!(
            "Unknown edge type '{}'. Valid types: {}",
            options.edge_type,
            EDGE_TYPES.join(", ")
        )));
    }

    let from_path = find_node_path(root, &options.from_id)?;
    let mut from_node = load_node(&from_path)?;

    let edges = match &mut from_node.edges {
        Some(e) => e,
        None => {
            return Err(StorageError::EdgeNotFound(format!(
                "No '{}' edge to '{}' found on node '{}'",
                options.edge_type, options.to_id, options.from_id
            )));
        }
    };

    macro_rules! remove_from {
        ($field:ident) => {{
            if let Some(vec) = &mut edges.$field {
                let before = vec.len();
                vec.retain(|e| e.target != options.to_id);
                if vec.len() == before {
                    return Err(StorageError::EdgeNotFound(format!(
                        "No '{}' edge to '{}' found on node '{}'",
                        options.edge_type, options.to_id, options.from_id
                    )));
                }
                if vec.is_empty() {
                    edges.$field = None;
                }
            } else {
                return Err(StorageError::EdgeNotFound(format!(
                    "No '{}' edge to '{}' found on node '{}'",
                    options.edge_type, options.to_id, options.from_id
                )));
            }
        }};
    }

    match options.edge_type.as_str() {
        "supported_by" => remove_from!(supported_by),
        "derives_from" => remove_from!(derives_from),
        "depends_on" => remove_from!(depends_on),
        "satisfies" => remove_from!(satisfies),
        "extends" => remove_from!(extends),
        "reveals_gap_in" => remove_from!(reveals_gap_in),
        "challenges" => remove_from!(challenges),
        "validates" => remove_from!(validates),
        "conflicts_with" => remove_from!(conflicts_with),
        "supersedes" => remove_from!(supersedes),
        "rebuts" => remove_from!(rebuts),
        "concedes" => remove_from!(concedes),
        "grounded_in" => remove_from!(grounded_in),
        _ => unreachable!(),
    }

    save_node(&from_path, &from_node)?;
    Ok(from_path)
}

/// Options for replacing an edge target on a node.
pub struct ReplaceEdgeOptions {
    pub from_id: String,
    pub edge_type: String,
    pub old_to_id: String,
    pub new_to_id: String,
    pub rationale: Option<String>,
}

/// Replace an edge's target with a new target, updating the version binding.
pub fn replace_edge(root: &Path, options: ReplaceEdgeOptions) -> Result<PathBuf, StorageError> {
    if !EDGE_TYPES.contains(&options.edge_type.as_str()) {
        return Err(StorageError::InvalidNodeType(format!(
            "Unknown edge type '{}'. Valid types: {}",
            options.edge_type,
            EDGE_TYPES.join(", ")
        )));
    }

    // Load new target to get its version
    let new_target_path = find_node_path(root, &options.new_to_id)?;
    let new_target_node = load_node(&new_target_path)?;

    let from_path = find_node_path(root, &options.from_id)?;
    let mut from_node = load_node(&from_path)?;

    let edges = match &mut from_node.edges {
        Some(e) => e,
        None => {
            return Err(StorageError::EdgeNotFound(format!(
                "No '{}' edge to '{}' found on node '{}'",
                options.edge_type, options.old_to_id, options.from_id
            )));
        }
    };

    macro_rules! replace_in {
        ($field:ident) => {{
            if let Some(vec) = &mut edges.$field {
                if let Some(existing) = vec.iter_mut().find(|e| e.target == options.old_to_id) {
                    existing.target = options.new_to_id.clone();
                    existing.version = Some(new_target_node.version.clone());
                    if let Some(rationale) = options.rationale {
                        existing.rationale = Some(rationale);
                    }
                } else {
                    return Err(StorageError::EdgeNotFound(format!(
                        "No '{}' edge to '{}' found on node '{}'",
                        options.edge_type, options.old_to_id, options.from_id
                    )));
                }
            } else {
                return Err(StorageError::EdgeNotFound(format!(
                    "No '{}' edge to '{}' found on node '{}'",
                    options.edge_type, options.old_to_id, options.from_id
                )));
            }
        }};
    }

    match options.edge_type.as_str() {
        "supported_by" => replace_in!(supported_by),
        "derives_from" => replace_in!(derives_from),
        "depends_on" => replace_in!(depends_on),
        "satisfies" => replace_in!(satisfies),
        "extends" => replace_in!(extends),
        "reveals_gap_in" => replace_in!(reveals_gap_in),
        "challenges" => replace_in!(challenges),
        "validates" => replace_in!(validates),
        "conflicts_with" => replace_in!(conflicts_with),
        "supersedes" => replace_in!(supersedes),
        "rebuts" => replace_in!(rebuts),
        "concedes" => replace_in!(concedes),
        "grounded_in" => replace_in!(grounded_in),
        _ => unreachable!(),
    }

    save_node(&from_path, &from_node)?;
    Ok(from_path)
}

/// Options for verifying an implementation satisfies a requirement.
pub struct VerifyOptions {
    pub implementation_id: String,
    pub requirement_id: String,
    pub tests_pass: bool,
    pub coverage: Option<f64>,
    pub files: Option<Vec<String>>,
    pub verified_by: String,
}

/// Record that an implementation satisfies a requirement.
///
/// Creates or updates a `satisfies` edge from the implementation to the
/// requirement, bound to the requirement's current version. Records
/// evidence (test results, coverage) as rationale on the edge.
pub fn verify_implementation(root: &Path, options: VerifyOptions) -> Result<PathBuf, StorageError> {
    // Load the requirement to get its current version
    let req_path = find_node_path(root, &options.requirement_id)?;
    let req_node = load_node(&req_path)?;

    // Load the implementation
    let impl_path = find_node_path(root, &options.implementation_id)?;
    let mut impl_node = load_node(&impl_path)?;

    // Build rationale from evidence
    let mut evidence = Vec::new();
    if options.tests_pass {
        evidence.push("tests pass".to_string());
    }
    if let Some(cov) = options.coverage {
        evidence.push(format!("coverage: {:.0}%", cov * 100.0));
    }
    if let Some(ref files) = options.files {
        evidence.push(format!("files: {}", files.join(", ")));
    }
    let rationale = if evidence.is_empty() {
        None
    } else {
        Some(evidence.join("; "))
    };

    let new_edge = EdgeReference {
        target: options.requirement_id.clone(),
        version: Some(req_node.version.clone()),
        rationale,
        ..Default::default()
    };

    // Update or create the satisfies edge
    let edges = impl_node.edges.get_or_insert_with(Edges::default);

    if let Some(satisfies) = &mut edges.satisfies {
        // Update existing edge or add new one
        if let Some(existing) = satisfies
            .iter_mut()
            .find(|e| e.target == options.requirement_id)
        {
            existing.version = Some(req_node.version.clone());
            existing.rationale = new_edge.rationale;
        } else {
            satisfies.push(new_edge);
        }
    } else {
        edges.satisfies = Some(vec![new_edge]);
    }

    // Always update verified_at so re-verification produces a diff
    if let Some(NodeMeta::Implementation(ref mut meta)) = impl_node.meta {
        meta.verified_at = Some(chrono::Utc::now().to_rfc3339());

        // Record content hashes for all bound files (#55)
        if let Some(ref mut file_refs) = meta.files {
            for file_ref in file_refs.iter_mut() {
                let file_path = root.join(&file_ref.path);
                file_ref.sha256 = compute_file_sha256(&file_path);
            }
        }
    }

    save_node(&impl_path, &impl_node)?;
    Ok(impl_path)
}

pub fn compute_file_sha256(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    let data = std::fs::read(path).ok()?;
    Some(format!("{:x}", Sha256::digest(&data)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_init_lattice_creates_structure() {
        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path();

        let created = init_lattice(root, false).unwrap();

        assert!(root.join(LATTICE_DIR).exists());
        assert!(root.join(LATTICE_DIR).join("config.yaml").exists());
        assert!(root.join(LATTICE_DIR).join("sources").exists());
        assert!(root.join(LATTICE_DIR).join("theses").exists());
        assert!(root.join(LATTICE_DIR).join("requirements").exists());
        assert!(root.join(LATTICE_DIR).join("implementations").exists());
        assert!(root.join(LATTICE_DIR).join("messages").exists());
        assert_eq!(created.len(), 6);
    }

    #[test]
    fn test_init_lattice_fails_if_exists() {
        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path();

        // First init should succeed
        init_lattice(root, false).unwrap();

        // Second init should fail
        let result = init_lattice(root, false);
        assert!(result.is_err());
    }

    #[test]
    fn test_init_lattice_force_overwrites() {
        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path();

        // First init
        init_lattice(root, false).unwrap();

        // Create a file in the lattice to verify it gets removed
        let marker = root.join(LATTICE_DIR).join("marker.txt");
        fs::write(&marker, "test").unwrap();
        assert!(marker.exists());

        // Force init should succeed and remove marker
        init_lattice(root, true).unwrap();
        assert!(!marker.exists());
    }

    #[test]
    fn test_find_lattice_root_finds_parent() {
        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path();

        init_lattice(root, false).unwrap();

        // Create a nested directory
        let nested = root.join("src").join("deep");
        fs::create_dir_all(&nested).unwrap();

        // Should find root from nested
        let found = find_lattice_root(&nested);
        assert!(found.is_some());
        assert_eq!(found.unwrap(), root);
    }

    #[test]
    fn test_find_lattice_root_returns_none() {
        let temp_dir = TempDir::new().unwrap();
        let root = temp_dir.path();

        // No lattice initialized
        let found = find_lattice_root(root);
        assert!(found.is_none());
    }

    #[test]
    fn test_get_git_user_returns_some_or_none() {
        // This test just verifies the function doesn't panic
        // It may return Some or None depending on git config
        let _result = get_git_user();
    }

    #[test]
    fn test_load_node_from_valid_yaml() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("test.yaml");
        fs::write(
            &file,
            "id: REQ-TEST\ntype: requirement\ntitle: Test\nbody: Body\nstatus: active\nversion: '1.0.0'\ncreated_at: '2026-01-01'\ncreated_by: test\n",
        ).unwrap();

        let node = load_node(&file).unwrap();
        assert_eq!(node.id, "REQ-TEST");
        assert_eq!(node.title, "Test");
    }

    #[test]
    fn test_load_node_from_invalid_yaml() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("bad.yaml");
        fs::write(&file, "not: valid: yaml: {{").unwrap();

        assert!(load_node(&file).is_err());
    }

    #[test]
    fn test_load_node_missing_file() {
        let result = load_node(Path::new("/nonexistent/file.yaml"));
        assert!(result.is_err());
    }

    #[test]
    fn test_save_and_load_node_roundtrip() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("node.yaml");

        let node = crate::types::LatticeNode {
            reviewed_at: None,
            id: "REQ-RT".to_string(),
            node_type: crate::types::NodeType::Requirement,
            title: "Roundtrip Test".to_string(),
            body: "Test body".to_string(),
            status: crate::types::Status::Active,
            version: "1.0.0".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            created_by: "test".to_string(),
            requested_by: None,
            priority: Some(crate::types::Priority::P0),
            category: Some("CORE".to_string()),
            tags: Some(vec!["test".to_string()]),
            acceptance: None,
            visibility: None,
            resolution: None,
            meta: None,
            edges: None,
        };

        save_node(&file, &node).unwrap();
        let loaded = load_node(&file).unwrap();

        assert_eq!(loaded.id, "REQ-RT");
        assert_eq!(loaded.title, "Roundtrip Test");
        assert_eq!(loaded.priority, Some(crate::types::Priority::P0));
    }

    #[test]
    fn test_load_nodes_by_type_skips_bad_files() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let req_dir = root.join(LATTICE_DIR).join("requirements");
        fs::create_dir_all(&req_dir).unwrap();

        // Valid file
        fs::write(
            req_dir.join("good.yaml"),
            "id: REQ-GOOD\ntype: requirement\ntitle: Good\nbody: OK\nstatus: active\nversion: '1.0.0'\ncreated_at: '2026-01-01'\ncreated_by: test\n",
        ).unwrap();

        // Bad file
        fs::write(req_dir.join("bad.yaml"), "invalid yaml {{").unwrap();

        let nodes = load_nodes_by_type(root, "requirements").unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].id, "REQ-GOOD");
    }

    #[test]
    fn test_load_nodes_by_type_empty_dir() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let req_dir = root.join(LATTICE_DIR).join("requirements");
        fs::create_dir_all(&req_dir).unwrap();

        let nodes = load_nodes_by_type(root, "requirements").unwrap();
        assert!(nodes.is_empty());
    }

    #[test]
    fn test_load_nodes_by_type_nonexistent_dir() {
        let dir = TempDir::new().unwrap();
        let nodes = load_nodes_by_type(dir.path(), "requirements").unwrap();
        assert!(nodes.is_empty());
    }

    #[test]
    fn test_find_node_path_finds_existing() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        let req_dir = root.join(LATTICE_DIR).join("requirements");
        fs::write(
            req_dir.join("test.yaml"),
            "id: REQ-FIND\ntype: requirement\ntitle: Find Me\nbody: Body\nstatus: active\nversion: '1.0.0'\ncreated_at: '2026-01-01'\ncreated_by: test\n",
        ).unwrap();

        let path = find_node_path(root, "REQ-FIND").unwrap();
        assert!(path.exists());
    }

    #[test]
    fn test_find_node_path_returns_error_for_missing() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        let result = find_node_path(root, "REQ-MISSING");
        assert!(result.is_err());
    }

    #[test]
    fn test_add_requirement_creates_file() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        let options = AddRequirementOptions {
            id: "REQ-TEST-001".to_string(),
            title: "Test Requirement".to_string(),
            body: "Body text".to_string(),
            priority: crate::types::Priority::P0,
            category: "TEST".to_string(),
            tags: Some(vec!["tag1".to_string()]),
            derives_from: None,
            depends_on: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };

        let path = add_requirement(root, options).unwrap();
        assert!(path.exists());

        let node = load_node(&path).unwrap();
        assert_eq!(node.id, "REQ-TEST-001");
        assert_eq!(node.priority, Some(crate::types::Priority::P0));
    }

    #[test]
    fn test_add_requirement_rejects_duplicate_id() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        let options = AddRequirementOptions {
            id: "REQ-DUP-001".to_string(),
            title: "First".to_string(),
            body: "Body".to_string(),
            priority: crate::types::Priority::P0,
            category: "TEST".to_string(),
            tags: None,
            derives_from: None,
            depends_on: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_requirement(root, options).unwrap();

        let duplicate = AddRequirementOptions {
            id: "REQ-DUP-001".to_string(),
            title: "Second with same ID".to_string(),
            body: "Body".to_string(),
            priority: crate::types::Priority::P1,
            category: "TEST".to_string(),
            tags: None,
            derives_from: None,
            depends_on: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        let result = add_requirement(root, duplicate);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("already exists"));
    }

    #[test]
    fn test_resolve_node_sets_resolution() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        let options = AddRequirementOptions {
            id: "REQ-RES-001".to_string(),
            title: "Resolvable".to_string(),
            body: "Body".to_string(),
            priority: crate::types::Priority::P1,
            category: "TEST".to_string(),
            tags: None,
            derives_from: None,
            depends_on: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_requirement(root, options).unwrap();

        let resolve_opts = ResolveOptions {
            node_id: "REQ-RES-001".to_string(),
            resolution: crate::types::Resolution::Verified,
            reason: Some("Tests pass".to_string()),
            resolved_by: "test".to_string(),
        };
        let path = resolve_node(root, resolve_opts).unwrap();

        let node = load_node(&path).unwrap();
        assert!(node.resolution.is_some());
        assert_eq!(
            node.resolution.unwrap().status,
            crate::types::Resolution::Verified
        );
    }

    #[test]
    fn test_slugify() {
        assert_eq!(slugify("Hello World!", 20), "hello-world");
        assert_eq!(slugify("Test", 2), "te");
        assert_eq!(slugify("---test---", 20), "test");
    }

    #[test]
    fn test_refine_creates_sub_requirement() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        // Create a parent requirement
        let parent_opts = AddRequirementOptions {
            id: "REQ-TEST-001".to_string(),
            title: "Parent Requirement".to_string(),
            body: "Parent body".to_string(),
            priority: crate::types::Priority::P0,
            category: "TEST".to_string(),
            tags: None,
            derives_from: Some(vec!["THX-001".to_string()]),
            depends_on: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_requirement(root, parent_opts).unwrap();

        // Refine it
        let refine_opts = RefineOptions {
            parent_id: "REQ-TEST-001".to_string(),
            gap_type: GapType::DesignDecision,
            title: "Error format choice".to_string(),
            description: "Need to decide JSON vs plain text errors".to_string(),
            proposed: Some("Use JSON with error code field".to_string()),
            implementation_id: None,
            created_by: "test".to_string(),
            requested_by: None,
        };
        let result = refine_requirement(root, refine_opts).unwrap();

        assert_eq!(result.sub_requirement_id, "REQ-TEST-001-A");
        assert!(result.sub_requirement_path.exists());
        assert!(result.parent_updated);
        assert!(!result.implementation_updated);

        // Verify sub-requirement was created correctly
        let sub_node = load_node(&result.sub_requirement_path).unwrap();
        assert_eq!(sub_node.id, "REQ-TEST-001-A");
        assert_eq!(sub_node.status, crate::types::Status::Draft); // design_decision = draft
        assert!(sub_node.body.contains("Proposed Resolution"));
        assert!(
            sub_node
                .tags
                .as_ref()
                .unwrap()
                .contains(&"refinement".to_string())
        );

        // Verify parent now has depends_on edge to sub-requirement
        let parent_path = find_node_path(root, "REQ-TEST-001").unwrap();
        let parent = load_node(&parent_path).unwrap();
        let deps = parent.edges.unwrap().depends_on.unwrap();
        assert!(deps.iter().any(|e| e.target == "REQ-TEST-001-A"));
    }

    #[test]
    fn test_refine_clarification_auto_resolves() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        let parent_opts = AddRequirementOptions {
            id: "REQ-CLR-001".to_string(),
            title: "Clarification Parent".to_string(),
            body: "Body".to_string(),
            priority: crate::types::Priority::P1,
            category: "TEST".to_string(),
            tags: None,
            derives_from: None,
            depends_on: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_requirement(root, parent_opts).unwrap();

        let refine_opts = RefineOptions {
            parent_id: "REQ-CLR-001".to_string(),
            gap_type: GapType::Clarification,
            title: "Use hyphens in slugs".to_string(),
            description: "Ambiguous separator character".to_string(),
            proposed: Some("Use hyphens, not underscores".to_string()),
            implementation_id: None,
            created_by: "test".to_string(),
            requested_by: None,
        };
        let result = refine_requirement(root, refine_opts).unwrap();

        let sub = load_node(&result.sub_requirement_path).unwrap();
        assert_eq!(sub.status, crate::types::Status::Active); // clarification with proposal = active
    }

    #[test]
    fn test_refine_with_implementation_adds_gap_edge() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        // Create parent requirement
        let parent_opts = AddRequirementOptions {
            id: "REQ-GAP-001".to_string(),
            title: "Gap Parent".to_string(),
            body: "Body".to_string(),
            priority: crate::types::Priority::P0,
            category: "TEST".to_string(),
            tags: None,
            derives_from: None,
            depends_on: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_requirement(root, parent_opts).unwrap();

        // Create implementation
        let impl_opts = AddImplementationOptions {
            id: "IMP-GAP-001".to_string(),
            title: "Gap Impl".to_string(),
            body: "Implementation".to_string(),
            language: Some("rust".to_string()),
            files: None,
            test_command: None,
            satisfies: Some(vec!["REQ-GAP-001".to_string()]),
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_implementation(root, impl_opts).unwrap();

        // Refine with implementation reference
        let refine_opts = RefineOptions {
            parent_id: "REQ-GAP-001".to_string(),
            gap_type: GapType::MissingRequirement,
            title: "Concurrent write handling".to_string(),
            description: "No spec for concurrent writes".to_string(),
            proposed: None,
            implementation_id: Some("IMP-GAP-001".to_string()),
            created_by: "test".to_string(),
            requested_by: None,
        };
        let result = refine_requirement(root, refine_opts).unwrap();

        assert!(result.implementation_updated);

        // Verify reveals_gap_in edge on implementation
        let impl_path = find_node_path(root, "IMP-GAP-001").unwrap();
        let impl_node = load_node(&impl_path).unwrap();
        let gaps = impl_node.edges.unwrap().reveals_gap_in.unwrap();
        assert!(gaps.iter().any(|e| e.target == "REQ-GAP-001"));
    }

    #[test]
    fn test_refine_sequential_suffixes() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        let parent_opts = AddRequirementOptions {
            id: "REQ-SEQ-001".to_string(),
            title: "Sequential Parent".to_string(),
            body: "Body".to_string(),
            priority: crate::types::Priority::P0,
            category: "TEST".to_string(),
            tags: None,
            derives_from: None,
            depends_on: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_requirement(root, parent_opts).unwrap();

        // First refinement
        let r1 = refine_requirement(
            root,
            RefineOptions {
                parent_id: "REQ-SEQ-001".to_string(),
                gap_type: GapType::Clarification,
                title: "First gap".to_string(),
                description: "First".to_string(),
                proposed: Some("Answer".to_string()),
                implementation_id: None,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();
        assert_eq!(r1.sub_requirement_id, "REQ-SEQ-001-A");

        // Second refinement
        let r2 = refine_requirement(
            root,
            RefineOptions {
                parent_id: "REQ-SEQ-001".to_string(),
                gap_type: GapType::DesignDecision,
                title: "Second gap".to_string(),
                description: "Second".to_string(),
                proposed: None,
                implementation_id: None,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();
        assert_eq!(r2.sub_requirement_id, "REQ-SEQ-001-B");
    }

    #[test]
    fn test_gap_type_parse() {
        assert_eq!(
            "clarification".parse::<GapType>().unwrap(),
            GapType::Clarification
        );
        assert_eq!(
            "design_decision".parse::<GapType>().unwrap(),
            GapType::DesignDecision
        );
        assert_eq!(
            "missing_requirement".parse::<GapType>().unwrap(),
            GapType::MissingRequirement
        );
        assert_eq!(
            "contradiction".parse::<GapType>().unwrap(),
            GapType::Contradiction
        );
        assert!("invalid".parse::<GapType>().is_err());
    }

    #[test]
    fn test_parse_owner_repo_https() {
        let result = parse_owner_repo("https://github.com/forkzero/lattice.git");
        assert_eq!(
            result,
            Some(("forkzero".to_string(), "lattice".to_string()))
        );
    }

    #[test]
    fn test_parse_owner_repo_https_no_git() {
        let result = parse_owner_repo("https://github.com/forkzero/lattice");
        assert_eq!(
            result,
            Some(("forkzero".to_string(), "lattice".to_string()))
        );
    }

    #[test]
    fn test_parse_owner_repo_ssh() {
        let result = parse_owner_repo("git@github.com:forkzero/lattice.git");
        assert_eq!(
            result,
            Some(("forkzero".to_string(), "lattice".to_string()))
        );
    }

    #[test]
    fn test_parse_owner_repo_non_github() {
        let result = parse_owner_repo("https://gitlab.com/user/repo.git");
        assert_eq!(result, None);
    }

    #[test]
    fn test_refine_nonexistent_parent() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        let result = refine_requirement(
            root,
            RefineOptions {
                parent_id: "REQ-MISSING-001".to_string(),
                gap_type: GapType::Clarification,
                title: "Test".to_string(),
                description: "Test".to_string(),
                proposed: None,
                implementation_id: None,
                created_by: "test".to_string(),
                requested_by: None,
            },
        );
        assert!(result.is_err());
    }

    #[test]
    fn test_add_edge_creates_edge() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        // Create two nodes
        let req_opts = AddRequirementOptions {
            id: "REQ-EDGE-001".to_string(),
            title: "Edge target".to_string(),
            body: "Body".to_string(),
            priority: crate::types::Priority::P1,
            category: "TEST".to_string(),
            tags: None,
            derives_from: None,
            depends_on: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_requirement(root, req_opts).unwrap();

        let impl_opts = AddImplementationOptions {
            id: "IMP-EDGE-001".to_string(),
            title: "Edge source".to_string(),
            body: "Impl".to_string(),
            language: None,
            files: None,
            test_command: None,
            satisfies: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_implementation(root, impl_opts).unwrap();

        // Add edge
        let edge_opts = AddEdgeOptions {
            from_id: "IMP-EDGE-001".to_string(),
            edge_type: "reveals_gap_in".to_string(),
            to_id: "REQ-EDGE-001".to_string(),
            rationale: Some("Missing timeout spec".to_string()),
            ..Default::default()
        };
        let path = add_edge(root, edge_opts).unwrap();

        // Verify edge was persisted
        let node = load_node(&path).unwrap();
        let edges = node.edges.unwrap();
        let gaps = edges.reveals_gap_in.unwrap();
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].target, "REQ-EDGE-001");
        assert_eq!(gaps[0].version.as_deref(), Some("1.0.0"));
        assert_eq!(gaps[0].rationale.as_deref(), Some("Missing timeout spec"));
    }

    #[test]
    fn test_add_edge_upserts_existing() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        let req_opts = AddRequirementOptions {
            id: "REQ-UPS-001".to_string(),
            title: "Upsert target".to_string(),
            body: "Body".to_string(),
            priority: crate::types::Priority::P0,
            category: "TEST".to_string(),
            tags: None,
            derives_from: None,
            depends_on: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_requirement(root, req_opts).unwrap();

        let impl_opts = AddImplementationOptions {
            id: "IMP-UPS-001".to_string(),
            title: "Upsert source".to_string(),
            body: "Impl".to_string(),
            language: None,
            files: None,
            test_command: None,
            satisfies: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_implementation(root, impl_opts).unwrap();

        // Add edge first time
        add_edge(
            root,
            AddEdgeOptions {
                from_id: "IMP-UPS-001".to_string(),
                edge_type: "validates".to_string(),
                to_id: "REQ-UPS-001".to_string(),
                rationale: Some("First rationale".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        // Add same edge again with different rationale (should upsert)
        let path = add_edge(
            root,
            AddEdgeOptions {
                from_id: "IMP-UPS-001".to_string(),
                edge_type: "validates".to_string(),
                to_id: "REQ-UPS-001".to_string(),
                rationale: Some("Updated rationale".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        let node = load_node(&path).unwrap();
        let edges = node.edges.unwrap();
        let validates = edges.validates.unwrap();
        assert_eq!(validates.len(), 1); // Should not duplicate
        assert_eq!(validates[0].rationale.as_deref(), Some("Updated rationale"));
    }

    #[test]
    fn test_add_edge_invalid_type() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        let result = add_edge(
            root,
            AddEdgeOptions {
                from_id: "IMP-X".to_string(),
                edge_type: "bad_type".to_string(),
                to_id: "REQ-Y".to_string(),
                rationale: None,
                ..Default::default()
            },
        );
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Unknown edge type")
        );
    }

    #[test]
    fn test_init_already_exists_error_contains_sentinel() {
        let dir = TempDir::new().unwrap();
        init_lattice(dir.path(), false).unwrap();
        let err = init_lattice(dir.path(), false).unwrap_err();
        // This string is matched by main.rs init handler; must not silently change
        assert!(
            err.to_string().contains("already initialized"),
            "Error message must contain 'already initialized' for main.rs handler. Got: {}",
            err
        );
    }

    #[test]
    fn test_add_edge_nonexistent_target() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        let impl_opts = AddImplementationOptions {
            id: "IMP-EXIST-001".to_string(),
            title: "Exists".to_string(),
            body: "Impl".to_string(),
            language: None,
            files: None,
            test_command: None,
            satisfies: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_implementation(root, impl_opts).unwrap();

        let result = add_edge(
            root,
            AddEdgeOptions {
                from_id: "IMP-EXIST-001".to_string(),
                edge_type: "validates".to_string(),
                to_id: "NONEXISTENT".to_string(),
                rationale: None,
                ..Default::default()
            },
        );
        assert!(result.is_err());
    }

    fn evidence_fixture(root: &Path) {
        init_lattice(root, false).unwrap();
        add_source(
            root,
            AddSourceOptions {
                id: "SRC-EV-001".to_string(),
                title: "S".to_string(),
                body: "B".to_string(),
                url: None,
                citations: None,
                reliability: Reliability::Blog,
                status: Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();
        add_thesis(
            root,
            AddThesisOptions {
                id: "THX-EV-001".to_string(),
                title: "T".to_string(),
                body: "B".to_string(),
                category: crate::types::ThesisCategory::Technical,
                confidence: Some(0.8),
                supported_by: None,
                status: Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();
    }

    #[test]
    fn test_add_edge_with_evidence_round_trips_and_survives_re_add() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        evidence_fixture(root);
        let evidence = crate::types::EdgeEvidence {
            excerpt: "the quote".to_string(),
            locator: Some("p. 3".to_string()),
            inferred: true,
        };
        add_edge(
            root,
            AddEdgeOptions {
                from_id: "THX-EV-001".to_string(),
                edge_type: "supported_by".to_string(),
                to_id: "SRC-EV-001".to_string(),
                confidence: Some(crate::types::EdgeConfidence::Ambiguous),
                evidence: Some(evidence.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        // Re-adding without evidence keeps the stored evidence and confidence.
        let path = add_edge(
            root,
            AddEdgeOptions {
                from_id: "THX-EV-001".to_string(),
                edge_type: "supported_by".to_string(),
                to_id: "SRC-EV-001".to_string(),
                rationale: Some("why".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        let node = load_node(&path).unwrap();
        let edge = &node.edges.unwrap().supported_by.unwrap()[0];
        assert_eq!(edge.evidence.as_ref(), Some(&evidence));
        assert_eq!(
            edge.confidence,
            Some(crate::types::EdgeConfidence::Ambiguous)
        );
        assert_eq!(edge.rationale.as_deref(), Some("why"));
    }

    #[test]
    fn test_add_edge_rejects_evidence_on_non_evidence_edge_and_empty_excerpt() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        evidence_fixture(root);
        let ev = |excerpt: &str| {
            Some(crate::types::EdgeEvidence {
                excerpt: excerpt.to_string(),
                locator: None,
                inferred: false,
            })
        };
        let wrong_type = add_edge(
            root,
            AddEdgeOptions {
                from_id: "THX-EV-001".to_string(),
                edge_type: "extends".to_string(),
                to_id: "SRC-EV-001".to_string(),
                evidence: ev("quote"),
                ..Default::default()
            },
        );
        assert!(wrong_type.is_err());
        let empty = add_edge(
            root,
            AddEdgeOptions {
                from_id: "THX-EV-001".to_string(),
                edge_type: "supported_by".to_string(),
                to_id: "SRC-EV-001".to_string(),
                evidence: ev("  "),
                ..Default::default()
            },
        );
        assert!(empty.is_err());
    }

    #[test]
    fn test_edit_source_meta_survives_rewrite() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();
        add_source(
            root,
            AddSourceOptions {
                id: "SRC-META-001".to_string(),
                title: "A source".to_string(),
                body: "Body".to_string(),
                url: Some("https://example.org/a".to_string()),
                citations: None,
                reliability: Reliability::Blog,
                status: Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();

        // A body edit rewrites the file; the source metadata must survive it.
        let path = edit_node(
            root,
            EditNodeOptions {
                node_id: "SRC-META-001".to_string(),
                body: Some("New body".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        match load_node(&path).unwrap().meta {
            Some(NodeMeta::Source(m)) => {
                assert_eq!(m.url.as_deref(), Some("https://example.org/a"));
                assert_eq!(m.reliability, Some(Reliability::Blog));
            }
            other => panic!("source meta lost: {:?}", other),
        }

        edit_node(
            root,
            EditNodeOptions {
                node_id: "SRC-META-001".to_string(),
                url: Some("https://example.org/b".to_string()),
                reliability: Some(Reliability::Industry),
                citations: Some(vec!["A. Author 2026".to_string()]),
                ..Default::default()
            },
        )
        .unwrap();
        let node = load_node(&path).unwrap();
        assert_eq!(node.version, "1.0.2");
        match node.meta {
            Some(NodeMeta::Source(m)) => {
                assert_eq!(m.url.as_deref(), Some("https://example.org/b"));
                assert_eq!(m.reliability, Some(Reliability::Industry));
                assert_eq!(m.citations, Some(vec!["A. Author 2026".to_string()]));
            }
            other => panic!("expected source meta, got {:?}", other),
        }
    }

    #[test]
    fn test_edit_url_rejected_on_non_source() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();
        add_requirement(
            root,
            AddRequirementOptions {
                id: "REQ-META-001".to_string(),
                title: "R".to_string(),
                body: "B".to_string(),
                priority: crate::types::Priority::P1,
                category: "TEST".to_string(),
                tags: None,
                derives_from: None,
                depends_on: None,
                status: Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();
        let result = edit_node(
            root,
            EditNodeOptions {
                node_id: "REQ-META-001".to_string(),
                url: Some("https://example.org".to_string()),
                ..Default::default()
            },
        );
        assert!(result.is_err());
    }

    #[test]
    fn test_edit_node_title_and_body() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        add_requirement(
            root,
            AddRequirementOptions {
                id: "REQ-EDIT-001".to_string(),
                title: "Original".to_string(),
                body: "Original body".to_string(),
                priority: crate::types::Priority::P1,
                category: "TEST".to_string(),
                tags: None,
                derives_from: None,
                depends_on: None,
                status: crate::types::Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();

        let path = edit_node(
            root,
            EditNodeOptions {
                node_id: "REQ-EDIT-001".to_string(),
                title: Some("Updated".to_string()),
                body: Some("New body".to_string()),
                status: None,
                priority: None,
                confidence: None,
                tags: None,
                category: None,
                files: None,
                test_command: None,
                url: None,
                reliability: None,
                citations: None,
            },
        )
        .unwrap();

        let node = load_node(&path).unwrap();
        assert_eq!(node.title, "Updated");
        assert_eq!(node.body, "New body");
        assert_eq!(node.version, "1.0.1");
    }

    #[test]
    fn test_edit_node_tags_and_category() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        add_requirement(
            root,
            AddRequirementOptions {
                id: "REQ-EDIT-002".to_string(),
                title: "Tags test".to_string(),
                body: "Body".to_string(),
                priority: crate::types::Priority::P1,
                category: "OLD".to_string(),
                tags: None,
                derives_from: None,
                depends_on: None,
                status: crate::types::Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();

        let path = edit_node(
            root,
            EditNodeOptions {
                node_id: "REQ-EDIT-002".to_string(),
                title: None,
                body: None,
                status: None,
                priority: None,
                confidence: None,
                tags: Some(vec!["alpha".to_string(), "beta".to_string()]),
                category: Some("NEW".to_string()),
                files: None,
                test_command: None,
                url: None,
                reliability: None,
                citations: None,
            },
        )
        .unwrap();

        let node = load_node(&path).unwrap();
        assert_eq!(
            node.tags,
            Some(vec!["alpha".to_string(), "beta".to_string()])
        );
        assert_eq!(node.category, Some("NEW".to_string()));
        assert_eq!(node.version, "1.0.1");
    }

    #[test]
    fn test_edit_node_no_changes() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        add_requirement(
            root,
            AddRequirementOptions {
                id: "REQ-EDIT-003".to_string(),
                title: "Same".to_string(),
                body: "Same body".to_string(),
                priority: crate::types::Priority::P1,
                category: "TEST".to_string(),
                tags: None,
                derives_from: None,
                depends_on: None,
                status: crate::types::Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();

        let path = edit_node(
            root,
            EditNodeOptions {
                node_id: "REQ-EDIT-003".to_string(),
                title: None,
                body: None,
                status: None,
                priority: None,
                confidence: None,
                tags: None,
                category: None,
                files: None,
                test_command: None,
                url: None,
                reliability: None,
                citations: None,
            },
        )
        .unwrap();

        let node = load_node(&path).unwrap();
        assert_eq!(node.version, "1.0.0");
    }

    #[test]
    fn test_edit_node_priority_change() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        add_requirement(
            root,
            AddRequirementOptions {
                id: "REQ-EDIT-004".to_string(),
                title: "Priority test".to_string(),
                body: "Body".to_string(),
                priority: crate::types::Priority::P1,
                category: "TEST".to_string(),
                tags: None,
                derives_from: None,
                depends_on: None,
                status: crate::types::Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();

        let path = edit_node(
            root,
            EditNodeOptions {
                node_id: "REQ-EDIT-004".to_string(),
                title: None,
                body: None,
                status: None,
                priority: Some(crate::types::Priority::P0),
                confidence: None,
                tags: None,
                category: None,
                files: None,
                test_command: None,
                url: None,
                reliability: None,
                citations: None,
            },
        )
        .unwrap();

        let node = load_node(&path).unwrap();
        assert_eq!(node.priority, Some(crate::types::Priority::P0));
        assert_eq!(node.version, "1.0.1");
    }

    #[test]
    fn test_edit_node_priority_on_non_requirement() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        add_source(
            root,
            AddSourceOptions {
                id: "SRC-EDIT-001".to_string(),
                title: "Source".to_string(),
                body: "Body".to_string(),
                url: None,
                citations: None,
                reliability: Reliability::Unverified,
                status: crate::types::Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();

        let result = edit_node(
            root,
            EditNodeOptions {
                node_id: "SRC-EDIT-001".to_string(),
                title: None,
                body: None,
                status: None,
                priority: Some(crate::types::Priority::P0),
                confidence: None,
                tags: None,
                category: None,
                files: None,
                test_command: None,
                url: None,
                reliability: None,
                citations: None,
            },
        );
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Priority can only be set on requirement nodes")
        );
    }

    #[test]
    fn test_edit_node_files_on_implementation() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        add_implementation(
            root,
            AddImplementationOptions {
                id: "IMP-EDIT-001".to_string(),
                title: "Impl".to_string(),
                body: "Body".to_string(),
                language: Some("rust".to_string()),
                files: Some(vec!["src/old.rs".to_string()]),
                test_command: None,
                satisfies: None,
                status: crate::types::Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();

        let path = edit_node(
            root,
            EditNodeOptions {
                node_id: "IMP-EDIT-001".to_string(),
                title: None,
                body: None,
                status: None,
                priority: None,
                confidence: None,
                tags: None,
                category: None,
                files: Some(vec!["src/new.rs".to_string(), "src/lib.rs".to_string()]),
                test_command: None,
                url: None,
                reliability: None,
                citations: None,
            },
        )
        .unwrap();

        let node = load_node(&path).unwrap();
        assert_eq!(node.version, "1.0.1");
        // Verify via YAML to avoid #[serde(untagged)] round-trip issues
        let yaml = std::fs::read_to_string(&path).unwrap();
        assert!(yaml.contains("src/new.rs"), "should contain src/new.rs");
        assert!(yaml.contains("src/lib.rs"), "should contain src/lib.rs");
        assert!(!yaml.contains("src/old.rs"), "should not contain old path");
    }

    #[test]
    fn test_edit_node_test_command_on_implementation() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        add_implementation(
            root,
            AddImplementationOptions {
                id: "IMP-EDIT-002".to_string(),
                title: "Impl".to_string(),
                body: "Body".to_string(),
                language: None,
                files: None,
                test_command: Some("cargo test".to_string()),
                satisfies: None,
                status: crate::types::Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();

        let path = edit_node(
            root,
            EditNodeOptions {
                node_id: "IMP-EDIT-002".to_string(),
                title: None,
                body: None,
                status: None,
                priority: None,
                confidence: None,
                tags: None,
                category: None,
                files: None,
                test_command: Some("cargo test -- --run".to_string()),
                url: None,
                reliability: None,
                citations: None,
            },
        )
        .unwrap();

        let node = load_node(&path).unwrap();
        assert_eq!(node.version, "1.0.1");
        let yaml = std::fs::read_to_string(&path).unwrap();
        assert!(
            yaml.contains("cargo test -- --run"),
            "should contain new test command"
        );
    }

    #[test]
    fn test_edit_node_files_on_non_implementation() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        add_source(
            root,
            AddSourceOptions {
                id: "SRC-EDIT-002".to_string(),
                title: "Source".to_string(),
                body: "Body".to_string(),
                url: None,
                citations: None,
                reliability: Reliability::Unverified,
                status: crate::types::Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();

        let result = edit_node(
            root,
            EditNodeOptions {
                node_id: "SRC-EDIT-002".to_string(),
                title: None,
                body: None,
                status: None,
                priority: None,
                confidence: None,
                tags: None,
                category: None,
                files: Some(vec!["src/foo.rs".to_string()]),
                test_command: None,
                url: None,
                reliability: None,
                citations: None,
            },
        );
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Files can only be set on implementation nodes")
        );
    }

    #[test]
    fn test_remove_edge_success() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        let req_opts = AddRequirementOptions {
            id: "REQ-REM-001".to_string(),
            title: "Remove target".to_string(),
            body: "Body".to_string(),
            priority: crate::types::Priority::P1,
            category: "TEST".to_string(),
            tags: None,
            derives_from: None,
            depends_on: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_requirement(root, req_opts).unwrap();

        let impl_opts = AddImplementationOptions {
            id: "IMP-REM-001".to_string(),
            title: "Remove source".to_string(),
            body: "Impl".to_string(),
            language: None,
            files: None,
            test_command: None,
            satisfies: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_implementation(root, impl_opts).unwrap();

        // Add edge then remove it
        add_edge(
            root,
            AddEdgeOptions {
                from_id: "IMP-REM-001".to_string(),
                edge_type: "reveals_gap_in".to_string(),
                to_id: "REQ-REM-001".to_string(),
                rationale: Some("test".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        let path = remove_edge(
            root,
            RemoveEdgeOptions {
                from_id: "IMP-REM-001".to_string(),
                edge_type: "reveals_gap_in".to_string(),
                to_id: "REQ-REM-001".to_string(),
            },
        )
        .unwrap();

        let node = load_node(&path).unwrap();
        // Edge field should be None (cleaned up empty vec)
        assert!(node.edges.is_none() || node.edges.as_ref().unwrap().reveals_gap_in.is_none());
    }

    #[test]
    fn test_remove_edge_not_found() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        let impl_opts = AddImplementationOptions {
            id: "IMP-RNF-001".to_string(),
            title: "Source".to_string(),
            body: "Impl".to_string(),
            language: None,
            files: None,
            test_command: None,
            satisfies: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_implementation(root, impl_opts).unwrap();

        let result = remove_edge(
            root,
            RemoveEdgeOptions {
                from_id: "IMP-RNF-001".to_string(),
                edge_type: "reveals_gap_in".to_string(),
                to_id: "REQ-NONEXISTENT".to_string(),
            },
        );
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("No 'reveals_gap_in' edge to")
        );
    }

    #[test]
    fn test_remove_edge_invalid_type() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        let impl_opts = AddImplementationOptions {
            id: "IMP-RIT-001".to_string(),
            title: "Source".to_string(),
            body: "Impl".to_string(),
            language: None,
            files: None,
            test_command: None,
            satisfies: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_implementation(root, impl_opts).unwrap();

        let result = remove_edge(
            root,
            RemoveEdgeOptions {
                from_id: "IMP-RIT-001".to_string(),
                edge_type: "invalid_type".to_string(),
                to_id: "REQ-FOO".to_string(),
            },
        );
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Unknown edge type")
        );
    }

    #[test]
    fn test_remove_edge_preserves_other_edges() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        // Create two targets
        for id in &["REQ-RPE-001", "REQ-RPE-002"] {
            add_requirement(
                root,
                AddRequirementOptions {
                    id: id.to_string(),
                    title: format!("Target {}", id),
                    body: "Body".to_string(),
                    priority: crate::types::Priority::P1,
                    category: "TEST".to_string(),
                    tags: None,
                    derives_from: None,
                    depends_on: None,
                    status: crate::types::Status::Active,
                    created_by: "test".to_string(),
                    requested_by: None,
                },
            )
            .unwrap();
        }

        let impl_opts = AddImplementationOptions {
            id: "IMP-RPE-001".to_string(),
            title: "Source".to_string(),
            body: "Impl".to_string(),
            language: None,
            files: None,
            test_command: None,
            satisfies: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_implementation(root, impl_opts).unwrap();

        // Add two edges of same type
        for to in &["REQ-RPE-001", "REQ-RPE-002"] {
            add_edge(
                root,
                AddEdgeOptions {
                    from_id: "IMP-RPE-001".to_string(),
                    edge_type: "reveals_gap_in".to_string(),
                    to_id: to.to_string(),
                    rationale: None,
                    ..Default::default()
                },
            )
            .unwrap();
        }

        // Remove one edge
        let path = remove_edge(
            root,
            RemoveEdgeOptions {
                from_id: "IMP-RPE-001".to_string(),
                edge_type: "reveals_gap_in".to_string(),
                to_id: "REQ-RPE-001".to_string(),
            },
        )
        .unwrap();

        let node = load_node(&path).unwrap();
        let gaps = node.edges.unwrap().reveals_gap_in.unwrap();
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].target, "REQ-RPE-002");
    }

    #[test]
    fn test_replace_edge_success() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        for id in &["REQ-RPL-001", "REQ-RPL-002"] {
            add_requirement(
                root,
                AddRequirementOptions {
                    id: id.to_string(),
                    title: format!("Target {}", id),
                    body: "Body".to_string(),
                    priority: crate::types::Priority::P1,
                    category: "TEST".to_string(),
                    tags: None,
                    derives_from: None,
                    depends_on: None,
                    status: crate::types::Status::Active,
                    created_by: "test".to_string(),
                    requested_by: None,
                },
            )
            .unwrap();
        }

        let impl_opts = AddImplementationOptions {
            id: "IMP-RPL-001".to_string(),
            title: "Source".to_string(),
            body: "Impl".to_string(),
            language: None,
            files: None,
            test_command: None,
            satisfies: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_implementation(root, impl_opts).unwrap();

        add_edge(
            root,
            AddEdgeOptions {
                from_id: "IMP-RPL-001".to_string(),
                edge_type: "reveals_gap_in".to_string(),
                to_id: "REQ-RPL-001".to_string(),
                rationale: Some("original".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        let path = replace_edge(
            root,
            ReplaceEdgeOptions {
                from_id: "IMP-RPL-001".to_string(),
                edge_type: "reveals_gap_in".to_string(),
                old_to_id: "REQ-RPL-001".to_string(),
                new_to_id: "REQ-RPL-002".to_string(),
                rationale: Some("replaced".to_string()),
            },
        )
        .unwrap();

        let node = load_node(&path).unwrap();
        let gaps = node.edges.unwrap().reveals_gap_in.unwrap();
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].target, "REQ-RPL-002");
        assert_eq!(gaps[0].rationale.as_deref(), Some("replaced"));
    }

    #[test]
    fn test_replace_edge_preserves_rationale() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        for id in &["REQ-RPR-001", "REQ-RPR-002"] {
            add_requirement(
                root,
                AddRequirementOptions {
                    id: id.to_string(),
                    title: format!("Target {}", id),
                    body: "Body".to_string(),
                    priority: crate::types::Priority::P1,
                    category: "TEST".to_string(),
                    tags: None,
                    derives_from: None,
                    depends_on: None,
                    status: crate::types::Status::Active,
                    created_by: "test".to_string(),
                    requested_by: None,
                },
            )
            .unwrap();
        }

        let impl_opts = AddImplementationOptions {
            id: "IMP-RPR-001".to_string(),
            title: "Source".to_string(),
            body: "Impl".to_string(),
            language: None,
            files: None,
            test_command: None,
            satisfies: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_implementation(root, impl_opts).unwrap();

        add_edge(
            root,
            AddEdgeOptions {
                from_id: "IMP-RPR-001".to_string(),
                edge_type: "reveals_gap_in".to_string(),
                to_id: "REQ-RPR-001".to_string(),
                rationale: Some("keep this".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        // Replace without providing new rationale — should keep original
        let path = replace_edge(
            root,
            ReplaceEdgeOptions {
                from_id: "IMP-RPR-001".to_string(),
                edge_type: "reveals_gap_in".to_string(),
                old_to_id: "REQ-RPR-001".to_string(),
                new_to_id: "REQ-RPR-002".to_string(),
                rationale: None,
            },
        )
        .unwrap();

        let node = load_node(&path).unwrap();
        let gaps = node.edges.unwrap().reveals_gap_in.unwrap();
        assert_eq!(gaps[0].target, "REQ-RPR-002");
        assert_eq!(gaps[0].rationale.as_deref(), Some("keep this"));
    }

    #[test]
    fn test_replace_edge_not_found() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        let req_opts = AddRequirementOptions {
            id: "REQ-RPNF-001".to_string(),
            title: "Target".to_string(),
            body: "Body".to_string(),
            priority: crate::types::Priority::P1,
            category: "TEST".to_string(),
            tags: None,
            derives_from: None,
            depends_on: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_requirement(root, req_opts).unwrap();

        let impl_opts = AddImplementationOptions {
            id: "IMP-RPNF-001".to_string(),
            title: "Source".to_string(),
            body: "Impl".to_string(),
            language: None,
            files: None,
            test_command: None,
            satisfies: None,
            status: crate::types::Status::Active,
            created_by: "test".to_string(),
            requested_by: None,
        };
        add_implementation(root, impl_opts).unwrap();

        let result = replace_edge(
            root,
            ReplaceEdgeOptions {
                from_id: "IMP-RPNF-001".to_string(),
                edge_type: "reveals_gap_in".to_string(),
                old_to_id: "REQ-NONEXISTENT".to_string(),
                new_to_id: "REQ-RPNF-001".to_string(),
                rationale: None,
            },
        );
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("No 'reveals_gap_in' edge to")
        );
    }

    #[test]
    fn test_edit_node_re_snapshots_edges() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        // Create two requirements
        add_requirement(
            root,
            AddRequirementOptions {
                id: "REQ-SNAP-001".to_string(),
                title: "Target".to_string(),
                body: "Body".to_string(),
                priority: crate::types::Priority::P1,
                category: "TEST".to_string(),
                tags: None,
                derives_from: None,
                depends_on: None,
                status: crate::types::Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();

        add_requirement(
            root,
            AddRequirementOptions {
                id: "REQ-SNAP-002".to_string(),
                title: "Source".to_string(),
                body: "Body".to_string(),
                priority: crate::types::Priority::P1,
                category: "TEST".to_string(),
                tags: None,
                derives_from: None,
                depends_on: Some(vec!["REQ-SNAP-001".to_string()]),
                status: crate::types::Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();

        // Verify edge is at version 1.0.0
        let path = find_node_path(root, "REQ-SNAP-002").unwrap();
        let node = load_node(&path).unwrap();
        let deps = node.edges.unwrap().depends_on.unwrap();
        assert_eq!(deps[0].version.as_deref(), Some("1.0.0"));

        // Edit the target to bump its version
        edit_node(
            root,
            EditNodeOptions {
                node_id: "REQ-SNAP-001".to_string(),
                title: Some("Updated target".to_string()),
                body: None,
                status: None,
                priority: None,
                confidence: None,
                tags: None,
                category: None,
                files: None,
                test_command: None,
                url: None,
                reliability: None,
                citations: None,
            },
        )
        .unwrap();

        // Verify target is now at 1.0.1
        let target_path = find_node_path(root, "REQ-SNAP-001").unwrap();
        let target = load_node(&target_path).unwrap();
        assert_eq!(target.version, "1.0.1");

        // Now edit the source — should re-snapshot edge to 1.0.1
        edit_node(
            root,
            EditNodeOptions {
                node_id: "REQ-SNAP-002".to_string(),
                title: Some("Updated source".to_string()),
                body: None,
                status: None,
                priority: None,
                confidence: None,
                tags: None,
                category: None,
                files: None,
                test_command: None,
                url: None,
                reliability: None,
                citations: None,
            },
        )
        .unwrap();

        let path = find_node_path(root, "REQ-SNAP-002").unwrap();
        let node = load_node(&path).unwrap();
        let deps = node.edges.unwrap().depends_on.unwrap();
        assert_eq!(deps[0].version.as_deref(), Some("1.0.1"));
    }

    #[test]
    fn test_acknowledge_drift() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        add_requirement(
            root,
            AddRequirementOptions {
                id: "REQ-ACK-001".to_string(),
                title: "Target".to_string(),
                body: "Body".to_string(),
                priority: crate::types::Priority::P1,
                category: "TEST".to_string(),
                tags: None,
                derives_from: None,
                depends_on: None,
                status: crate::types::Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();

        add_requirement(
            root,
            AddRequirementOptions {
                id: "REQ-ACK-002".to_string(),
                title: "Source".to_string(),
                body: "Body".to_string(),
                priority: crate::types::Priority::P1,
                category: "TEST".to_string(),
                tags: None,
                derives_from: None,
                depends_on: Some(vec!["REQ-ACK-001".to_string()]),
                status: crate::types::Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();

        // Bump target version to create drift
        edit_node(
            root,
            EditNodeOptions {
                node_id: "REQ-ACK-001".to_string(),
                title: Some("Updated".to_string()),
                body: None,
                status: None,
                priority: None,
                confidence: None,
                tags: None,
                category: None,
                files: None,
                test_command: None,
                url: None,
                reliability: None,
                citations: None,
            },
        )
        .unwrap();

        // Verify drift exists (edge still at 1.0.0, target at 1.0.1)
        let path = find_node_path(root, "REQ-ACK-002").unwrap();
        let node = load_node(&path).unwrap();
        let deps = node.edges.unwrap().depends_on.unwrap();
        assert_eq!(deps[0].version.as_deref(), Some("1.0.0"));

        // Acknowledge drift
        acknowledge_drift(root, "REQ-ACK-002").unwrap();

        // Verify edge is now at 1.0.1
        let path = find_node_path(root, "REQ-ACK-002").unwrap();
        let node = load_node(&path).unwrap();
        let deps = node.edges.unwrap().depends_on.unwrap();
        assert_eq!(deps[0].version.as_deref(), Some("1.0.1"));

        // Verify node version was NOT bumped (acknowledge doesn't change content)
        assert_eq!(node.version, "1.0.0");
    }

    #[test]
    fn test_acknowledge_drift_no_edges() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        init_lattice(root, false).unwrap();

        add_requirement(
            root,
            AddRequirementOptions {
                id: "REQ-ACNE-001".to_string(),
                title: "No edges".to_string(),
                body: "Body".to_string(),
                priority: crate::types::Priority::P1,
                category: "TEST".to_string(),
                tags: None,
                derives_from: None,
                depends_on: None,
                status: crate::types::Status::Active,
                created_by: "test".to_string(),
                requested_by: None,
            },
        )
        .unwrap();

        let result = acknowledge_drift(root, "REQ-ACNE-001");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("has no edges"));
    }
}
