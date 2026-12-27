use super::*;
use crate::domains::query_ir::QueryTargetKind;
use crate::interfaces::http::auth::reload_request_authority;
use crate::services::query::execution::semantic_verification::admitted_source_from_chunk_row;

fn context_reference_set_grounding_count(
    reference_set: &KnowledgeContextBundleReferenceSetRow,
) -> usize {
    reference_set.chunk_references.len()
        + reference_set.entity_references.len()
        + reference_set.relation_references.len()
        + reference_set.evidence_references.len()
        + reference_set.bundle.selected_fact_ids.len()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MaterializedAgentGrounding {
    pub(super) source_execution_id: Uuid,
    pub(super) primary_execution_id: Uuid,
}

#[derive(Default)]
struct CollectedAgentGrounding {
    primary_reference_set: Option<KnowledgeContextBundleReferenceSetRow>,
    primary_execution_id: Option<Uuid>,
    primary_reference_score: usize,
    grounding_sources: Vec<(Uuid, Uuid)>,
    chunk_references: HashMap<Uuid, KnowledgeBundleChunkReferenceRow>,
    entity_references: HashMap<Uuid, KnowledgeBundleEntityReferenceRow>,
    relation_references: HashMap<Uuid, KnowledgeBundleRelationReferenceRow>,
    evidence_references: HashMap<Uuid, KnowledgeBundleEvidenceReferenceRow>,
    selected_fact_ids: Vec<Uuid>,
}

struct MaterializedGroundingReferences {
    chunk_references: Vec<KnowledgeBundleChunkReferenceRow>,
    entity_references: Vec<KnowledgeBundleEntityReferenceRow>,
    relation_references: Vec<KnowledgeBundleRelationReferenceRow>,
    evidence_references: Vec<KnowledgeBundleEvidenceReferenceRow>,
}

impl CollectedAgentGrounding {
    fn merge(
        &mut self,
        child_execution: &query_repository::QueryExecutionScopeRow,
        reference_set: KnowledgeContextBundleReferenceSetRow,
    ) {
        let reference_score = context_reference_set_grounding_count(&reference_set);
        if self.primary_reference_set.is_none() || reference_score > self.primary_reference_score {
            self.primary_reference_score = reference_score;
            self.primary_execution_id = Some(child_execution.id);
            self.primary_reference_set = Some(reference_set.clone());
        }
        self.grounding_sources.push((child_execution.id, child_execution.runtime_execution_id));
        for fact_id in &reference_set.bundle.selected_fact_ids {
            if !self.selected_fact_ids.contains(fact_id) {
                self.selected_fact_ids.push(*fact_id);
            }
        }
        for reference in reference_set.chunk_references {
            merge_chunk_reference(&mut self.chunk_references, reference);
        }
        for reference in reference_set.entity_references {
            merge_entity_reference(&mut self.entity_references, reference);
        }
        for reference in reference_set.relation_references {
            merge_relation_reference(&mut self.relation_references, reference);
        }
        for reference in reference_set.evidence_references {
            merge_evidence_reference(&mut self.evidence_references, reference);
        }
    }
}

pub(super) async fn materialize_agent_grounding_from_child_execution(
    state: &AppState,
    parent_execution: &query_repository::QueryExecutionRow,
    parent_context_bundle_id: Uuid,
    child_query_execution_ids: &[Uuid],
) -> anyhow::Result<Option<MaterializedAgentGrounding>> {
    let mut collected = match collect_agent_grounding_from_children(
        state,
        parent_execution,
        child_query_execution_ids,
    )
    .await?
    {
        Ok(collected) => collected,
        Err(misses) => {
            tracing::warn!(
                execution_id = %parent_execution.id,
                child_execution_count = child_query_execution_ids.len(),
                misses = %misses.iter().map(|miss| miss.as_str()).collect::<Vec<_>>().join(","),
                "no child grounding could be attached to the UI agent execution; the answer will \
                 reach the client with an empty reference list"
            );
            return Ok(None);
        }
    };
    let primary_execution_id =
        collected.primary_execution_id.context("primary agent grounding execution is missing")?;
    let source_execution_id = collected
        .grounding_sources
        .first()
        .map(|(execution_id, _)| *execution_id)
        .context("agent grounding source execution is missing")?;
    let reference_set = collected
        .primary_reference_set
        .take()
        .context("primary agent grounding reference set is missing")?;
    let now = Timestamp::now();
    let mut bundle = reference_set.bundle;
    bundle.bundle_id = parent_context_bundle_id;
    bundle.workspace_id = parent_execution.workspace_id;
    bundle.library_id = parent_execution.library_id;
    bundle.query_execution_id = Some(parent_execution.id);
    bundle.selected_fact_ids = std::mem::take(&mut collected.selected_fact_ids);
    bundle.assembly_diagnostics = agent_grounding_assembly_diagnostics(
        &bundle.assembly_diagnostics,
        &collected.grounding_sources,
    );
    bundle.created_at = now;
    bundle.updated_at = now;

    let references = sorted_materialized_grounding_references(collected);
    persist_materialized_agent_grounding(
        state,
        parent_execution,
        parent_context_bundle_id,
        &bundle,
        &references,
        now,
    )
    .await?;
    Ok(Some(MaterializedAgentGrounding { source_execution_id, primary_execution_id }))
}

/// Why one child execution contributed no grounding. Carried out of the scan so
/// a turn that ends up with no evidence at all can say which check dropped it;
/// silently skipping a child is how an answer reaches the client with an empty
/// reference list and nothing in the log to explain it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChildGroundingMiss {
    SelfReference,
    ExecutionRowMissing,
    ScopeMismatch,
    ReferenceSetMissing,
    ReferenceSetWithoutGrounding,
}

impl ChildGroundingMiss {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::SelfReference => "self_reference",
            Self::ExecutionRowMissing => "execution_row_missing",
            Self::ScopeMismatch => "scope_mismatch",
            Self::ReferenceSetMissing => "reference_set_missing",
            Self::ReferenceSetWithoutGrounding => "reference_set_without_grounding",
        }
    }
}

async fn collect_agent_grounding_from_children(
    state: &AppState,
    parent_execution: &query_repository::QueryExecutionRow,
    child_query_execution_ids: &[Uuid],
) -> anyhow::Result<Result<CollectedAgentGrounding, Vec<ChildGroundingMiss>>> {
    let mut collected = CollectedAgentGrounding::default();
    let mut misses = Vec::new();
    for child_execution_id in child_query_execution_ids.iter().rev().copied() {
        match load_child_agent_grounding(state, parent_execution, child_execution_id).await? {
            Ok((child_execution, reference_set)) => {
                collected.merge(&child_execution, reference_set);
            }
            Err(miss) => misses.push(miss),
        }
    }
    if collected.primary_reference_set.is_some() {
        return Ok(Ok(collected));
    }
    Ok(Err(misses))
}

type ChildGrounding =
    (query_repository::QueryExecutionScopeRow, KnowledgeContextBundleReferenceSetRow);

async fn load_child_agent_grounding(
    state: &AppState,
    parent_execution: &query_repository::QueryExecutionRow,
    child_execution_id: Uuid,
) -> anyhow::Result<Result<ChildGrounding, ChildGroundingMiss>> {
    if child_execution_id == parent_execution.id {
        return Ok(Err(ChildGroundingMiss::SelfReference));
    }
    // Deliberately not `get_execution_by_id`: that read inner-joins
    // `runtime_execution`, so a child whose runtime companion row is not yet
    // visible reads as absent. Attaching grounding needs only identity and
    // scope, and must not fail for a reason it does not depend on.
    let Some(child_execution) = query_repository::get_execution_scope_by_id(
        &state.persistence.postgres,
        child_execution_id,
    )
    .await?
    else {
        return Ok(Err(ChildGroundingMiss::ExecutionRowMissing));
    };
    if child_execution.workspace_id != parent_execution.workspace_id
        || child_execution.library_id != parent_execution.library_id
    {
        return Ok(Err(ChildGroundingMiss::ScopeMismatch));
    }
    let Some(reference_set) =
        state.context_store.get_bundle_reference_set_by_query_execution(child_execution_id).await?
    else {
        return Ok(Err(ChildGroundingMiss::ReferenceSetMissing));
    };
    if !context_reference_set_has_grounding(&reference_set) {
        return Ok(Err(ChildGroundingMiss::ReferenceSetWithoutGrounding));
    }
    Ok(Ok((child_execution, reference_set)))
}

fn sorted_materialized_grounding_references(
    collected: CollectedAgentGrounding,
) -> MaterializedGroundingReferences {
    let mut references = MaterializedGroundingReferences {
        chunk_references: collected.chunk_references.into_values().collect(),
        entity_references: collected.entity_references.into_values().collect(),
        relation_references: collected.relation_references.into_values().collect(),
        evidence_references: collected.evidence_references.into_values().collect(),
    };
    sort_chunk_references(&mut references.chunk_references);
    sort_entity_references(&mut references.entity_references);
    sort_relation_references(&mut references.relation_references);
    sort_evidence_references(&mut references.evidence_references);
    references
}

async fn persist_materialized_agent_grounding(
    state: &AppState,
    parent_execution: &query_repository::QueryExecutionRow,
    parent_context_bundle_id: Uuid,
    bundle: &KnowledgeContextBundleRow,
    references: &MaterializedGroundingReferences,
    now: ironrag_contracts::Timestamp,
) -> anyhow::Result<()> {
    state.context_store.upsert_bundle(bundle).await?;
    state
        .context_store
        .replace_bundle_chunk_edges(
            parent_context_bundle_id,
            parent_execution.library_id,
            &clone_chunk_reference_edges(
                parent_context_bundle_id,
                &references.chunk_references,
                now,
            ),
        )
        .await?;
    state
        .context_store
        .replace_bundle_entity_edges(
            parent_context_bundle_id,
            parent_execution.library_id,
            &clone_entity_reference_edges(
                parent_context_bundle_id,
                &references.entity_references,
                now,
            ),
        )
        .await?;
    state
        .context_store
        .replace_bundle_relation_edges(
            parent_context_bundle_id,
            parent_execution.library_id,
            &clone_relation_reference_edges(
                parent_context_bundle_id,
                &references.relation_references,
                now,
            ),
        )
        .await?;
    state
        .context_store
        .replace_bundle_evidence_edges(
            parent_context_bundle_id,
            parent_execution.library_id,
            &clone_evidence_reference_edges(
                parent_context_bundle_id,
                &references.evidence_references,
                now,
            ),
        )
        .await?;
    append_materialized_chunk_references(state, parent_execution.id, &references.chunk_references)
        .await
}

async fn append_materialized_chunk_references(
    state: &AppState,
    parent_execution_id: Uuid,
    references: &[KnowledgeBundleChunkReferenceRow],
) -> anyhow::Result<()> {
    let chunk_refs = references
        .iter()
        .map(|reference| query_repository::NewQueryChunkReference {
            chunk_id: reference.chunk_id,
            rank: reference.rank,
            score: reference.score,
        })
        .collect::<Vec<_>>();
    query_repository::append_chunk_references(
        &state.persistence.postgres,
        parent_execution_id,
        &chunk_refs,
    )
    .await?;
    Ok(())
}

/// Persist only whole search chunks whose admitted window is still readable and
/// whose canonical replay text and coordinates still match that window.
pub(super) async fn persist_admitted_search_chunks(
    state: &AppState,
    auth: &AuthContext,
    execution: &query_repository::QueryExecutionRow,
    bundle_id: Uuid,
    grounding: &AssistantGroundingEvidence,
) -> anyhow::Result<()> {
    let candidates: Vec<_> = grounding
        .document_references
        .iter()
        .filter_map(|reference| reference.exact_chunk_window.map(|window| (reference, window)))
        .collect();
    if candidates.is_empty() {
        return Ok(());
    }
    // Write with the caller's current authority, not the one captured when the
    // turn started: a revocation before persistence must not create new links.
    let fresh = reload_request_authority(state, auth).await?;
    let stale = || ApiError::resource_not_found("query_execution", execution.id);
    fresh.require_any_scope(crate::interfaces::http::authorization::POLICY_MCP_MEMORY_READ)?;
    let ids = candidates.iter().map(|(_, window)| window.chunk_id).collect::<Vec<_>>();
    let chunks = state.document_store.list_chunks_by_ids(&ids).await?;
    let mut admitted = Vec::new();
    for (reference, window) in candidates {
        let Some(chunk) = chunks.iter().find(|chunk| chunk.chunk_id == window.chunk_id) else {
            return Err(stale().into());
        };
        if !exact_chunk_persistence_eligible(
            reference,
            window,
            chunk,
            execution.workspace_id,
            execution.library_id,
        ) {
            return Err(stale().into());
        }
        // Access and currentness are rechecked after loading the chunk.
        let read = crate::services::mcp::access::resolve_document_state(
            &fresh,
            state,
            window.document_id,
            crate::interfaces::http::authorization::POLICY_MCP_MEMORY_READ,
        )
        .await?;
        if read.snapshot.suppressed || !read.snapshot.is_active()
            || read.library.workspace_id != execution.workspace_id
            || read.library.id != execution.library_id
            || !exact_chunk_current_document_matches(
                reference, window, read.latest_revision_id,
                read.readability_state == crate::mcp_types::McpReadabilityState::Readable,
                read.content.as_deref(),
            )
            || !crate::infra::repositories::content_document_head_repository::document_read_snapshot_is_current(
                &state.persistence.postgres, &read.snapshot,
            ).await?
        {
            return Err(stale().into());
        }
        admitted.push(query_repository::AdmittedSearchChunk {
            chunk: chunk.clone(),
            snapshot: read.snapshot,
            rank: reference.rank,
        });
    }
    if admitted.is_empty() {
        return Ok(());
    }
    let mut authority = fresh;
    let mut retried = false;
    loop {
        let mut tx = state.persistence.postgres.begin().await?;
        query_repository::append_admitted_search_chunks(
            &mut tx,
            execution.id,
            bundle_id,
            execution.workspace_id,
            execution.library_id,
            &admitted,
            super::super::session::ADMITTED_SEARCH_CHUNK_REASON,
        )
        .await
        .map_err(|error| match error {
            sqlx::Error::RowNotFound => anyhow::Error::from(stale()),
            other => other.into(),
        })?;
        let check = crate::interfaces::http::auth::lock_document_read_authority(
            state,
            &mut tx,
            authority,
            execution.workspace_id,
            execution.library_id,
            admitted.iter().map(|candidate| candidate.chunk.document_id),
        )
        .await;
        if let Err(error) = check {
            tx.rollback().await?;
            // Activity updates can briefly hold the session or token row.
            if !retried
                && error
                    .downcast_ref::<sqlx::Error>()
                    .and_then(sqlx::Error::as_database_error)
                    .is_some_and(|db| db.code().as_deref() == Some("55P03"))
            {
                retried = true;
                authority = reload_request_authority(state, auth).await?;
                continue;
            }
            return Err(error);
        }
        tx.commit().await?;
        return Ok(());
    }
}

fn exact_chunk_current_document_matches(
    reference: &crate::services::query::assistant_grounding::AssistantGroundingDocumentReference,
    window: crate::mcp_types::McpExactChunkWindow,
    current_revision: Option<Uuid>,
    readable: bool,
    content: Option<&str>,
) -> bool {
    let Some(length) = window.end_offset.checked_sub(window.start_offset) else {
        return false;
    };
    readable
        && current_revision == Some(window.revision_id)
        && content.is_some_and(|text| {
            text.chars().skip(window.start_offset).take(length).eq(reference.excerpt.chars())
        })
}

fn exact_chunk_persistence_eligible(
    reference: &crate::services::query::assistant_grounding::AssistantGroundingDocumentReference,
    window: crate::mcp_types::McpExactChunkWindow,
    chunk: &crate::infra::knowledge_rows::KnowledgeChunkRow,
    workspace_id: Uuid,
    library_id: Uuid,
) -> bool {
    reference.exact_chunk_window == Some(window)
        && window.workspace_id == workspace_id
        && window.library_id == library_id
        && reference.document_id == window.document_id
        && reference.revision_id == Some(window.revision_id)
        && reference.slice_start_offset == window.start_offset
        && reference.slice_end_offset == window.end_offset
        && window.matches_source(chunk, &reference.excerpt)
}

#[cfg(test)]
mod exact_chunk_tests {
    use super::*;
    use crate::infra::knowledge_rows::KnowledgeChunkRow;
    use crate::services::query::assistant_grounding::AssistantGroundingDocumentReference;

    #[test]
    fn exact_chunk_persistence_requires_scope_revision_span_text_and_admission() {
        let chunk = KnowledgeChunkRow {
            chunk_id: Uuid::from_u128(1),
            workspace_id: Uuid::from_u128(2),
            library_id: Uuid::from_u128(3),
            document_id: Uuid::from_u128(4),
            revision_id: Uuid::from_u128(5),
            chunk_index: 0,
            chunk_kind: Some("paragraph".into()),
            content_text: "exact source".into(),
            normalized_text: "exact source".into(),
            span_start: Some(0),
            span_end: Some(12),
            token_count: None,
            support_block_ids: vec![],
            section_path: vec![],
            heading_trail: vec![],
            literal_digest: None,
            chunk_state: "ready".into(),
            text_generation: None,
            vector_generation: None,
            quality_score: None,
            window_text: None,
            occurred_at: None,
            occurred_until: None,
        };
        let window = crate::mcp_types::McpExactChunkWindow {
            workspace_id: chunk.workspace_id,
            library_id: chunk.library_id,
            chunk_id: chunk.chunk_id,
            document_id: chunk.document_id,
            revision_id: chunk.revision_id,
            start_offset: 0,
            end_offset: 12,
        };
        let mut reference = AssistantGroundingDocumentReference {
            exact_chunk_window: Some(window),
            document_id: chunk.document_id,
            revision_id: Some(chunk.revision_id),
            document_title: String::new(),
            source_uri: None,
            source_access: None,
            slice_start_offset: 0,
            slice_end_offset: 12,
            excerpt: "exact source".into(),
            rank: 1,
        };
        let check = |reference: &AssistantGroundingDocumentReference, chunk: &KnowledgeChunkRow| {
            exact_chunk_persistence_eligible(
                reference,
                window,
                chunk,
                Uuid::from_u128(2),
                Uuid::from_u128(3),
            )
        };
        assert!(check(&reference, &chunk));
        assert!(exact_chunk_current_document_matches(
            &reference,
            window,
            Some(window.revision_id),
            true,
            Some("exact source")
        ));
        assert!(!exact_chunk_current_document_matches(
            &reference,
            window,
            Some(Uuid::from_u128(99)),
            true,
            Some("exact source")
        ));
        assert!(!exact_chunk_current_document_matches(
            &reference,
            window,
            Some(window.revision_id),
            false,
            Some("exact source")
        ));
        assert!(!exact_chunk_current_document_matches(
            &reference,
            window,
            Some(window.revision_id),
            true,
            Some("wrong source")
        ));
        reference.excerpt = "other source".into();
        assert!(!check(&reference, &chunk));
        reference.excerpt = "exact source".into();
        reference.revision_id = Some(Uuid::from_u128(99));
        assert!(!check(&reference, &chunk));
        reference.revision_id = Some(chunk.revision_id);
        reference.slice_end_offset = 11;
        assert!(!check(&reference, &chunk));
        reference.slice_end_offset = 12;
        let mut stale = chunk.clone();
        stale.chunk_state = "processing".into();
        assert!(!check(&reference, &stale));
        stale = chunk.clone();
        stale.library_id = Uuid::from_u128(99);
        assert!(!check(&reference, &stale));
    }
}

/// Evidence inputs for verifying an agent answer against the tool evidence
/// gathered during the agent loop.
pub(super) struct AgentAnswerVerificationRequest<'a> {
    pub(super) state: &'a AppState,
    pub(super) execution: &'a query_repository::QueryExecutionRow,
    pub(super) context_bundle_id: Uuid,
    pub(super) answer_text: &'a str,
    pub(super) assistant_grounding: &'a AssistantGroundingEvidence,
}

pub(super) fn admitted_manifest_chunks(
    manifest: &AgentEvidenceManifest,
    rows: &[crate::infra::knowledge_rows::KnowledgeChunkRow],
) -> Vec<crate::services::query::execution::RuntimeMatchedChunk> {
    manifest
        .sources
        .iter()
        .map(|source| {
            // Metadata can qualify a source already shown to the agent. It
            // must never admit a new source or replace the text it saw.
            let row = rows.iter().find(|row| {
                row.chunk_id == source.chunk_id
                    && row.chunk_state == "ready"
                    && &admitted_source_from_chunk_row(row) == source
            });
            crate::services::query::execution::RuntimeMatchedChunk {
                chunk_id: source.chunk_id,
                document_id: source.document_id,
                revision_id: source.document_revision_id,
                chunk_index: row.map_or(0, |row| row.chunk_index),
                chunk_kind: row.and_then(|row| row.chunk_kind.clone()),
                document_label: String::new(),
                excerpt: String::new(),
                score_kind: crate::services::query::execution::RuntimeChunkScoreKind::Relevance,
                score: None,
                source_text: source.text.clone(),
            }
        })
        .collect()
}

/// Draft-only formal checks. Child outcome and semantic execution belong to
/// the selected parent finalizer, never to this repeatable revision probe.
#[cfg(any(test, feature = "test-support"))]
pub(super) async fn prepare_agent_verification_stage(
    request: AgentAnswerVerificationRequest<'_>,
) -> anyhow::Result<crate::services::query::execution::AnswerVerificationStage> {
    prepare_agent_verification_stage_with_manifest(request, &AgentEvidenceManifest::default(), true)
        .await
}

/// Composed synthesis verifies only the admitted primary chunks. Bundle chunk
/// rows, segments, technical facts and their bundle object are not generator
/// evidence and must not enter the literal/claim corpus.
pub(super) fn composed_verification_evidence(
    mut evidence: AuthoritativeAnswerEvidence,
) -> AuthoritativeAnswerEvidence {
    evidence.bundle = None;
    evidence.chunk_rows.clear();
    evidence.structured_blocks.clear();
    evidence.technical_facts.clear();
    evidence
}

/// Same stage, but the semantic loader and the non-semantic literal probe see
/// exactly the typed sources admitted to the agent budget before generation.
/// The controlled verifier fixture can use its prepared bundle; a live agent
/// verifies only the sources admitted during its own calls.
pub(super) async fn prepare_agent_verification_stage_with_manifest(
    request: AgentAnswerVerificationRequest<'_>,
    manifest: &AgentEvidenceManifest,
    include_bundle_blocks: bool,
) -> anyhow::Result<crate::services::query::execution::AnswerVerificationStage> {
    let AgentAnswerVerificationRequest {
        state,
        execution,
        context_bundle_id,
        answer_text,
        assistant_grounding,
    } = request;
    ensure_agent_tool_context_bundle(
        state,
        execution,
        context_bundle_id,
        assistant_grounding,
        QueryVerificationState::NotRun,
        serde_json::json!([]),
    )
    .await?;
    let mut reference_context = if include_bundle_blocks {
        load_execution_prepared_reference_context(state, execution.id).await.map_err(|error| {
            anyhow::anyhow!("failed to hydrate UI agent verifier evidence: {error}")
        })?
    } else {
        // Live synthesis needs the compiled IR, not the bundle's unadmitted
        // facts, graph evidence, blocks or document previews.
        super::super::ExecutionPreparedReferenceContext {
            bundle_refs: state
                .context_store
                .get_bundle_reference_set_by_query_execution(execution.id)
                .await?,
            ..Default::default()
        }
    };
    let query_ir = reference_context
        .bundle_refs
        .as_ref()
        .and_then(|refs| query_ir_from_bundle_diagnostics(&refs.bundle.assembly_diagnostics));
    let intent_profile = query_intent_profile_from_query_ir(query_ir.as_ref());
    if !include_bundle_blocks
        && !manifest.sources.is_empty()
        && query_ir.as_ref().is_some_and(|ir| {
            ir.targets(QueryTargetKind::TableAverage) || ir.targets(QueryTargetKind::TableFrequency)
        })
    {
        let ids = manifest.sources.iter().map(|source| source.chunk_id).collect::<Vec<_>>();
        reference_context.chunk_rows = state.document_store.list_chunks_by_ids(&ids).await?;
        reference_context.chunk_rows.retain(|row| {
            row.workspace_id == execution.workspace_id && row.library_id == execution.library_id
        });
    }
    let primary_answer_chunks = admitted_manifest_chunks(manifest, &reference_context.chunk_rows);
    let mut authoritative_evidence = AuthoritativeAnswerEvidence {
        bundle: reference_context.bundle_refs.map(|refs| refs.bundle),
        chunk_rows: reference_context.chunk_rows,
        structured_blocks: reference_context.structured_block_rows,
        technical_facts: reference_context.technical_fact_rows,
    };
    // Composed synthesis may verify only the admitted primary chunks; every
    // bundle-derived text source must be cleared, or an answer could validate
    // a literal present only in an unadmitted bundle chunk/fact.
    if !include_bundle_blocks {
        authoritative_evidence = composed_verification_evidence(authoritative_evidence);
    }
    let prompt_context = manifest.source_context(assistant_grounding);
    let verification = verify_answer_against_authoritative_evidence(AnswerVerificationRequest {
        question: &execution.query_text,
        answer: answer_text,
        intent_profile: &intent_profile,
        evidence: &authoritative_evidence,
        chunks: &primary_answer_chunks,
        assistant_grounding,
    });
    Ok(crate::services::query::execution::AnswerVerificationStage {
        verification,
        generation: crate::services::query::execution::AnswerGenerationStage {
            intent_profile,
            primary_answer_chunks,
            authoritative_evidence,
            assistant_grounding: assistant_grounding.clone(),
            answer: answer_text.to_owned(),
            usage_json: serde_json::Value::Null,
            prompt_context,
            query_ir: query_ir.unwrap_or_else(|| {
                crate::services::query::compiler::provider_free_fallback_query_ir(
                    &execution.query_text,
                )
            }),
        },
    })
}

pub(super) async fn ensure_agent_tool_context_bundle(
    state: &AppState,
    execution: &query_repository::QueryExecutionRow,
    context_bundle_id: Uuid,
    assistant_grounding: &AssistantGroundingEvidence,
    verification_state: QueryVerificationState,
    verification_warnings: serde_json::Value,
) -> anyhow::Result<()> {
    if state.context_store.get_bundle_by_query_execution(execution.id).await?.is_some() {
        return Ok(());
    }

    let now = Timestamp::now();
    let bundle = KnowledgeContextBundleRow {
        bundle_id: context_bundle_id,
        workspace_id: execution.workspace_id,
        library_id: execution.library_id,
        query_execution_id: Some(execution.id),
        bundle_state: "ready".to_string(),
        bundle_strategy: "agent_tool_evidence".to_string(),
        requested_mode: super::runtime_mode_label(GROUNDED_ANSWER_QUERY_MODE).to_string(),
        resolved_mode: super::runtime_mode_label(GROUNDED_ANSWER_QUERY_MODE).to_string(),
        selected_fact_ids: Vec::new(),
        verification_state: verification_state_storage_label(verification_state).to_string(),
        verification_warnings,
        freshness_snapshot: serde_json::json!({}),
        candidate_summary: serde_json::json!({
            "finalAssistantDocumentReferences": assistant_grounding.document_references.len(),
            "finalToolEvidenceFragments": assistant_grounding.verification_corpus.len(),
        }),
        assembly_diagnostics: serde_json::json!({
            "queryExecutionId": execution.id,
            "bundleId": context_bundle_id,
            "toolEvidenceFragmentCount": assistant_grounding.verification_corpus.len(),
        }),
        created_at: now,
        updated_at: now,
    };
    state.context_store.upsert_bundle(&bundle).await?;
    Ok(())
}

fn agent_grounding_assembly_diagnostics(
    source: &serde_json::Value,
    child_executions: &[(Uuid, Uuid)],
) -> serde_json::Value {
    let mut diagnostics = source.clone();
    let marker = serde_json::json!(
        child_executions
            .iter()
            .map(|(execution_id, runtime_execution_id)| {
                serde_json::json!({
                    "sourceExecutionId": execution_id,
                    "sourceRuntimeExecutionId": runtime_execution_id
                })
            })
            .collect::<Vec<_>>()
    );
    match diagnostics.as_object_mut() {
        Some(object) => {
            object.insert("uiAgentGroundingSources".to_string(), marker);
            diagnostics
        }
        None => serde_json::json!({
            "source": diagnostics,
            "uiAgentGroundingSources": marker
        }),
    }
}

fn should_replace_reference(current_rank: i32, current_score: f64, rank: i32, score: f64) -> bool {
    rank < current_rank || (rank == current_rank && score > current_score)
}

fn merge_chunk_reference(
    references: &mut HashMap<Uuid, KnowledgeBundleChunkReferenceRow>,
    reference: KnowledgeBundleChunkReferenceRow,
) {
    let replace = references.get(&reference.chunk_id).is_none_or(|current| {
        should_replace_reference(current.rank, current.score, reference.rank, reference.score)
    });
    if replace {
        references.insert(reference.chunk_id, reference);
    }
}

fn merge_entity_reference(
    references: &mut HashMap<Uuid, KnowledgeBundleEntityReferenceRow>,
    reference: KnowledgeBundleEntityReferenceRow,
) {
    let replace = references.get(&reference.entity_id).is_none_or(|current| {
        should_replace_reference(current.rank, current.score, reference.rank, reference.score)
    });
    if replace {
        references.insert(reference.entity_id, reference);
    }
}

fn merge_relation_reference(
    references: &mut HashMap<Uuid, KnowledgeBundleRelationReferenceRow>,
    reference: KnowledgeBundleRelationReferenceRow,
) {
    let replace = references.get(&reference.relation_id).is_none_or(|current| {
        should_replace_reference(current.rank, current.score, reference.rank, reference.score)
    });
    if replace {
        references.insert(reference.relation_id, reference);
    }
}

fn merge_evidence_reference(
    references: &mut HashMap<Uuid, KnowledgeBundleEvidenceReferenceRow>,
    reference: KnowledgeBundleEvidenceReferenceRow,
) {
    let replace = references.get(&reference.evidence_id).is_none_or(|current| {
        should_replace_reference(current.rank, current.score, reference.rank, reference.score)
    });
    if replace {
        references.insert(reference.evidence_id, reference);
    }
}

fn sort_chunk_references(references: &mut [KnowledgeBundleChunkReferenceRow]) {
    references.sort_by(|left, right| {
        left.rank
            .cmp(&right.rank)
            .then_with(|| right.score.total_cmp(&left.score))
            .then_with(|| left.chunk_id.cmp(&right.chunk_id))
    });
}

fn sort_entity_references(references: &mut [KnowledgeBundleEntityReferenceRow]) {
    references.sort_by(|left, right| {
        left.rank
            .cmp(&right.rank)
            .then_with(|| right.score.total_cmp(&left.score))
            .then_with(|| left.entity_id.cmp(&right.entity_id))
    });
}

fn sort_relation_references(references: &mut [KnowledgeBundleRelationReferenceRow]) {
    references.sort_by(|left, right| {
        left.rank
            .cmp(&right.rank)
            .then_with(|| right.score.total_cmp(&left.score))
            .then_with(|| left.relation_id.cmp(&right.relation_id))
    });
}

fn sort_evidence_references(references: &mut [KnowledgeBundleEvidenceReferenceRow]) {
    references.sort_by(|left, right| {
        left.rank
            .cmp(&right.rank)
            .then_with(|| right.score.total_cmp(&left.score))
            .then_with(|| left.evidence_id.cmp(&right.evidence_id))
    });
}

fn clone_chunk_reference_edges(
    bundle_id: Uuid,
    references: &[KnowledgeBundleChunkReferenceRow],
    created_at: ironrag_contracts::Timestamp,
) -> Vec<KnowledgeBundleChunkEdgeRow> {
    references
        .iter()
        .map(|reference| KnowledgeBundleChunkEdgeRow {
            bundle_id,
            chunk_id: reference.chunk_id,
            rank: reference.rank,
            score: reference.score,
            inclusion_reason: reference.inclusion_reason.clone(),
            created_at,
        })
        .collect()
}

fn clone_entity_reference_edges(
    bundle_id: Uuid,
    references: &[KnowledgeBundleEntityReferenceRow],
    created_at: ironrag_contracts::Timestamp,
) -> Vec<KnowledgeBundleEntityEdgeRow> {
    references
        .iter()
        .map(|reference| KnowledgeBundleEntityEdgeRow {
            bundle_id,
            entity_id: reference.entity_id,
            rank: reference.rank,
            score: reference.score,
            inclusion_reason: reference.inclusion_reason.clone(),
            created_at,
        })
        .collect()
}

fn clone_relation_reference_edges(
    bundle_id: Uuid,
    references: &[KnowledgeBundleRelationReferenceRow],
    created_at: ironrag_contracts::Timestamp,
) -> Vec<KnowledgeBundleRelationEdgeRow> {
    references
        .iter()
        .map(|reference| KnowledgeBundleRelationEdgeRow {
            bundle_id,
            relation_id: reference.relation_id,
            rank: reference.rank,
            score: reference.score,
            inclusion_reason: reference.inclusion_reason.clone(),
            created_at,
        })
        .collect()
}

fn clone_evidence_reference_edges(
    bundle_id: Uuid,
    references: &[KnowledgeBundleEvidenceReferenceRow],
    created_at: ironrag_contracts::Timestamp,
) -> Vec<KnowledgeBundleEvidenceEdgeRow> {
    references
        .iter()
        .map(|reference| KnowledgeBundleEvidenceEdgeRow {
            bundle_id,
            evidence_id: reference.evidence_id,
            rank: reference.rank,
            score: reference.score,
            inclusion_reason: reference.inclusion_reason.clone(),
            created_at,
        })
        .collect()
}
