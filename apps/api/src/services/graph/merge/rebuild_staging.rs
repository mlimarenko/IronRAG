use std::collections::{BTreeSet, HashMap, HashSet};

use uuid::Uuid;

use super::persistence::{
    ExistingNodeState, build_entity_key_index, entity_node_input, partition_relations,
    relation_endpoint_input,
};
use super::{GraphMergeScope, MergeChunkInput, merge_graph_quality_metadata};
use crate::{
    domains::graph_quality::ExtractionRecoverySummary,
    infra::repositories::{self, ChunkRow, DocumentRow},
    services::graph::error::GraphServiceError,
    services::graph::quality_guard::GraphQualityGuardService,
};

const STAGED_NODE_INSERT_BATCH_SIZE: usize = 2_000;
const STAGED_EDGE_INSERT_BATCH_SIZE: usize = 5_000;

struct StagedNode {
    id: Uuid,
    label: String,
    node_type: String,
    document_id: Option<Uuid>,
    aliases_json: serde_json::Value,
    summary: Option<String>,
    metadata_json: serde_json::Value,
    support_count: i32,
}

struct StagedEdge {
    id: Uuid,
    from_node_id: Uuid,
    to_node_id: Uuid,
    relation_type: String,
    summary: Option<String>,
    weight: Option<f64>,
    support_count: i32,
    metadata_json: serde_json::Value,
}

/// Outputs emitted by staging one chunk during a whole-library graph rebuild.
pub(crate) struct StagedChunkOutputs {
    pub(crate) evidence_targets: Vec<repositories::GraphEvidenceTarget>,
    pub(crate) filtered_artifacts: Vec<repositories::RuntimeGraphFilteredArtifactOwnedInput>,
}

/// In-memory accumulator for unique nodes and edges of a fresh whole-library
/// projection build before batched insert.
pub(crate) struct RebuildGraphStaging {
    library_id: Uuid,
    projection_version: i64,
    nodes: HashMap<String, StagedNode>,
    edges: HashMap<String, StagedEdge>,
    node_evidence_counts: HashMap<Uuid, i32>,
    edge_evidence_counts: HashMap<Uuid, i32>,
}

impl RebuildGraphStaging {
    #[must_use]
    pub(crate) fn new(library_id: Uuid, projection_version: i64) -> Self {
        Self {
            library_id,
            projection_version,
            nodes: HashMap::new(),
            edges: HashMap::new(),
            node_evidence_counts: HashMap::new(),
            edge_evidence_counts: HashMap::new(),
        }
    }

    #[must_use]
    pub(crate) fn stage_chunk(
        &mut self,
        graph_quality_guard: &GraphQualityGuardService,
        scope: &GraphMergeScope,
        input: MergeChunkInput<'_>,
    ) -> StagedChunkOutputs {
        let MergeChunkInput { document, chunk, candidates, extraction_recovery } = input;
        let entity_key_index = build_entity_key_index(candidates);

        let document_key = format!("document:{}", document.id);
        let document_node_id = self.upsert_document_node(document, &document_key);
        let mut evidence_targets = vec![repositories::GraphEvidenceTarget {
            target_kind: "node",
            target_id: document_node_id,
            evidence_context_key: "document_node",
        }];

        let chunk_entity_ids = self.stage_entity_nodes_and_mentions(
            document,
            chunk,
            candidates,
            &entity_key_index,
            &document_key,
            document_node_id,
            extraction_recovery,
            &mut evidence_targets,
        );

        let relations = partition_relations(graph_quality_guard, &entity_key_index, candidates);
        let filtered_artifacts = relations
            .filtered
            .iter()
            .map(|filtered| {
                filtered_artifact_input(graph_quality_guard, scope, document, chunk, filtered)
            })
            .collect();

        self.stage_relation_endpoints(&relations.admitted, &chunk_entity_ids, extraction_recovery);
        self.stage_admitted_relations(
            &relations.admitted,
            extraction_recovery,
            &mut evidence_targets,
        );

        let mut seen_targets = HashSet::with_capacity(evidence_targets.len());
        evidence_targets.retain(|target| {
            seen_targets.insert((target.target_kind, target.target_id, target.evidence_context_key))
        });
        for target in &evidence_targets {
            match target.target_kind {
                "node" => {
                    let count = self.node_evidence_counts.entry(target.target_id).or_insert(0);
                    *count = count.saturating_add(1);
                }
                "edge" => {
                    let count = self.edge_evidence_counts.entry(target.target_id).or_insert(0);
                    *count = count.saturating_add(1);
                }
                _ => {}
            }
        }

        StagedChunkOutputs { evidence_targets, filtered_artifacts }
    }

    /// Flushes all staged nodes and edges into PostgreSQL in key order.
    ///
    /// Nodes are flushed and dropped before edges so endpoint foreign keys are
    /// satisfied without `ON CONFLICT` probes.
    ///
    /// # Errors
    /// Returns any database error raised while inserting staged nodes or edges.
    pub(crate) async fn flush_to_connection(
        self,
        connection: &mut sqlx::PgConnection,
    ) -> Result<(), GraphServiceError> {
        let library_id = self.library_id;
        let projection_version = self.projection_version;
        let node_evidence_counts = self.node_evidence_counts;
        let edge_evidence_counts = self.edge_evidence_counts;

        let mut nodes: Vec<(String, StagedNode)> = self.nodes.into_iter().collect();
        nodes.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        let node_count = nodes.len();
        let mut node_iter = nodes.into_iter().map(|(identity_key, node)| {
            repositories::RuntimeGraphStagedNodeInsert {
                id: node.id,
                identity_key,
                label: node.label,
                node_type: node.node_type,
                document_id: node.document_id,
                aliases_json: node.aliases_json,
                summary: node.summary,
                metadata_json: node.metadata_json,
                support_count: node_evidence_counts.get(&node.id).copied().unwrap_or(0),
            }
        });
        loop {
            let batch: Vec<_> = node_iter.by_ref().take(STAGED_NODE_INSERT_BATCH_SIZE).collect();
            if batch.is_empty() {
                break;
            }
            repositories::bulk_insert_runtime_graph_nodes_with_ids_with_executor(
                &mut *connection,
                library_id,
                projection_version,
                &batch,
            )
            .await?;
        }

        let mut edges: Vec<(String, StagedEdge)> = self.edges.into_iter().collect();
        edges.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        let edge_count = edges.len();
        let mut edge_iter = edges.into_iter().map(|(identity_key, edge)| {
            repositories::RuntimeGraphStagedEdgeInsert {
                id: edge.id,
                from_node_id: edge.from_node_id,
                to_node_id: edge.to_node_id,
                relation_type: edge.relation_type,
                identity_key,
                summary: edge.summary,
                weight: edge.weight,
                support_count: edge_evidence_counts.get(&edge.id).copied().unwrap_or(0),
                metadata_json: edge.metadata_json,
            }
        });
        loop {
            let batch: Vec<_> = edge_iter.by_ref().take(STAGED_EDGE_INSERT_BATCH_SIZE).collect();
            if batch.is_empty() {
                break;
            }
            repositories::bulk_insert_runtime_graph_edges_with_ids_with_executor(
                &mut *connection,
                library_id,
                projection_version,
                &batch,
            )
            .await?;
        }

        tracing::info!(
            %library_id,
            nodes = node_count,
            edges = edge_count,
            "runtime graph rebuild staged flush complete"
        );
        Ok(())
    }

    fn upsert_document_node(&mut self, document: &DocumentRow, identity_key: &str) -> Uuid {
        let label = document
            .title
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(&document.external_key);
        let support_count = self.nodes.get(identity_key).map_or(1, |row| row.support_count.max(1));
        self.upsert_node(
            repositories::RuntimeGraphNodeUpsertInput {
                identity_key: identity_key.to_string(),
                label: label.to_string(),
                node_type: "document".to_string(),
                aliases_json: serde_json::json!([label, document.external_key.clone()]),
                summary: Some("Source document node".to_string()),
                metadata_json: serde_json::json!({
                    "document_id": document.id,
                    "mime_type": document.mime_type,
                }),
                support_count,
            },
            Some(document.id),
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors chunk entity and mention-edge persistence without allocating an intermediate batch"
    )]
    fn stage_entity_nodes_and_mentions(
        &mut self,
        _document: &DocumentRow,
        chunk: &ChunkRow,
        candidates: &crate::services::graph::extract::GraphExtractionCandidateSet,
        entity_key_index: &crate::services::graph::identity::GraphLabelNodeTypeIndex,
        document_key: &str,
        document_node_id: Uuid,
        extraction_recovery: Option<&ExtractionRecoverySummary>,
        evidence_targets: &mut Vec<repositories::GraphEvidenceTarget>,
    ) -> HashMap<String, Uuid> {
        let mut identity_keys = Vec::with_capacity(candidates.entities.len());
        let mut chunk_entity_ids = HashMap::with_capacity(candidates.entities.len());

        for entity in &candidates.entities {
            let identity_key = entity_key_index.node_identity_key_for_label(&entity.label);
            identity_keys.push(identity_key.clone());
            if chunk_entity_ids.contains_key(&identity_key) {
                continue;
            }
            let input = entity_node_input(
                entity,
                chunk,
                &identity_key,
                existing_node_state(&self.nodes, &identity_key),
                extraction_recovery,
            );
            let node_id = self.upsert_node(input, None);
            chunk_entity_ids.insert(identity_key, node_id);
        }

        for key in &identity_keys {
            let Some(&entity_node_id) = chunk_entity_ids.get(key) else {
                continue;
            };
            evidence_targets.push(repositories::GraphEvidenceTarget {
                target_kind: "node",
                target_id: entity_node_id,
                evidence_context_key: "entity_node",
            });
            if let Some(edge_id) = self.upsert_edge(
                document_key,
                key,
                document_node_id,
                entity_node_id,
                "mentions",
                Some("Document mentions extracted entity"),
                extraction_recovery,
            ) {
                evidence_targets.push(repositories::GraphEvidenceTarget {
                    target_kind: "edge",
                    target_id: edge_id,
                    evidence_context_key: "document_mentions_edge",
                });
            }
        }

        chunk_entity_ids
    }

    fn stage_relation_endpoints(
        &mut self,
        admitted: &[super::AdmittedRelation<'_>],
        chunk_entity_ids: &HashMap<String, Uuid>,
        extraction_recovery: Option<&ExtractionRecoverySummary>,
    ) {
        let mut seen_keys = BTreeSet::new();
        for relation in admitted {
            for (key, label) in [
                (relation.source_key.as_str(), relation.relation.source_label.as_str()),
                (relation.target_key.as_str(), relation.relation.target_label.as_str()),
            ] {
                if !chunk_entity_ids.contains_key(key) && seen_keys.insert(key.to_string()) {
                    let input = relation_endpoint_input(
                        key,
                        label,
                        existing_node_state(&self.nodes, key),
                        extraction_recovery,
                    );
                    self.upsert_node(input, None);
                }
            }
        }
    }

    fn stage_admitted_relations(
        &mut self,
        admitted: &[super::AdmittedRelation<'_>],
        extraction_recovery: Option<&ExtractionRecoverySummary>,
        evidence_targets: &mut Vec<repositories::GraphEvidenceTarget>,
    ) {
        for relation in admitted {
            let (Some(source_node_id), Some(target_node_id)) = (
                self.nodes.get(&relation.source_key).map(|node| node.id),
                self.nodes.get(&relation.target_key).map(|node| node.id),
            ) else {
                continue;
            };
            evidence_targets.push(repositories::GraphEvidenceTarget {
                target_kind: "node",
                target_id: source_node_id,
                evidence_context_key: "relation_source_node",
            });
            evidence_targets.push(repositories::GraphEvidenceTarget {
                target_kind: "node",
                target_id: target_node_id,
                evidence_context_key: "relation_target_node",
            });
            if let Some(edge_id) = self.upsert_edge(
                &relation.source_key,
                &relation.target_key,
                source_node_id,
                target_node_id,
                &relation.relation.relation_type,
                relation.relation.summary.as_deref(),
                extraction_recovery,
            ) {
                evidence_targets.push(repositories::GraphEvidenceTarget {
                    target_kind: "edge",
                    target_id: edge_id,
                    evidence_context_key: "relation_edge",
                });
            }
        }
    }

    fn upsert_node(
        &mut self,
        input: repositories::RuntimeGraphNodeUpsertInput,
        document_id: Option<Uuid>,
    ) -> Uuid {
        let safe_document_id = if input.node_type == "document" { document_id } else { None };
        if let Some(existing) = self.nodes.get_mut(&input.identity_key) {
            existing.label = input.label;
            existing.node_type = input.node_type;
            existing.document_id = safe_document_id;
            existing.aliases_json = input.aliases_json;
            existing.summary = preferred_node_summary(existing.summary.take(), input.summary);
            existing.metadata_json = input.metadata_json;
            existing.support_count = input.support_count;
            return existing.id;
        }
        let id = Uuid::now_v7();
        self.nodes.insert(
            input.identity_key,
            StagedNode {
                id,
                label: input.label,
                node_type: input.node_type,
                document_id: safe_document_id,
                aliases_json: input.aliases_json,
                summary: input.summary,
                metadata_json: input.metadata_json,
                support_count: input.support_count,
            },
        );
        id
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors planned edge fold and upsert semantics cleanly"
    )]
    fn upsert_edge(
        &mut self,
        from_key: &str,
        to_key: &str,
        from_node_id: Uuid,
        to_node_id: Uuid,
        raw_relation_type: &str,
        summary: Option<&str>,
        extraction_recovery: Option<&ExtractionRecoverySummary>,
    ) -> Option<Uuid> {
        let normalized_relation_type =
            crate::services::graph::identity::normalize_relation_type(raw_relation_type);
        if normalized_relation_type.is_empty() {
            return None;
        }
        let identity_key = crate::services::graph::identity::graph_edge_identity_key(
            from_key,
            &normalized_relation_type,
            to_key,
        );
        if let Some(existing) = self.edges.get_mut(&identity_key) {
            existing.from_node_id = from_node_id;
            existing.to_node_id = to_node_id;
            existing.relation_type = normalized_relation_type;
            existing.summary = summary.map(str::to_string);
            existing.weight = None;
            existing.support_count = existing.support_count.max(1);
            existing.metadata_json = merge_graph_quality_metadata(
                Some(&existing.metadata_json),
                extraction_recovery,
                summary,
            );
            return Some(existing.id);
        }
        let id = Uuid::now_v7();
        let metadata_json = merge_graph_quality_metadata(None, extraction_recovery, summary);
        self.edges.insert(
            identity_key,
            StagedEdge {
                id,
                from_node_id,
                to_node_id,
                relation_type: normalized_relation_type,
                summary: summary.map(str::to_string),
                weight: None,
                support_count: 1,
                metadata_json,
            },
        );
        Some(id)
    }
}

fn existing_node_state<'a>(
    nodes: &'a HashMap<String, StagedNode>,
    identity_key: &str,
) -> Option<ExistingNodeState<'a>> {
    nodes.get(identity_key).map(|node| ExistingNodeState {
        metadata_json: &node.metadata_json,
        support_count: node.support_count,
    })
}

fn preferred_node_summary(existing: Option<String>, incoming: Option<String>) -> Option<String> {
    match incoming {
        Some(next) if !next.is_empty() => {
            let keep_existing = existing.as_deref().is_some_and(|prev| {
                !prev.is_empty() && next.chars().count() <= prev.chars().count()
            });
            if keep_existing { existing } else { Some(next) }
        }
        _ => existing,
    }
}

fn filtered_artifact_input(
    graph_quality_guard: &GraphQualityGuardService,
    scope: &GraphMergeScope,
    document: &DocumentRow,
    chunk: &ChunkRow,
    filtered: &super::FilteredRelation<'_>,
) -> repositories::RuntimeGraphFilteredArtifactOwnedInput {
    let relation = filtered.relation;
    repositories::RuntimeGraphFilteredArtifactOwnedInput {
        ingestion_run_id: scope.activated_by_attempt_id,
        revision_id: scope.revision_id,
        target_kind: "edge".to_string(),
        candidate_key: crate::services::graph::identity::graph_edge_identity_key(
            &filtered.source_key,
            &relation.relation_type,
            &filtered.target_key,
        ),
        source_node_key: Some(filtered.source_key.clone()),
        target_node_key: Some(filtered.target_key.clone()),
        relation_type: Some(graph_quality_guard.normalized_relation_type(&relation.relation_type)),
        filter_reason: filtered.reason_label.to_string(),
        summary: relation.summary.clone(),
        metadata_json: serde_json::json!({
            "document_id": document.id,
            "chunk_id": chunk.id,
            "source_label": &relation.source_label,
            "target_label": &relation.target_label,
            "raw_relation_type": &relation.relation_type,
            "source_file_name": &document.external_key,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::graph_quality::{ExtractionOutcomeStatus, ExtractionRecoverySummary};
    use crate::domains::runtime_graph::RuntimeNodeType;
    use crate::services::graph::extract::{
        GraphEntityCandidate, GraphExtractionCandidateSet, GraphRelationCandidate,
    };
    use ironrag_contracts::Timestamp;

    fn sample_document(library_id: Uuid, document_id: Uuid) -> DocumentRow {
        DocumentRow {
            id: document_id,
            library_id,
            source_id: None,
            external_key: "docs/alpha.md".to_string(),
            title: Some("Alpha Guide".to_string()),
            mime_type: Some("text/markdown".to_string()),
            checksum: None,
            active_revision_id: None,
            document_state: "active".to_string(),
            mutation_kind: None,
            mutation_status: None,
            deleted_at: None,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        }
    }

    fn sample_chunk(library_id: Uuid, document_id: Uuid, ordinal: i32, content: &str) -> ChunkRow {
        ChunkRow {
            id: Uuid::now_v7(),
            document_id,
            library_id,
            ordinal,
            content: content.to_string(),
            token_count: Some(12),
            metadata_json: serde_json::json!({}),
            created_at: Timestamp::now(),
        }
    }

    #[test]
    fn staged_chunks_deduplicate_nodes_and_edges_with_stable_ids_and_richer_summary() {
        let library_id = Uuid::now_v7();
        let document_id = Uuid::now_v7();
        let revision_id = Uuid::now_v7();
        let document = sample_document(library_id, document_id);
        let scope = GraphMergeScope::new(library_id, 7).with_lifecycle(Some(revision_id), None);
        let guard = GraphQualityGuardService::default();
        let mut staging = RebuildGraphStaging::new(library_id, 7);

        let chunk_one = sample_chunk(library_id, document_id, 0, "Gateway connects to Auth.");
        let recovery_one = ExtractionRecoverySummary {
            status: ExtractionOutcomeStatus::Recovered,
            second_pass_applied: false,
            warning: None,
        };
        let candidates_one = GraphExtractionCandidateSet {
            entities: vec![
                GraphEntityCandidate {
                    label: "Gateway".to_string(),
                    node_type: RuntimeNodeType::Entity,
                    sub_type: None,
                    aliases: vec![],
                    summary: Some("Detailed edge gateway component handling TLS.".to_string()),
                },
                GraphEntityCandidate {
                    label: "Auth".to_string(),
                    node_type: RuntimeNodeType::Entity,
                    sub_type: None,
                    aliases: vec![],
                    summary: None,
                },
            ],
            relations: vec![GraphRelationCandidate {
                source_label: "Gateway".to_string(),
                target_label: "Auth".to_string(),
                relation_type: "calls".to_string(),
                summary: Some("First pass call".to_string()),
            }],
        };

        let out_one = staging.stage_chunk(
            &guard,
            &scope,
            MergeChunkInput {
                document: &document,
                chunk: &chunk_one,
                candidates: &candidates_one,
                extraction_recovery: Some(&recovery_one),
            },
        );

        let chunk_two = sample_chunk(library_id, document_id, 1, "Gateway still calls Auth.");
        let recovery_two = ExtractionRecoverySummary {
            status: ExtractionOutcomeStatus::Clean,
            second_pass_applied: true,
            warning: None,
        };
        let candidates_two = GraphExtractionCandidateSet {
            entities: vec![
                GraphEntityCandidate {
                    label: "Gateway".to_string(),
                    node_type: RuntimeNodeType::Entity,
                    sub_type: Some("service".to_string()),
                    aliases: vec!["GW".to_string()],
                    summary: Some("Short summary".to_string()),
                },
                GraphEntityCandidate {
                    label: "Auth".to_string(),
                    node_type: RuntimeNodeType::Entity,
                    sub_type: None,
                    aliases: vec![],
                    summary: None,
                },
            ],
            relations: vec![GraphRelationCandidate {
                source_label: "Gateway".to_string(),
                target_label: "Auth".to_string(),
                relation_type: "calls".to_string(),
                summary: Some("Second pass call".to_string()),
            }],
        };

        let out_two = staging.stage_chunk(
            &guard,
            &scope,
            MergeChunkInput {
                document: &document,
                chunk: &chunk_two,
                candidates: &candidates_two,
                extraction_recovery: Some(&recovery_two),
            },
        );

        assert_eq!(staging.nodes.len(), 3);
        assert_eq!(staging.edges.len(), 3);

        let gateway = staging.nodes.get("entity:gateway").expect("gateway staged");
        assert_eq!(
            gateway.summary.as_deref(),
            Some("Detailed edge gateway component handling TLS.")
        );
        assert_eq!(gateway.metadata_json["sub_type"], serde_json::json!("service"));
        assert_eq!(gateway.metadata_json["has_recovered_support"], serde_json::json!(true));
        assert_eq!(gateway.metadata_json["second_pass_applied"], serde_json::json!(true));
        assert_eq!(
            gateway.metadata_json["summary_fragments"],
            serde_json::json!(["Detailed edge gateway component handling TLS.", "Short summary"])
        );

        let edge = staging.edges.get("entity:gateway--calls--entity:auth").expect("edge staged");
        assert_eq!(edge.summary.as_deref(), Some("Second pass call"));
        assert_eq!(
            edge.metadata_json["summary_fragments"],
            serde_json::json!(["First pass call", "Second pass call"])
        );

        let edge_target_one = out_one
            .evidence_targets
            .iter()
            .find(|target| target.evidence_context_key == "relation_edge")
            .map(|target| target.target_id);
        let edge_target_two = out_two
            .evidence_targets
            .iter()
            .find(|target| target.evidence_context_key == "relation_edge")
            .map(|target| target.target_id);
        assert_eq!(edge_target_one, Some(edge.id));
        assert_eq!(edge_target_two, Some(edge.id));
    }

    #[test]
    fn staged_chunk_skips_entity_overwrite_by_endpoints_and_collects_filtered_relations() {
        let library_id = Uuid::now_v7();
        let document_id = Uuid::now_v7();
        let document = sample_document(library_id, document_id);
        let chunk = sample_chunk(library_id, document_id, 0, "Alpha connects to Alpha and Beta.");
        let scope = GraphMergeScope::new(library_id, 2);
        let guard = GraphQualityGuardService::default();
        let mut staging = RebuildGraphStaging::new(library_id, 2);

        let candidates = GraphExtractionCandidateSet {
            entities: vec![GraphEntityCandidate {
                label: "Alpha".to_string(),
                node_type: RuntimeNodeType::Entity,
                sub_type: None,
                aliases: vec![],
                summary: Some("Primary entity summary".to_string()),
            }],
            relations: vec![
                GraphRelationCandidate {
                    source_label: "Alpha".to_string(),
                    target_label: "Alpha".to_string(),
                    relation_type: "self_loop".to_string(),
                    summary: Some("Should be filtered".to_string()),
                },
                GraphRelationCandidate {
                    source_label: "Alpha".to_string(),
                    target_label: "Beta".to_string(),
                    relation_type: "links".to_string(),
                    summary: Some("Links Alpha and Beta".to_string()),
                },
            ],
        };

        let outputs = staging.stage_chunk(
            &guard,
            &scope,
            MergeChunkInput {
                document: &document,
                chunk: &chunk,
                candidates: &candidates,
                extraction_recovery: None,
            },
        );

        assert_eq!(outputs.filtered_artifacts.len(), 1);
        assert_eq!(outputs.filtered_artifacts[0].filter_reason, "degenerate_self_loop");
        assert!(staging.edges.contains_key("entity:alpha--links--entity:beta"));
        assert!(!staging.edges.contains_key("entity:alpha--self_loop--entity:alpha"));

        let alpha = staging.nodes.get("entity:alpha").expect("alpha staged");
        assert_eq!(alpha.summary.as_deref(), Some("Primary entity summary"));
        assert_eq!(
            alpha.metadata_json["summary_fragments"],
            serde_json::json!(["Primary entity summary"])
        );
        assert!(staging.nodes.contains_key("entity:beta"));
    }

    #[test]
    fn staged_document_node_sets_document_id_while_entity_nodes_keep_none() {
        let library_id = Uuid::now_v7();
        let document_id = Uuid::now_v7();
        let document = sample_document(library_id, document_id);
        let chunk = sample_chunk(library_id, document_id, 0, "Worker processes Queue.");
        let scope = GraphMergeScope::new(library_id, 5);
        let guard = GraphQualityGuardService::default();
        let mut staging = RebuildGraphStaging::new(library_id, 5);

        let candidates = GraphExtractionCandidateSet {
            entities: vec![GraphEntityCandidate {
                label: "Worker".to_string(),
                node_type: RuntimeNodeType::Entity,
                sub_type: None,
                aliases: vec![],
                summary: None,
            }],
            relations: vec![],
        };

        let _ = staging.stage_chunk(
            &guard,
            &scope,
            MergeChunkInput {
                document: &document,
                chunk: &chunk,
                candidates: &candidates,
                extraction_recovery: None,
            },
        );

        let doc_node =
            staging.nodes.get(&format!("document:{document_id}")).expect("document node staged");
        assert_eq!(doc_node.node_type, "document");
        assert_eq!(doc_node.document_id, Some(document_id));

        let worker_node = staging.nodes.get("entity:worker").expect("worker node staged");
        assert_ne!(worker_node.node_type, "document");
        assert_eq!(worker_node.document_id, None);
    }

    #[test]
    fn staged_evidence_counts_match_deduplicated_chunk_targets_across_chunks() {
        let library_id = Uuid::now_v7();
        let document_id = Uuid::now_v7();
        let document = sample_document(library_id, document_id);
        let scope = GraphMergeScope::new(library_id, 9);
        let guard = GraphQualityGuardService::default();
        let mut staging = RebuildGraphStaging::new(library_id, 9);

        let chunk_one = sample_chunk(library_id, document_id, 0, "Gateway calls Auth and Auth.");
        let candidates_one = GraphExtractionCandidateSet {
            entities: vec![
                GraphEntityCandidate {
                    label: "Gateway".to_string(),
                    node_type: RuntimeNodeType::Entity,
                    sub_type: None,
                    aliases: vec![],
                    summary: None,
                },
                GraphEntityCandidate {
                    label: "Gateway".to_string(),
                    node_type: RuntimeNodeType::Entity,
                    sub_type: None,
                    aliases: vec![],
                    summary: None,
                },
                GraphEntityCandidate {
                    label: "Auth".to_string(),
                    node_type: RuntimeNodeType::Entity,
                    sub_type: None,
                    aliases: vec![],
                    summary: None,
                },
            ],
            relations: vec![GraphRelationCandidate {
                source_label: "Gateway".to_string(),
                target_label: "Auth".to_string(),
                relation_type: "calls".to_string(),
                summary: Some("First call".to_string()),
            }],
        };

        let out_one = staging.stage_chunk(
            &guard,
            &scope,
            MergeChunkInput {
                document: &document,
                chunk: &chunk_one,
                candidates: &candidates_one,
                extraction_recovery: None,
            },
        );

        let chunk_two = sample_chunk(library_id, document_id, 1, "Gateway calls Auth again.");
        let candidates_two = GraphExtractionCandidateSet {
            entities: vec![GraphEntityCandidate {
                label: "Gateway".to_string(),
                node_type: RuntimeNodeType::Entity,
                sub_type: None,
                aliases: vec![],
                summary: None,
            }],
            relations: vec![GraphRelationCandidate {
                source_label: "Gateway".to_string(),
                target_label: "Auth".to_string(),
                relation_type: "calls".to_string(),
                summary: Some("Second call".to_string()),
            }],
        };

        let out_two = staging.stage_chunk(
            &guard,
            &scope,
            MergeChunkInput {
                document: &document,
                chunk: &chunk_two,
                candidates: &candidates_two,
                extraction_recovery: None,
            },
        );

        let mut expected_node_counts: HashMap<Uuid, i32> = HashMap::new();
        let mut expected_edge_counts: HashMap<Uuid, i32> = HashMap::new();
        for targets in [&out_one.evidence_targets, &out_two.evidence_targets] {
            let mut seen = HashSet::new();
            for target in targets {
                assert!(
                    seen.insert((
                        target.target_kind,
                        target.target_id,
                        target.evidence_context_key,
                    )),
                    "stage_chunk must return deduplicated per-chunk evidence targets"
                );
                match target.target_kind {
                    "node" => *expected_node_counts.entry(target.target_id).or_insert(0) += 1,
                    "edge" => *expected_edge_counts.entry(target.target_id).or_insert(0) += 1,
                    other => panic!("unexpected target_kind {other}"),
                }
            }
        }

        let doc_id = staging.nodes.get(&format!("document:{document_id}")).unwrap().id;
        let gateway_id = staging.nodes.get("entity:gateway").unwrap().id;
        let auth_id = staging.nodes.get("entity:auth").unwrap().id;
        let calls_edge_id = staging.edges.get("entity:gateway--calls--entity:auth").unwrap().id;

        assert_eq!(staging.node_evidence_counts.get(&doc_id).copied(), Some(2));
        // chunk 1: entity_node + relation_source_node = 2; chunk 2: entity_node + relation_source_node = 2
        assert_eq!(staging.node_evidence_counts.get(&gateway_id).copied(), Some(4));
        // chunk 1: entity_node + relation_target_node = 2; chunk 2: relation_target_node = 1
        assert_eq!(staging.node_evidence_counts.get(&auth_id).copied(), Some(3));
        assert_eq!(staging.edge_evidence_counts.get(&calls_edge_id).copied(), Some(2));
        assert_eq!(staging.node_evidence_counts, expected_node_counts);
        assert_eq!(staging.edge_evidence_counts, expected_edge_counts);
    }
}
