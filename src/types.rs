//! Core types for Lattice nodes and edges.
//!
//! Linked requirements: REQ-CORE-001, REQ-CORE-002

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Node type enumeration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeType {
    Source,
    Thesis,
    Requirement,
    Implementation,
    Message,
}

/// Priority levels for requirements.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Priority {
    P0,
    P1,
    P2,
}

impl std::str::FromStr for Priority {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_uppercase().as_str() {
            "P0" => Ok(Priority::P0),
            "P1" => Ok(Priority::P1),
            "P2" => Ok(Priority::P2),
            _ => Err(format!("Invalid priority: {}. Must be P0, P1, or P2", s)),
        }
    }
}

/// Node status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Draft,
    Active,
    Contested,
    Deprecated,
    Superseded,
}

impl std::str::FromStr for Status {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "draft" => Ok(Status::Draft),
            "active" => Ok(Status::Active),
            "contested" => Ok(Status::Contested),
            "deprecated" => Ok(Status::Deprecated),
            "superseded" => Ok(Status::Superseded),
            _ => Err(format!(
                "Invalid status: {}. Must be draft, active, contested, deprecated, or superseded",
                s
            )),
        }
    }
}

/// Resolution status for requirements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Resolution {
    /// Requirement is satisfied and working
    Verified,
    /// External constraint prevents implementation (implies revisit)
    Blocked,
    /// User chose to postpone (implies revisit)
    Deferred,
    /// Will not implement (no revisit)
    Wontfix,
}

/// Resolution information for a requirement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolutionInfo {
    pub status: Resolution,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub resolved_at: String,
    pub resolved_by: String,
}

/// Reliability level for sources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reliability {
    PeerReviewed,
    Industry,
    Blog,
    Unverified,
}

/// Thesis category.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThesisCategory {
    ValueProp,
    Market,
    Technical,
    Risk,
    Competitive,
}

/// How an edge came to exist (REQ-CORE-016). An absent value means asserted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeConfidence {
    /// Explicitly created with evidence (weight 1.0).
    Asserted,
    /// Derived from analysis, e.g. by an agent (weight 0.8).
    Inferred,
    /// Suspected but unconfirmed (weight 0.5); reviewed first.
    Ambiguous,
}

impl EdgeConfidence {
    pub fn weight(self) -> f64 {
        match self {
            EdgeConfidence::Asserted => 1.0,
            EdgeConfidence::Inferred => 0.8,
            EdgeConfidence::Ambiguous => 0.5,
        }
    }
}

impl std::str::FromStr for EdgeConfidence {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "asserted" => Ok(EdgeConfidence::Asserted),
            "inferred" => Ok(EdgeConfidence::Inferred),
            "ambiguous" => Ok(EdgeConfidence::Ambiguous),
            other => Err(format!(
                "Invalid confidence '{}': expected asserted, inferred or ambiguous",
                other
            )),
        }
    }
}

/// Edge types that may carry an evidence record.
pub const EVIDENCE_EDGE_TYPES: &[&str] = &["supported_by", "challenges", "validates"];

/// Where in the cited node a claim comes from (REQ-CORE-016).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeEvidence {
    /// A short verbatim excerpt from the cited node.
    pub excerpt: String,
    /// Section, page, URL fragment or file:line where the excerpt appears.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locator: Option<String>,
    /// True when the claim is the author's inference from the excerpt rather
    /// than something the source states directly.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inferred: bool,
}

/// A version-bound edge reference.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeReference {
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<EdgeConfidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<EdgeEvidence>,
    /// When the edge was first added; used to tell challenges raised since a
    /// thesis was last reviewed (REQ-CORE-019). Absent on older edges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

impl EdgeReference {
    /// The edge's confidence, treating an absent value as asserted.
    pub fn confidence_or_default(&self) -> EdgeConfidence {
        self.confidence.unwrap_or(EdgeConfidence::Asserted)
    }

    pub fn version_or_default(&self) -> &str {
        self.version.as_deref().unwrap_or("1.0.0")
    }
}

/// Edges container for different relationship types.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edges {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supported_by: Option<Vec<EdgeReference>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub derives_from: Option<Vec<EdgeReference>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<Vec<EdgeReference>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub satisfies: Option<Vec<EdgeReference>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extends: Option<Vec<EdgeReference>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reveals_gap_in: Option<Vec<EdgeReference>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub challenges: Option<Vec<EdgeReference>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validates: Option<Vec<EdgeReference>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflicts_with: Option<Vec<EdgeReference>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<Vec<EdgeReference>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rebuts: Option<Vec<EdgeReference>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concedes: Option<Vec<EdgeReference>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grounded_in: Option<Vec<EdgeReference>>,
}

/// Acceptance test for requirements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceTest {
    pub id: String,
    pub given: String,
    pub when: String,
    pub then: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification: Option<String>,
}

/// File reference for implementations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRef {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub functions: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// Source node metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub citations: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reliability: Option<Reliability>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retrieved_at: Option<String>,
}

/// A timestamped confidence change for audit trail.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfidenceEntry {
    pub value: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub updated_by: String,
    pub updated_at: String,
}

/// Thesis node metadata.
/// Note: `category` is required — this is what distinguishes ThesisMeta from other
/// variants in the untagged NodeMeta enum during deserialization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThesisMeta {
    pub category: ThesisCategory,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub confidence_history: Vec<ConfidenceEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_researched: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub research_scope: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_directive: Option<String>,
}

impl ThesisMeta {
    pub fn confidence_value(&self) -> f64 {
        self.confidence.unwrap_or(0.8)
    }
}

/// Message node metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageMeta {
    pub persona: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<Vec<String>>,
}

/// Implementation node metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImplementationMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<FileRef>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<String>,
}

/// A generic lattice node that can be any type.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LatticeNode {
    pub id: String,
    #[serde(rename = "type")]
    pub node_type: NodeType,
    pub title: String,
    pub body: String,
    pub status: Status,
    pub version: String,
    pub created_at: String,
    pub created_by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<String>,
    /// When a source or thesis was last reviewed (REQ-CORE-019). Set on
    /// creation, edit and `lattice review`; reviewing does not bump the version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_at: Option<String>,

    // Optional fields depending on node type
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<Vec<AcceptanceTest>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,

    // Resolution status (for requirements)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution: Option<ResolutionInfo>,

    // Type-specific metadata
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<NodeMeta>,

    // Edges
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edges: Option<Edges>,
}

/// Union type for node-specific metadata.
///
/// Serialized untagged. Deserialization picks the variant from the keys present
/// rather than by trial order: `ImplementationMeta` and `SourceMeta` have only
/// optional fields, so trial-order matching read every source's meta as an
/// (empty) implementation meta and silently dropped `url`, `citations` and
/// `reliability`, which were then lost on the next rewrite of the file.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum NodeMeta {
    Thesis(ThesisMeta),
    Message(MessageMeta),
    Implementation(ImplementationMeta),
    Source(SourceMeta),
}

impl<'de> Deserialize<'de> for NodeMeta {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let value = serde_json::Value::deserialize(deserializer)?;
        let has = |key: &str| value.get(key).is_some();
        let meta = if has("category") {
            NodeMeta::Thesis(serde_json::from_value(value).map_err(D::Error::custom)?)
        } else if has("persona") {
            NodeMeta::Message(serde_json::from_value(value).map_err(D::Error::custom)?)
        } else if ["url", "citations", "reliability", "retrieved_at"]
            .iter()
            .any(|k| has(k))
        {
            NodeMeta::Source(serde_json::from_value(value).map_err(D::Error::custom)?)
        } else {
            NodeMeta::Implementation(serde_json::from_value(value).map_err(D::Error::custom)?)
        };
        Ok(meta)
    }
}

impl Edges {
    /// Keep only edges that are asserted and carry an evidence excerpt; drop
    /// edge types left empty.
    pub fn retain_evidenced(&mut self) {
        for refs in [
            &mut self.supported_by,
            &mut self.derives_from,
            &mut self.depends_on,
            &mut self.satisfies,
            &mut self.extends,
            &mut self.reveals_gap_in,
            &mut self.challenges,
            &mut self.validates,
            &mut self.conflicts_with,
            &mut self.supersedes,
            &mut self.rebuts,
            &mut self.concedes,
            &mut self.grounded_in,
        ] {
            if let Some(v) = refs {
                v.retain(|e| {
                    e.evidence.is_some() && e.confidence_or_default() == EdgeConfidence::Asserted
                });
                if v.is_empty() {
                    *refs = None;
                }
            }
        }
    }

    /// Every edge with its type name, in a fixed order.
    pub fn typed_edges(&self) -> Vec<(&'static str, &Vec<EdgeReference>)> {
        [
            ("supported_by", &self.supported_by),
            ("derives_from", &self.derives_from),
            ("depends_on", &self.depends_on),
            ("satisfies", &self.satisfies),
            ("extends", &self.extends),
            ("reveals_gap_in", &self.reveals_gap_in),
            ("challenges", &self.challenges),
            ("validates", &self.validates),
            ("conflicts_with", &self.conflicts_with),
            ("supersedes", &self.supersedes),
            ("rebuts", &self.rebuts),
            ("concedes", &self.concedes),
            ("grounded_in", &self.grounded_in),
        ]
        .into_iter()
        .filter_map(|(name, refs)| refs.as_ref().map(|r| (name, r)))
        .collect()
    }
}

impl LatticeNode {
    /// Get all edge references from this node.
    pub fn all_edges(&self) -> Vec<&EdgeReference> {
        let mut refs = Vec::new();
        if let Some(edges) = &self.edges {
            if let Some(e) = &edges.supported_by {
                refs.extend(e.iter());
            }
            if let Some(e) = &edges.derives_from {
                refs.extend(e.iter());
            }
            if let Some(e) = &edges.depends_on {
                refs.extend(e.iter());
            }
            if let Some(e) = &edges.satisfies {
                refs.extend(e.iter());
            }
            if let Some(e) = &edges.extends {
                refs.extend(e.iter());
            }
            if let Some(e) = &edges.reveals_gap_in {
                refs.extend(e.iter());
            }
            if let Some(e) = &edges.challenges {
                refs.extend(e.iter());
            }
            if let Some(e) = &edges.validates {
                refs.extend(e.iter());
            }
            if let Some(e) = &edges.conflicts_with {
                refs.extend(e.iter());
            }
            if let Some(e) = &edges.supersedes {
                refs.extend(e.iter());
            }
            if let Some(e) = &edges.rebuts {
                refs.extend(e.iter());
            }
            if let Some(e) = &edges.concedes {
                refs.extend(e.iter());
            }
            if let Some(e) = &edges.grounded_in {
                refs.extend(e.iter());
            }
        }
        refs
    }
}

/// Node index type alias.
pub type NodeIndex = HashMap<String, LatticeNode>;

#[cfg(test)]
mod tests {
    use super::*;

    fn meta_from_yaml(yaml: &str) -> NodeMeta {
        serde_yaml::from_str(yaml).unwrap()
    }

    #[test]
    fn test_source_meta_keeps_url_and_reliability() {
        let meta = meta_from_yaml("url: https://example.org/a\nreliability: blog\n");
        match meta {
            NodeMeta::Source(s) => {
                assert_eq!(s.url.as_deref(), Some("https://example.org/a"));
                assert_eq!(s.reliability, Some(Reliability::Blog));
            }
            other => panic!("expected source meta, got {:?}", other),
        }
    }

    #[test]
    fn test_source_meta_round_trips_through_yaml() {
        let yaml = "url: https://example.org/a\ncitations:\n- A. Author 2026\n";
        let meta = meta_from_yaml(yaml);
        let again: NodeMeta = serde_yaml::from_str(&serde_yaml::to_string(&meta).unwrap()).unwrap();
        assert!(
            matches!(again, NodeMeta::Source(ref s) if s.citations.as_ref().map(|c| c.len()) == Some(1))
        );
    }

    #[test]
    fn test_retain_evidenced_keeps_only_asserted_edges_with_evidence() {
        let ev = Some(EdgeEvidence {
            excerpt: "q".to_string(),
            locator: None,
            inferred: false,
        });
        let mut edges = Edges {
            supported_by: Some(vec![
                EdgeReference {
                    target: "A".to_string(),
                    evidence: ev.clone(),
                    ..Default::default()
                },
                EdgeReference {
                    target: "B".to_string(),
                    evidence: ev,
                    confidence: Some(EdgeConfidence::Inferred),
                    ..Default::default()
                },
                EdgeReference {
                    target: "C".to_string(),
                    ..Default::default()
                },
            ]),
            derives_from: Some(vec![EdgeReference {
                target: "D".to_string(),
                ..Default::default()
            }]),
            ..Default::default()
        };
        edges.retain_evidenced();
        let kept: Vec<_> = edges
            .supported_by
            .unwrap()
            .into_iter()
            .map(|e| e.target)
            .collect();
        assert_eq!(kept, vec!["A"]);
        assert!(edges.derives_from.is_none());
    }

    #[test]
    fn test_edge_confidence_parse_and_weight() {
        assert_eq!(
            "Ambiguous".parse::<EdgeConfidence>(),
            Ok(EdgeConfidence::Ambiguous)
        );
        assert!("maybe".parse::<EdgeConfidence>().is_err());
        assert_eq!(EdgeConfidence::Inferred.weight(), 0.8);
        assert_eq!(
            EdgeReference::default().confidence_or_default(),
            EdgeConfidence::Asserted
        );
    }

    #[test]
    fn test_other_meta_variants_still_detected() {
        assert!(matches!(
            meta_from_yaml("category: technical\n"),
            NodeMeta::Thesis(_)
        ));
        assert!(matches!(
            meta_from_yaml("persona: cto\n"),
            NodeMeta::Message(_)
        ));
        assert!(matches!(
            meta_from_yaml("files:\n- path: src/a.rs\n"),
            NodeMeta::Implementation(_)
        ));
        assert!(matches!(meta_from_yaml("{}"), NodeMeta::Implementation(_)));
    }
}
