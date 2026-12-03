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

/// Compare two YAML values, ignoring fields that naturally differ between
/// CLI and MCP (created_at, created_by, requested_by).
fn assert_nodes_equivalent(cli_node: &serde_yaml::Value, mcp_node: &serde_yaml::Value) {
    let ignore_fields = ["created_at", "created_by", "requested_by"];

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
