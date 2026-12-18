use super::{
    failures::{fail_embed_chunks_after_cleanup, fail_embed_chunks_if_cancelled},
    persistence::resolve_active_embedding_binding,
    reuse::{
        ResolveReusedRevisionChunkIdsInput, chunk_ids_missing_vectors, embed_coverage_is_complete,
        resolve_reused_revision_chunk_ids,
    },
    *,
};
use crate::{
    integrations::llm::LlmGateway,
    services::ops::billing::provider_reservation::ProviderCallReservation,
    shared::provider_send::ProviderSendScope,
};
use std::sync::atomic::{AtomicUsize, Ordering};

struct RevisionChunkEmbeddingReply {
    batch: Vec<usize>,
    response: EmbeddingBatchResponse,
    provider_call: ProviderCallReservation,
}

struct PersistedChunkEmbeddingBatch {
    vector_ids: Vec<Uuid>,
    dimensions: EmbeddingDimensions,
    usage_json: serde_json::Value,
}

pub(super) fn take_dimension_learning_batch(
    observed_dimensions: Option<EmbeddingDimensions>,
    batches: &mut Vec<ChunkEmbeddingBatch>,
) -> Option<ChunkEmbeddingBatch> {
    if observed_dimensions.is_some() || batches.is_empty() {
        return None;
    }
    Some(batches.remove(0))
}

struct RevisionChunkEmbeddingRun<'a> {
    service: &'a SearchService,
    state: &'a AppState,
    library_id: Uuid,
    revision_id: Uuid,
    attempt_id: Uuid,
    source_truth_version: i64,
    cancellation_token: &'a CancellationToken,
    binding: &'a ResolvedRuntimeBinding,
    embedding_profile_key: &'a str,
    freshness_generation: i64,
    ingest_attempt: IngestVectorWriteFence,
    total_chunk_count: usize,
    reused_chunk_count: usize,
}

impl RevisionChunkEmbeddingRun<'_> {
    async fn request_and_persist_batch(
        &self,
        chunks: &[&KnowledgeChunkRow],
        batch: Vec<usize>,
        expected_dimensions: Option<EmbeddingDimensions>,
    ) -> AnyhowResult<PersistedChunkEmbeddingBatch> {
        let mut reply = request_revision_chunk_embedding_batch(
            self.state,
            self.state.llm_gateway.as_ref(),
            RevisionChunkEmbeddingBatch {
                library_id: self.library_id,
                attempt_id: self.attempt_id,
                revision_id: self.revision_id,
                chunks,
                batch,
                binding: self.binding,
            },
            self.cancellation_token,
        )
        .await?;
        let result = self.persist_reply(chunks, &mut reply, expected_dimensions).await;
        if result.is_err() {
            // A rejected profile, invalid response or rolled-back write does not
            // undo the provider's work. Drop reconciliation covers cancellation.
            reply.provider_call.complete(&reply.response.usage_json).await?;
        }
        result
    }

    async fn persist_reply(
        &self,
        chunks: &[&KnowledgeChunkRow],
        reply: &mut RevisionChunkEmbeddingReply,
        expected_dimensions: Option<EmbeddingDimensions>,
    ) -> AnyhowResult<PersistedChunkEmbeddingBatch> {
        let RevisionChunkEmbeddingReply { batch, response, provider_call } = reply;
        let dimensions = validate_embedding_batch_dimensions(
            batch.len(),
            response.dimensions,
            &response.embeddings,
            expected_dimensions,
            "revision chunk batch",
        )?;
        let mut rows = Vec::with_capacity(batch.len());
        for (index, vector) in batch.iter().zip(std::mem::take(&mut response.embeddings)) {
            let chunk = chunks[*index];
            rows.push(KnowledgeChunkVectorRow {
                vector_id: Uuid::now_v7(),
                workspace_id: chunk.workspace_id,
                library_id: chunk.library_id,
                chunk_id: chunk.chunk_id,
                revision_id: chunk.revision_id,
                embedding_model_key: self.embedding_profile_key.to_owned(),
                vector_kind: KNOWLEDGE_CHUNK_VECTOR_KIND.to_owned(),
                dimensions: validate_embedding_vector_dimensions(
                    dimensions.get(),
                    &vector,
                    format!("chunk {}", chunk.chunk_id),
                )?,
                vector,
                freshness_generation: self.freshness_generation,
                created_at: Utc::now(),
                occurred_at: chunk.occurred_at,
                occurred_until: chunk.occurred_until,
            });
        }
        let _guard = self.service.vector_plane_read_guard(self.state, self.library_id).await?;
        ensure_active_embedding_profile_key(
            self.state,
            self.library_id,
            self.embedding_profile_key,
        )
        .await?;
        self.state.search_store.ensure_chunk_vector_shard(dimensions.get()).await?;
        let mut tx = self.state.persistence.postgres.begin().await?;
        self.state
            .search_store
            .upsert_ingest_chunk_vectors_bulk_fenced_in_transaction(
                &mut tx,
                &rows,
                &VectorWriteFence {
                    expected_source_truth_version: self.source_truth_version,
                    embedding_profile_key: self.embedding_profile_key.to_owned(),
                    ingest_attempt: Some(self.ingest_attempt),
                    advance_source_truth_version: false,
                },
                self.state,
            )
            .await?;
        let committed = provider_call.commit_with_result(tx).await;
        invalidate_library_vector_index_dimensions(self.library_id);
        if let Err(error) = committed {
            // Only our freshly allocated vector IDs prove an unacknowledged
            // commit. A matching chunk written by another attempt is not ours.
            let ids = rows.iter().map(|row| row.chunk_id).collect::<Vec<_>>();
            let saved = self
                .state
                .search_store
                .list_chunk_vectors_by_chunks(
                    &ids,
                    self.embedding_profile_key,
                    KNOWLEDGE_CHUNK_VECTOR_KIND,
                )
                .await?;
            if !rows.iter().all(|row| {
                saved.iter().any(|item| {
                    item.vector_id == row.vector_id
                        && item.chunk_id == row.chunk_id
                        && item.revision_id == self.revision_id
                        && item.freshness_generation == self.freshness_generation
                })
            }) {
                return Err(error.into());
            }
            provider_call.complete(&response.usage_json).await?;
        }
        Ok(PersistedChunkEmbeddingBatch {
            vector_ids: rows.into_iter().map(|row| row.vector_id).collect(),
            dimensions,
            usage_json: std::mem::take(&mut response.usage_json),
        })
    }

    async fn fail_coverage<T>(
        &self,
        cleanup_owned_vector_ids: &BTreeSet<Uuid>,
        error: anyhow::Error,
    ) -> std::result::Result<T, QueryServiceError> {
        fail_embed_chunks_after_cleanup(
            self.state,
            self.revision_id,
            self.source_truth_version,
            self.ingest_attempt,
            cleanup_owned_vector_ids,
            error,
        )
        .await
    }

    async fn sync_progress(&self, chunks_embedded: usize) {
        sync_embed_chunk_stage_progress(
            self.state,
            self.attempt_id,
            chunks_embedded.saturating_add(self.reused_chunk_count),
            self.total_chunk_count,
        )
        .await;
    }
}

async fn sync_embed_chunk_stage_progress(
    state: &AppState,
    attempt_id: Uuid,
    completed_units: usize,
    total_units: usize,
) {
    if total_units == 0 {
        return;
    }
    let command = RecordStageUnitProgressCommand {
        attempt_id,
        stage_name: INGEST_STAGE_EMBED_CHUNK.to_string(),
        completed_units: u32::try_from(completed_units).unwrap_or(u32::MAX),
        total_units: u32::try_from(total_units).unwrap_or(u32::MAX),
        details_json: serde_json::json!({}),
    };
    if let Err(error) =
        state.application_services.ingest.record_stage_unit_progress(state, command).await
    {
        tracing::warn!(
            attempt_id = %attempt_id,
            ?error,
            "failed to sync embed_chunk stage progress"
        );
    }
}

/// One revision's chunk-embedding batch: the library, attempt and revision it is
/// billed to, the chunks it indexes and the binding that must serve them.
pub(super) struct RevisionChunkEmbeddingBatch<'a> {
    pub(super) library_id: Uuid,
    pub(super) attempt_id: Uuid,
    pub(super) revision_id: Uuid,
    pub(super) chunks: &'a [&'a KnowledgeChunkRow],
    pub(super) batch: Vec<usize>,
    pub(super) binding: &'a ResolvedRuntimeBinding,
}

async fn request_revision_chunk_embedding_batch(
    state: &AppState,
    gateway: &dyn LlmGateway,
    embedding_batch: RevisionChunkEmbeddingBatch<'_>,
    cancellation_token: &CancellationToken,
) -> AnyhowResult<RevisionChunkEmbeddingReply> {
    let RevisionChunkEmbeddingBatch { library_id, attempt_id, revision_id, chunks, batch, binding } =
        embedding_batch;
    ensure_not_cancelled(cancellation_token)?;
    if let Some(bounds) = binding.embedding_input_bounds()
        && !bounds.accepts(batch.iter().map(|index| chunks[*index].normalized_text.as_str()))
    {
        return Err(crate::integrations::retry::ProviderCallError::local_request_rejected().into());
    }
    let inputs = batch.iter().map(|index| chunks[*index].normalized_text.clone()).collect();
    let first_offset = batch.first().copied().unwrap_or_default();
    let request = EmbeddingBatchRequest {
        provider_kind: binding.provider_kind.clone(),
        model_name: binding.model_name.clone(),
        inputs,
        api_key_override: binding.api_key.clone(),
        base_url_override: binding.provider_base_url.clone(),
        extra_parameters_json: binding.extra_parameters_json.clone(),
        dispatch: Some(binding.dispatch_authority()),
    };
    // One durable ledger row per physical send, written by the send admission
    // owner; the reservation carries the attribution this batch sends under. A
    // reservation failure rejects the dispatch instead of sending untracked.
    let mut provider_call =
        reserve_embedding_provider_call(state, attempt_id, library_id, binding, cancellation_token)
            .await?;
    let response = match dispatch_revision_chunk_embedding_batch(
        gateway,
        provider_call.send_scope(),
        request,
        cancellation_token,
    )
    .await
    {
        Ok(response) => response,
        Err(error) if anyhow_is_cancelled(&error) => return Err(error),
        Err(error) => {
            let provider_call_id = provider_call
                .send_scope()
                .current_send_id()
                .unwrap_or_else(|| provider_call.provider_call_id());
            tracing::warn!(%attempt_id, %revision_id, %provider_call_id, first_offset, "embed_chunk provider call failed");
            return Err(fail_embedding_provider_call(provider_call, error, provider_call_id).await);
        }
    };
    provider_call.observe_response_usage(&response.usage_json)?;
    Ok(RevisionChunkEmbeddingReply { batch, response, provider_call })
}

/// Reserves one durable ledger row for this batch before the paid request; a
/// cancellation or reservation failure rejects the dispatch.
async fn reserve_embedding_provider_call(
    state: &AppState,
    attempt_id: Uuid,
    library_id: Uuid,
    binding: &ResolvedRuntimeBinding,
    cancellation_token: &CancellationToken,
) -> AnyhowResult<ProviderCallReservation> {
    tokio::select! {
        _ = cancellation_token.cancelled() => Err(anyhow::Error::new(StageError::Cancelled)),
        result = ProviderCallReservation::reserve_ingest_attempt(
            state, attempt_id, binding.workspace_id, library_id, binding,
        ) => Ok(result?),
    }
}

/// Terminalizes a failed embedding batch call and maps it to the typed failure.
async fn fail_embedding_provider_call(
    mut provider_call: ProviderCallReservation,
    error: anyhow::Error,
    provider_call_id: Uuid,
) -> anyhow::Error {
    if let Err(settlement_error) = provider_call.fail().await {
        tracing::error!(%provider_call_id, %settlement_error, "embed_chunk failure could not be terminalized; drop reconciliation will retry");
        return anyhow::Error::new(settlement_error);
    }
    embedding_provider_failure(error, provider_call_id)
}

pub(super) fn embedding_provider_failure(
    error: anyhow::Error,
    provider_call_id: Uuid,
) -> anyhow::Error {
    match error.downcast::<crate::integrations::retry::ProviderCallError>() {
        Ok(error) => {
            error.report_terminal_failure();
            QueryServiceError::EmbeddingProvider { provider_call_id, failure: error.into() }.into()
        }
        Err(error) => error,
    }
}

pub(super) async fn dispatch_revision_chunk_embedding_batch(
    gateway: &dyn LlmGateway,
    provider_send_scope: ProviderSendScope,
    request: EmbeddingBatchRequest,
    cancellation_token: &CancellationToken,
) -> AnyhowResult<EmbeddingBatchResponse> {
    ensure_not_cancelled(cancellation_token)?;
    tokio::select! {
        biased;
        _ = cancellation_token.cancelled() => Err(anyhow::Error::new(StageError::Cancelled)),
        result = crate::shared::provider_send::with_provider_send(
            provider_send_scope,
            gateway.embed_many(request),
        ) => result,
    }
}

pub(super) fn revision_chunk_embedding_batches<I>(byte_lengths: I) -> Vec<ChunkEmbeddingBatch>
where
    I: IntoIterator<Item = usize>,
{
    let mut batches = Vec::new();
    let mut current = Vec::new();
    let mut current_bytes = 0usize;

    for (index, byte_len) in byte_lengths.into_iter().enumerate() {
        let exceeds_count = current.len() >= CHUNK_EMBEDDING_BATCH_SIZE;
        let exceeds_bytes = !current.is_empty()
            && current_bytes.saturating_add(byte_len) > CHUNK_EMBEDDING_BATCH_MAX_BYTES;
        if exceeds_count || exceeds_bytes {
            batches.push(std::mem::take(&mut current));
            current_bytes = 0;
        }
        current.push(index);
        current_bytes = current_bytes.saturating_add(byte_len);
    }

    if !current.is_empty() {
        batches.push(current);
    }
    batches
}

async fn learn_revision_embedding_dimensions(
    run: &RevisionChunkEmbeddingRun<'_>,
    chunks: &[&KnowledgeChunkRow],
    batches: &mut Vec<ChunkEmbeddingBatch>,
    observed_dimensions: Option<EmbeddingDimensions>,
    usage: &mut EmbeddingUsageTotals,
    persisted_vector_ids: &mut BTreeSet<Uuid>,
) -> std::result::Result<(EmbeddingDimensions, usize), QueryServiceError> {
    if let Some(dimensions) = observed_dimensions {
        return Ok((dimensions, 0));
    }
    let first_batch = take_dimension_learning_batch(observed_dimensions, batches).ok_or_else(|| {
        QueryServiceError::StateConflict {
            message: format!(
                "library {} has chunks but no real embedding batch was available to establish its vector dimension",
                run.library_id
            ),
        }
    })?;
    let persisted = run.request_and_persist_batch(chunks, first_batch, None).await?;
    usage.record(&persisted.usage_json);
    let count = persisted.vector_ids.len();
    persisted_vector_ids.extend(persisted.vector_ids);
    run.sync_progress(count).await;
    fail_embed_chunks_if_cancelled(run.revision_id, run.cancellation_token)?;
    Ok((persisted.dimensions, count))
}

/// Inputs for [`persist_revision_embedding_batches`].
struct PersistRevisionEmbeddingBatchesInput<'a> {
    run: &'a RevisionChunkEmbeddingRun<'a>,
    chunks: &'a [&'a KnowledgeChunkRow],
    batches: Vec<ChunkEmbeddingBatch>,
    expected_dimensions: EmbeddingDimensions,
    parallelism: usize,
    initial_chunks_embedded: usize,
    usage: &'a mut EmbeddingUsageTotals,
    persisted_vector_ids: &'a mut BTreeSet<Uuid>,
}

async fn persist_revision_embedding_batches(
    input: PersistRevisionEmbeddingBatchesInput<'_>,
) -> std::result::Result<usize, QueryServiceError> {
    let PersistRevisionEmbeddingBatchesInput {
        run,
        chunks,
        batches,
        expected_dimensions,
        parallelism,
        initial_chunks_embedded,
        usage,
        persisted_vector_ids,
    } = input;
    let remaining = batches.into_iter().take_while(|_| !run.cancellation_token.is_cancelled());
    let chunks_embedded = AtomicUsize::new(initial_chunks_embedded);
    let mut pending = stream::iter(remaining)
        .map(|batch| async {
            let persisted =
                run.request_and_persist_batch(chunks, batch, Some(expected_dimensions)).await?;
            let count = persisted.vector_ids.len();
            let before = chunks_embedded.fetch_add(count, Ordering::Relaxed);
            // Progress updates lock the attempt. Keep polling sibling admissions
            // and writes so they can release their SHARE locks on that row.
            if !run.cancellation_token.is_cancelled() {
                run.sync_progress(before + count).await;
            }
            Ok::<_, anyhow::Error>(persisted)
        })
        .buffer_unordered(parallelism);
    let mut failure = None;
    while let Some(batch_result) = pending.next().await {
        match batch_result {
            Ok(persisted) => {
                usage.record(&persisted.usage_json);
                persisted_vector_ids.extend(persisted.vector_ids);
            }
            Err(error) => {
                // Drain paid responses. Failure of another batch does not
                // invalidate vectors that passed their own checks and committed.
                failure.get_or_insert(error);
                run.cancellation_token.cancel();
            }
        }
    }
    if let Some(error) = failure {
        return Err(error.into());
    }
    fail_embed_chunks_if_cancelled(run.revision_id, run.cancellation_token)?;
    Ok(chunks_embedded.load(Ordering::Relaxed))
}

async fn verify_revision_embedding_coverage(
    run: &RevisionChunkEmbeddingRun<'_>,
    chunks_embedded: usize,
    cleanup_owned_vector_ids: &BTreeSet<Uuid>,
) -> std::result::Result<(), QueryServiceError> {
    fail_embed_chunks_if_cancelled(run.revision_id, run.cancellation_token)?;
    if !embed_coverage_is_complete(chunks_embedded, run.reused_chunk_count, run.total_chunk_count) {
        return run
            .fail_coverage(
                cleanup_owned_vector_ids,
                anyhow!(
                    "embedding coverage mismatch for revision {}: {} chunks, {} embedded, {} reused",
                    run.revision_id,
                    run.total_chunk_count,
                    chunks_embedded,
                    run.reused_chunk_count,
                ),
            )
            .await;
    }
    let persisted_vector_count = run
        .state
        .search_store
        .count_chunk_vectors_by_revision(
            run.revision_id,
            run.embedding_profile_key,
            KNOWLEDGE_CHUNK_VECTOR_KIND,
            run.freshness_generation,
        )
        .await
        .with_context(|| {
            format!(
                "failed to verify persisted chunk-vector coverage for revision {}",
                run.revision_id
            )
        })?;
    ensure_not_cancelled(run.cancellation_token)?;
    if persisted_vector_count == run.total_chunk_count {
        return Ok(());
    }
    run.fail_coverage(
        cleanup_owned_vector_ids,
        anyhow!(
            "persisted chunk-vector coverage mismatch for revision {}: {} chunks, {} current vectors",
            run.revision_id,
            run.total_chunk_count,
            persisted_vector_count,
        ),
    )
    .await
}

pub(super) fn embedding_usage_token_counts(
    usage: &EmbeddingUsageTotals,
) -> (Option<i32>, Option<i32>, Option<i32>) {
    let prompt_tokens =
        usage.saw_prompt.then(|| i32::try_from(usage.prompt_tokens).unwrap_or(i32::MAX));
    let completion_tokens =
        usage.saw_completion.then(|| i32::try_from(usage.completion_tokens).unwrap_or(i32::MAX));
    let total_tokens = if usage.saw_total {
        Some(i32::try_from(usage.total_tokens).unwrap_or(i32::MAX))
    } else if usage.saw_prompt || usage.saw_completion {
        Some(
            i32::try_from(usage.prompt_tokens.saturating_add(usage.completion_tokens))
                .unwrap_or(i32::MAX),
        )
    } else {
        None
    };
    (prompt_tokens, completion_tokens, total_tokens)
}

/// Inputs for [`SearchService::embed_chunks_for_revision`].
pub struct EmbedRevisionChunksInput<'a> {
    pub state: &'a AppState,
    pub library_id: Uuid,
    pub revision_id: Uuid,
    pub attempt_id: Uuid,
    pub vector_write_source_truth_version: i64,
    pub cancellation_token: &'a CancellationToken,
}

impl SearchService {
    /// Embeds every chunk of a single revision using the library's active
    /// EmbedChunk binding, persists the vectors into per-dim vector relations,
    /// and returns per-stage usage
    /// for billing + stage-event reporting.
    ///
    /// Called inline from the ingest worker and inline-mutation pipelines
    /// so a newly readable revision gets queryable vectors before graph
    /// extraction runs. The revision's `vector_state` / library's
    /// `active_vector_generation` only flip to "ready" when this returns
    /// a matching chunks_embedded count — no silent "pretend ready"
    /// divergence between revision metadata and actual vector inventory.
    pub async fn embed_chunks_for_revision(
        &self,
        input: EmbedRevisionChunksInput<'_>,
    ) -> std::result::Result<EmbedChunksStageOutcome, QueryServiceError> {
        let EmbedRevisionChunksInput {
            state,
            library_id,
            revision_id,
            attempt_id,
            vector_write_source_truth_version,
            cancellation_token,
        } = input;
        ensure_not_cancelled(cancellation_token)?;
        let revision = state
            .document_store
            .get_revision(revision_id)
            .await
            .with_context(|| format!("failed to load revision {revision_id}"))?
            .ok_or_else(|| anyhow!("knowledge revision {revision_id} not found"))?;
        let chunks = state
            .document_store
            .list_chunks_by_revision(revision_id)
            .await
            .with_context(|| format!("failed to list chunks for revision {revision_id}"))?;
        ensure_not_cancelled(cancellation_token)?;
        if chunks.is_empty() {
            return Ok(EmbedChunksStageOutcome::default());
        }

        // The caller captures this snapshot before entering the stage so the
        // same fence can authorize success or failure publication even when a
        // provider call returns an error.
        if vector_write_source_truth_version <= 0 {
            return Err(QueryServiceError::StateConflict {
                message: "embed_chunk requires a positive source-truth fence".to_string(),
            });
        }
        let ingest_attempt = IngestVectorWriteFence { attempt_id, revision_id };
        let mut persisted_vector_ids = BTreeSet::new();
        let binding = resolve_active_embedding_binding(state, library_id).await?;
        ensure_not_cancelled(cancellation_token)?;
        let embedding_model_key = binding.embedding_execution_profile_key();
        let parallelism = state.settings.ingestion_embedding_parallelism.max(1);
        let freshness_generation = revision.revision_number;
        let (dimension_state, reused_chunk_ids) =
            resolve_reused_revision_chunk_ids(ResolveReusedRevisionChunkIdsInput {
                service: self,
                state,
                library_id,
                revision_id,
                chunks: &chunks,
                binding: &binding,
                embedding_profile_key: &embedding_model_key,
                freshness_generation,
                source_truth_version: vector_write_source_truth_version,
                ingest_attempt,
                cleanup_owned_vector_ids: &mut persisted_vector_ids,
            })
            .await?;
        ensure_not_cancelled(cancellation_token)?;
        // Resume path: only the chunks not already covered by a persisted /
        // reusable vector are embedded on this attempt. After a transient failure
        // that preserved partial vectors, the prior batches land in
        // `reused_chunk_ids` and the retry pays only for the missing remainder.
        let chunk_ids = chunks.iter().map(|chunk| chunk.chunk_id).collect::<Vec<_>>();
        let missing_chunk_ids: BTreeSet<Uuid> =
            chunk_ids_missing_vectors(&chunk_ids, &reused_chunk_ids).into_iter().collect();
        let chunks_to_embed: Vec<&KnowledgeChunkRow> =
            chunks.iter().filter(|chunk| missing_chunk_ids.contains(&chunk.chunk_id)).collect();
        sync_embed_chunk_stage_progress(state, attempt_id, reused_chunk_ids.len(), chunks.len())
            .await;

        let provider_kind_owned = binding.provider_kind.clone();
        let model_name_owned = binding.model_name.clone();

        let mut batches = revision_chunk_embedding_batches(
            chunks_to_embed.iter().map(|chunk| chunk.normalized_text.len()),
        );
        let chunks_ref = &chunks_to_embed;
        let observed_dimensions = match dimension_state {
            EmbeddingDimensionState::Known(dimensions) => Some(dimensions),
            EmbeddingDimensionState::Unobserved => None,
        };
        let mut usage = EmbeddingUsageTotals::default();
        let batch_cancellation = cancellation_token.child_token();
        let run = RevisionChunkEmbeddingRun {
            service: self,
            state,
            library_id,
            revision_id,
            attempt_id,
            source_truth_version: vector_write_source_truth_version,
            cancellation_token: &batch_cancellation,
            binding: &binding,
            embedding_profile_key: &embedding_model_key,
            freshness_generation,
            ingest_attempt,
            total_chunk_count: chunks.len(),
            reused_chunk_count: reused_chunk_ids.len(),
        };
        let (expected_dimensions, learned_chunk_count) =
            Box::pin(learn_revision_embedding_dimensions(
                &run,
                chunks_ref,
                &mut batches,
                observed_dimensions,
                &mut usage,
                &mut persisted_vector_ids,
            ))
            .await?;
        let chunks_embedded =
            persist_revision_embedding_batches(PersistRevisionEmbeddingBatchesInput {
                run: &run,
                chunks: chunks_ref.as_slice(),
                batches,
                expected_dimensions,
                parallelism,
                initial_chunks_embedded: learned_chunk_count,
                usage: &mut usage,
                persisted_vector_ids: &mut persisted_vector_ids,
            })
            .await?;
        verify_revision_embedding_coverage(&run, chunks_embedded, &persisted_vector_ids).await?;

        let (prompt_tokens, completion_tokens, total_tokens) = embedding_usage_token_counts(&usage);

        let usage_json = serde_json::json!({
            "provider_kind": provider_kind_owned,
            "model_name": model_name_owned,
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "total_tokens": total_tokens,
            "chunks_embedded": chunks_embedded,
            "chunks_reused": reused_chunk_ids.len(),
        });

        Ok(EmbedChunksStageOutcome {
            embedding_profile_key: Some(embedding_model_key),
            chunks_embedded,
            chunks_reused: reused_chunk_ids.len(),
            usage_json: (chunks_embedded > 0).then_some(usage_json),
            provider_kind: Some(provider_kind_owned),
            model_name: Some(model_name_owned),
            prompt_tokens,
            completion_tokens,
            total_tokens,
        })
    }
}
