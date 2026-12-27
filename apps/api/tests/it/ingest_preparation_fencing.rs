use crate::{
    content_lifecycle_support::{ContentLifecycleFixture, PendingReplacement},
    postgres_activity::wait_for_blocked_query,
    temp_postgres_database,
};

use anyhow::{Context, Result, anyhow};
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgPool, PgPoolOptions};
use uuid::Uuid;

use temp_postgres_database::TempPostgresDatabase;

use ironrag_backend::{
    app::config::Settings,
    domains::query_ir::SourceSliceDirection,
    domains::webhook::{WebhookEvent, revision_ready_event_id},
    infra::{
        knowledge_plane::{
            DocumentPointersUpdate, DocumentStore, IngestAttemptMutationOutcome,
            IngestRevisionExtractArtifact, IngestRevisionWriteAuthority,
        },
        knowledge_rows::{
            KnowledgeStructuredBlockRow, KnowledgeStructuredRevisionRow, KnowledgeTechnicalFactRow,
        },
        postgres::pg_document_store::PgDocumentStore,
        repositories::{
            admission_repository::{
                AdmissionOutcome, ContentAdmissionBundle, ContentAdmissionTarget,
                admit_content_with_failpoint, admit_web_capture_materialization_with_failpoint,
            },
            catalog_repository, content_chunk_repository, content_document_repository,
            content_knowledge_projection_repository, content_mutation_repository,
            content_revision_repository, ingest_repository,
        },
    },
    services::content::service::{
        AppendInlineMutationCommand, CreateDocumentCommand, CreateRevisionCommand,
        PromoteHeadCommand,
    },
};

fn authority(
    workspace_id: Uuid,
    library_id: Uuid,
    attempt_id: Uuid,
    revision_id: Uuid,
) -> IngestRevisionWriteAuthority {
    IngestRevisionWriteAuthority { workspace_id, library_id, attempt_id, revision_id }
}

fn structured_artifact(
    workspace_id: Uuid,
    library_id: Uuid,
    document_id: Uuid,
    revision_id: Uuid,
    marker: &str,
) -> (KnowledgeStructuredRevisionRow, KnowledgeStructuredBlockRow) {
    let now = ironrag_contracts::Timestamp::now();
    let block_id = Uuid::new_v5(&revision_id, marker.as_bytes());
    (
        KnowledgeStructuredRevisionRow {
            revision_id,
            workspace_id,
            library_id,
            document_id,
            preparation_state: marker.to_string(),
            normalization_profile: format!("neutral-profile-{marker}"),
            source_format: "text".to_string(),
            language_code: None,
            block_count: 1,
            chunk_count: 1,
            typed_fact_count: 1,
            outline_json: serde_json::json!([{ "blockId": block_id, "marker": marker }]),
            prepared_at: now,
            updated_at: now,
        },
        KnowledgeStructuredBlockRow {
            block_id,
            workspace_id,
            library_id,
            document_id,
            revision_id,
            ordinal: 0,
            block_kind: "paragraph".to_string(),
            text: format!("{marker} structured evidence"),
            normalized_text: format!("{marker} structured evidence"),
            heading_trail: vec![marker.to_string()],
            section_path: vec![marker.to_string()],
            page_number: None,
            span_start: Some(0),
            span_end: Some(24),
            parent_block_id: None,
            table_coordinates_json: None,
            code_language: None,
            created_at: now,
            updated_at: now,
        },
    )
}

fn chunk_projection(
    workspace_id: Uuid,
    library_id: Uuid,
    document_id: Uuid,
    revision_id: Uuid,
    support_block_id: Uuid,
    marker: &str,
) -> content_chunk_repository::NewContentChunkProjection {
    content_chunk_repository::NewContentChunkProjection {
        workspace_id,
        library_id,
        document_id,
        revision_id,
        chunk_index: 0,
        start_offset: 0,
        end_offset: 20,
        token_count: Some(3),
        chunk_kind: Some("paragraph".to_string()),
        content_text: format!("{marker} chunk evidence"),
        normalized_text: format!("{marker} chunk evidence"),
        text_checksum: format!("sha256:{marker}"),
        support_block_ids: vec![support_block_id],
        section_path: vec![marker.to_string()],
        heading_trail: vec![marker.to_string()],
        literal_digest: None,
        chunk_state: "ready".to_string(),
        text_generation: Some(1),
        vector_generation: None,
        quality_score: Some(1.0),
        window_text: Some(format!("{marker} chunk evidence")),
        occurred_at: None,
        occurred_until: None,
    }
}

/// The row identity and supporting evidence for one seeded technical fact.
struct TechnicalFactSeed<'a> {
    workspace_id: Uuid,
    library_id: Uuid,
    document_id: Uuid,
    revision_id: Uuid,
    support_block_id: Uuid,
    support_chunk_id: Uuid,
    marker: &'a str,
}

fn technical_fact(seed: TechnicalFactSeed<'_>) -> KnowledgeTechnicalFactRow {
    let now = ironrag_contracts::Timestamp::now();
    KnowledgeTechnicalFactRow {
        fact_id: Uuid::new_v5(&seed.revision_id, format!("fact:{}", seed.marker).as_bytes()),
        workspace_id: seed.workspace_id,
        library_id: seed.library_id,
        document_id: seed.document_id,
        revision_id: seed.revision_id,
        fact_kind: "identifier".to_string(),
        normalized_value_text: seed.marker.to_string(),
        normalized_value_exact: seed.marker.to_string(),
        normalized_value_json: serde_json::json!({ "value": seed.marker }),
        display_value: seed.marker.to_string(),
        qualifiers_json: serde_json::json!([]),
        support_block_ids: vec![seed.support_block_id],
        support_chunk_ids: vec![seed.support_chunk_id],
        confidence: Some(1.0),
        extraction_kind: "deterministic".to_string(),
        conflict_group_id: None,
        created_at: now,
        updated_at: now,
    }
}

struct ContentMutationRevisionScope {
    workspace_id: Uuid,
    library_id: Uuid,
    document_id: Uuid,
    revision_id: Uuid,
}

/// Creates the upload mutation, its pending item and the leased
/// content-mutation job the fencing tests drive directly, without a worker.
async fn create_leased_content_mutation_job(
    pool: &PgPool,
    scope: ContentMutationRevisionScope,
    dedupe_key: String,
    file_name: &str,
) -> Result<ingest_repository::IngestJobRow> {
    let ContentMutationRevisionScope { workspace_id, library_id, document_id, revision_id } = scope;
    let revision = content_revision_repository::get_revision_by_id(pool, revision_id)
        .await?
        .context("preparation fixture revision missing")?;
    anyhow::ensure!(
        (revision.workspace_id, revision.library_id, revision.document_id)
            == (workspace_id, library_id, document_id),
        "preparation fixture revision scope mismatch"
    );
    let request_identity = serde_json::json!({
        "workspaceId":workspace_id,"libraryId":library_id,"operationKind":"upload","sourceIdentity":null,"materializationToken":null,
        "target":{"kind":"existing","documentId":document_id},
        "revision":{"contentSourceKind":revision.content_source_kind,"baseRevisionId":null,"visibilityIntentId":null},
        "replacement":{"checksum":revision.checksum,"byteSize":revision.byte_size,"mimeType":revision.mime_type,"fileName":file_name,
            "title":revision.title,"languageCode":revision.language_code,"sourceUri":revision.source_uri,"documentHint":revision.document_hint},
    });
    let mutation = content_mutation_repository::create_mutation(
        pool,
        &content_mutation_repository::NewContentMutation {
            request_identity: &request_identity,
            workspace_id,
            library_id,
            operation_kind: "upload",
            requested_by_principal_id: None,
            request_surface: "internal",
            idempotency_key: None,
            source_identity: None,
            mutation_state: "running",
            failure_code: None,
            conflict_code: None,
        },
    )
    .await?;
    let mutation_item = content_mutation_repository::create_mutation_item(
        pool,
        &content_mutation_repository::NewContentMutationItem {
            mutation_id: mutation.id,
            document_id,
            base_revision_id: None,
            result_revision_id: Some(revision_id),
            item_state: "pending",
            message: None,
        },
    )
    .await?;
    let job = ingest_repository::create_ingest_job(
        pool,
        &ingest_repository::NewIngestJob {
            workspace_id,
            library_id,
            mutation_id: Some(mutation.id),
            mutation_item_id: Some(mutation_item.id),
            connector_id: None,
            async_operation_id: None,
            knowledge_document_id: Some(document_id),
            knowledge_revision_id: Some(revision_id),
            job_kind: "content_mutation".to_string(),
            queue_state: "leased".to_string(),
            priority: 10,
            dedupe_key: Some(dedupe_key),
            queued_at: Some(ironrag_contracts::Timestamp::now()),
            available_at: Some(ironrag_contracts::Timestamp::now()),
            completed_at: None,
        },
    )
    .await?;
    Ok(job)
}

/// Creates one leased attempt for a job from
/// [`create_leased_content_mutation_job`].
async fn lease_content_mutation_attempt(
    pool: &PgPool,
    job_id: Uuid,
    attempt_number: i32,
    lease_token: &str,
    progress_percent: i32,
) -> Result<ingest_repository::IngestAttemptRow> {
    let attempt = ingest_repository::create_ingest_attempt(
        pool,
        &ingest_repository::NewIngestAttempt {
            job_id,
            attempt_number,
            worker_principal_id: None,
            lease_token: Some(lease_token.to_string()),
            knowledge_generation_id: None,
            attempt_state: "leased".to_string(),
            current_stage: Some("prepare_structure".to_string()),
            started_at: Some(ironrag_contracts::Timestamp::now()),
            heartbeat_at: Some(ironrag_contracts::Timestamp::now()),
            finished_at: None,
            failure_class: None,
            failure_code: None,
            failure_message: None,
            progress_percent,
            retryable: true,
        },
    )
    .await?;
    Ok(attempt)
}

#[tokio::test]
#[ignore = "requires isolated postgres with required extensions; no providers"]
async fn bounded_preparation_rebuilds_only_authorized_derived_chunks_without_losing_source()
-> Result<()> {
    use ironrag_backend::{
        app::seed_clean_v1_ai_catalog,
        infra::repositories::ai_repository,
        shared::{
            extraction::file_extract::build_inline_text_extraction_plan,
            secret_encryption::SecretPurpose,
        },
    };
    use tokio_util::sync::CancellationToken;

    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let state = &fixture.state;
        let pool = &state.persistence.postgres;
        seed_clean_v1_ai_catalog(pool).await?;
        let provider = ai_repository::list_provider_catalog(pool)
            .await?
            .into_iter()
            .find(|provider| provider.provider_kind == "openai")
            .context("seeded OpenAI provider")?;
        let model = ai_repository::list_model_catalog(pool, Some(provider.id))
            .await?
            .into_iter()
            .find(|model| model.model_name == "text-embedding-3-large")
            .context("seeded embedding contract")?;
        let account_id = Uuid::now_v7();
        let fixture_key = state.credential_cipher.encrypt(
            SecretPurpose::AiAccountApiKey,
            account_id,
            "synthetic-preparation-only-not-sent",
        )?;
        let account = ai_repository::create_account(
            pool,
            ai_repository::NewAiAccount {
                account_id,
                scope_kind: "library",
                workspace_id: Some(fixture.workspace_id),
                library_id: Some(fixture.library_id),
                provider_catalog_id: provider.id,
                label: "bounded-preparation-fixture",
                base_url: None,
                created_by_principal_id: None,
            },
            Some(&fixture_key),
        )
        .await?;
        ai_repository::create_binding(
            pool,
            ai_repository::CreateAiBindingInput {
                scope_kind: "library",
                workspace_id: Some(fixture.workspace_id),
                library_id: Some(fixture.library_id),
                binding_purpose: "embed_chunk",
                account_id: account.id,
                provider_catalog_id: provider.id,
                model_catalog_id: model.id,
                system_prompt: None,
                temperature: None,
                top_p: None,
                max_output_tokens_override: None,
                extra_parameters_json: serde_json::json!({}),
                binding_state: "active",
                updated_by_principal_id: None,
            },
        )
        .await?;
        let text = "🦀".repeat(4620);
        let plan = build_inline_text_extraction_plan(&text);
        let normalized = plan.normalized_text.as_deref().context("normalized fixture")?;
        let checksum = format!("sha256:{}", hex::encode(Sha256::digest(text.as_bytes())));
        let extracted_checksum = hex::encode(Sha256::digest(normalized.as_bytes()));
        let document = state
            .application_services
            .content
            .create_document(
                state,
                CreateDocumentCommand {
                    workspace_id: fixture.workspace_id,
                    library_id: fixture.library_id,
                    external_key: Some(format!("bounded-preparation-{}", Uuid::now_v7())),
                    file_name: Some("bounded-fixture.txt".into()),
                    created_by_principal_id: None,
                    parent_external_key: None,
                },
            )
            .await
            .context("create bounded fixture document")?;
        let admission = crate::content_repository::unbound_mutation_admission(
            ironrag_contracts::documents::ReplacementIdentity {
                checksum: checksum.clone(),
                mime_type: "text/plain".into(),
                byte_size: i64::try_from(text.len())?,
                file_name: "bounded-fixture.txt".into(),
                title: None,
                language_code: None,
                source_uri: None,
                document_hint: None,
            },
        )?;
        let created = content_revision_repository::create_revision_with_projection(
            pool,
            &content_revision_repository::NewContentRevisionProjection {
                admission_identity: Some(&admission),
                document_id: document.id,
                workspace_id: fixture.workspace_id,
                library_id: fixture.library_id,
                content_source_kind: "upload",
                checksum: &checksum,
                mime_type: "text/plain",
                byte_size: i64::try_from(text.len())?,
                title: None,
                language_code: None,
                source_uri: None,
                document_hint: None,
                storage_key: None,
                created_by_principal_id: None,
            },
        )
        .await
        .context("create bounded fixture source revision")?;
        let content_revision_repository::CreateContentRevisionOutcome::Created(revision) = created
        else {
            anyhow::bail!("fixture revision was not created");
        };
        let job = create_leased_content_mutation_job(
            pool,
            ContentMutationRevisionScope {
                workspace_id: fixture.workspace_id,
                library_id: fixture.library_id,
                document_id: document.id,
                revision_id: revision.id,
            },
            format!("bounded-preparation-{}", revision.id),
            "bounded-fixture.txt",
        )
        .await?;
        let attempt =
            lease_content_mutation_attempt(pool, job.id, 1, "bounded-preparation", 30).await?;
        let fence = authority(fixture.workspace_id, fixture.library_id, attempt.id, revision.id);
        let extraction = state
            .document_store
            .update_revision_extract_artifact_fenced(
                fence,
                "text_readable",
                IngestRevisionExtractArtifact::Replace {
                    normalized_text: normalized,
                    text_checksum: &extracted_checksum,
                    text_readable_at: Some(ironrag_contracts::Timestamp::now()),
                    image_checksum: None,
                },
            )
            .await
            .context("persist bounded fixture extraction")?;
        assert!(matches!(extraction, IngestAttemptMutationOutcome::Applied(_)));
        let before: serde_json::Value =
            sqlx::query_scalar("select to_jsonb(j) from ingest_job j where id=$1")
                .bind(job.id)
                .fetch_one(pool)
                .await
                .context("capture bounded fixture job before preparation")?;
        let mut expected_chunks = None;
        for _ in 0..2 {
            let prepared = state
                .application_services
                .content
                .prepare_and_persist_revision_structure(
                    state,
                    fence,
                    &plan,
                    &CancellationToken::new(),
                )
                .await
                .context("prepare bounded fixture revision through native service")?;
            assert!(matches!(prepared, IngestAttemptMutationOutcome::Applied(_)));
            let chunks =
                content_chunk_repository::list_chunks_by_revision(pool, revision.id).await?;
            assert!(chunks.len() >= 3);
            let mut covered = std::collections::BTreeSet::new();
            let mut identity = Vec::new();
            for chunk in &chunks {
                assert!(chunk.normalized_text.len() <= 8192);
                assert!(!chunk.normalized_text.trim().is_empty());
                let source_slice: String = normalized
                    .chars()
                    .skip(usize::try_from(chunk.start_offset)?)
                    .take(usize::try_from(chunk.end_offset - chunk.start_offset)?)
                    .collect();
                assert_eq!(source_slice, chunk.normalized_text);
                covered.extend(chunk.start_offset..chunk.end_offset);
                identity.push((
                    chunk.id,
                    chunk.text_checksum.clone(),
                    chunk.start_offset,
                    chunk.end_offset,
                ));
            }
            assert_eq!(covered.len(), normalized.chars().count());
            if let Some(expected) = &expected_chunks {
                assert_eq!(&identity, expected);
            } else {
                expected_chunks = Some(identity);
            }
        }
        let source = content_revision_repository::get_revision_by_id(pool, revision.id)
            .await?
            .context("revision retained")?;
        assert_eq!(source.checksum, checksum);
        assert_eq!(source.byte_size, i64::try_from(text.len())?);
        assert_eq!(source.document_id, document.id);
        let after: serde_json::Value =
            sqlx::query_scalar("select to_jsonb(j) from ingest_job j where id=$1")
                .bind(job.id)
                .fetch_one(pool)
                .await?;
        assert_eq!(after, before, "preparation must not mutate job lifecycle");
        Ok(())
    }
    .await;
    let cleanup = fixture.cleanup().await;
    result?;
    cleanup?;
    Ok(())
}

async fn admit_chunk_writer_bundle(
    fixture: &ContentLifecycleFixture,
) -> Result<(IngestRevisionWriteAuthority, ContentAdmissionBundle)> {
    let pool = &fixture.state.persistence.postgres;
    let library = fixture.library_id;
    let request = crate::atomic_admission::content_request(fixture, &Uuid::now_v7().to_string());
    let bundle = admit_content_with_failpoint(pool, &request, None).await?.into_bundle();
    let revision = bundle.revision.as_ref().context("admitted revision")?.id;
    let job = bundle.job.as_ref().context("admitted job")?.id;
    ingest_repository::claim_queued_ingest_job_by_id(pool, job, "chunk-lease", "worker")
        .await?
        .context("claim chunk job")?;
    let attempt = lease_content_mutation_attempt(pool, job, 1, "chunk-lease", 30).await?;
    Ok((authority(fixture.workspace_id, library, attempt.id, revision), bundle))
}

async fn admit_chunk_writer(
    fixture: &ContentLifecycleFixture,
) -> Result<(IngestRevisionWriteAuthority, Uuid)> {
    let (owner, bundle) = admit_chunk_writer_bundle(fixture).await?;
    Ok((owner, bundle.document.id))
}

async fn install_preparation_gate(pool: &PgPool) -> Result<()> {
    sqlx::raw_sql(
        "create function hold_preparation_insert() returns trigger language plpgsql as $$
         begin perform pg_advisory_xact_lock(811, 1); return null; end $$;
         create trigger hold_insert after insert on knowledge_chunk
         for each statement execute function hold_preparation_insert();
         create trigger hold_insert after insert on knowledge_structured_block
         for each statement execute function hold_preparation_insert();
         create trigger hold_insert after insert on knowledge_technical_fact
         for each statement execute function hold_preparation_insert()",
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn block_preparation_insert(
    pool: &PgPool,
) -> Result<(sqlx::Transaction<'_, sqlx::Postgres>, i32)> {
    let mut gate = pool.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(811, 1)").execute(&mut *gate).await?;
    let pid = sqlx::query_scalar("select pg_backend_pid()").fetch_one(&mut *gate).await?;
    Ok((gate, pid))
}

async fn assert_chunk_pair(
    pool: &PgPool,
    revision: Uuid,
    id: Uuid,
    expected: &content_chunk_repository::NewContentChunkProjection,
) -> Result<()> {
    let source = sqlx::query_as::<_, (Uuid, String)>(
        "select id, normalized_text from content_chunk where revision_id = $1",
    )
    .bind(revision)
    .fetch_all(pool)
    .await?;
    let projection = sqlx::query_as::<_, (Uuid, String)>(
        "select chunk_id, content_text from knowledge_chunk where revision_id = $1",
    )
    .bind(revision)
    .fetch_all(pool)
    .await?;
    assert_eq!(source, vec![(id, expected.normalized_text.clone())]);
    assert_eq!(projection, vec![(id, expected.content_text.clone())]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated postgres with required extensions"]
async fn waiting_chunk_publisher_cannot_take_the_parent_under_a_sibling_writer() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let pool = &fixture.state.persistence.postgres;
        let (first, first_doc) = admit_chunk_writer(&fixture).await?;
        let (second, second_doc) = admit_chunk_writer(&fixture).await?;
        let projection = |owner: IngestRevisionWriteAuthority, doc, marker| {
            chunk_projection(
                owner.workspace_id,
                owner.library_id,
                doc,
                owner.revision_id,
                Uuid::now_v7(),
                marker,
            )
        };
        let a = [projection(first, first_doc, "first")];
        let b = [projection(second, second_doc, "second")];
        install_preparation_gate(pool).await?;
        let (gate, blocker) = block_preparation_insert(pool).await?;
        let replace = content_chunk_repository::replace_chunks_with_projection_fenced;
        let first_write = async { Ok::<_, anyhow::Error>(replace(pool, first, &a).await?) };
        let second_write = async {
            wait_for_blocked_query(pool, blocker, "insert into knowledge_chunk").await?;
            let mut parent = pool.begin().await?;
            let pid = sqlx::query_scalar(
                "select pg_backend_pid() from catalog_library where id = $1 for no key update",
            )
            .bind(first.library_id)
            .fetch_one(&mut *parent)
            .await?;
            gate.rollback().await?;
            let probe = wait_for_blocked_query(pool, pid, "from catalog_library").await?;
            let release = async {
                wait_for_blocked_query(pool, probe, "pg_advisory_xact_lock").await?;
                parent.commit().await?;
                Ok::<_, anyhow::Error>(())
            };
            let write = async { Ok::<_, anyhow::Error>(replace(pool, second, &b).await?) };
            let (outcome, ()) = tokio::try_join!(write, release)?;
            Ok::<_, anyhow::Error>(outcome)
        };
        let outcomes = tokio::try_join!(first_write, second_write)?;
        for (outcome, owner, expected) in [(outcomes.0, first, &a[0]), (outcomes.1, second, &b[0])]
        {
            let IngestAttemptMutationOutcome::Applied(rows) = outcome else {
                anyhow::bail!("a sibling lost its lease");
            };
            assert_chunk_pair(pool, owner.revision_id, rows[0].id, expected).await?;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await;
    fixture.cleanup().await?;
    result?
}

#[tokio::test]
#[ignore = "requires isolated postgres with required extensions"]
async fn visibility_intents_pass_slow_block_and_fact_writes() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let pool = &fixture.state.persistence.postgres;
        let store = PgDocumentStore { pool: pool.clone() };
        let (owner, document_id) = admit_chunk_writer(&fixture).await?;
        let sibling = fixture
            .state
            .application_services
            .content
            .create_document(
                &fixture.state,
                CreateDocumentCommand {
                    workspace_id: owner.workspace_id,
                    library_id: owner.library_id,
                    external_key: Some("sibling".into()),
                    file_name: Some("sibling.txt".into()),
                    created_by_principal_id: None,
                    parent_external_key: None,
                },
            )
            .await?;
        let mut payload = crate::atomic_admission::content_request(&fixture, "replacement");
        payload.target = ContentAdmissionTarget::Existing { document_id: sibling.id };
        let intent =
            |key| crate::atomic_admission::admit_replacement_intent(&fixture, &payload, key);
        let (metadata, block) = structured_artifact(
            owner.workspace_id,
            owner.library_id,
            document_id,
            owner.revision_id,
            "preparing",
        );
        install_preparation_gate(pool).await?;
        let (gate, blocker) = block_preparation_insert(pool).await?;
        let admission = async {
            wait_for_blocked_query(pool, blocker, "INSERT INTO knowledge_structured_block").await?;
            let first = intent("during-blocks").await?;
            assert_eq!(intent("during-blocks").await?, first);
            assert!(store.get_structured_revision(owner.revision_id).await?.is_none());
            gate.rollback().await?;
            Ok::<_, anyhow::Error>(first)
        };
        let write = store.replace_structured_revision_artifact_fenced(
            owner,
            &metadata,
            std::slice::from_ref(&block),
        );
        let (result, first) = tokio::try_join!(write, admission)?;
        assert!(matches!(result, IngestAttemptMutationOutcome::Applied(_)));

        let fact = technical_fact(TechnicalFactSeed {
            workspace_id: owner.workspace_id,
            library_id: owner.library_id,
            document_id,
            revision_id: owner.revision_id,
            support_block_id: block.block_id,
            support_chunk_id: Uuid::now_v7(),
            marker: "canceled",
        });
        let (gate, blocker) = block_preparation_insert(pool).await?;
        let cancel = async {
            wait_for_blocked_query(pool, blocker, "INSERT INTO knowledge_technical_fact").await?;
            assert_ne!(intent("during-facts").await?, first);
            let mut parent = pool.begin().await?;
            let pid = sqlx::query_scalar(
                "select pg_backend_pid() from catalog_library where id = $1 for no key update",
            )
            .bind(owner.library_id)
            .fetch_one(&mut *parent)
            .await?;
            gate.rollback().await?;
            wait_for_blocked_query(pool, pid, "from catalog_library").await?;
            sqlx::query(
                "update ingest_attempt set attempt_state = 'canceled', finished_at = now()
                 where id = $1 and attempt_state = 'leased' returning id",
            )
            .bind(owner.attempt_id)
            .fetch_one(&mut *parent)
            .await?;
            parent.commit().await?;
            Ok::<_, anyhow::Error>(())
        };
        let write = store.replace_technical_facts_fenced(owner, std::slice::from_ref(&fact));
        let (result, ()) = tokio::try_join!(write, cancel)?;
        assert!(matches!(result, IngestAttemptMutationOutcome::AuthorityLost));
        let (blocks, facts) = sqlx::query_as::<_, (i64, i64)>(
            "select (select count(*) from knowledge_structured_block where revision_id = $1),
                    (select count(*) from knowledge_technical_fact where revision_id = $1)",
        )
        .bind(owner.revision_id)
        .fetch_one(pool)
        .await?;
        assert_eq!((blocks, facts), (1, 0));
        Ok::<_, anyhow::Error>(())
    })
    .await;
    fixture.cleanup().await?;
    result?
}

#[tokio::test]
#[ignore = "requires isolated postgres with required extensions"]
async fn prepared_blocks_publish_before_the_next_sibling_admission() -> Result<()> {
    for sibling in [Sibling::Upload, Sibling::Web, Sibling::WebReplay] {
        check_publication_turn(sibling).await?;
    }
    Ok(())
}

enum Sibling {
    Upload,
    Web,
    WebReplay,
}

async fn check_publication_turn(sibling: Sibling) -> Result<()> {
    use crate::atomic_admission::web_capture_materialization_request;
    let fixture = ContentLifecycleFixture::create().await?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let pool = &fixture.state.persistence.postgres;
        let store = PgDocumentStore { pool: pool.clone() };
        let (owner, bundle) = admit_chunk_writer_bundle(&fixture).await?;
        let document = bundle.document.id;
        let page = if matches!(sibling, Sibling::Upload) {
            None
        } else {
            // The writer's revision has the same bytes but isn't readable.
            let mut page = web_capture_materialization_request(&fixture, "web").await?;
            let revision = bundle.revision.context("writer revision")?;
            page.replacement.checksum = revision.checksum;
            page.replacement.byte_size = revision.byte_size;
            if matches!(sibling, Sibling::WebReplay) {
                admit_web_capture_materialization_with_failpoint(pool, &page, None).await?;
            }
            Some(page)
        };
        let (metadata, block) = structured_artifact(
            owner.workspace_id,
            owner.library_id,
            document,
            owner.revision_id,
            "preparing",
        );
        // Sequence values survive rollback, so a successful retry cannot hide a repeated insert.
        sqlx::raw_sql(
            "create sequence block_inserts;
             create function count_block_insert() returns trigger language plpgsql as $$
             begin perform nextval('block_inserts'); return null; end $$;
             create trigger count_insert after insert on knowledge_structured_block
             for each statement execute function count_block_insert();
             create function hold_admission() returns trigger language plpgsql as $$
             begin
               if (select is_called from block_inserts)
                  and not exists (select 1 from knowledge_structured_block) then
                 raise exception 'admission overtook the prepared writer';
               end if;
               perform pg_advisory_xact_lock(811, 1);
               return null;
             end $$;
             create trigger hold_admission after insert on content_mutation
             for each row when (new.operation_kind <> 'web_capture')
             execute function hold_admission()",
        )
        .execute(pool)
        .await?;
        let (mut gate, blocker) = block_preparation_insert(pool).await?;
        let blocked_query = if let Some(page) = &page {
            // Both a first capture and its replay lock the parent. Only the
            // next upload should trip the ordering assertion after this gate.
            sqlx::query("select id from content_mutation where id = $1 for update")
                .bind(page.mutation_id)
                .execute(&mut *gate)
                .await?;
            "for update of m"
        } else {
            "insert into content_mutation"
        };
        let admit = async |key: &str| {
            let request = crate::atomic_admission::content_request(&fixture, key);
            admit_content_with_failpoint(pool, &request, None).await?;
            Ok::<_, anyhow::Error>(())
        };
        let write = async {
            wait_for_blocked_query(pool, blocker, blocked_query).await?;
            let outcome = store
                .replace_structured_revision_artifact_fenced(
                    owner,
                    &metadata,
                    std::slice::from_ref(&block),
                )
                .await?;
            assert!(matches!(outcome, IngestAttemptMutationOutcome::Applied(_)));
            Ok::<_, anyhow::Error>(())
        };
        let traffic = async {
            let first = wait_for_blocked_query(pool, blocker, blocked_query).await?;
            let publisher = wait_for_blocked_query(pool, first, "pg_advisory_xact_lock").await?;
            let release = async {
                let next = wait_for_blocked_query(pool, first, "content.admission:").await?;
                assert_ne!(publisher, next);
                gate.rollback().await?;
                Ok::<_, anyhow::Error>(())
            };
            tokio::try_join!(admit("next-sibling"), release)?;
            Ok::<_, anyhow::Error>(())
        };
        let first = async {
            if let Some(page) = page {
                let result =
                    admit_web_capture_materialization_with_failpoint(pool, &page, None).await?;
                assert_eq!(
                    matches!(result, AdmissionOutcome::Replayed(_)),
                    matches!(sibling, Sibling::WebReplay),
                );
            } else {
                admit("first-sibling").await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        tokio::try_join!(first, write, traffic)?;
        let inserts: i64 =
            sqlx::query_scalar("select last_value from block_inserts").fetch_one(pool).await?;
        assert_eq!(inserts, 1);
        Ok::<_, anyhow::Error>(())
    })
    .await;
    fixture.cleanup().await?;
    result?
}

#[tokio::test]
#[ignore = "requires isolated postgres with required extensions"]
async fn chunk_writer_yields_to_an_intent_waiting_on_its_document() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let pool = &fixture.state.persistence.postgres;
        let (owner, document_id) = admit_chunk_writer(&fixture).await?;
        let chunk = chunk_projection(
            owner.workspace_id,
            owner.library_id,
            document_id,
            owner.revision_id,
            Uuid::now_v7(),
            "same-document",
        );
        install_preparation_gate(pool).await?;
        let (gate, blocker) = block_preparation_insert(pool).await?;
        let release = async {
            let writer =
                wait_for_blocked_query(pool, blocker, "insert into knowledge_chunk").await?;
            wait_for_blocked_query(pool, writer, "from content_document").await?;
            gate.rollback().await?;
            Ok::<_, anyhow::Error>(())
        };
        let intent = async {
            wait_for_blocked_query(pool, blocker, "insert into knowledge_chunk").await?;
            let mut payload = crate::atomic_admission::content_request(&fixture, "same-document");
            payload.target = ContentAdmissionTarget::Existing { document_id };
            crate::atomic_admission::admit_replacement_intent(&fixture, &payload, "deny").await
        };
        let write = async {
            Ok::<_, anyhow::Error>(
                content_chunk_repository::replace_chunks_with_projection_fenced(
                    pool,
                    owner,
                    std::slice::from_ref(&chunk),
                )
                .await?,
            )
        };
        let (result, intent, ()) = tokio::try_join!(write, intent, release)?;
        let IngestAttemptMutationOutcome::Applied(rows) = result else {
            anyhow::bail!("intent is not a cancellation");
        };
        let active: Uuid = sqlx::query_scalar(
            "select visibility_intent_id from content_document_head where document_id = $1",
        )
        .bind(document_id)
        .fetch_one(pool)
        .await?;
        assert_eq!(active, intent);
        assert_chunk_pair(pool, owner.revision_id, rows[0].id, &chunk).await
    })
    .await;
    fixture.cleanup().await?;
    result?
}

#[tokio::test]
#[ignore = "requires isolated postgres with required extensions"]
async fn archived_library_keeps_previous_structure_after_contested_revision_write() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let pool = &fixture.state.persistence.postgres;
        let store = PgDocumentStore { pool: pool.clone() };
        let (owner, document) = admit_chunk_writer(&fixture).await?;
        let artifact = |marker| {
            structured_artifact(
                owner.workspace_id,
                owner.library_id,
                document,
                owner.revision_id,
                marker,
            )
        };
        let (original, old_block) = artifact("prepared");
        store
            .replace_structured_revision_artifact(&original, std::slice::from_ref(&old_block))
            .await?;
        let (metadata, block) = artifact("preparing");
        install_preparation_gate(pool).await?;
        let (gate, blocker) = block_preparation_insert(pool).await?;
        let mut revision = pool.begin().await?;
        let pid = sqlx::query_scalar(
            "select pg_backend_pid() from knowledge_revision where revision_id = $1 for update",
        )
        .bind(owner.revision_id)
        .fetch_one(&mut *revision)
        .await?;
        let archive = async {
            wait_for_blocked_query(pool, pid, "from knowledge_revision").await?;
            sqlx::query("select id from ingest_attempt where id = $1 for update nowait")
                .bind(owner.attempt_id)
                .fetch_one(&mut *revision)
                .await?;
            revision.rollback().await?;
            wait_for_blocked_query(pool, blocker, "INSERT INTO knowledge_structured_block").await?;
            catalog_repository::archive_library(pool, owner.library_id)
                .await?
                .context("archive")?;
            gate.rollback().await?;
            Ok::<_, anyhow::Error>(())
        };
        let write = store.replace_structured_revision_artifact_fenced(
            owner,
            &metadata,
            std::slice::from_ref(&block),
        );
        let (result, ()) = tokio::try_join!(write, archive)?;
        assert!(matches!(result, IngestAttemptMutationOutcome::AuthorityLost));
        let (profile, id) = sqlx::query_as::<_, (String, Uuid)>(
            "select normalization_profile, block_id from knowledge_structured_revision
             join knowledge_structured_block using (revision_id)
             where revision_id = $1 and preparation_state = 'prepared'",
        )
        .bind(owner.revision_id)
        .fetch_one(pool)
        .await?;
        assert_eq!((profile, id), (original.normalization_profile, old_block.block_id));
        Ok::<_, anyhow::Error>(())
    })
    .await;
    fixture.cleanup().await?;
    result?
}

#[tokio::test]
#[ignore = "requires isolated postgres with required extensions"]
async fn slow_chunk_insert_allows_sibling_admission_and_yields_to_cancellation() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result =
        tokio::time::timeout(std::time::Duration::from_secs(30), check_chunk_publication(&fixture))
            .await;
    fixture.cleanup().await?;
    result?
}

async fn check_chunk_publication(fixture: &ContentLifecycleFixture) -> Result<()> {
    let pool = &fixture.state.persistence.postgres;
    let (owner, document) = admit_chunk_writer(fixture).await?;
    let IngestRevisionWriteAuthority {
        workspace_id,
        library_id: library,
        revision_id: revision,
        attempt_id,
    } = owner;
    let projection = |marker| {
        chunk_projection(workspace_id, library, document, revision, Uuid::now_v7(), marker)
    };
    let sibling = PendingReplacement::create(fixture, "sibling".into()).await?;
    install_preparation_gate(pool).await?;
    let replace = content_chunk_repository::replace_chunks_with_projection_fenced;
    let previous = [projection("previous")];
    let (mut gate, mut blocker) = block_preparation_insert(pool).await?;
    let admissions = async {
        wait_for_blocked_query(pool, blocker, "insert into knowledge_chunk").await?;
        assert_eq!(sibling.send().await?.status(), axum::http::StatusCode::ACCEPTED);
        let deletion =
            sqlx::query("select id from catalog_library where id = $1 for update nowait")
                .bind(library)
                .fetch_one(pool)
                .await;
        assert!(
            matches!(deletion, Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("55P03"))
        );
        // Force four distinct promotion conflicts without changing the lease.
        for _ in 0..4 {
            let mut parent = pool.begin().await?;
            let pid = sqlx::query_scalar(
                "select pg_backend_pid() from catalog_library where id = $1 for no key update",
            )
            .bind(library)
            .fetch_one(&mut *parent)
            .await?;
            gate.rollback().await?;
            wait_for_blocked_query(pool, pid, "from catalog_library").await?;
            (gate, blocker) = block_preparation_insert(pool).await?;
            parent.commit().await?;
            wait_for_blocked_query(pool, blocker, "insert into knowledge_chunk").await?;
        }
        let version = catalog_repository::get_library_source_truth_version(pool, library).await?;
        gate.rollback().await?;
        Ok::<_, anyhow::Error>(version)
    };
    let write = async { Ok::<_, anyhow::Error>(replace(pool, owner, &previous).await?) };
    let (outcome, version) = tokio::try_join!(write, admissions)?;
    let IngestAttemptMutationOutcome::Applied(rows) = outcome else {
        anyhow::bail!("lost the active lease during sibling admission");
    };
    assert!(catalog_repository::get_library_source_truth_version(pool, library).await? > version);
    assert_chunk_pair(pool, revision, rows[0].id, &previous[0]).await?;

    let (gate, blocker) = block_preparation_insert(pool).await?;
    let cancel = async {
        wait_for_blocked_query(pool, blocker, "insert into knowledge_chunk").await?;
        let mut parent = pool.begin().await?;
        let (pid, version) = sqlx::query_as::<_, (i32, i64)>(
            "select pg_backend_pid(), source_truth_version from catalog_library
             where id = $1 for no key update",
        )
        .bind(library)
        .fetch_one(&mut *parent)
        .await?;
        gate.rollback().await?;
        wait_for_blocked_query(pool, pid, "from catalog_library").await?;
        sqlx::query("set local lock_timeout = '1s'").execute(&mut *parent).await?;
        let canceled = sqlx::query(
            "update ingest_attempt set attempt_state = 'canceled', finished_at = now()
             where id = $1 and attempt_state = 'leased'",
        )
        .bind(attempt_id)
        .execute(&mut *parent)
        .await?;
        assert_eq!(canceled.rows_affected(), 1);
        parent.commit().await?;
        Ok::<_, anyhow::Error>(version)
    };
    let replacement = [projection("canceled")];
    let write = async { Ok::<_, anyhow::Error>(replace(pool, owner, &replacement).await?) };
    let (outcome, version) = tokio::try_join!(write, cancel)?;
    assert!(matches!(outcome, IngestAttemptMutationOutcome::AuthorityLost));
    assert_eq!(catalog_repository::get_library_source_truth_version(pool, library).await?, version);
    assert_chunk_pair(pool, revision, rows[0].id, &previous[0]).await
}

#[tokio::test]
#[ignore = "requires isolated postgres with required extensions"]
async fn late_projection_failure_rolls_back_every_chunk_batch_and_the_version() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = async {
        let pool = &fixture.state.persistence.postgres;
        let (owner, document) = admit_chunk_writer(&fixture).await?;
        let library = owner.library_id;
        let revision = owner.revision_id;
        let original = chunk_projection(
            owner.workspace_id, library, document, revision, Uuid::now_v7(), "original",
        );
        let replace = content_chunk_repository::replace_chunks_with_projection_fenced;
        let IngestAttemptMutationOutcome::Applied(rows) =
            replace(pool, owner, std::slice::from_ref(&original)).await?
        else {
            anyhow::bail!("active writer lost its lease");
        };
        let version = catalog_repository::get_library_source_truth_version(pool, library).await?;
        // Cross the bind limit for both tables, then fail only the last projection batch.
        let chunks: Vec<_> = (0..6_554)
            .map(|chunk_index| content_chunk_repository::NewContentChunkProjection {
                chunk_index,
                ..original.clone()
            })
            .collect();
        sqlx::query("alter table knowledge_chunk add constraint reject_last check (chunk_index < 6553)")
            .execute(pool)
            .await?;
        let error = replace(pool, owner, &chunks).await.expect_err("last batch must fail");
        assert_eq!(error.as_database_error().and_then(|e| e.constraint()), Some("reject_last"));
        assert_eq!(catalog_repository::get_library_source_truth_version(pool, library).await?, version);
        assert_chunk_pair(pool, revision, rows[0].id, &original).await?;

        sqlx::query("alter table knowledge_chunk drop constraint reject_last").execute(pool).await?;
        let IngestAttemptMutationOutcome::Applied(rows) = replace(pool, owner, &chunks).await? else {
            anyhow::bail!("rollback invalidated a live attempt");
        };
        let ids = sqlx::query_scalar::<_, Uuid>(
            "select c.id from content_chunk c join knowledge_chunk k
               on k.chunk_id = c.id and k.chunk_index = c.chunk_index and k.revision_id = c.revision_id
             where c.revision_id = $1 order by c.chunk_index",
        )
        .bind(revision)
        .fetch_all(pool)
        .await?;
        assert_eq!(ids.len(), chunks.len());
        assert!(ids.iter().copied().eq(rows.iter().map(|row| row.id)));
        assert!(catalog_repository::get_library_source_truth_version(pool, library).await? > version);
        Ok::<_, anyhow::Error>(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires isolated postgres with required extensions"]
async fn archive_during_chunk_insert_prevents_publication() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let pool = &fixture.state.persistence.postgres;
        let (owner, document) = admit_chunk_writer(&fixture).await?;
        let library = owner.library_id;
        let revision = owner.revision_id;
        let projection = |marker| {
            chunk_projection(
                owner.workspace_id,
                library,
                document,
                revision,
                Uuid::now_v7(),
                marker,
            )
        };
        let replace = content_chunk_repository::replace_chunks_with_projection_fenced;
        let original = [projection("original")];
        let IngestAttemptMutationOutcome::Applied(rows) = replace(pool, owner, &original).await?
        else {
            anyhow::bail!("active writer lost its lease");
        };
        let wrong_revision = IngestRevisionWriteAuthority { revision_id: Uuid::now_v7(), ..owner };
        assert!(matches!(
            replace(pool, wrong_revision, &[]).await?,
            IngestAttemptMutationOutcome::AuthorityLost
        ));
        install_preparation_gate(pool).await?;
        let (gate, blocker) = block_preparation_insert(pool).await?;
        let archive = async {
            wait_for_blocked_query(pool, blocker, "insert into knowledge_chunk").await?;
            catalog_repository::archive_library(pool, library).await?.context("archive library")?;
            let version =
                catalog_repository::get_library_source_truth_version(pool, library).await?;
            gate.rollback().await?;
            Ok::<_, anyhow::Error>(version)
        };
        let stale = [projection("stale")];
        let write = async { Ok::<_, anyhow::Error>(replace(pool, owner, &stale).await?) };
        let (outcome, version) = tokio::try_join!(write, archive)?;
        assert!(matches!(outcome, IngestAttemptMutationOutcome::AuthorityLost));
        assert_eq!(
            catalog_repository::get_library_source_truth_version(pool, library).await?,
            version
        );
        assert_chunk_pair(pool, revision, rows[0].id, &original[0]).await?;
        assert_eq!(
            catalog_repository::delete_library(pool, library).await?,
            catalog_repository::CatalogLibraryDeleteOutcome::Deleted
        );
        assert!(matches!(
            replace(pool, owner, &stale).await?,
            IngestAttemptMutationOutcome::AuthorityLost
        ));
        Ok::<_, anyhow::Error>(())
    })
    .await;
    fixture.cleanup().await?;
    result?
}

#[tokio::test]
#[ignore = "requires isolated postgres with required extensions"]
async fn chunk_writer_releases_job_before_waiting_for_deleting_document() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let state = &fixture.state;
        let pool = &state.persistence.postgres;
        let (owner, document) = admit_chunk_writer(&fixture).await?;
        let mut head = pool.begin().await?;
        let pid = sqlx::query_scalar(
            "select pg_backend_pid() from content_document_head where document_id = $1 for update",
        )
        .bind(document)
        .fetch_one(&mut *head)
        .await?;
        let delete = async {
            state.application_services.content.delete_document(state, document).await?;
            Ok::<_, anyhow::Error>(())
        };
        let write = async {
            // Deletion holds the document and will need the job after the head.
            let deleting = wait_for_blocked_query(pool, pid, "from content_document_head").await?;
            let release = async {
                wait_for_blocked_query(pool, deleting, "from content_document").await?;
                head.rollback().await?;
                Ok::<_, anyhow::Error>(())
            };
            let replace = async {
                let chunk = chunk_projection(
                    owner.workspace_id,
                    owner.library_id,
                    document,
                    owner.revision_id,
                    Uuid::now_v7(),
                    "stale",
                );
                let outcome = content_chunk_repository::replace_chunks_with_projection_fenced(
                    pool,
                    owner,
                    &[chunk],
                )
                .await?;
                assert!(matches!(outcome, IngestAttemptMutationOutcome::AuthorityLost));
                Ok::<_, anyhow::Error>(())
            };
            tokio::try_join!(release, replace)?;
            Ok::<_, anyhow::Error>(())
        };
        tokio::try_join!(delete, write)?;
        let counts = sqlx::query_as::<_, (i64, i64)>(
            "select (select count(*) from content_chunk where revision_id = $1),
                    (select count(*) from knowledge_chunk where revision_id = $1)",
        )
        .bind(owner.revision_id)
        .fetch_one(pool)
        .await?;
        assert_eq!(counts, (0, 0));
        Ok::<_, anyhow::Error>(())
    })
    .await;
    fixture.cleanup().await?;
    result?
}

/// Runs the production attempt finalizer, including the lifecycle event that
/// makes it lock the parent library row before the child job row. This mirrors
/// the worker success path instead of writing attempt state by hand.
async fn finalize_leased_attempt_success(
    pool: &PgPool,
    owner: IngestRevisionWriteAuthority,
) -> Result<Option<ingest_repository::IngestAttemptRow>> {
    let attempt = ingest_repository::get_ingest_attempt_by_id(pool, owner.attempt_id)
        .await?
        .context("finalizer attempt missing")?;
    let job = ingest_repository::get_ingest_job_by_id(pool, attempt.job_id)
        .await?
        .context("finalizer job missing")?;
    let event = WebhookEvent {
        event_type: "revision.ready".to_string(),
        event_id: revision_ready_event_id(owner.revision_id),
        occurred_at: ironrag_contracts::Timestamp::now(),
        workspace_id: owner.workspace_id,
        library_id: owner.library_id,
        payload_json: serde_json::json!({
            "document_id": job.knowledge_document_id,
            "revision_id": owner.revision_id,
            "library_id": owner.library_id,
        }),
    };
    let attempt_input = ingest_repository::UpdateIngestAttempt {
        worker_principal_id: attempt.worker_principal_id,
        lease_token: attempt.lease_token.clone(),
        knowledge_generation_id: attempt.knowledge_generation_id,
        attempt_state: "succeeded".to_string(),
        current_stage: attempt.current_stage.clone(),
        heartbeat_at: Some(ironrag_contracts::Timestamp::now()),
        finished_at: Some(ironrag_contracts::Timestamp::now()),
        failure_class: None,
        failure_code: None,
        failure_message: None,
        progress_percent: 100,
        retryable: false,
    };
    let job_input = ingest_repository::UpdateIngestJob {
        mutation_id: job.mutation_id,
        connector_id: job.connector_id,
        async_operation_id: job.async_operation_id,
        knowledge_document_id: job.knowledge_document_id,
        knowledge_revision_id: job.knowledge_revision_id,
        job_kind: job.job_kind.clone(),
        queue_state: "completed".to_string(),
        priority: job.priority,
        dedupe_key: job.dedupe_key.clone(),
        available_at: job.available_at,
        completed_at: Some(ironrag_contracts::Timestamp::now()),
    };
    ingest_repository::finalize_leased_ingest_attempt_and_update_job(
        pool,
        owner.attempt_id,
        &attempt_input,
        &job_input,
        Some(&event),
    )
    .await
    .context("finalize leased attempt")
}

/// The finalizer takes the parent library row and then waits for the child job
/// row while chunk replacement is paused inside its insert. The replacement's
/// late publication lock must conflict without waiting, roll back, recheck the
/// lease, and leave the published chunk in both projections untouched.
#[tokio::test]
#[ignore = "requires isolated postgres with required extensions"]
async fn finalization_waiting_on_child_job_rolls_back_paused_chunk_replacement() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let pool = &fixture.state.persistence.postgres;
        let (owner, document) = admit_chunk_writer(&fixture).await?;
        let library = owner.library_id;
        let revision = owner.revision_id;
        let published = chunk_projection(
            owner.workspace_id,
            library,
            document,
            revision,
            Uuid::now_v7(),
            "published",
        );
        let replacement = chunk_projection(
            owner.workspace_id,
            library,
            document,
            revision,
            Uuid::now_v7(),
            "replacement",
        );
        let replace = content_chunk_repository::replace_chunks_with_projection_fenced;
        let IngestAttemptMutationOutcome::Applied(published_rows) =
            replace(pool, owner, std::slice::from_ref(&published)).await?
        else {
            anyhow::bail!("the seeded writer lost its lease before the interleaving");
        };

        install_preparation_gate(pool).await?;
        let (gate, gate_pid) = block_preparation_insert(pool).await?;

        let replacement_future = replace(pool, owner, std::slice::from_ref(&replacement));
        let finalizer_future = async {
            // Start the finalizer only once the replacement holds its child
            // locks inside the paused insert.
            wait_for_blocked_query(pool, gate_pid, "insert into knowledge_chunk").await?;
            finalize_leased_attempt_success(pool, owner).await
        };
        let driver_future = async {
            let replacement_pid =
                wait_for_blocked_query(pool, gate_pid, "insert into knowledge_chunk").await?;
            // The finalizer locks the parent before this statement, so a block
            // on the child job row proves it already holds the parent lock.
            let finalizer_pid =
                wait_for_blocked_query(pool, replacement_pid, "for update of job").await?;
            // An admission behind the finalizer cannot keep the publication
            // turn: that would close a cycle through the blocked child job.
            let request = crate::atomic_admission::content_request(&fixture, "during-finalization");
            let admit = async {
                admit_content_with_failpoint(pool, &request, None).await?;
                Ok::<_, anyhow::Error>(())
            };
            let release = async {
                wait_for_blocked_query(pool, finalizer_pid, "from catalog_library").await?;
                gate.rollback().await?;
                Ok::<_, anyhow::Error>(())
            };
            tokio::try_join!(admit, release)?;
            Ok::<_, anyhow::Error>((replacement_pid, finalizer_pid))
        };

        let (replacement_outcome, finalizer_outcome, observed) =
            tokio::join!(replacement_future, finalizer_future, driver_future);
        let (replacement_pid, finalizer_pid) = observed?;
        assert!(replacement_pid > 0 && finalizer_pid > 0);

        assert!(
            matches!(replacement_outcome?, IngestAttemptMutationOutcome::AuthorityLost),
            "the late publication conflict must roll the replacement back instead of waiting"
        );
        let finalized = finalizer_outcome?.context("finalizer did not finalize the attempt")?;
        assert_eq!(finalized.attempt_state, "succeeded");
        assert_eq!(finalized.id, owner.attempt_id);

        // The rollback restored the originally published chunk in both tables.
        assert_chunk_pair(pool, revision, published_rows[0].id, &published).await?;
        let projection_count = sqlx::query_scalar::<_, i64>(
            "select count(*)::bigint from knowledge_chunk where revision_id = $1",
        )
        .bind(revision)
        .fetch_one(pool)
        .await?;
        assert_eq!(projection_count, 1, "the replacement must not survive its rollback");
        Ok::<_, anyhow::Error>(())
    })
    .await;
    fixture.cleanup().await?;
    result?
}

/// Failure publication must revalidate the attempt lease after it waits for the
/// job lock. A concurrent cancel in that window is an authority loss: the
/// failure must not rewrite revision readiness or the queue surfaces.
#[tokio::test]
#[ignore = "requires isolated postgres with required extensions"]
async fn failure_publication_loses_authority_after_a_late_attempt_cancellation() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let pool = &fixture.state.persistence.postgres;
        let (owner, bundle) = admit_chunk_writer_bundle(&fixture).await?;
        let job = bundle.job.as_ref().context("admitted job")?.id;
        let mutation_id = bundle.mutation.id;
        let mutation_item_id = bundle.item.as_ref().context("admitted item")?.id;
        let revision_id = owner.revision_id;

        let readiness_before = sqlx::query_as::<_, (String, String, String)>(
            "select text_state::text, vector_state::text, graph_state::text
             from knowledge_revision where revision_id = $1",
        )
        .bind(revision_id)
        .fetch_one(pool)
        .await?;

        // Hold the child job row so failure publication blocks after it has
        // locked the parent library row.
        let mut gate = pool.begin().await?;
        let gate_pid = sqlx::query_scalar::<_, i32>(
            "select pg_backend_pid() from ingest_job where id = $1 for update",
        )
        .bind(job)
        .fetch_one(&mut *gate)
        .await?;

        let failure_input = ingest_repository::FailContentIngestAttempt {
            workspace_id: owner.workspace_id,
            library_id: owner.library_id,
            document_id: bundle.document.id,
            revision_id,
            mutation_id,
            mutation_item_id,
            attempt_id: owner.attempt_id,
            current_stage: None,
            failure_class: Some("provider".to_string()),
            failure_code: Some("temporary".to_string()),
            failure_disposition: None,
            failure_message: Some("temporary provider failure".to_string()),
            retryable: true,
            operational_defer: None,
            delete_vectors: false,
            failed_at: ironrag_contracts::Timestamp::now(),
        };
        let publish_future = ingest_repository::fail_content_ingest_attempt(pool, &failure_input);
        let cancel_future = async {
            wait_for_blocked_query(pool, gate_pid, "for update of job").await?;
            // Commit the cancel and the released job lock together so failure
            // publication cannot revalidate the lease before the cancel lands.
            let canceled = sqlx::query(
                "update ingest_attempt
                 set attempt_state = 'canceled', finished_at = now()
                 where id = $1 and attempt_state = 'leased'",
            )
            .bind(owner.attempt_id)
            .execute(&mut *gate)
            .await?;
            assert_eq!(canceled.rows_affected(), 1);
            gate.commit().await?;
            Ok::<_, anyhow::Error>(())
        };

        let (outcome, ()) = tokio::try_join!(publish_future, cancel_future)?;
        let ingest_repository::FailContentIngestAttemptOutcome::AuthorityLost {
            source_truth_version,
        } = outcome
        else {
            anyhow::bail!("failure publication kept authority after the attempt was canceled");
        };
        assert_eq!(
            source_truth_version,
            catalog_repository::get_library_source_truth_version(pool, owner.library_id).await?,
            "the lost authority must report the version it observed and change nothing"
        );

        let readiness_after = sqlx::query_as::<_, (String, String, String)>(
            "select text_state::text, vector_state::text, graph_state::text
             from knowledge_revision where revision_id = $1",
        )
        .bind(revision_id)
        .fetch_one(pool)
        .await?;
        assert_eq!(readiness_after, readiness_before);
        let job_state = sqlx::query_scalar::<_, String>(
            "select queue_state::text from ingest_job where id = $1",
        )
        .bind(job)
        .fetch_one(pool)
        .await?;
        assert_eq!(job_state, "leased");
        let item_state = sqlx::query_scalar::<_, String>(
            "select item_state::text from content_mutation_item where id = $1",
        )
        .bind(mutation_item_id)
        .fetch_one(pool)
        .await?;
        assert_eq!(item_state, "pending");
        Ok::<_, anyhow::Error>(())
    })
    .await;
    fixture.cleanup().await?;
    result?
}

#[tokio::test]
#[ignore = "requires local postgres service"]
async fn stale_attempt_cannot_replace_any_persisted_preparation_artifact() -> Result<()> {
    let settings = Settings::from_env().context("load ingest preparation fencing settings")?;
    let database =
        TempPostgresDatabase::create(&settings.database_url, "ingest_preparation_fencing").await?;
    let pool = PgPoolOptions::new().max_connections(4).connect(&database.database_url).await?;
    sqlx::migrate!("./migrations").run(&pool).await?;

    let result = Box::pin(async {
        let suffix = Uuid::now_v7().simple().to_string();
        let workspace = catalog_repository::create_workspace(
            &pool,
            &format!("preparation-fence-workspace-{suffix}"),
            "Preparation Fence Workspace",
            None,
        )
        .await?;
        let library = catalog_repository::create_library(
            &pool,
            workspace.id,
            &format!("preparation-fence-library-{suffix}"),
            "Preparation Fence Library",
            None,
            None,
        )
        .await?;
        let document = content_knowledge_projection_repository::create_document_with_projection(
            &pool,
            &content_document_repository::NewContentDocument {
                workspace_id: workspace.id,
                library_id: library.id,
                external_key: &format!("preparation-fence-document-{suffix}"),
                document_state: "active",
                created_by_principal_id: None,
                parent_external_key: None,
                parent_document_id: None,
                document_role: "primary",
            },
            Some("preparation-fence.txt"),
        )
        .await?;
        let revision = match content_revision_repository::create_revision_with_projection(
            &pool,
            &content_revision_repository::NewContentRevisionProjection {
                admission_identity: Some(&crate::content_repository::unbound_mutation_admission(
                    ironrag_contracts::documents::ReplacementIdentity {
                        checksum: format!("sha256:{}", "c".repeat(64)), mime_type: "text/plain".to_owned(),
                        byte_size: 64, file_name: "preparation-fence.txt".to_owned(),
                        title: Some("Preparation Fence Fixture".to_owned()),
                        language_code: None, source_uri: None, document_hint: None,
                    },
                )?),
                document_id: document.id,
                workspace_id: workspace.id,
                library_id: library.id,
                content_source_kind: "upload",
                checksum: &format!("sha256:{}", "c".repeat(64)),
                mime_type: "text/plain",
                byte_size: 64,
                title: Some("Preparation Fence Fixture"),
                language_code: None,
                source_uri: None,
                document_hint: None,
                storage_key: None,
                created_by_principal_id: None,
            },
        )
        .await?
        {
            content_revision_repository::CreateContentRevisionOutcome::Created(revision) => {
                *revision
            }
            outcome => return Err(anyhow!("revision fixture was not created: {outcome:?}")),
        };
        let job = create_leased_content_mutation_job(
            &pool,
            ContentMutationRevisionScope {
                workspace_id: workspace.id,
                library_id: library.id,
                document_id: document.id,
                revision_id: revision.id,
            },
            format!("preparation-fence:{suffix}"),
            "preparation-fence.txt",
        )
        .await?;
        let old_attempt =
            lease_content_mutation_attempt(&pool, job.id, 1, "preparation-old", 30).await?;
        let new_attempt =
            lease_content_mutation_attempt(&pool, job.id, 2, "preparation-new", 40).await?;
        let old = authority(workspace.id, library.id, old_attempt.id, revision.id);
        let current = authority(workspace.id, library.id, new_attempt.id, revision.id);
        let store = PgDocumentStore { pool: pool.clone() };

        let current_extract = store
            .update_revision_extract_artifact_fenced(
                current,
                "text_readable",
                IngestRevisionExtractArtifact::Replace {
                    normalized_text: "current normalized text",
                    text_checksum: "sha256:current-text",
                    text_readable_at: Some(ironrag_contracts::Timestamp::now()),
                    image_checksum: Some("sha256:current-image"),
                },
            )
            .await?;
        assert!(matches!(current_extract, IngestAttemptMutationOutcome::Applied(_)));
        let revision_with_image = store.get_revision(revision.id).await?.context("revision")?;
        assert_eq!(revision_with_image.image_checksum.as_deref(), Some("sha256:current-image"));
        let current_extract_without_image = store
            .update_revision_extract_artifact_fenced(
                current,
                "text_readable",
                IngestRevisionExtractArtifact::Replace {
                    normalized_text: "current normalized text",
                    text_checksum: "sha256:current-text",
                    text_readable_at: Some(ironrag_contracts::Timestamp::now()),
                    image_checksum: None,
                },
            )
            .await?;
        assert!(matches!(current_extract_without_image, IngestAttemptMutationOutcome::Applied(_)));
        store
            .update_document_pointers(DocumentPointersUpdate {
                document_id: document.id,
                document_state: "active",
                active_revision_id: Some(revision.id),
                readable_revision_id: Some(revision.id),
                latest_revision_no: Some(i64::from(revision.revision_number)),
                title: Some("current projection"),
                deleted_at: None,
            })
            .await?
            .context("current document projection")?;
        sqlx::query("update knowledge_document set file_name = null where document_id = $1")
            .bind(document.id)
            .execute(&pool)
            .await?;
        let mut stale_document_projection =
            store.get_document(document.id).await?.context("document projection")?;
        assert_eq!(stale_document_projection.file_name, None);
        let projection_timestamp_before_repair = stale_document_projection.updated_at;
        stale_document_projection.updated_at = stale_document_projection.created_at;
        stale_document_projection.file_name = Some("untrusted-stale-name.txt".to_string());
        stale_document_projection.document_state = "processing".to_string();
        stale_document_projection.active_revision_id = None;
        stale_document_projection.readable_revision_id = None;
        stale_document_projection.latest_revision_no = None;
        let mut stale_revision_projection =
            store.get_revision(revision.id).await?.context("revision projection")?;
        stale_revision_projection.normalized_text = None;
        stale_revision_projection.text_checksum = None;
        stale_revision_projection.text_state = "accepted".to_string();
        let stale_self_heal = store
            .ensure_ingest_revision_projection_fenced(
                old,
                &stale_document_projection,
                &stale_revision_projection,
            )
            .await?;
        assert!(matches!(stale_self_heal, IngestAttemptMutationOutcome::AuthorityLost));
        let preserved_document =
            store.get_document(document.id).await?.context("preserved document projection")?;
        assert_eq!(
            preserved_document.file_name, None,
            "a stale attempt must not repair even a missing projection display name",
        );
        assert_eq!(preserved_document.active_revision_id, Some(revision.id));
        assert_eq!(preserved_document.readable_revision_id, Some(revision.id));
        let preserved_revision =
            store.get_revision(revision.id).await?.context("preserved revision projection")?;
        assert_eq!(preserved_revision.normalized_text.as_deref(), Some("current normalized text"));
        assert_eq!(preserved_revision.text_checksum.as_deref(), Some("sha256:current-text"));
        let stale_extract = store
            .update_revision_extract_artifact_fenced(
                old,
                "failed",
                IngestRevisionExtractArtifact::StateOnly,
            )
            .await?;
        assert!(matches!(stale_extract, IngestAttemptMutationOutcome::AuthorityLost));
        let persisted_revision = store.get_revision(revision.id).await?.context("revision")?;
        assert_eq!(persisted_revision.normalized_text.as_deref(), Some("current normalized text"));
        assert_eq!(persisted_revision.text_checksum.as_deref(), Some("sha256:current-text"));
        assert_eq!(persisted_revision.image_checksum, None);
        assert_eq!(persisted_revision.text_state, "text_readable");

        let current_self_heal = store
            .ensure_ingest_revision_projection_fenced(
                current,
                &stale_document_projection,
                &stale_revision_projection,
            )
            .await?;
        assert!(matches!(current_self_heal, IngestAttemptMutationOutcome::Applied(_)));
        let repaired_document =
            store.get_document(document.id).await?.context("repaired document projection")?;
        assert_eq!(
            repaired_document.file_name.as_deref(),
            Some("preparation-fence.txt"),
            "the exact-scoped authoritative source name must win over the caller payload",
        );
        assert!(
            repaired_document.updated_at >= projection_timestamp_before_repair,
            "display-name repair must never regress projection freshness to a stale caller timestamp",
        );
        assert_eq!(
            repaired_document.active_revision_id,
            Some(revision.id),
            "display-name repair must not regress the existing head",
        );

        sqlx::query(
            "update knowledge_document
             set file_name = 'preserved-canonical-name.txt'
             where document_id = $1",
        )
        .bind(document.id)
        .execute(&pool)
        .await?;
        stale_document_projection.file_name = Some("replacement-name.txt".to_string());
        let repeated_self_heal = store
            .ensure_ingest_revision_projection_fenced(
                current,
                &stale_document_projection,
                &stale_revision_projection,
            )
            .await?;
        assert!(matches!(repeated_self_heal, IngestAttemptMutationOutcome::Applied(_)));
        let preserved_named_document = store
            .get_document(document.id)
            .await?
            .context("named document projection")?;
        assert_eq!(
            preserved_named_document.file_name.as_deref(),
            Some("preserved-canonical-name.txt"),
            "self-heal must never overwrite a non-null projection display name",
        );

        let foreign_library = catalog_repository::create_library(
            &pool,
            workspace.id,
            &format!("preparation-fence-foreign-library-{suffix}"),
            "Preparation Fence Foreign Library",
            None,
            None,
        )
        .await?;
        sqlx::query(
            "update knowledge_document
             set workspace_id = $2, library_id = $3, file_name = null
             where document_id = $1",
        )
        .bind(document.id)
        .bind(workspace.id)
        .bind(foreign_library.id)
        .execute(&pool)
        .await?;
        let incompatible_scope_error = store
            .ensure_ingest_revision_projection_fenced(
                current,
                &stale_document_projection,
                &stale_revision_projection,
            )
            .await
            .expect_err("an incompatible existing projection scope must be rejected");
        assert!(
            incompatible_scope_error
                .to_string()
                .contains("incompatible authority scope")
        );
        let foreign_scoped_name = sqlx::query_scalar::<_, Option<String>>(
            "select file_name
             from knowledge_document
             where document_id = $1
               and workspace_id = $2
               and library_id = $3",
        )
        .bind(document.id)
        .bind(workspace.id)
        .bind(foreign_library.id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(
            foreign_scoped_name, None,
            "a mismatched scope must not be repaired before rejection",
        );
        assert_eq!(
            store
                .repair_missing_document_file_names(workspace.id, library.id, 1)
                .await?,
            0,
            "bounded reconciliation must not cross its exact library scope",
        );
        sqlx::query(
            "update knowledge_document
             set workspace_id = $2, library_id = $3,
                 file_name = 'preserved-canonical-name.txt'
             where document_id = $1",
        )
        .bind(document.id)
        .bind(workspace.id)
        .bind(library.id)
        .execute(&pool)
        .await?;
        let foreign_delete = catalog_repository::delete_library(&pool, foreign_library.id).await?;
        assert!(matches!(
            foreign_delete,
            ironrag_backend::infra::repositories::catalog_repository::CatalogLibraryDeleteOutcome::Deleted
        ));
        let additional_document =
            content_knowledge_projection_repository::create_document_with_projection(
                &pool,
                &content_document_repository::NewContentDocument {
                    workspace_id: workspace.id,
                    library_id: library.id,
                    external_key: &format!("preparation-fence-additional-{suffix}"),
                    document_state: "active",
                    created_by_principal_id: None,
                    parent_external_key: None,
                    parent_document_id: None,
                    document_role: "primary",
                },
                Some("preparation-fence-additional.txt"),
            )
            .await?;
        sqlx::query(
            "update knowledge_document
             set file_name = null
             where document_id = any($1)",
        )
            .bind([document.id, additional_document.id])
            .execute(&pool)
            .await?;
        assert_eq!(
            store
                .repair_missing_document_file_names(workspace.id, library.id, 1)
                .await?,
            1,
            "bounded reconciliation must repair only its requested batch",
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "select count(*)::bigint
                 from knowledge_document
                 where document_id = any($1)
                   and file_name is null",
            )
            .bind([document.id, additional_document.id])
            .fetch_one(&pool)
            .await?,
            1,
            "one candidate must remain after a one-row repair batch",
        );
        assert_eq!(
            store
                .repair_missing_document_file_names(workspace.id, library.id, 1)
                .await?,
            1,
            "the next bounded pass must repair the remaining exact-scoped row",
        );
        let repaired_file_names = sqlx::query_scalar::<_, Option<String>>(
            "select file_name
             from knowledge_document
             where document_id = any($1)
             order by file_name",
        )
        .bind([document.id, additional_document.id])
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            repaired_file_names,
            vec![
                Some("preparation-fence-additional.txt".to_string()),
                Some("preparation-fence.txt".to_string()),
            ],
        );
        assert_eq!(
            store
                .repair_missing_document_file_names(workspace.id, library.id, 1)
                .await?,
            0,
            "bounded reconciliation must be idempotent and preserve non-null names",
        );

        sqlx::query(
            "update knowledge_document
             set file_name = null
             where document_id = any($1)",
        )
        .bind([document.id, additional_document.id])
        .execute(&pool)
        .await?;
        let locked_document_id = [document.id, additional_document.id]
            .into_iter()
            .min()
            .context("concurrent repair fixture must have a first candidate")?;
        let unlocked_document_id = [document.id, additional_document.id]
            .into_iter()
            .max()
            .context("concurrent repair fixture must have a second candidate")?;
        let mut competing_transaction = pool.begin().await?;
        sqlx::query(
            "select document_id
             from knowledge_document
             where document_id = $1
             for update",
        )
        .bind(locked_document_id)
        .execute(&mut *competing_transaction)
        .await?;
        let concurrent_repaired = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            store.repair_missing_document_file_names(workspace.id, library.id, 1),
        )
        .await
        .context("SKIP LOCKED repair blocked behind a competing document lock")??;
        assert_eq!(concurrent_repaired, 1);
        let concurrent_names = sqlx::query_as::<_, (Uuid, Option<String>)>(
            "select document_id, file_name
             from knowledge_document
             where document_id = any($1)
             order by document_id",
        )
        .bind([document.id, additional_document.id])
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            concurrent_names
                .iter()
                .find(|(document_id, _)| *document_id == locked_document_id)
                .and_then(|(_, file_name)| file_name.as_deref()),
            None,
            "the contended first candidate must remain untouched",
        );
        assert!(
            concurrent_names
                .iter()
                .find(|(document_id, _)| *document_id == unlocked_document_id)
                .and_then(|(_, file_name)| file_name.as_deref())
                .is_some(),
            "the same bounded pass must promptly repair the next unlocked candidate",
        );
        competing_transaction.rollback().await?;

        let (mut current_metadata, mut current_block) =
            structured_artifact(workspace.id, library.id, document.id, revision.id, "current");
        current_metadata.preparation_state = "preparing".to_string();
        current_block.block_kind = "source_unit".to_string();
        current_block.text =
            "[unit_id=u-7 | occurred_at=2026-04-28T14:32:00.000999999+05:30 | role=user] current structured evidence".to_string();
        current_block.normalized_text = current_block.text.to_lowercase();
        for negative_metadata in [
            {
                let mut metadata = current_metadata.clone();
                metadata.block_count = -1;
                metadata
            },
            {
                let mut metadata = current_metadata.clone();
                metadata.chunk_count = -1;
                metadata
            },
            {
                let mut metadata = current_metadata.clone();
                metadata.typed_fact_count = -1;
                metadata
            },
        ] {
            assert!(
                store
                    .replace_structured_revision_artifact_fenced(
                        current,
                        &negative_metadata,
                        std::slice::from_ref(&current_block),
                    )
                    .await
                    .is_err(),
                "negative structured artifact counts must be rejected before publication"
            );
        }
        let (mut directly_prepared_metadata, directly_prepared_block) = structured_artifact(
            workspace.id,
            library.id,
            document.id,
            revision.id,
            "direct-prepared",
        );
        directly_prepared_metadata.preparation_state = "prepared".to_string();
        assert!(
            store
                .replace_structured_revision_artifact_fenced(
                    current,
                    &directly_prepared_metadata,
                    std::slice::from_ref(&directly_prepared_block),
                )
                .await
                .is_err(),
            "ingest replacement must not bypass finalization by writing prepared directly"
        );
        let current_structured = store
            .replace_structured_revision_artifact_fenced(
                current,
                &current_metadata,
                std::slice::from_ref(&current_block),
            )
            .await?;
        assert!(matches!(current_structured, IngestAttemptMutationOutcome::Applied(_)));
        let (mut stale_metadata, stale_block) =
            structured_artifact(workspace.id, library.id, document.id, revision.id, "stale");
        stale_metadata.preparation_state = "preparing".to_string();
        let stale_structured = store
            .replace_structured_revision_artifact_fenced(
                old,
                &stale_metadata,
                std::slice::from_ref(&stale_block),
            )
            .await?;
        assert!(matches!(stale_structured, IngestAttemptMutationOutcome::AuthorityLost));
        assert!(
            store.get_structured_revision(revision.id).await?.is_none(),
            "generic readers must not observe a preparing structured artifact"
        );
        assert!(
            store.list_structured_blocks_by_revision(revision.id).await?.is_empty(),
            "generic readers must not observe preparing blocks"
        );
        let persisted_metadata = sqlx::query_as::<_, (String, i32, i32)>(
            "select preparation_state, block_count::int4, chunk_count::int4
             from knowledge_structured_revision
             where revision_id = $1",
        )
        .bind(revision.id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(persisted_metadata, ("preparing".to_string(), 1, 1));
        let persisted_block = sqlx::query_as::<_, (Uuid, String)>(
            "select block_id, text
             from knowledge_structured_block
             where revision_id = $1",
        )
        .bind(revision.id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(persisted_block.0, current_block.block_id);
        assert_eq!(persisted_block.1, current_block.text);

        let mut current_chunk = chunk_projection(
            workspace.id,
            library.id,
            document.id,
            revision.id,
            current_block.block_id,
            "current",
        );
        let current_chunk_text =
            "current_code=204 endpoint=https://service.invalid/export?filter=literalneedle port=443 current chunk evidence";
        current_chunk.content_text = current_chunk_text.to_string();
        current_chunk.normalized_text = current_chunk_text.to_string();
        current_chunk.window_text = Some(current_chunk_text.to_string());
        // Graph evidence references the revision but does not write its chunks.
        let mut graph = pool.begin().await?;
        sqlx::query("select id from content_revision where id = $1 for key share")
            .bind(revision.id)
            .fetch_one(&mut *graph)
            .await?;
        let current_chunks = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            content_chunk_repository::replace_chunks_with_projection_fenced(
                &pool,
                current,
                std::slice::from_ref(&current_chunk),
            ),
        )
        .await
        .context("chunk replacement blocked on a revision reference")??;
        graph.rollback().await?;
        let current_chunk_id = match current_chunks {
            IngestAttemptMutationOutcome::Applied(rows) => {
                assert_eq!(rows.len(), 1);
                rows[0].id
            }
            IngestAttemptMutationOutcome::AuthorityLost => {
                return Err(anyhow!("current attempt unexpectedly lost chunk authority"));
            }
        };
        let stale_chunk = chunk_projection(
            workspace.id,
            library.id,
            document.id,
            revision.id,
            stale_block.block_id,
            "stale",
        );
        let stale_chunks = content_chunk_repository::replace_chunks_with_projection_fenced(
            &pool,
            old,
            std::slice::from_ref(&stale_chunk),
        )
        .await?;
        assert!(matches!(stale_chunks, IngestAttemptMutationOutcome::AuthorityLost));
        let content_chunks =
            content_chunk_repository::list_chunks_by_revision(&pool, revision.id).await?;
        assert_eq!(content_chunks.len(), 1);
        assert_eq!(content_chunks[0].id, current_chunk_id);
        assert_eq!(content_chunks[0].normalized_text, current_chunk_text);
        let knowledge_chunk = sqlx::query_as::<_, (Uuid, String, Vec<Uuid>)>(
            "select chunk_id, content_text, support_block_ids
             from knowledge_chunk
             where revision_id = $1",
        )
        .bind(revision.id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(knowledge_chunk.0, current_chunk_id);
        assert_eq!(knowledge_chunk.1, current_chunk_text);
        assert_eq!(knowledge_chunk.2, vec![current_block.block_id]);
        let current_terms = vec!["current".to_string()];
        let code_terms = vec!["current_code".to_string()];
        let transport_terms = vec!["endpoint".to_string()];
        assert!(store.list_chunks_by_revision(revision.id).await?.is_empty());
        assert!(store.list_head_chunks_by_revision(revision.id, 1).await?.is_empty());
        assert_eq!(store.count_chunks_by_revision(revision.id).await?, 0);
        assert!(
            store
                .list_chunks_by_revision_matching_terms(revision.id, &current_terms, 1)
                .await?
                .is_empty()
        );
        assert!(
            store
                .list_chunks_by_revisions_matching_terms(&[revision.id], &current_terms, 1)
                .await?
                .is_empty()
        );
        assert!(store.list_chunks_by_revision_range(revision.id, 0, 0).await?.is_empty());
        assert!(store.list_chunks_by_revision_windows(revision.id, &[(0, 0)]).await?.is_empty());
        assert!(store.list_chunks_by_revisions_windows(&[(revision.id, 0, 0)]).await?.is_empty());
        assert!(store.list_tail_chunks_by_revision(revision.id, 1).await?.is_empty());
        assert!(store.get_chunk(current_chunk_id).await?.is_none());
        assert!(store.list_chunks_by_ids(&[current_chunk_id]).await?.is_empty());
        assert!(store.list_chunk_support_references_by_revision(revision.id).await?.is_empty());
        for direction in [SourceSliceDirection::Head, SourceSliceDirection::Tail] {
            assert!(
                store
                    .list_source_unit_blocks_by_revision(revision.id, direction, 1, None, None, false)
                    .await?
                    .is_empty()
            );
        }
        assert!(
            store
                .search_code_pattern_chunks_by_terms(library.id, &[document.id], &code_terms, 1,)
                .await?
                .is_empty()
        );
        assert!(
            store
                .search_transport_pattern_chunks_by_terms(
                    library.id,
                    &[document.id],
                    &transport_terms,
                    1,
                )
                .await?
                .is_empty()
        );

        let current_fact = technical_fact(TechnicalFactSeed {
            workspace_id: workspace.id,
            library_id: library.id,
            document_id: document.id,
            revision_id: revision.id,
            support_block_id: current_block.block_id,
            support_chunk_id: current_chunk_id,
            marker: "current",
        });
        let current_facts = store
            .replace_technical_facts_fenced(current, std::slice::from_ref(&current_fact))
            .await?;
        assert!(matches!(current_facts, IngestAttemptMutationOutcome::Applied(_)));
        let invalid_replacement = [
            technical_fact(TechnicalFactSeed {
                workspace_id: workspace.id,
                library_id: library.id,
                document_id: document.id,
                revision_id: revision.id,
                support_block_id: current_block.block_id,
                support_chunk_id: current_chunk_id,
                marker: "rollback",
            }),
            technical_fact(TechnicalFactSeed {
                workspace_id: workspace.id,
                library_id: library.id,
                document_id: document.id,
                revision_id: revision.id,
                support_block_id: current_block.block_id,
                support_chunk_id: current_chunk_id,
                marker: "rollback",
            }),
        ];
        assert!(
            store.replace_technical_facts_fenced(current, &invalid_replacement).await.is_err(),
            "a duplicate fact id must reject the whole replacement"
        );
        let fact_id_after_rejected_replacement = sqlx::query_scalar::<_, Uuid>(
            "select fact_id from knowledge_technical_fact where revision_id = $1",
        )
        .bind(revision.id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(fact_id_after_rejected_replacement, current_fact.fact_id);
        let stale_fact = technical_fact(TechnicalFactSeed {
            workspace_id: workspace.id,
            library_id: library.id,
            document_id: document.id,
            revision_id: revision.id,
            support_block_id: stale_block.block_id,
            support_chunk_id: Uuid::now_v7(),
            marker: "stale",
        });
        let stale_facts =
            store.replace_technical_facts_fenced(old, std::slice::from_ref(&stale_fact)).await?;
        assert!(matches!(stale_facts, IngestAttemptMutationOutcome::AuthorityLost));
        assert!(
            store.list_technical_facts_by_revision(revision.id).await?.is_empty(),
            "generic readers must not observe preparing facts"
        );
        let persisted_fact = sqlx::query_as::<_, (Uuid, String, Vec<Uuid>, Vec<Uuid>)>(
            "select fact_id, display_value, support_block_ids, support_chunk_ids
             from knowledge_technical_fact
             where revision_id = $1",
        )
        .bind(revision.id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(persisted_fact.0, current_fact.fact_id);
        assert_eq!(persisted_fact.1, "current");
        assert_eq!(persisted_fact.2, vec![current_block.block_id]);
        assert_eq!(persisted_fact.3, vec![current_chunk_id]);

        let stale_finalize =
            store.finalize_structured_revision_artifact_fenced(old, "sha256:current-text").await?;
        assert!(matches!(stale_finalize, IngestAttemptMutationOutcome::AuthorityLost));
        assert!(
            store
                .finalize_structured_revision_artifact_fenced(current, "sha256:wrong-text")
                .await
                .is_err(),
            "the finalizer must reject a checksum that does not match the extracted artifact"
        );
        for (column, mismatched_count) in
            [("block_count", 2_i32), ("chunk_count", 2_i32), ("typed_fact_count", 2_i32)]
        {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "update knowledge_structured_revision set {column} = $2 where revision_id = $1"
            )))
            .bind(revision.id)
            .bind(mismatched_count)
            .execute(&pool)
            .await?;
            assert!(
                store
                    .finalize_structured_revision_artifact_fenced(current, "sha256:current-text",)
                    .await
                    .is_err(),
                "the finalizer must reject a mismatched {column}"
            );
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "update knowledge_structured_revision set {column} = $2 where revision_id = $1"
            )))
            .bind(revision.id)
            .bind(1_i32)
            .execute(&pool)
            .await?;
        }
        let current_finalize = store
            .finalize_structured_revision_artifact_fenced(current, "sha256:current-text")
            .await?;
        assert!(matches!(current_finalize, IngestAttemptMutationOutcome::Applied(_)));
        let finalized_metadata = store
            .get_structured_revision(revision.id)
            .await?
            .context("finalized structured metadata")?;
        assert_eq!(finalized_metadata.preparation_state, "prepared");
        assert_eq!(store.list_structured_blocks_by_revision(revision.id).await?.len(), 1);
        assert_eq!(store.list_chunks_by_revision(revision.id).await?.len(), 1);
        assert_eq!(store.list_technical_facts_by_revision(revision.id).await?.len(), 1);
        // Keep one physical session so the restored policy and execution counters
        // describe the public calls, not another pool connection.
        let matching_pool = PgPoolOptions::new().max_connections(1)
            .connect(&database.database_url).await?;
        sqlx::query("set plan_cache_mode = force_generic_plan")
            .execute(&matching_pool).await?;
        let matching_store = PgDocumentStore { pool: matching_pool.clone() };
        for (terms, limit, expected) in [
            (current_terms.clone(), 1, vec![current_chunk_id]),
            (vec!["filter=literalneedle".to_string()], 1, vec![current_chunk_id]),
            (vec!["absentliteral".to_string()], 1, vec![]),
            (current_terms.clone(), 0, vec![]),
            (vec![], 1, vec![]),
        ] {
            let single = matching_store.list_chunks_by_revision_matching_terms(
                revision.id, &terms, limit,
            ).await?;
            let multi = matching_store.list_chunks_by_revisions_matching_terms(
                &[revision.id], &terms, limit,
            ).await?;
            assert_eq!(single.iter().map(|row| row.chunk_id).collect::<Vec<_>>(), expected);
            assert_eq!(multi.iter().map(|row| row.chunk_id).collect::<Vec<_>>(), expected);
            assert_eq!(serde_json::to_value(&single)?, serde_json::to_value(&multi)?);
        }
        assert!(matching_store.list_chunks_by_revisions_matching_terms(
            &[], &current_terms, 1,
        ).await?.is_empty());
        let restored: String = sqlx::query_scalar("select current_setting('plan_cache_mode')")
            .fetch_one(&matching_pool).await?;
        assert_eq!(restored, "force_generic_plan");
        let (generic, custom): (i64, i64) = sqlx::query_as(
            "select coalesce(sum(generic_plans),0)::bigint, coalesce(sum(custom_plans),0)::bigint
             from pg_prepared_statements
             where position('knowledge_chunk' in statement)>0 and position('strpos' in statement)>0",
        ).fetch_one(&matching_pool).await?;
        assert_eq!(generic, 1, "only SQLx describe may use the session generic policy");
        assert!(custom >= 6, "both matching entrypoints must execute custom plans");
        matching_pool.close().await;
        assert_eq!(
            store
                .list_source_unit_blocks_by_revision(
                    revision.id,
                    SourceSliceDirection::Head,
                    1,
                    Some("2026-04-28T09:02:00.000999999Z".parse()?),
                    Some("2026-04-28T09:02:00.001Z".parse()?),
                    false,
                )
                .await?
                .len(),
            1
        );
        assert_eq!(
            store
                .search_code_pattern_chunks_by_terms(library.id, &[document.id], &code_terms, 1,)
                .await?
                .len(),
            0,
            "prepared pending candidates are not public code-search sources"
        );
        assert_eq!(
            store
                .search_transport_pattern_chunks_by_terms(
                    library.id,
                    &[document.id],
                    &transport_terms,
                    1,
                )
                .await?
                .len(),
            0,
            "prepared pending candidates are not public transport-search sources"
        );

        let mut publication = pool.begin().await?;
        sqlx::query("update content_mutation_item set item_state='applied' where id=$1")
            .bind(job.mutation_item_id.context("preparation job item")?)
            .execute(&mut *publication).await?;
        sqlx::query("update content_mutation set mutation_state='applied',completed_at=now() where id=$1")
            .bind(job.mutation_id.context("preparation job mutation")?)
            .execute(&mut *publication).await?;
        sqlx::query("update ingest_attempt set attempt_state='succeeded',finished_at=now() where id=$1")
            .bind(new_attempt.id).execute(&mut *publication).await?;
        sqlx::query("update ingest_job set queue_state='completed',completed_at=now() where id=$1")
            .bind(job.id).execute(&mut *publication).await?;
        sqlx::query("update content_document_head set active_revision_id=$2,readable_revision_id=$2,latest_mutation_id=$3,latest_successful_attempt_id=$4 where document_id=$1")
            .bind(document.id).bind(revision.id)
            .bind(job.mutation_id).bind(new_attempt.id).execute(&mut *publication).await?;
        publication.commit().await?;
        let current_revision: Option<Uuid> = sqlx::query_scalar(
            "select revision_id from content_current_revision where document_id=$1",
        ).bind(document.id).fetch_optional(&pool).await?;
        assert_eq!(current_revision, Some(revision.id), "positive search control requires canonical publication");
        assert_eq!(store.search_code_pattern_chunks_by_terms(
            library.id, &[document.id], &code_terms, 1,
        ).await?.len(), 1);
        assert_eq!(store.search_transport_pattern_chunks_by_terms(
            library.id, &[document.id], &transport_terms, 1,
        ).await?.len(), 1);

        Ok(())
    })
    .await;
    pool.close().await;
    database.drop().await?;
    result
}

/// IRG-175: the inline append materializer and the preparation fence must share
/// one checksum semantic — the SHA-256 of the extraction plan's normalized
/// text. `record_jsonl` is a non-identity adapter: its normalized text is a
/// re-rendered transcript, not the raw JSONL bytes. Hashing the raw merge in
/// the inline path stranded every valid append in `preparing` behind a 500
/// "extracted text changed before structured artifact finalization".
#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn inline_record_jsonl_append_reaches_prepared_through_the_preparation_fence() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;

    let result = async {
        let transcript = concat!(
            "{\"id\":\"msg-1\",\"recordedAt\":\"2026-04-28T09:00:00Z\",\"speaker\":{\"role\":\"user\",\"label\":\"User One\"},\"text\":\"How do I configure search in 2.4?\"}\n",
            "{\"id\":\"undated\",\"text\":\"An example: occurred_at=2026-04-28T09:01:00+00:00\"}\n",
            "{\"id\":\"msg-2\",\"recordedAt\":\"2026-04-28T14:32:00+05:30\",\"speaker\":{\"role\":\"assistant\",\"label\":\"Assistant\"},\"text\":\"Use the library settings page.\"}\n",
        );
        let document = fixture
            .state
            .application_services
            .content
            .create_document(
                &fixture.state,
                CreateDocumentCommand {
                    workspace_id: fixture.workspace_id,
                    library_id: fixture.library_id,
                    external_key: Some(format!("irg175-transcript-{}", Uuid::now_v7())),
                    file_name: Some("leader-gpt-transcript.jsonl".to_string()),
                    created_by_principal_id: None,
                    parent_external_key: None,
                },
            )
            .await
            .context("failed to create the record_jsonl transcript document")?;
        let document_id = document.id;
        let transcript_checksum = format!("sha256:{}", hex::encode(Sha256::digest(transcript.as_bytes())));
        let storage_key = fixture
            .state
            .content_storage
            .persist_revision_source(
                fixture.workspace_id,
                fixture.library_id,
                "leader-gpt-transcript.jsonl",
                &transcript_checksum,
                transcript.as_bytes(),
            )
            .await
            .context("failed to persist the record_jsonl transcript source bytes")?;
        let base_revision = crate::content_lifecycle_support::create_imported_revision(
                &fixture.state,
                CreateRevisionCommand {
                    document_id,
                    content_source_kind: "upload".to_string(),
                    checksum: transcript_checksum,
                    mime_type: "application/x-ndjson".to_string(),
                    byte_size: i64::try_from(transcript.len()).unwrap_or(i64::MAX),
                    title: Some("LeaderGPT transcript".to_string()),
                    language_code: None,
                    source_uri: Some("upload://leader-gpt-transcript.jsonl".to_string()),
                    document_hint: None,
                    storage_key: Some(storage_key),
                    created_by_principal_id: None,
                },
                "leader-gpt-transcript.jsonl",
            )
            .await
            .context("failed to create the record_jsonl transcript base revision")?;
        let base_revision_id = base_revision.id;
        // No worker runs in this fixture, so make the base revision readable by
        // hand. The stored source bytes the append path re-reads are already in
        // content storage under `storage_key`.
        fixture
            .state
            .application_services
            .knowledge
            .set_revision_extract_state(
                &fixture.state,
                base_revision_id,
                "ready",
                Some(transcript),
                Some("sha256:irg175-base"),
            )
            .await
            .context("failed to make the transcript base revision readable")?;
        fixture
            .state
            .application_services
            .content
            .promote_document_head(
                &fixture.state,
                PromoteHeadCommand {
                    publishing_mutation_item_id: None,
                    document_id,
                    active_revision_id: Some(base_revision_id),
                    readable_revision_id: Some(base_revision_id),
                    latest_mutation_id: None,
                    latest_successful_attempt_id: None,
                },
            )
            .await
            .context("failed to promote the transcript base head")?;

        let appended_record = r#"{"id":"msg-3","events":[0,1,2,3,4,5,6,7,{"recordedAt":1777366920001,"stage":"published;indexed"}],"speaker":{"role":"user","label":"User One"},"text":"Show me the ingestion status."}"#;
        // This fixture configures no EmbedChunk binding, so the append's
        // post-preparation embed stage fails after the fence has already
        // committed. IRG-175 is about the fence, so the assertion is on the
        // persisted artifact state: a fence failure strands the artifact in
        // `preparing`, a fence pass leaves it `prepared`.
        let _append_outcome = fixture
            .state
            .application_services
            .content
            .append_inline_mutation(
                &fixture.state,
                AppendInlineMutationCommand {
                    base_revision_id,
                    workspace_id: fixture.workspace_id,
                    library_id: fixture.library_id,
                    document_id,
                    idempotency_key: Some(format!("irg175-append-{}", Uuid::now_v7())),
                    requested_by_principal_id: None,
                    request_surface: "rest".to_string(),
                    source_identity: None,
                    appended_text: appended_record.to_string(),
                },
            )
            .await;
        let appended_revision_id = fixture
            .state
            .application_services
            .content
            .list_revisions(&fixture.state, document_id)
            .await
            .context("failed to list revisions after the append")?
            .into_iter()
            .filter(|revision| revision.content_source_kind == "append")
            .max_by_key(|revision| revision.revision_number)
            .map(|revision| revision.id)
            .context("append did not create a result revision")?;

        let appended_revision = fixture
            .state
            .document_store
            .get_revision(appended_revision_id)
            .await?
            .context("missing appended revision")?;
        let structured = fixture
            .state
            .document_store
            .get_structured_revision(appended_revision_id)
            .await?
            .context("append did not persist a structured artifact")?;

        assert_eq!(structured.source_format, "record_jsonl");
        assert_eq!(
            structured.preparation_state, "prepared",
            "a valid inline record_jsonl append must finalize, not strand the revision in preparing",
        );
        assert_eq!(appended_revision.text_state, "text_readable");

        let chunks = fixture.state.document_store.list_chunks_by_revision(appended_revision_id).await?;
        let events = chunks.iter().filter(|chunk| chunk.chunk_kind.as_deref() == Some("source_unit"))
            .map(|chunk| (chunk.occurred_at, chunk.occurred_until))
            .collect::<Vec<_>>();
        let [first, second, third] =
            ["2026-04-28T09:00:00Z", "2026-04-28T09:02:00Z", "2026-04-28T09:02:00.001Z"]
                .map(|value| value.parse::<ironrag_contracts::Timestamp>().unwrap());
        assert_eq!(events, [Some(first), None, Some(second), Some(third)].map(|at| (at, at)));
        assert!(chunks.iter().any(|chunk| {
            chunk.occurred_at == Some(third)
                && chunk.content_text.contains("events.8.stage=published;indexed")
        }));

        let store = &fixture.state.document_store;
        use SourceSliceDirection::{All, Head, Tail};
        for (direction, limit, start, end, releases, ids) in [
            (Head, 1, Some(third), None, false, &["msg-3"][..]),
            (Tail, 1, Some(first), Some(second), false, &["msg-1"]),
            (All, 4, Some(second), Some(third), false, &["msg-2"]),
            (Tail, 2, Some(first), None, false, &["msg-2", "msg-3"]),
            (Head, 2, None, None, false, &["msg-1", "undated"]),
            (Tail, 1, None, None, true, &["msg-1"]),
            (All, 4, Some(second), Some(second), false, &[]),
        ] {
            let blocks = store.list_source_unit_blocks_by_revision(
                appended_revision_id, direction, limit, start, end, releases,
            ).await?;
            assert_eq!(blocks.len(), ids.len(), "{direction:?} {start:?}..{end:?}");
            for (block, id) in blocks.iter().zip(ids) {
                assert!(block.text.contains(id), "{direction:?} {start:?}..{end:?} expected {id}");
            }
        }

        let normalized_text = appended_revision
            .normalized_text
            .clone()
            .context("a finalized append must store the normalized text")?;
        let canonical_checksum = hex::encode(Sha256::digest(normalized_text.as_bytes()));
        assert!(normalized_text.contains("events.8.recordedAt=1777366920001"));
        assert_eq!(
            appended_revision.text_checksum.as_deref(),
            Some(canonical_checksum.as_str()),
            "revision text_checksum must hash the stored normalized text",
        );

        // Prove the fixture exercised a non-identity adapter: the raw merge is
        // not the string the fence hashes.
        let merged_text = format!(
            "{}{}{}",
            transcript.trim_end_matches(['\r', '\n', ' ', '\t']),
            "\n",
            appended_record.trim_start_matches(['\r', '\n', ' ', '\t']),
        );
        assert_ne!(
            normalized_text, merged_text,
            "record_jsonl normalization must differ from the raw merged bytes for this proof to mean anything",
        );

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}

/// IRG-175 negative control: the fence still rejects a checksum that does not
/// match the revision text it locks. Only the semantic was unified; the
/// comparison itself was neither deleted nor weakened.
#[tokio::test]
#[ignore = "requires local postgres with required extensions"]
async fn preparation_fence_rejects_a_checksum_that_differs_from_stored_revision_text() -> Result<()>
{
    let fixture = ContentLifecycleFixture::create().await?;

    let result = async {
        let content = &fixture.state.application_services.content;
        let document = content
            .create_document(
                &fixture.state,
                CreateDocumentCommand {
                    workspace_id: fixture.workspace_id,
                    library_id: fixture.library_id,
                    external_key: Some(format!("fence-drift-document-{}", Uuid::now_v7())),
                    file_name: Some("fence-drift.jsonl".to_string()),
                    created_by_principal_id: None,
                    parent_external_key: None,
                },
            )
            .await
            .context("failed to create the fence drift document")?;
        let revision = content
            .create_revision(
                &fixture.state,
                CreateRevisionCommand {
                    document_id: document.id,
                    content_source_kind: "upload".to_string(),
                    checksum: crate::content_lifecycle_support::fixture_checksum(&format!(
                        "fence-drift-{}",
                        Uuid::now_v7()
                    )),
                    mime_type: "application/x-ndjson".to_string(),
                    byte_size: 64,
                    title: Some("Fence Drift".to_string()),
                    language_code: None,
                    source_uri: None,
                    document_hint: None,
                    storage_key: None,
                    created_by_principal_id: None,
                },
            )
            .await
            .context("failed to create the fence drift revision")?;
        let pool = fixture.state.persistence.postgres.clone();
        let job = create_leased_content_mutation_job(
            &pool,
            ContentMutationRevisionScope {
                workspace_id: fixture.workspace_id,
                library_id: fixture.library_id,
                document_id: document.id,
                revision_id: revision.id,
            },
            format!("fence-drift-{}", Uuid::now_v7()),
            "fence-drift.jsonl",
        )
        .await?;
        let attempt =
            lease_content_mutation_attempt(&pool, job.id, 1, "fence-drift-lease", 30).await?;
        let store = PgDocumentStore { pool: pool.clone() };
        let authority =
            authority(fixture.workspace_id, fixture.library_id, attempt.id, revision.id);

        let extract = store
            .update_revision_extract_artifact_fenced(
                authority,
                "text_readable",
                IngestRevisionExtractArtifact::Replace {
                    normalized_text: "canonical normalized transcript",
                    text_checksum: "sha256:canonical-transcript",
                    text_readable_at: Some(ironrag_contracts::Timestamp::now()),
                    image_checksum: None,
                },
            )
            .await?;
        assert!(matches!(extract, IngestAttemptMutationOutcome::Applied(_)));
        let now = ironrag_contracts::Timestamp::now();
        let preparing = store
            .replace_structured_revision_artifact_fenced(
                authority,
                &KnowledgeStructuredRevisionRow {
                    revision_id: revision.id,
                    workspace_id: fixture.workspace_id,
                    library_id: fixture.library_id,
                    document_id: document.id,
                    preparation_state: "preparing".to_string(),
                    normalization_profile: "fence-drift-v1".to_string(),
                    source_format: "record_jsonl".to_string(),
                    language_code: None,
                    block_count: 0,
                    chunk_count: 0,
                    typed_fact_count: 0,
                    outline_json: serde_json::json!([]),
                    prepared_at: now,
                    updated_at: now,
                },
                &[],
            )
            .await?;
        assert!(matches!(preparing, IngestAttemptMutationOutcome::Applied(_)));

        let drift = store
            .finalize_structured_revision_artifact_fenced(authority, "sha256:raw-merged-jsonl")
            .await
            .expect_err(
                "a checksum that differs from the stored revision text must fail the fence",
            );
        assert!(
            drift
                .to_string()
                .contains("extracted text changed before structured artifact finalization"),
            "the fence must reject drift with its explicit message, got: {drift}",
        );

        let finalized = store
            .finalize_structured_revision_artifact_fenced(authority, "sha256:canonical-transcript")
            .await?;
        match finalized {
            IngestAttemptMutationOutcome::Applied(row) => {
                assert_eq!(row.preparation_state, "prepared");
            }
            IngestAttemptMutationOutcome::AuthorityLost => {
                return Err(anyhow!("matching checksum finalization lost its authority"));
            }
        }

        Ok(())
    }
    .await;

    fixture.cleanup().await?;
    result
}
