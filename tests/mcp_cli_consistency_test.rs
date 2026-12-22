//! MCP/CLI consistency tests (#51).
//!
//! Each test runs the same logical operation through both the CLI (subprocess)
//! and the MCP server (via `call_tool_direct`), then asserts the resulting YAML
//! files are structurally equivalent (modulo timestamps and created_by).

use assert_cmd::Command;
use lattice::mcp::LatticeServer;
use std::path::Path;
use tempfile::TempDir;

fn init_lattice(dir: &Path) {
    Command::cargo_bin("lattice")
        .unwrap()
        .current_dir(dir)
        .args(["init"])
        .assert()
        .success();
}

fn load_node_yaml(dir: &Path, id: &str) -> serde_yaml::Value {
    let lattice_dir = dir.join(".lattice");
    for entry in walkdir::WalkDir::new(&lattice_dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .map(|ext| ext == "yaml")
                .unwrap_or(false)
        })
    {
        if let Ok(content) = std::fs::read_to_string(entry.path())
            && let Ok(val) = serde_yaml::from_str::<serde_yaml::Value>(&content)
            && val.get("id").and_then(|v| v.as_str()) == Some(id)
        {
            return val;
        }
    }
    panic!("Node {} not found in {}", id, lattice_dir.display());
}

/// Drop edge timestamps, which differ between two runs by construction.
fn strip_edge_timestamps(node: &serde_yaml::Value) -> serde_yaml::Value {
    let mut node = node.clone();
    if let Some(edges) = node.get_mut("edges").and_then(|e| e.as_mapping_mut()) {
        for (_, list) in edges.iter_mut() {
            for edge in list.as_sequence_mut().into_iter().flatten() {
                if let Some(m) = edge.as_mapping_mut() {
                    m.remove("created_at");
                }
            }
        }
    }
    node
}

/// Compare two YAML values, ignoring fields that naturally differ between
/// CLI and MCP (timestamps, created_by, requested_by).
fn assert_nodes_equivalent(cli_node: &serde_yaml::Value, mcp_node: &serde_yaml::Value) {
    let ignore_fields = ["created_at", "reviewed_at", "created_by", "requested_by"];

    let (cli_node, mcp_node) = (
        strip_edge_timestamps(cli_node),
        strip_edge_timestamps(mcp_node),
    );
    let cli_map = cli_node.as_mapping().expect("CLI node should be a mapping");
    let mcp_map = mcp_node.as_mapping().expect("MCP node should be a mapping");

    for (key, mcp_val) in mcp_map {
        let key_str = key.as_str().unwrap_or("");
        if ignore_fields.contains(&key_str) {
            continue;
        }
        let cli_val = cli_map.get(key).unwrap_or_else(|| {
            panic!(
                "CLI node missing field '{}'\nCLI: {:?}\nMCP: {:?}",
                key_str, cli_map, mcp_map
            )
        });
        assert_eq!(
            cli_val, mcp_val,
            "Field '{}' differs:\n  CLI={:?}\n  MCP={:?}",
            key_str, cli_val, mcp_val
        );
    }

    for (key, _) in cli_map {
        let key_str = key.as_str().unwrap_or("");
        if ignore_fields.contains(&key_str) {
            continue;
        }
        assert!(
            mcp_map.contains_key(key),
            "MCP node missing field '{}' that CLI produced",
            key_str
        );
    }
}

fn mcp_call(dir: &Path, tool: &str, args: serde_json::Value) -> Result<serde_json::Value, String> {
    let server = LatticeServer::new(dir.to_path_buf());
    let arguments: serde_json::Map<String, serde_json::Value> =
        serde_json::from_value(args).expect("args must be a JSON object");
    server.call_tool_direct(tool, arguments)
}

// --- Tests ---

#[test]
fn test_add_requirement_consistency() {
    let cli_dir = TempDir::new().unwrap();
    let mcp_dir = TempDir::new().unwrap();
    init_lattice(cli_dir.path());
    init_lattice(mcp_dir.path());

    // CLI path
    Command::cargo_bin("lattice")
        .unwrap()
        .current_dir(cli_dir.path())
        .args([
            "add",
            "requirement",
            "--id",
            "REQ-TEST-001",
            "--title",
            "Test requirement",
            "--body",
            "A test requirement for consistency checking",
            "--priority",
            "P1",
            "--category",
            "core",
        ])
        .assert()
        .success();

    // MCP path
    mcp_call(
        mcp_dir.path(),
        "lattice_add_requirement",
        serde_json::json!({
            "id": "REQ-TEST-001",
            "title": "Test requirement",
            "body": "A test requirement for consistency checking",
            "priority": "P1",
            "category": "core"
        }),
    )
    .expect("MCP add_requirement should succeed");

    let cli_node = load_node_yaml(cli_dir.path(), "REQ-TEST-001");
    let mcp_node = load_node_yaml(mcp_dir.path(), "REQ-TEST-001");
    assert_nodes_equivalent(&cli_node, &mcp_node);
}

#[test]
fn test_add_implementation_consistency() {
    let cli_dir = TempDir::new().unwrap();
    let mcp_dir = TempDir::new().unwrap();
    init_lattice(cli_dir.path());
    init_lattice(mcp_dir.path());

    // CLI path
    Command::cargo_bin("lattice")
        .unwrap()
        .current_dir(cli_dir.path())
        .args([
            "add",
            "implementation",
            "--id",
            "IMP-TEST-001",
            "--title",
            "Test implementation",
            "--body",
            "A test implementation for consistency",
            "--files",
            "src/main.rs,src/lib.rs",
        ])
        .assert()
        .success();

    // MCP path
    mcp_call(
        mcp_dir.path(),
        "lattice_add_implementation",
        serde_json::json!({
            "id": "IMP-TEST-001",
            "title": "Test implementation",
            "body": "A test implementation for consistency",
            "files": ["src/main.rs", "src/lib.rs"]
        }),
    )
    .expect("MCP add_implementation should succeed");

    let cli_node = load_node_yaml(cli_dir.path(), "IMP-TEST-001");
    let mcp_node = load_node_yaml(mcp_dir.path(), "IMP-TEST-001");
    assert_nodes_equivalent(&cli_node, &mcp_node);
}

#[test]
fn test_resolve_consistency() {
    let cli_dir = TempDir::new().unwrap();
    let mcp_dir = TempDir::new().unwrap();
    init_lattice(cli_dir.path());
    init_lattice(mcp_dir.path());

    // Create the same requirement in both via CLI
    for dir in [cli_dir.path(), mcp_dir.path()] {
        Command::cargo_bin("lattice")
            .unwrap()
            .current_dir(dir)
            .args([
                "add",
                "requirement",
                "--id",
                "REQ-RES-001",
                "--title",
                "Resolvable req",
                "--body",
                "Will be resolved",
                "--priority",
                "P0",
                "--category",
                "core",
            ])
            .assert()
            .success();
    }

    // CLI resolve
    Command::cargo_bin("lattice")
        .unwrap()
        .current_dir(cli_dir.path())
        .args(["resolve", "REQ-RES-001", "--verified"])
        .assert()
        .success();

    // MCP resolve
    mcp_call(
        mcp_dir.path(),
        "lattice_resolve",
        serde_json::json!({
            "id": "REQ-RES-001",
            "status": "verified"
        }),
    )
    .expect("MCP resolve should succeed");

    let cli_node = load_node_yaml(cli_dir.path(), "REQ-RES-001");
    let mcp_node = load_node_yaml(mcp_dir.path(), "REQ-RES-001");

    let cli_res = cli_node
        .get("resolution")
        .expect("CLI should have resolution");
    let mcp_res = mcp_node
        .get("resolution")
        .expect("MCP should have resolution");
    assert_eq!(
        cli_res.get("status").and_then(|v| v.as_str()),
        mcp_res.get("status").and_then(|v| v.as_str()),
        "Resolution status should match"
    );
}

#[test]
fn test_refine_consistency() {
    let cli_dir = TempDir::new().unwrap();
    let mcp_dir = TempDir::new().unwrap();
    init_lattice(cli_dir.path());
    init_lattice(mcp_dir.path());

    // Create parent requirement in both via CLI
    for dir in [cli_dir.path(), mcp_dir.path()] {
        Command::cargo_bin("lattice")
            .unwrap()
            .current_dir(dir)
            .args([
                "add",
                "requirement",
                "--id",
                "REQ-PARENT-001",
                "--title",
                "Parent requirement",
                "--body",
                "Parent for refinement test",
                "--priority",
                "P0",
                "--category",
                "core",
            ])
            .assert()
            .success();
    }

    // CLI refine
    Command::cargo_bin("lattice")
        .unwrap()
        .current_dir(cli_dir.path())
        .args([
            "refine",
            "REQ-PARENT-001",
            "--gap-type",
            "clarification",
            "--title",
            "Sub-requirement from gap",
            "--description",
            "Clarifies edge case behavior",
        ])
        .assert()
        .success();

    // MCP refine
    mcp_call(
        mcp_dir.path(),
        "lattice_refine",
        serde_json::json!({
            "parent": "REQ-PARENT-001",
            "gap_type": "clarification",
            "title": "Sub-requirement from gap",
            "description": "Clarifies edge case behavior"
        }),
    )
    .expect("MCP refine should succeed");

    let cli_sub = load_node_yaml(cli_dir.path(), "REQ-PARENT-001-A");
    let mcp_sub = load_node_yaml(mcp_dir.path(), "REQ-PARENT-001-A");
    assert_nodes_equivalent(&cli_sub, &mcp_sub);
}

// --- REQ-API-012: tools added for the lattice-first workflow ---

fn cli(dir: &Path, args: &[&str]) {
    Command::cargo_bin("lattice")
        .unwrap()
        .current_dir(dir)
        .args(args)
        .assert()
        .success();
}

/// Run `setup` in two fresh lattices, apply the same operation through the CLI
/// in one and MCP in the other, then compare the named nodes.
fn assert_cli_mcp_same(
    setup: &[&[&str]],
    cli_args: &[&str],
    tool: &str,
    mcp_args: serde_json::Value,
    compare: &[&str],
) {
    let cli_dir = TempDir::new().unwrap();
    let mcp_dir = TempDir::new().unwrap();
    for dir in [cli_dir.path(), mcp_dir.path()] {
        init_lattice(dir);
        for step in setup {
            cli(dir, step);
        }
    }
    cli(cli_dir.path(), cli_args);
    mcp_call(mcp_dir.path(), tool, mcp_args)
        .unwrap_or_else(|e| panic!("MCP {} failed: {}", tool, e));
    for id in compare {
        assert_nodes_equivalent(
            &without_timestamps(load_node_yaml(cli_dir.path(), id)),
            &without_timestamps(load_node_yaml(mcp_dir.path(), id)),
        );
    }
}

/// Drop nested timestamps that differ between any two runs (meta.verified_at).
fn without_timestamps(mut node: serde_yaml::Value) -> serde_yaml::Value {
    if let Some(meta) = node.get_mut("meta").and_then(|m| m.as_mapping_mut()) {
        meta.remove("verified_at");
    }
    node
}

const SOURCE: &[&str] = &[
    "add",
    "source",
    "--id",
    "SRC-T-001",
    "--title",
    "Source",
    "--body",
    "Evidence text",
    "--url",
    "https://example.com",
    "--reliability",
    "industry",
];
const THESIS: &[&str] = &[
    "add",
    "thesis",
    "--id",
    "THX-T-001",
    "--title",
    "Claim",
    "--body",
    "Argument",
    "--category",
    "technical",
    "--supported-by",
    "SRC-T-001",
];
const REQUIREMENT: &[&str] = &[
    "add",
    "requirement",
    "--id",
    "REQ-T-001",
    "--title",
    "Req",
    "--body",
    "Must do X",
    "--priority",
    "P1",
    "--category",
    "core",
];
const IMPLEMENTATION: &[&str] = &[
    "add",
    "implementation",
    "--id",
    "IMP-T-001",
    "--title",
    "Impl",
    "--body",
    "Does X",
];

#[test]
fn test_add_source_consistency() {
    assert_cli_mcp_same(
        &[],
        SOURCE,
        "lattice_add_source",
        serde_json::json!({
            "id": "SRC-T-001", "title": "Source", "body": "Evidence text",
            "url": "https://example.com", "reliability": "industry"
        }),
        &["SRC-T-001"],
    );
}

#[test]
fn test_add_thesis_consistency() {
    assert_cli_mcp_same(
        &[SOURCE],
        THESIS,
        "lattice_add_thesis",
        serde_json::json!({
            "id": "THX-T-001", "title": "Claim", "body": "Argument",
            "category": "technical", "supported_by": ["SRC-T-001"]
        }),
        &["THX-T-001"],
    );
}

#[test]
fn test_add_edge_consistency() {
    // MCP edges default to inferred (agent-created, REQ-CORE-016); the CLI
    // states it explicitly so both write the same edge.
    assert_cli_mcp_same(
        &[SOURCE, THESIS, REQUIREMENT],
        &[
            "add",
            "edge",
            "--from",
            "REQ-T-001",
            "--edge-type",
            "derives_from",
            "--to",
            "THX-T-001",
            "--rationale",
            "Spec follows from the claim",
            "--confidence",
            "inferred",
        ],
        "lattice_add_edge",
        serde_json::json!({
            "from": "REQ-T-001", "edge_type": "derives_from", "to": "THX-T-001",
            "rationale": "Spec follows from the claim"
        }),
        &["REQ-T-001"],
    );
}

#[test]
fn test_add_evidence_edge_consistency() {
    assert_cli_mcp_same(
        &[SOURCE, THESIS],
        &[
            "add",
            "edge",
            "--from",
            "THX-T-001",
            "--edge-type",
            "supported_by",
            "--to",
            "SRC-T-001",
            "--confidence",
            "asserted",
            "--evidence-excerpt",
            "the exact quote",
            "--evidence-locator",
            "section 2",
            "--inferred",
        ],
        "lattice_add_edge",
        serde_json::json!({
            "from": "THX-T-001", "edge_type": "supported_by", "to": "SRC-T-001",
            "confidence": "asserted", "evidence_excerpt": "the exact quote",
            "evidence_locator": "section 2", "inferred": true
        }),
        &["THX-T-001"],
    );
}

#[test]
fn test_edit_replace_consistency() {
    assert_cli_mcp_same(
        &[REQUIREMENT],
        &[
            "edit",
            "REQ-T-001",
            "--replace",
            "do X",
            "do Y",
            "--priority",
            "P0",
        ],
        "lattice_edit",
        serde_json::json!({
            "id": "REQ-T-001", "replace": {"old": "do X", "new": "do Y"}, "priority": "P0"
        }),
        &["REQ-T-001"],
    );
}

#[test]
fn test_verify_consistency() {
    assert_cli_mcp_same(
        &[REQUIREMENT, IMPLEMENTATION],
        &[
            "verify",
            "IMP-T-001",
            "satisfies",
            "REQ-T-001",
            "--tests-pass",
            "--coverage",
            "0.8",
        ],
        "lattice_verify",
        serde_json::json!({
            "implementation": "IMP-T-001", "requirement": "REQ-T-001",
            "tests_pass": true, "coverage": 0.8
        }),
        &["IMP-T-001"],
    );
}

/// Every command in the CLI catalog (`lattice --json`) must have an MCP tool,
/// or be listed here with the reason it has none. A new CLI command therefore
/// fails this test until it is exposed or explicitly excluded (REQ-API-012).
#[test]
fn test_mcp_tools_cover_cli_catalog() {
    const NOT_EXPOSED: &[(&str, &str)] = &[
        ("init", "project setup, run once by a human"),
        ("update", "replaces the binary"),
        ("help", "the MCP tool list is the help"),
        ("export", "writes human-facing documents and sites"),
        (
            "diff",
            "git-history review; not part of the lattice-first workflow",
        ),
        (
            "push",
            "sends the lattice to a remote API with credentials; left to humans and CI",
        ),
        (
            "capture show",
            "capture list already returns every nomination field",
        ),
        (
            "capture accept",
            "a human materializes nominations (REQ-CAPTURE-005)",
        ),
        (
            "capture reject",
            "a human decides on nominations (REQ-CAPTURE-005)",
        ),
        ("capture gate", "pre-push hook step for humans"),
        ("capture install-hooks", "project setup"),
    ];

    let output = Command::cargo_bin("lattice")
        .unwrap()
        .arg("--json")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json_start = stdout.find('{').expect("catalog JSON on stdout");
    let catalog: serde_json::Value = serde_json::from_str(&stdout[json_start..]).unwrap();
    let tools = lattice::mcp::tool_names();

    let mut missing = Vec::new();
    for cmd in catalog["commands"].as_array().unwrap() {
        let name = cmd["name"].as_str().unwrap();
        if NOT_EXPOSED.iter().any(|(n, _)| *n == name) {
            continue;
        }
        let tool = format!("lattice_{}", name.replace([' ', '-'], "_"));
        if !tools.contains(&tool) {
            missing.push(format!("{} (expected {})", name, tool));
        }
    }
    assert!(
        missing.is_empty(),
        "CLI commands with no MCP tool: {:?}",
        missing
    );
}

/// Read-only analysis tools must return exactly what the CLI prints as JSON,
/// since both now come from `lattice::health` (REQ-API-012-A).
#[test]
fn test_read_only_json_tools_match_cli() {
    let dir = TempDir::new().unwrap();
    init_lattice(dir.path());
    cli(dir.path(), SOURCE);
    cli(dir.path(), THESIS);
    cli(dir.path(), REQUIREMENT);
    cli(dir.path(), &["edit", "THX-T-001", "--status", "contested"]);

    cli(
        dir.path(),
        &[
            "add",
            "edge",
            "--from",
            "THX-T-001",
            "--edge-type",
            "supported_by",
            "--to",
            "SRC-T-001",
            "--evidence-excerpt",
            "a quote",
        ],
    );

    for (cli_args, tool, args) in [
        (
            vec!["context", "REQ-T-001", "-f", "json"],
            "lattice_context",
            serde_json::json!({"id": "REQ-T-001"}),
        ),
        (
            vec!["context", "REQ-T-001", "--budget", "40", "-f", "json"],
            "lattice_context",
            serde_json::json!({"id": "REQ-T-001", "budget": 40}),
        ),
        (
            vec!["health", "--strict", "-f", "json"],
            "lattice_health",
            serde_json::json!({"strict": true}),
        ),
        (
            vec!["assess", "-f", "json"],
            "lattice_assess",
            serde_json::json!({}),
        ),
        (
            vec!["freshness", "-f", "json"],
            "lattice_freshness",
            serde_json::json!({}),
        ),
    ] {
        let output = Command::cargo_bin("lattice")
            .unwrap()
            .current_dir(dir.path())
            .args(&cli_args)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let start = stdout.find('{').expect("JSON on stdout");
        let from_cli: serde_json::Value = serde_json::from_str(&stdout[start..]).unwrap();
        let from_mcp = mcp_call(dir.path(), tool, args).unwrap();
        assert_eq!(
            from_cli, from_mcp,
            "{} differs from CLI {:?}",
            tool, cli_args
        );
    }
}
