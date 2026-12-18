use super::*;
use anyhow::Result as AnyhowResult;
use std::collections::BTreeMap;

pub(super) struct ExistingNodeState<'a> {
    pub(super) metadata_json: &'a serde_json::Value,
    pub(super) support_count: i32,
}

impl<'a> From<&'a RuntimeGraphNodeRow> for ExistingNodeState<'a> {
    fn from(row: &'a RuntimeGraphNodeRow) -> Self {
        Self { metadata_json: &row.metadata_json, support_count: row.support_count }
    }
}

pub(super) fn entity_node_input(
    entity: &crate::services::graph::extract::GraphEntityCandidate,
    chunk: &ChunkRow,
    identity_key: &str,
    existing: Option<ExistingNodeState<'_>>,
    extraction_recovery: Option<&ExtractionRecoverySummary>,
) -> repositories::RuntimeGraphNodeUpsertInput {
    let mut entity_aliases = entity.aliases.clone();
    entity_aliases.extend(
        crate::services::graph::extract::acronym_gloss::detect_acronym_aliases_for_label(
            &chunk.content,
            &entity.label,
        ),
    );
    let aliases = normalize_graph_aliases(&entity.label, &entity_aliases);
    let node_type_from_identity_key =
        crate::services::graph::identity::runtime_node_type_from_key(identity_key);
    let mut metadata = merge_graph_quality_metadata(
        existing.as_ref().map(|state| state.metadata_json),
        extraction_recovery,
        entity.summary.as_deref(),
    );
    if let Some(sub_type) = entity.sub_type.as_deref()
        && let Some(object) = metadata.as_object_mut()
    {
        object.insert("sub_type".to_string(), serde_json::Value::String(sub_type.to_string()));
    }
    repositories::RuntimeGraphNodeUpsertInput {
        identity_key: identity_key.to_string(),
        label: entity.label.trim().to_string(),
        node_type: crate::services::graph::identity::runtime_node_type_slug(
            &node_type_from_identity_key,
        )
        .to_string(),
        aliases_json: serde_json::to_value(aliases).unwrap_or_else(|_| serde_json::json!([])),
        summary: entity.summary.clone(),
        metadata_json: metadata,
        support_count: existing.map_or(1, |state| state.support_count.max(1)),
    }
}

pub(super) fn partition_relations<'a>(
    graph_quality_guard: &GraphQualityGuardService,
    entity_key_index: &crate::services::graph::identity::GraphLabelNodeTypeIndex,
    candidates: &'a GraphExtractionCandidateSet,
) -> RelationPartition<'a> {
    let mut filtered = Vec::new();
    let mut admitted = Vec::new();
    for relation in &candidates.relations {
        let source_key = entity_key_index.node_identity_key_for_label(&relation.source_label);
        let target_key = entity_key_index.node_identity_key_for_label(&relation.target_label);
        if let Some(reason) =
            graph_quality_guard.filter_reason(&source_key, &target_key, &relation.relation_type)
        {
            filtered.push(FilteredRelation {
                relation,
                source_key,
                target_key,
                reason_label: artifact_filter_reason_label(reason),
            });
        } else {
            admitted.push(AdmittedRelation { relation, source_key, target_key });
        }
    }
    RelationPartition { filtered, admitted }
}

const fn artifact_filter_reason_label(
    reason: crate::domains::runtime_graph::RuntimeGraphArtifactFilterReason,
) -> &'static str {
    match reason {
        crate::domains::runtime_graph::RuntimeGraphArtifactFilterReason::EmptyRelation => {
            "empty_relation"
        }
        crate::domains::runtime_graph::RuntimeGraphArtifactFilterReason::DegenerateSelfLoop => {
            "degenerate_self_loop"
        }
        crate::domains::runtime_graph::RuntimeGraphArtifactFilterReason::LowValueArtifact => {
            "low_value_artifact"
        }
    }
}

pub(super) fn relation_endpoint_input(
    identity_key: &str,
    label: &str,
    existing: Option<ExistingNodeState<'_>>,
    extraction_recovery: Option<&ExtractionRecoverySummary>,
) -> repositories::RuntimeGraphNodeUpsertInput {
    let node_type = crate::services::graph::identity::runtime_node_type_from_key(identity_key);
    let aliases = normalize_graph_aliases(label, &[label.to_string()]);
    repositories::RuntimeGraphNodeUpsertInput {
        identity_key: identity_key.to_string(),
        label: label.trim().to_string(),
        node_type: crate::services::graph::identity::runtime_node_type_slug(&node_type).to_string(),
        aliases_json: serde_json::to_value(aliases).unwrap_or_else(|_| serde_json::json!([])),
        summary: None,
        metadata_json: merge_graph_quality_metadata(
            existing.as_ref().map(|state| state.metadata_json),
            extraction_recovery,
            None,
        ),
        support_count: existing.map_or(1, |state| state.support_count.max(1)),
    }
}

fn relation_endpoint(
    nodes_by_key: &HashMap<String, RuntimeGraphNodeRow>,
    identity_key: &str,
    role: &str,
) -> std::result::Result<RuntimeGraphNodeRow, GraphServiceError> {
    nodes_by_key.get(identity_key).cloned().ok_or_else(|| {
        GraphServiceError::Internal(anyhow::anyhow!(
            "bulk upsert did not return {role} node for relation endpoint {identity_key}"
        ))
    })
}

#[must_use]
pub(super) fn build_entity_key_index(
    candidates: &GraphExtractionCandidateSet,
) -> crate::services::graph::identity::GraphLabelNodeTypeIndex {
    let mut index = crate::services::graph::identity::GraphLabelNodeTypeIndex::new();
    for entity in &candidates.entities {
        index.insert_aliases(&entity.label, &entity.aliases, entity.node_type);
    }
    index
}

pub(super) fn graph_edge_integrity_skip_reason(
    scope: &GraphMergeScope,
    from_node: &RuntimeGraphNodeRow,
    to_node: &RuntimeGraphNodeRow,
) -> Option<&'static str> {
    if from_node.id.is_nil() || to_node.id.is_nil() {
        return Some("missing_node_id");
    }
    let from_library_id = from_node.library_id;
    let to_library_id = to_node.library_id;
    if from_library_id != scope.library_id || to_library_id != scope.library_id {
        return Some("cross_library_node_reference");
    }
    if from_node.projection_version != scope.projection_version
        || to_node.projection_version != scope.projection_version
    {
        return Some("projection_version_mismatch");
    }
    None
}

pub(super) async fn preload_existing_nodes_for_merge_with_connection(
    connection: &mut sqlx::PgConnection,
    scope: &GraphMergeScope,
    document: &DocumentRow,
    candidates: &GraphExtractionCandidateSet,
    entity_key_index: &crate::services::graph::identity::GraphLabelNodeTypeIndex,
) -> AnyhowResult<HashMap<String, RuntimeGraphNodeRow>> {
    let mut identity_keys = BTreeSet::<String>::new();
    identity_keys.insert(format!("document:{}", document.id));
    for entity in &candidates.entities {
        identity_keys.insert(entity_key_index.node_identity_key_for_label(&entity.label));
    }
    for relation in &candidates.relations {
        identity_keys.insert(entity_key_index.node_identity_key_for_label(&relation.source_label));
        identity_keys.insert(entity_key_index.node_identity_key_for_label(&relation.target_label));
    }
    let rows = repositories::list_runtime_graph_nodes_by_identity_keys_with_executor(
        &mut *connection,
        scope.library_id,
        &identity_keys.into_iter().collect::<Vec<_>>(),
        scope.projection_version,
    )
    .await?;
    Ok(rows.into_iter().map(|row| (row.identity_key.clone(), row)).collect())
}

pub(super) async fn upsert_document_node_with_connection(
    connection: &mut sqlx::PgConnection,
    scope: &GraphMergeScope,
    document: &DocumentRow,
    preloaded_existing: &HashMap<String, RuntimeGraphNodeRow>,
) -> AnyhowResult<RuntimeGraphNodeRow> {
    let label = document
        .title
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(&document.external_key);
    let identity_key = format!("document:{}", document.id);
    let support_count =
        preloaded_existing.get(&identity_key).map_or(1, |row| row.support_count.max(1));
    repositories::upsert_runtime_graph_document_node_with_executor(
        &mut *connection,
        repositories::RuntimeGraphDocumentNodeInput {
            library_id: scope.library_id,
            document_id: document.id,
            identity_key: &identity_key,
            label,
            aliases_json: serde_json::json!([label, document.external_key.clone()]),
            summary: Some("Source document node"),
            metadata_json: serde_json::json!({
                "document_id": document.id,
                "mime_type": document.mime_type,
            }),
            support_count,
            projection_version: scope.projection_version,
        },
    )
    .await
    .map_err(Into::into)
}

/// Node-upsert inputs for one chunk's extracted entities.
///
/// Groups the chunk/candidate rows with the preloaded key index and existing
/// nodes so the bulk-upsert entry point stays within the argument budget.
pub(super) struct EntityNodeUpsertInputs<'a> {
    pub(super) chunk: &'a ChunkRow,
    pub(super) candidates: &'a GraphExtractionCandidateSet,
    pub(super) entity_key_index: &'a crate::services::graph::identity::GraphLabelNodeTypeIndex,
    pub(super) preloaded_existing: &'a HashMap<String, RuntimeGraphNodeRow>,
    pub(super) extraction_recovery: Option<&'a ExtractionRecoverySummary>,
}

pub(super) async fn upsert_entity_nodes_with_connection(
    connection: &mut sqlx::PgConnection,
    scope: &GraphMergeScope,
    input: EntityNodeUpsertInputs<'_>,
) -> std::result::Result<EntityMergeResult, GraphServiceError> {
    let EntityNodeUpsertInputs {
        chunk,
        candidates,
        entity_key_index,
        preloaded_existing,
        extraction_recovery,
    } = input;
    let mut inputs = Vec::with_capacity(candidates.entities.len());
    let mut identity_keys = Vec::with_capacity(candidates.entities.len());
    let mut seen_keys = BTreeSet::new();
    for entity in &candidates.entities {
        let identity_key = entity_key_index.node_identity_key_for_label(&entity.label);
        identity_keys.push(identity_key.clone());
        if seen_keys.insert(identity_key.clone()) {
            inputs.push(entity_node_input(
                entity,
                chunk,
                &identity_key,
                preloaded_existing.get(&identity_key).map(Into::into),
                extraction_recovery,
            ));
        }
    }
    let rows = repositories::bulk_upsert_runtime_graph_nodes_with_executor(
        &mut *connection,
        scope.library_id,
        scope.projection_version,
        &inputs,
    )
    .await?;
    Ok(EntityMergeResult {
        nodes_by_key: rows.into_iter().map(|row| (row.identity_key.clone(), row)).collect(),
        identity_keys,
    })
}

/// One mention or relation occurrence, before normalization and filtering.
pub(super) struct PlannedEdge<'a> {
    pub(super) from_node: &'a RuntimeGraphNodeRow,
    pub(super) to_node: &'a RuntimeGraphNodeRow,
    pub(super) relation_type: &'a str,
    pub(super) summary: Option<&'a str>,
}

pub(super) async fn upsert_entity_mention_edges_with_connection(
    connection: &mut sqlx::PgConnection,
    scope: &GraphMergeScope,
    document_node: &RuntimeGraphNodeRow,
    entity_merge: &EntityMergeResult,
    extraction_recovery: Option<&ExtractionRecoverySummary>,
) -> std::result::Result<Vec<(RuntimeGraphNodeRow, EdgePersistenceOutcome)>, GraphServiceError> {
    let mut nodes = Vec::with_capacity(entity_merge.identity_keys.len());
    let mut edges = Vec::with_capacity(entity_merge.identity_keys.len());
    for key in &entity_merge.identity_keys {
        let Some(entity_node) = entity_merge.nodes_by_key.get(key) else {
            continue;
        };
        nodes.push(entity_node.clone());
        edges.push(PlannedEdge {
            from_node: document_node,
            to_node: entity_node,
            relation_type: "mentions",
            summary: Some("Document mentions extracted entity"),
        });
    }
    let outcomes =
        persist_planned_edges_with_connection(connection, scope, &edges, extraction_recovery)
            .await?;
    Ok(nodes.into_iter().zip(outcomes).collect())
}

pub(super) async fn persist_filtered_relations_with_connection(
    connection: &mut sqlx::PgConnection,
    graph_quality_guard: &GraphQualityGuardService,
    scope: &GraphMergeScope,
    document: &DocumentRow,
    chunk: &ChunkRow,
    relations: &[FilteredRelation<'_>],
) -> std::result::Result<usize, GraphServiceError> {
    for filtered in relations {
        let relation = filtered.relation;
        repositories::create_runtime_graph_filtered_artifact_with_executor(
            &mut *connection,
            repositories::RuntimeGraphFilteredArtifactInput {
                library_id: scope.library_id,
                ingestion_run_id: scope.activated_by_attempt_id,
                revision_id: scope.revision_id,
                target_kind: "edge",
                candidate_key: &crate::services::graph::identity::graph_edge_identity_key(
                    &filtered.source_key,
                    &relation.relation_type,
                    &filtered.target_key,
                ),
                source_node_key: Some(filtered.source_key.as_str()),
                target_node_key: Some(filtered.target_key.as_str()),
                relation_type: Some(
                    &graph_quality_guard.normalized_relation_type(&relation.relation_type),
                ),
                filter_reason: filtered.reason_label,
                summary: relation.summary.as_deref(),
                metadata_json: serde_json::json!({
                    "document_id": document.id,
                    "chunk_id": chunk.id,
                    "source_label": &relation.source_label,
                    "target_label": &relation.target_label,
                    "raw_relation_type": &relation.relation_type,
                    "source_file_name": &document.external_key,
                }),
            },
        )
        .await?;
    }
    Ok(relations.len())
}

pub(super) async fn upsert_relation_endpoint_nodes_with_connection(
    connection: &mut sqlx::PgConnection,
    scope: &GraphMergeScope,
    relations: &[AdmittedRelation<'_>],
    mut nodes_by_key: HashMap<String, RuntimeGraphNodeRow>,
    preloaded_existing: &HashMap<String, RuntimeGraphNodeRow>,
    extraction_recovery: Option<&ExtractionRecoverySummary>,
) -> std::result::Result<HashMap<String, RuntimeGraphNodeRow>, GraphServiceError> {
    let mut inputs = Vec::new();
    let mut seen_keys = BTreeSet::new();
    for admitted in relations {
        for (key, label) in [
            (admitted.source_key.as_str(), admitted.relation.source_label.as_str()),
            (admitted.target_key.as_str(), admitted.relation.target_label.as_str()),
        ] {
            if !nodes_by_key.contains_key(key) && seen_keys.insert(key.to_string()) {
                inputs.push(relation_endpoint_input(
                    key,
                    label,
                    preloaded_existing.get(key).map(Into::into),
                    extraction_recovery,
                ));
            }
        }
    }
    let rows = repositories::bulk_upsert_runtime_graph_nodes_with_executor(
        &mut *connection,
        scope.library_id,
        scope.projection_version,
        &inputs,
    )
    .await?;
    nodes_by_key.extend(rows.into_iter().map(|row| (row.identity_key.clone(), row)));
    Ok(nodes_by_key)
}

pub(super) async fn upsert_admitted_relation_edges_with_connection(
    connection: &mut sqlx::PgConnection,
    scope: &GraphMergeScope,
    relations: &[AdmittedRelation<'_>],
    nodes_by_key: &HashMap<String, RuntimeGraphNodeRow>,
    extraction_recovery: Option<&ExtractionRecoverySummary>,
) -> std::result::Result<Vec<RelationMergeResult>, GraphServiceError> {
    let mut endpoints = Vec::with_capacity(relations.len());
    for admitted in relations {
        endpoints.push((
            relation_endpoint(nodes_by_key, &admitted.source_key, "source")?,
            relation_endpoint(nodes_by_key, &admitted.target_key, "target")?,
        ));
    }
    let planned = relations
        .iter()
        .zip(&endpoints)
        .map(|(admitted, (source_node, target_node))| PlannedEdge {
            from_node: source_node,
            to_node: target_node,
            relation_type: &admitted.relation.relation_type,
            summary: admitted.relation.summary.as_deref(),
        })
        .collect::<Vec<_>>();
    let outcomes =
        persist_planned_edges_with_connection(connection, scope, &planned, extraction_recovery)
            .await?;
    let mut results = Vec::with_capacity(relations.len());
    for ((source_node, target_node), outcome) in endpoints.into_iter().zip(outcomes) {
        results.push(match outcome {
            EdgePersistenceOutcome::Admitted(edge) => RelationMergeResult::Admitted {
                source_node: Box::new(source_node),
                target_node: Box::new(target_node),
                edge,
            },
            EdgePersistenceOutcome::Filtered => RelationMergeResult::Filtered {
                source_node: Box::new(source_node),
                target_node: Box::new(target_node),
            },
        });
    }
    Ok(results)
}

/// Write each key once but return one outcome per occurrence in input order.
async fn persist_planned_edges_with_connection(
    connection: &mut sqlx::PgConnection,
    scope: &GraphMergeScope,
    edges: &[PlannedEdge<'_>],
    extraction_recovery: Option<&ExtractionRecoverySummary>,
) -> std::result::Result<Vec<EdgePersistenceOutcome>, GraphServiceError> {
    let mut plans = Vec::with_capacity(edges.len());
    for edge in edges {
        plans.push(plan_edge_occurrence(connection, scope, edge).await?);
    }
    let admitted_keys = plans.iter().flatten().map(|(key, _)| key.as_str()).collect::<Vec<_>>();
    let existing = repositories::list_runtime_graph_edges_by_identity_keys_with_executor(
        &mut *connection,
        scope.library_id,
        &admitted_keys,
        scope.projection_version,
    )
    .await?;
    let existing_by_key: HashMap<String, RuntimeGraphEdgeRow> =
        existing.into_iter().map(|row| (row.identity_key.clone(), row)).collect();
    let inputs = fold_edge_occurrences(edges, &plans, &existing_by_key, extraction_recovery);
    let rows =
        repositories::bulk_upsert_runtime_graph_edges_with_executor(connection, inputs).await?;
    let rows_by_key: HashMap<String, RuntimeGraphEdgeRow> =
        rows.into_iter().map(|row| (row.identity_key.clone(), row)).collect();
    plans.iter().map(|plan| edge_occurrence_outcome(plan.as_ref(), &rows_by_key)).collect()
}

async fn plan_edge_occurrence(
    connection: &mut sqlx::PgConnection,
    scope: &GraphMergeScope,
    edge: &PlannedEdge<'_>,
) -> std::result::Result<Option<(String, String)>, GraphServiceError> {
    let normalized_relation_type =
        crate::services::graph::identity::normalize_relation_type(edge.relation_type);
    if normalized_relation_type.is_empty() {
        return Ok(None);
    }
    let identity_key = crate::services::graph::identity::graph_edge_identity_key(
        &edge.from_node.identity_key,
        &normalized_relation_type,
        &edge.to_node.identity_key,
    );
    let Some(reason) = graph_edge_integrity_skip_reason(scope, edge.from_node, edge.to_node) else {
        return Ok(Some((identity_key, normalized_relation_type)));
    };
    repositories::create_runtime_graph_filtered_artifact_with_executor(
        &mut *connection,
        repositories::RuntimeGraphFilteredArtifactInput {
            library_id: scope.library_id,
            ingestion_run_id: scope.activated_by_attempt_id,
            revision_id: scope.revision_id,
            target_kind: "edge",
            candidate_key: &identity_key,
            source_node_key: Some(&edge.from_node.identity_key),
            target_node_key: Some(&edge.to_node.identity_key),
            relation_type: Some(&normalized_relation_type),
            filter_reason: "graph_persistence_integrity",
            summary: edge.summary,
            metadata_json: serde_json::json!({
                "skip_reason": reason,
                "from_node_id": edge.from_node.id,
                "to_node_id": edge.to_node.id,
                "from_projection_version": edge.from_node.projection_version,
                "to_projection_version": edge.to_node.projection_version,
                "expected_projection_version": scope.projection_version,
            }),
        },
    )
    .await?;
    Ok(None)
}

/// Keep the last summary but accumulate its fragments and recovery flags in
/// occurrence order. Sort only the final writes so row locks follow key order.
pub(super) fn fold_edge_occurrences<'a>(
    edges: &[PlannedEdge<'a>],
    plans: &'a [Option<(String, String)>],
    existing_by_key: &HashMap<String, RuntimeGraphEdgeRow>,
    extraction_recovery: Option<&ExtractionRecoverySummary>,
) -> Vec<repositories::RuntimeGraphEdgeInput<'a>> {
    let mut inputs = BTreeMap::<&str, repositories::RuntimeGraphEdgeInput<'a>>::new();
    for (edge, plan) in edges.iter().zip(plans) {
        let Some((identity_key, normalized_relation_type)) = plan.as_ref() else {
            continue;
        };
        let existing = existing_by_key.get(identity_key);
        let previous = inputs
            .get(identity_key.as_str())
            .map(|row| &row.metadata_json)
            .or_else(|| existing.map(|row| &row.metadata_json));
        let input = repositories::RuntimeGraphEdgeInput {
            library_id: edge.from_node.library_id,
            projection_version: edge.from_node.projection_version,
            from_node_id: edge.from_node.id,
            to_node_id: edge.to_node.id,
            relation_type: normalized_relation_type,
            identity_key,
            summary: edge.summary,
            weight: None,
            support_count: existing.map_or(1, |row| row.support_count.max(1)),
            metadata_json: merge_graph_quality_metadata(
                previous,
                extraction_recovery,
                edge.summary,
            ),
        };
        inputs.insert(identity_key, input);
    }
    inputs.into_values().collect()
}

/// Maps one planned occurrence to its written row or its filtered outcome.
fn edge_occurrence_outcome(
    plan: Option<&(String, String)>,
    rows_by_key: &HashMap<String, RuntimeGraphEdgeRow>,
) -> std::result::Result<EdgePersistenceOutcome, GraphServiceError> {
    let Some((identity_key, _)) = plan else {
        return Ok(EdgePersistenceOutcome::Filtered);
    };
    let row = rows_by_key.get(identity_key).cloned().ok_or_else(|| {
        GraphServiceError::Internal(anyhow::anyhow!(
            "bulk edge upsert did not return edge for identity key {identity_key}"
        ))
    })?;
    Ok(EdgePersistenceOutcome::Admitted(Box::new(row)))
}
