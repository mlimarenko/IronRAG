//! PostgreSQL integration coverage for ingest-authorized graph publication.
//!
//! Run with:
//! `cargo test -p ironrag-backend --test it -- --ignored graph_atomicity_fencing::`

use crate::{postgres_activity, temp_postgres_database};

use std::time::Duration as StdDuration;

use anyhow::{Context, Result, bail};
use ironrag_backend::{
    app::{config::Settings, state::AppState},
    domains::agent_runtime::{RuntimeExecutionOwnerKind, RuntimeLifecycleState, RuntimeTaskKind},
    infra::{
        knowledge_plane::{IngestAttemptMutationOutcome, IngestRevisionWriteAuthority},
        persistence::Persistence,
        repositories::{
            admission_repository, catalog_repository, content_chunk_repository,
            content_document_repository, content_fingerprint_repository,
            content_knowledge_projection_repository, content_revision_repository,
            ingest_repository, query_repository, runtime_graph_repository, runtime_repository,
        },
    },
    services::graph::{error::GraphServiceError, service::GraphService},
};
use postgres_activity::wait_for_backend_lock;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, postgres::PgPoolOptions};
use temp_postgres_database::TempPostgresDatabase;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const GRAPH_EXTRACTION_VERSION: &str = "graph_extract";
const FIXTURE_TEXT: &str = concat!(
    "A neutral record connects reusable entities through explicit structural evidence. ",
    "The record is long enough to exercise the graph reconciliation path deterministically."
);

struct PreparedRevision {
    revision_id: Uuid,
    chunk_id: Uuid,
}

struct GraphAttempt {
    job_id: Uuid,
    attempt_id: Uuid,
    authority: IngestRevisionWriteAuthority,
}

struct GraphAtomicityFixture {
    database: TempPostgresDatabase,
    state: AppState,
    workspace_id: Uuid,
    library_id: Uuid,
    document_id: Uuid,
    revision_id: Uuid,
    chunk_id: Uuid,
}

pub(super) async fn deny_graph_source(
    pool: &PgPool,
    workspace_id: Uuid,
    library_id: Uuid,
    document_id: Uuid,
    revision_id: Uuid,
) -> Result<()> {
    let replacement =
        content_revision_repository::get_revision_replacement_identity(pool, revision_id)
            .await?
            .context("visibility source replacement identity")?;
    admission_repository::admit_visibility_intent_with_failpoint(
        pool,
        &admission_repository::VisibilityAdmissionRequest {
            workspace_id,
            library_id,
            document_id,
            requested_by_principal_id: None,
            request_surface: "rest".to_owned(),
            intent: ironrag_contracts::documents::CreateVisibilityIntentRequest {
                idempotency_key: format!("graph-denial-{document_id}"),
                source_identity: format!("graph-source-{document_id}"),
                materialization_token: None,
                replacement,
            },
        },
        None,
    )
    .await?;
    assert_eq!(
        content_fingerprint_repository::get_current_revision_id(pool, document_id).await?,
        None,
        "a completed extraction must not undo an independent later denial"
    );
    Ok(())
}

impl GraphAtomicityFixture {
    async fn create(label: &str) -> Result<Self> {
        let mut settings = Settings::from_env().context("load graph atomicity settings")?;
        let database =
            TempPostgresDatabase::create(&settings.database_url, "graph_atomicity").await?;
        settings.database_url = database.database_url.clone();
        settings.credential_master_key =
            Some("KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio=".to_string());

        let postgres = PgPoolOptions::new()
            .max_connections(12)
            .connect(&settings.database_url)
            .await
            .context("connect graph atomicity postgres")?;
        sqlx::migrate!("./migrations")
            .run(&postgres)
            .await
            .context("apply graph atomicity migrations")?;
        let redis = redis::Client::open(settings.redis_url.clone())
            .context("create graph atomicity redis client")?;
        let state = AppState::from_dependencies(settings, Persistence::for_tests(postgres, redis))?;

        let suffix = Uuid::now_v7().simple().to_string();
        let workspace = catalog_repository::create_workspace(
            &state.persistence.postgres,
            &format!("graph-atomicity-workspace-{suffix}"),
            "Graph Atomicity Workspace",
            None,
        )
        .await?;
        let library = catalog_repository::create_library(
            &state.persistence.postgres,
            workspace.id,
            &format!("graph-atomicity-library-{suffix}"),
            "Graph Atomicity Library",
            None,
            None,
        )
        .await?;
        let document = content_knowledge_projection_repository::create_document_with_projection(
            &state.persistence.postgres,
            &content_document_repository::NewContentDocument {
                workspace_id: workspace.id,
                library_id: library.id,
                external_key: &format!("graph-atomicity-document-{suffix}"),
                document_state: "active",
                created_by_principal_id: None,
                parent_external_key: None,
                parent_document_id: None,
                document_role: "primary",
            },
            Some("graph-atomicity.txt"),
        )
        .await?;
        let prepared = create_prepared_revision(
            &state.persistence.postgres,
            workspace.id,
            library.id,
            document.id,
            label,
        )
        .await?;
        publish_readable_head(&state.persistence.postgres, document.id, prepared.revision_id)
            .await?;

        Ok(Self {
            database,
            state,
            workspace_id: workspace.id,
            library_id: library.id,
            document_id: document.id,
            revision_id: prepared.revision_id,
            chunk_id: prepared.chunk_id,
        })
    }

    fn pool(&self) -> &PgPool {
        &self.state.persistence.postgres
    }

    async fn create_replacement_revision(&self, label: &str) -> Result<PreparedRevision> {
        let prepared = create_prepared_revision(
            self.pool(),
            self.workspace_id,
            self.library_id,
            self.document_id,
            label,
        )
        .await?;
        publish_readable_head(self.pool(), self.document_id, prepared.revision_id).await?;
        Ok(prepared)
    }

    async fn create_graph_attempt(
        &self,
        revision_id: Uuid,
        chunk_id: Uuid,
        label: &str,
        entities: &[&str],
    ) -> Result<GraphAttempt> {
        create_graph_attempt(GraphAttemptFixture {
            pool: self.pool(),
            workspace_id: self.workspace_id,
            library_id: self.library_id,
            document_id: self.document_id,
            revision_id,
            chunk_id,
            label,
            entities,
        })
        .await
    }

    async fn reconcile(
        &self,
        attempt: &GraphAttempt,
        cancellation_token: &CancellationToken,
    ) -> Result<ironrag_backend::services::graph::service::AuthorizedRevisionGraphReconcile> {
        match GraphService::new()
            .reconcile_revision_graph(
                &self.state,
                attempt.authority,
                self.document_id,
                cancellation_token,
            )
            .await?
        {
            IngestAttemptMutationOutcome::Applied(authorized) => Ok(authorized),
            IngestAttemptMutationOutcome::AuthorityLost => {
                bail!("graph reconcile unexpectedly lost exact attempt authority")
            }
        }
    }

    async fn reconcile_and_publish(&self, attempt: &GraphAttempt) -> Result<usize> {
        self.reconcile_and_publish_source(self.document_id, attempt).await
    }

    async fn reconcile_and_publish_source(
        &self,
        document_id: Uuid,
        attempt: &GraphAttempt,
    ) -> Result<usize> {
        let authorized = match GraphService::new()
            .reconcile_revision_graph(
                &self.state,
                attempt.authority,
                document_id,
                &CancellationToken::new(),
            )
            .await?
        {
            IngestAttemptMutationOutcome::Applied(authorized) => authorized,
            IngestAttemptMutationOutcome::AuthorityLost => {
                bail!("graph reconcile unexpectedly lost exact attempt authority")
            }
        };
        let outcome = authorized.outcome?;
        let contribution = outcome.graph_contribution_count;
        let completed_at = ironrag_contracts::Timestamp::now();
        let publication = ingest_repository::publish_graph_refresh_success_with_graph_guard(
            authorized.publication_guard,
            &ingest_repository::PublishGraphRefreshSuccess {
                document_id,
                ..graph_publication_command(self, attempt, completed_at)
            },
            &ingest_repository::GraphRefreshPublicationEffects {
                terminal_stage_events: vec![terminal_graph_event(
                    attempt.attempt_id,
                    contribution,
                    completed_at,
                )],
            },
        )
        .await?;
        assert!(matches!(
            publication,
            ingest_repository::PublishGraphRefreshSuccessOutcome::Applied { .. }
        ));
        Ok(contribution)
    }

    async fn publish_sibling_graph(&self, label: &str, entities: &[&str]) -> Result<(Uuid, Uuid)> {
        let document = content_knowledge_projection_repository::create_document_with_projection(
            self.pool(),
            &content_document_repository::NewContentDocument {
                workspace_id: self.workspace_id,
                library_id: self.library_id,
                external_key: &format!("graph-source-{label}"),
                document_state: "active",
                created_by_principal_id: None,
                parent_external_key: None,
                parent_document_id: None,
                document_role: "primary",
            },
            Some("graph-source.txt"),
        )
        .await?;
        let revision = create_prepared_revision(
            self.pool(),
            self.workspace_id,
            self.library_id,
            document.id,
            label,
        )
        .await?;
        publish_readable_head(self.pool(), document.id, revision.revision_id).await?;
        let attempt = create_graph_attempt(GraphAttemptFixture {
            pool: self.pool(),
            workspace_id: self.workspace_id,
            library_id: self.library_id,
            document_id: document.id,
            revision_id: revision.revision_id,
            chunk_id: revision.chunk_id,
            label,
            entities,
        })
        .await?;
        assert!(self.reconcile_and_publish_source(document.id, &attempt).await? > 0);
        Ok((document.id, revision.revision_id))
    }

    async fn deny_source(&self, document_id: Uuid, revision_id: Uuid) -> Result<()> {
        deny_graph_source(self.pool(), self.workspace_id, self.library_id, document_id, revision_id)
            .await
    }

    async fn snapshot(&self) -> Result<runtime_graph_repository::RuntimeGraphSnapshotRow> {
        runtime_graph_repository::get_runtime_graph_snapshot(self.pool(), self.library_id)
            .await?
            .context("published graph fixture snapshot")
    }

    #[cfg(feature = "test-support")]
    async fn race_scheduled_rebuild<T>(
        &self,
        attempt: &GraphAttempt,
        rebuild: impl AsyncFnOnce(&AppState) -> T,
        write: impl Future<Output = Result<()>>,
    ) -> Result<(T, GraphDigest)> {
        let pool = self.pool();
        sqlx::query(
            "update runtime_graph_snapshot set graph_status = 'stale' where library_id = $1",
        )
        .bind(self.library_id)
        .execute(pool)
        .await?;
        let mut worker = self.state.clone();
        worker.persistence.postgres =
            PgPoolOptions::new().max_connections(1).connect(&self.database.database_url).await?;
        let pid: i32 = sqlx::query_scalar("select pg_backend_pid()")
            .fetch_one(&worker.persistence.postgres)
            .await?;

        // Stop the rebuild at its first evidence write, after it took its snapshot.
        let mut barrier = pool.begin().await?;
        sqlx::query("lock table runtime_graph_evidence in share mode")
            .execute(&mut *barrier)
            .await?;
        let writer = async {
            wait_for_backend_lock(pool, pid, "runtime_graph_evidence").await?;
            tokio::time::timeout(StdDuration::from_secs(5), write)
                .await
                .context("source change waited for the scheduled rebuild")??;
            let committed =
                graph_digest(self, attempt.job_id, attempt.attempt_id, self.revision_id).await?;
            barrier.rollback().await?;
            Ok::<_, anyhow::Error>(committed)
        };
        let (outcome, committed) = tokio::join!(rebuild(&worker), writer);
        worker.persistence.postgres.close().await;
        let committed = committed?;
        let after =
            graph_digest(self, attempt.job_id, attempt.attempt_id, self.revision_id).await?;
        assert_graph_projection_unchanged(&committed, &after);
        Ok((outcome, committed))
    }

    async fn assert_summary_status(
        &self,
        expected: ironrag_contracts::graph::GraphStatus,
    ) -> Result<()> {
        let summary = self
            .state
            .application_services
            .knowledge
            .get_library_summary(&self.state, self.library_id)
            .await?;
        assert_eq!(summary.graph_status, expected);
        Ok(())
    }

    async fn extraction_history_digest(&self, document_id: Uuid) -> Result<String> {
        sqlx::query_scalar(
            "select md5(coalesce(jsonb_agg(jsonb_build_array(extraction.xmin::text, to_jsonb(extraction)) order by extraction.id)::text, '[]'))
             from runtime_graph_extraction extraction
             where extraction.library_id = $1 and extraction.document_id = $2",
        )
        .bind(self.library_id)
        .bind(document_id)
        .fetch_one(self.pool())
        .await
        .map_err(Into::into)
    }

    #[cfg(feature = "test-support")]
    async fn reconcile_projection_through_scheduler(&self) -> Result<()> {
        use ironrag_backend::services::maintenance::{lease, scheduler};
        lease::ensure_row(
            self.pool(),
            lease::MaintenanceClass::GraphProjection,
            lease::Scope::Library(self.library_id),
            None,
        )
        .await?;
        scheduler::process_graph_projection_class_once_for_test(
            &self.state,
            "graph-lifecycle-test",
        )
        .await;
        let run = lease::load(
            self.pool(),
            lease::MaintenanceClass::GraphProjection,
            lease::Scope::Library(self.library_id),
        )
        .await?
        .context("graph projection maintenance lease")?;
        assert_eq!(run.attempts, 0, "projection convergence failed: {:?}", run.error_code);
        assert!(run.last_completed_at.is_some());
        Ok(())
    }

    async fn query_reference_count(&self) -> Result<i64> {
        sqlx::query_scalar::<_, i64>(
            "select count(*)::bigint
             from query_chunk_reference as reference
             join content_chunk as chunk on chunk.id = reference.chunk_id
             where chunk.revision_id = $1",
        )
        .bind(self.revision_id)
        .fetch_one(self.pool())
        .await
        .map_err(Into::into)
    }

    async fn append_query_reference(&self, chunk_id: Uuid) -> Result<Uuid> {
        let conversation = query_repository::create_conversation(
            self.pool(),
            &query_repository::NewQueryConversation {
                workspace_id: self.workspace_id,
                library_id: self.library_id,
                created_by_principal_id: None,
                title: Some("Graph atomicity reference"),
                conversation_state: "active",
                request_surface: "ui",
            },
            10,
        )
        .await?;
        let execution_id = Uuid::now_v7();
        let runtime_execution_id = Uuid::now_v7();
        runtime_repository::create_runtime_execution(
            self.pool(),
            &runtime_repository::NewRuntimeExecution {
                id: runtime_execution_id,
                owner_kind: RuntimeExecutionOwnerKind::QueryExecution.as_str(),
                owner_id: execution_id,
                task_kind: RuntimeTaskKind::QueryAnswer.as_str(),
                surface_kind: "ui",
                contract_name: "graph_atomicity_query",
                contract_version: "test",
                lifecycle_state: RuntimeLifecycleState::Running.as_str(),
                active_stage: None,
                turn_budget: 1,
                turn_count: 0,
                parallel_action_limit: 1,
                failure_code: None,
                failure_summary_redacted: None,
                parent_execution_id: None,
            },
        )
        .await?;
        query_repository::create_execution(
            self.pool(),
            &query_repository::NewQueryExecution {
                execution_id,
                context_bundle_id: Uuid::now_v7(),
                workspace_id: self.workspace_id,
                library_id: self.library_id,
                conversation_id: conversation.id,
                request_turn_id: None,
                response_turn_id: None,
                binding_id: None,
                runtime_execution_id,
                query_text: "neutral structural lookup",
                failure_code: None,
            },
        )
        .await?;
        let inserted = query_repository::append_chunk_references(
            self.pool(),
            execution_id,
            &[query_repository::NewQueryChunkReference { chunk_id, rank: 1, score: 1.0 }],
        )
        .await?;
        anyhow::ensure!(inserted == 1, "query reference fixture was not inserted");
        Ok(execution_id)
    }

    async fn cleanup(self) -> Result<()> {
        self.state.persistence.postgres.close().await;
        self.database.drop().await
    }
}

async fn create_prepared_revision(
    pool: &PgPool,
    workspace_id: Uuid,
    library_id: Uuid,
    document_id: Uuid,
    label: &str,
) -> Result<PreparedRevision> {
    let checksum = format!("sha256:{0}{0}", Uuid::now_v7().simple());
    let revision = match content_revision_repository::create_revision_with_projection(
        pool,
        &content_revision_repository::NewContentRevisionProjection {
            admission_identity: Some(&crate::content_repository::synthetic_import_admission(
                ironrag_contracts::documents::ReplacementIdentity {
                    checksum: checksum.clone(),
                    mime_type: "text/plain".to_owned(),
                    byte_size: i64::try_from(FIXTURE_TEXT.len())?,
                    file_name: "graph-source.txt".to_owned(),
                    title: Some(label.to_owned()),
                    language_code: None,
                    source_uri: None,
                    document_hint: None,
                },
            )?),
            document_id,
            workspace_id,
            library_id,
            content_source_kind: "upload",
            checksum: &checksum,
            mime_type: "text/plain",
            byte_size: i64::try_from(FIXTURE_TEXT.len()).unwrap_or(i64::MAX),
            title: Some(label),
            language_code: None,
            source_uri: None,
            document_hint: None,
            storage_key: None,
            created_by_principal_id: None,
        },
    )
    .await?
    {
        content_revision_repository::CreateContentRevisionOutcome::Created(revision) => *revision,
        other => bail!("prepared revision fixture was not created: {other:?}"),
    };
    let text_checksum = format!("sha256:text:{label}:{}", revision.id);
    let chunks = content_chunk_repository::replace_chunks_with_projection(
        pool,
        revision.id,
        &[content_chunk_repository::NewContentChunkProjection {
            workspace_id,
            library_id,
            document_id,
            revision_id: revision.id,
            chunk_index: 0,
            start_offset: 0,
            end_offset: i32::try_from(FIXTURE_TEXT.len()).unwrap_or(i32::MAX),
            token_count: Some(24),
            chunk_kind: Some("paragraph".to_string()),
            content_text: FIXTURE_TEXT.to_string(),
            normalized_text: FIXTURE_TEXT.to_string(),
            text_checksum: text_checksum.clone(),
            support_block_ids: Vec::new(),
            section_path: Vec::new(),
            heading_trail: Vec::new(),
            literal_digest: None,
            chunk_state: "ready".to_string(),
            text_generation: Some(i64::from(revision.revision_number)),
            vector_generation: Some(i64::from(revision.revision_number)),
            quality_score: Some(1.0),
            window_text: None,
            occurred_at: None,
            occurred_until: None,
        }],
    )
    .await?;
    let chunk = chunks.first().context("prepared revision chunk missing")?;
    sqlx::query(
        "update knowledge_revision
         set revision_state = 'ready',
             normalized_text = $2,
             text_checksum = $3,
             text_state = 'text_readable',
             vector_state = 'ready',
             graph_state = 'graph_degraded',
             text_readable_at = now(),
             vector_ready_at = now()
         where revision_id = $1",
    )
    .bind(revision.id)
    .bind(FIXTURE_TEXT)
    .bind(&text_checksum)
    .execute(pool)
    .await?;
    sqlx::query(
        "insert into knowledge_structured_revision (
            revision_id, workspace_id, library_id, document_id,
            preparation_state, normalization_profile, source_format, language_code,
            block_count, chunk_count, typed_fact_count, outline_json,
            prepared_at, updated_at
         ) values (
            $1, $2, $3, $4,
            'prepared', 'graph-atomicity-v1', 'text', null,
            0, 1, 0, '[]'::jsonb,
            now(), now()
         )",
    )
    .bind(revision.id)
    .bind(workspace_id)
    .bind(library_id)
    .bind(document_id)
    .execute(pool)
    .await?;
    Ok(PreparedRevision { revision_id: revision.id, chunk_id: chunk.id })
}

async fn publish_readable_head(pool: &PgPool, document_id: Uuid, revision_id: Uuid) -> Result<()> {
    crate::graph_reconcile_support::publish_readable_head(pool, document_id, revision_id).await
}

// The fixture spells out every persisted scope key so a test cannot
// accidentally inherit authority from mutable ambient state.
struct GraphAttemptFixture<'a, 'b> {
    pool: &'a PgPool,
    workspace_id: Uuid,
    library_id: Uuid,
    document_id: Uuid,
    revision_id: Uuid,
    chunk_id: Uuid,
    label: &'a str,
    entities: &'a [&'b str],
}

async fn create_graph_attempt(input: GraphAttemptFixture<'_, '_>) -> Result<GraphAttempt> {
    let GraphAttemptFixture {
        pool,
        workspace_id,
        library_id,
        document_id,
        revision_id,
        chunk_id,
        label,
        entities,
    } = input;
    let job = crate::graph_reconcile_support::create_leased_ingest_job(
        pool,
        crate::graph_reconcile_support::LeasedIngestJobSeed {
            workspace_id,
            library_id,
            document_id,
            revision_id,
            job_kind: "graph_refresh",
            dedupe_key_prefix: &format!("graph-atomicity:{label}"),
        },
    )
    .await?;
    let attempt =
        crate::graph_reconcile_support::create_leased_graph_attempt(pool, job.id, label).await?;
    let runtime_execution_id = Uuid::now_v7();
    runtime_repository::create_runtime_execution(
        pool,
        &runtime_repository::NewRuntimeExecution {
            id: runtime_execution_id,
            owner_kind: RuntimeExecutionOwnerKind::GraphExtractionAttempt.as_str(),
            owner_id: attempt.id,
            task_kind: RuntimeTaskKind::GraphExtract.as_str(),
            surface_kind: "worker",
            contract_name: "graph_atomicity_extract",
            contract_version: "test",
            lifecycle_state: RuntimeLifecycleState::Running.as_str(),
            active_stage: None,
            turn_budget: 1,
            turn_count: 0,
            parallel_action_limit: 1,
            failure_code: None,
            failure_summary_redacted: None,
            parent_execution_id: None,
        },
    )
    .await?;
    let normalized_entities = entities
        .iter()
        .map(|entity| {
            json!({
                "label": entity,
                "node_type": "concept",
                "sub_type": null,
                "aliases": [],
                "summary": null,
            })
        })
        .collect::<Vec<_>>();
    runtime_graph_repository::create_runtime_graph_extraction_record(
        pool,
        &runtime_graph_repository::CreateRuntimeGraphExtractionRecordInput {
            id: Uuid::now_v7(),
            runtime_execution_id,
            library_id,
            document_id,
            chunk_id,
            provider_kind: "synthetic".to_string(),
            model_name: "fixture".to_string(),
            extraction_version: GRAPH_EXTRACTION_VERSION.to_string(),
            prompt_hash: format!("sha256:{label}"),
            status: "ready".to_string(),
            raw_output_json: json!({
                "lifecycle": {
                    "revision_id": revision_id,
                    "activated_by_attempt_id": attempt.id,
                }
            }),
            normalized_output_json: json!({
                "entities": normalized_entities,
                "relations": [],
            }),
            glean_pass_count: 0,
            error_message: None,
        },
    )
    .await?;
    Ok(GraphAttempt {
        job_id: job.id,
        attempt_id: attempt.id,
        authority: IngestRevisionWriteAuthority {
            workspace_id,
            library_id,
            attempt_id: attempt.id,
            revision_id,
        },
    })
}

fn graph_publication_command(
    fixture: &GraphAtomicityFixture,
    attempt: &GraphAttempt,
    completed_at: ironrag_contracts::Timestamp,
) -> ingest_repository::PublishGraphRefreshSuccess {
    ingest_repository::PublishGraphRefreshSuccess {
        workspace_id: fixture.workspace_id,
        library_id: fixture.library_id,
        document_id: fixture.document_id,
        revision_id: attempt.authority.revision_id,
        attempt_id: attempt.attempt_id,
        graph_state: "ready".to_string(),
        graph_ready_at: Some(completed_at),
        completed_at,
    }
}

fn terminal_graph_event(
    attempt_id: Uuid,
    graph_contribution_count: usize,
    recorded_at: ironrag_contracts::Timestamp,
) -> ingest_repository::NewIngestStageEvent {
    ingest_repository::NewIngestStageEvent {
        attempt_id,
        stage_name: "extract_graph".to_string(),
        stage_state: "completed".to_string(),
        ordinal: 999,
        message: None,
        details_json: json!({
            "extractionVersion": GRAPH_EXTRACTION_VERSION,
            "graphContributionCount": graph_contribution_count,
        }),
        recorded_at: Some(recorded_at),
        provider_kind: None,
        model_name: None,
        prompt_tokens: None,
        completion_tokens: None,
        total_tokens: None,
        cached_tokens: None,
        estimated_cost: None,
        currency_code: None,
        elapsed_ms: Some(1),
    }
}

fn ordinary_graph_event(attempt_id: Uuid) -> ingest_repository::NewIngestStageEvent {
    ingest_repository::NewIngestStageEvent {
        attempt_id,
        stage_name: "extract_graph".to_string(),
        stage_state: "started".to_string(),
        ordinal: 777,
        message: None,
        details_json: json!({"checkpoint": "ordinary-writer"}),
        recorded_at: Some(ironrag_contracts::Timestamp::now()),
        provider_kind: None,
        model_name: None,
        prompt_tokens: None,
        completion_tokens: None,
        total_tokens: None,
        cached_tokens: None,
        estimated_cost: None,
        currency_code: None,
        elapsed_ms: Some(1),
    }
}

#[derive(Debug, PartialEq)]
struct GraphDigest {
    head: (Option<Uuid>, Option<Uuid>),
    nodes: Vec<GraphNodeDigest>,
    edges: Vec<GraphEdgeDigest>,
    evidence: Vec<GraphEvidenceDigest>,
    snapshot: Option<GraphSnapshotDigest>,
    source_truth_version: i64,
    graph_state: String,
    job_state: String,
    attempt_state: String,
    stage_events: Vec<(String, String, i32, Value)>,
    revision_query_references: i64,
}

type GraphNodeDigest = (Uuid, String, String, i32, i64);
type GraphEdgeDigest = (Uuid, String, i32, i64);
type GraphEvidenceDigest = (Uuid, String, Uuid, Option<Uuid>, Option<Uuid>, Option<Uuid>);
type GraphSnapshotDigest = (String, i64, i32, i32, Option<f64>, i64, Uuid);

async fn graph_digest(
    fixture: &GraphAtomicityFixture,
    job_id: Uuid,
    attempt_id: Uuid,
    revision_id: Uuid,
) -> Result<GraphDigest> {
    let head = sqlx::query_as::<_, (Option<Uuid>, Option<Uuid>)>(
        "select active_revision_id, readable_revision_id
         from content_document_head
         where document_id = $1",
    )
    .bind(fixture.document_id)
    .fetch_one(fixture.pool())
    .await?;
    let nodes = sqlx::query_as::<_, GraphNodeDigest>(
        "select id, label, node_type, support_count, projection_version
         from runtime_graph_node
         where library_id = $1
         order by id",
    )
    .bind(fixture.library_id)
    .fetch_all(fixture.pool())
    .await?;
    let edges = sqlx::query_as::<_, GraphEdgeDigest>(
        "select id, canonical_key, support_count, projection_version
         from runtime_graph_edge
         where library_id = $1
         order by id",
    )
    .bind(fixture.library_id)
    .fetch_all(fixture.pool())
    .await?;
    let evidence = sqlx::query_as::<_, GraphEvidenceDigest>(
        "select id, target_kind, target_id, revision_id, activated_by_attempt_id, chunk_id
         from runtime_graph_evidence
         where library_id = $1
         order by id",
    )
    .bind(fixture.library_id)
    .fetch_all(fixture.pool())
    .await?;
    let snapshot = sqlx::query_as::<_, GraphSnapshotDigest>(
        "select graph_status, projection_version, node_count, edge_count,
                provenance_coverage_percent, topology_generation, build_epoch
         from runtime_graph_snapshot
         where library_id = $1",
    )
    .bind(fixture.library_id)
    .fetch_optional(fixture.pool())
    .await?;
    let source_truth_version =
        catalog_repository::get_library_source_truth_version(fixture.pool(), fixture.library_id)
            .await?;
    let graph_state = sqlx::query_scalar::<_, String>(
        "select graph_state from knowledge_revision where revision_id = $1",
    )
    .bind(revision_id)
    .fetch_one(fixture.pool())
    .await?;
    let job_state =
        sqlx::query_scalar::<_, String>("select queue_state::text from ingest_job where id = $1")
            .bind(job_id)
            .fetch_one(fixture.pool())
            .await?;
    let attempt_state = sqlx::query_scalar::<_, String>(
        "select attempt_state::text from ingest_attempt where id = $1",
    )
    .bind(attempt_id)
    .fetch_one(fixture.pool())
    .await?;
    let stage_events = sqlx::query_as::<_, (String, String, i32, Value)>(
        "select stage_name, stage_state::text, ordinal, details_json
         from ingest_stage_event
         where attempt_id = $1
         order by ordinal, id",
    )
    .bind(attempt_id)
    .fetch_all(fixture.pool())
    .await?;
    let revision_query_references = sqlx::query_scalar::<_, i64>(
        "select count(*)::bigint
         from query_chunk_reference as reference
         join content_chunk as chunk on chunk.id = reference.chunk_id
         where chunk.revision_id = $1",
    )
    .bind(revision_id)
    .fetch_one(fixture.pool())
    .await?;
    Ok(GraphDigest {
        head,
        nodes,
        edges,
        evidence,
        snapshot,
        source_truth_version,
        graph_state,
        job_state,
        attempt_state,
        stage_events,
        revision_query_references,
    })
}

#[derive(Clone, Copy)]
enum ConcurrentJobTransition {
    Cancel,
    Pause,
}

impl ConcurrentJobTransition {
    async fn apply(self, state: &AppState, job_id: Uuid) -> Result<()> {
        let pool = &state.persistence.postgres;
        match self {
            Self::Cancel => {
                let job = state.application_services.ingest.get_job(state, job_id).await?;
                let canceled = tokio::time::timeout(StdDuration::from_secs(2), async move {
                    ingest_repository::cancel_ingest_job(pool, &job).await
                })
                .await
                .context("database cancellation blocked behind the graph publication guard")??;
                assert_eq!(canceled, 1);
            }
            Self::Pause => {
                let paused = tokio::time::timeout(StdDuration::from_secs(2), async move {
                    ingest_repository::pause_ingest_job(pool, job_id).await
                })
                .await
                .context("database pause blocked behind the graph publication guard")??;
                assert_eq!(paused, Some(()));
            }
        }
        Ok(())
    }

    fn expected_states(self) -> (&'static str, &'static str) {
        match self {
            Self::Cancel => ("canceled", "canceled"),
            Self::Pause => ("paused", "leased"),
        }
    }
}

async fn assert_database_transition_beats_guarded_publication(
    fixture: &GraphAtomicityFixture,
    label: &str,
    entity: &str,
    transition: ConcurrentJobTransition,
) -> Result<()> {
    let attempt = fixture
        .create_graph_attempt(fixture.revision_id, fixture.chunk_id, label, &[entity])
        .await?;
    let before =
        graph_digest(fixture, attempt.job_id, attempt.attempt_id, fixture.revision_id).await?;
    let authorized = fixture.reconcile(&attempt, &CancellationToken::new()).await?;
    let reconcile = authorized.outcome?;
    assert!(reconcile.projection.has_materialized_graph());

    transition.apply(&fixture.state, attempt.job_id).await?;

    let completed_at = ironrag_contracts::Timestamp::now();
    let publication = ingest_repository::publish_graph_refresh_success_with_graph_guard(
        authorized.publication_guard,
        &graph_publication_command(fixture, &attempt, completed_at),
        &ingest_repository::GraphRefreshPublicationEffects {
            terminal_stage_events: vec![terminal_graph_event(
                attempt.attempt_id,
                reconcile.graph_contribution_count,
                completed_at,
            )],
        },
    )
    .await?;
    assert!(matches!(
        publication,
        ingest_repository::PublishGraphRefreshSuccessOutcome::AuthorityLost { .. }
    ));

    let after =
        graph_digest(fixture, attempt.job_id, attempt.attempt_id, fixture.revision_id).await?;
    assert_graph_projection_unchanged(&before, &after);
    let (expected_job_state, expected_attempt_state) = transition.expected_states();
    assert_eq!(after.job_state, expected_job_state);
    assert_eq!(after.attempt_state, expected_attempt_state);
    Ok(())
}

fn assert_graph_projection_unchanged(before: &GraphDigest, after: &GraphDigest) {
    assert_eq!(after.nodes, before.nodes);
    assert_eq!(after.edges, before.edges);
    assert_eq!(after.evidence, before.evidence);
    assert_eq!(after.snapshot, before.snapshot);
    assert_eq!(after.source_truth_version, before.source_truth_version);
    assert_eq!(after.head, before.head);
}

#[derive(Debug, PartialEq, Eq)]
struct SemanticGraphProjection {
    nodes: Vec<(String, String, i32)>,
    edges: Vec<(String, String, String, i32)>,
    evidence: Vec<(String, String, i64)>,
}

async fn semantic_graph_projection(
    pool: &PgPool,
    library_id: Uuid,
) -> Result<SemanticGraphProjection> {
    let nodes = sqlx::query_as::<_, (String, String, i32)>(
        "select label, node_type, support_count
         from runtime_graph_node
         where library_id = $1
         order by label, node_type",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await?;
    let edges = sqlx::query_as::<_, (String, String, String, i32)>(
        "select source.label, edge.relation_type, target.label, edge.support_count
         from runtime_graph_edge as edge
         join runtime_graph_node as source on source.id = edge.from_node_id
         join runtime_graph_node as target on target.id = edge.to_node_id
         where edge.library_id = $1
         order by source.label, edge.relation_type, target.label",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await?;
    let evidence = sqlx::query_as::<_, (String, String, i64)>(
        "with evidence_target as (
            select evidence.target_kind,
                   coalesce(
                       case evidence.target_kind
                           when 'node' then node.label
                           when 'edge' then edge.canonical_key
                       end,
                       '<missing-target>'
                   ) as target_label
            from runtime_graph_evidence as evidence
            left join runtime_graph_node as node
              on evidence.target_kind = 'node' and node.id = evidence.target_id
            left join runtime_graph_edge as edge
              on evidence.target_kind = 'edge' and edge.id = evidence.target_id
            where evidence.library_id = $1
         )
         select target_kind, target_label, count(*)::bigint
         from evidence_target
         group by target_kind, target_label
         order by target_kind, target_label",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await?;
    Ok(SemanticGraphProjection { nodes, edges, evidence })
}

fn assert_attempt_entities(
    projection: &SemanticGraphProjection,
    absent_label: &str,
    shared_label: &str,
    current_label: &str,
) {
    assert!(
        projection.nodes.iter().all(|(label, _, _)| label != absent_label),
        "superseded attempt-only node survived: {projection:#?}"
    );
    assert!(
        projection
            .edges
            .iter()
            .all(|(source, _, target, _)| source != absent_label && target != absent_label),
        "superseded attempt-only edge survived: {projection:#?}"
    );
    for label in [shared_label, current_label] {
        let rows = projection
            .nodes
            .iter()
            .filter(|(candidate, kind, _)| candidate == label && kind == "concept")
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 1, "expected one current entity node for {label}");
        assert_eq!(rows[0].2, 1, "entity support must be recomputed, not accumulated");
        let mention_edges = projection
            .edges
            .iter()
            .filter(|(_, relation, target, _)| relation == "mentions" && target == label)
            .collect::<Vec<_>>();
        assert_eq!(mention_edges.len(), 1, "expected one mention edge for {label}");
        assert_eq!(mention_edges[0].3, 1, "edge support must not double on retry");
    }
    assert!(
        projection.evidence.iter().all(|(_, target, _)| !target.contains(absent_label)),
        "superseded attempt evidence survived: {projection:#?}"
    );
    assert!(
        projection.evidence.iter().all(|(_, target, _)| target != "<missing-target>"),
        "graph evidence must never dangle after retry pruning: {projection:#?}"
    );
    for label in [shared_label, current_label] {
        assert!(
            projection
                .evidence
                .iter()
                .any(|(kind, target, count)| kind == "node" && target == label && *count == 1),
            "expected one current node-evidence row for {label}: {projection:#?}"
        );
    }
}

#[cfg(feature = "test-support")]
#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn late_visibility_then_targeted_refresh_cannot_publish_invalid_snapshot() -> Result<()> {
    let fixture = GraphAtomicityFixture::create("retained-source").await?;
    let result = async {
        let (denied_document, denied_revision) = fixture
            .publish_sibling_graph("denied-source", &["Denied Entity", "Shared Entity"])
            .await?;
        let initial = fixture
            .create_graph_attempt(
                fixture.revision_id,
                fixture.chunk_id,
                "retained-initial",
                &["Retained Entity", "Shared Entity"],
            )
            .await?;
        assert!(fixture.reconcile_and_publish(&initial).await? > 0);
        let before = fixture.snapshot().await?;
        assert!(content_fingerprint_repository::graph_projection_is_current(
            fixture.pool(),
            before.projection_identity(),
        )
        .await?);
        let denied_history = fixture.extraction_history_digest(denied_document).await?;
        fixture.assert_summary_status(ironrag_contracts::graph::GraphStatus::Ready).await?;

        fixture.deny_source(denied_document, denied_revision).await?;
        fixture.assert_summary_status(ironrag_contracts::graph::GraphStatus::Stale).await?;
        assert!(!content_fingerprint_repository::graph_projection_is_current(
            fixture.pool(),
            before.projection_identity(),
        )
        .await?);
        let refresh = fixture
            .create_graph_attempt(
                fixture.revision_id,
                fixture.chunk_id,
                "retained-after-denial",
                &["Retained Entity", "Shared Entity"],
            )
            .await?;
        assert!(fixture.reconcile_and_publish(&refresh).await? > 0);
        assert_eq!(
            fixture.extraction_history_digest(denied_document).await?,
            denied_history,
            "denial and another document's publication must preserve retained extraction results"
        );
        assert_eq!(
            content_fingerprint_repository::get_current_revision_id(
                fixture.pool(),
                fixture.document_id,
            )
            .await?,
            Some(fixture.revision_id)
        );
        let after = fixture.snapshot().await?;
        let current = content_fingerprint_repository::graph_projection_is_current(
            fixture.pool(),
            after.projection_identity(),
        )
        .await?;
        let membership: (i64, i64, i64) = sqlx::query_as(
            "with targets as (
                 select id, 'node' as kind from runtime_graph_node
                 where library_id=$1 and projection_version=$2
                 union all
                 select id, 'edge' as kind from runtime_graph_edge
                 where library_id=$1 and projection_version=$2
             ), membership as (
                 select targets.id,
                        bool_or(current_revision.revision_id is not null) as has_current,
                        bool_or(evidence.id is not null and current_revision.revision_id is null) as has_stale
                 from targets
                 left join runtime_graph_evidence evidence
                   on evidence.library_id=$1 and evidence.target_id=targets.id
                  and evidence.target_kind=targets.kind
                 left join content_current_revision current_revision
                   on current_revision.library_id=evidence.library_id
                  and current_revision.document_id=evidence.document_id
                  and current_revision.revision_id=evidence.revision_id
                 group by targets.id
             )
             select count(*), count(*) filter (where has_stale),
                    count(*) filter (where has_current and has_stale) from membership",
        )
        .bind(fixture.library_id)
        .bind(after.projection_version)
        .fetch_one(fixture.pool())
        .await?;
        assert!(
            !matches!(after.graph_status.as_str(), "ready" | "empty") || current,
            "a later targeted publication must not advertise ready counts while retaining denied sources: \
             stored={}, stale={}, mixed={}, metadata={}",
            membership.0,
            membership.1,
            membership.2,
            i64::from(after.node_count) + i64::from(after.edge_count),
        );
        fixture.reconcile_projection_through_scheduler().await?;
        let repaired = fixture.snapshot().await?;
        assert_eq!(repaired.graph_status, "ready");
        fixture.assert_summary_status(ironrag_contracts::graph::GraphStatus::Ready).await?;
        assert!(repaired.projection_version > before.projection_version);
        assert!(content_fingerprint_repository::graph_projection_is_current(
            fixture.pool(), repaired.projection_identity(),
        ).await?);
        let labels: Vec<String> = sqlx::query_scalar(
            "select label from runtime_graph_node where library_id=$1 and projection_version=$2",
        ).bind(fixture.library_id).bind(repaired.projection_version).fetch_all(fixture.pool()).await?;
        assert!(!labels.iter().any(|label| label == "Denied Entity"));
        assert!(labels.iter().any(|label| label == "Retained Entity"));
        assert!(labels.iter().any(|label| label == "Shared Entity"));
        assert_eq!(fixture.extraction_history_digest(denied_document).await?, denied_history);
        assert_eq!(content_fingerprint_repository::get_current_revision_id(fixture.pool(), denied_document).await?, None);

        // Rechecking an unchanged healthy graph must not rebuild it again.
        ironrag_backend::services::maintenance::graph_projection::reconcile(&fixture.state, fixture.library_id).await?;
        assert_eq!(fixture.snapshot().await?.projection_identity(), repaired.projection_identity());
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[cfg(feature = "test-support")]
#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn stale_projection_wakes_after_source_publications_settle() -> Result<()> {
    use ironrag_backend::services::maintenance::lease::{
        self, AcquirePreference, MaintenanceClass, Scope,
    };

    let fixture = GraphAtomicityFixture::create("projection-wakeup").await?;
    let result = async {
        let pool = fixture.pool();
        let class = MaintenanceClass::GraphProjection;
        let scope = Scope::Library(fixture.library_id);
        lease::ensure_row(
            pool,
            class,
            scope,
            Some(ironrag_contracts::Timestamp::now() + time::SignedDuration::days(1)),
        )
        .await?;
        sqlx::query(
            "update maintenance_job_run
             set last_started_at = now() - interval '10 minutes',
                 last_completed_at = now() - interval '9 minutes',
                 last_success_at = now() - interval '9 minutes'
             where class = $1 and scope_id = $2",
        )
        .bind(class.as_str())
        .bind(fixture.library_id)
        .execute(pool)
        .await?;
        sqlx::query(
            "insert into runtime_graph_snapshot (library_id, graph_status, projection_version)
             values ($1, 'stale', 1)
             on conflict (library_id) do update set graph_status = 'stale'",
        )
        .bind(fixture.library_id)
        .execute(pool)
        .await?;

        let acquire = || {
            lease::acquire_next_due(
                pool,
                class,
                "projection-wakeup",
                AcquirePreference::Fresh,
                StdDuration::from_secs(3600),
            )
        };
        assert!(acquire().await?.is_none(), "fresh publications must defer a rebuild");
        let age_source = |seconds: f64| {
            sqlx::query(
                "update catalog_library
                 set source_truth_version = (extract(epoch from now() -
                     make_interval(secs => $2)) * 1000000)::bigint
                 where id = $1",
            )
            .bind(fixture.library_id)
            .bind(seconds)
            .execute(pool)
        };
        age_source(660.0).await?;
        assert!(acquire().await?.is_none(), "a source unchanged since the last run must not wake");
        age_source(180.0).await?;
        sqlx::query(
            "update maintenance_job_run
             set attempts = 1, last_completed_at = now() - interval '11 minutes'
             where class = $1 and scope_id = $2",
        )
        .bind(class.as_str())
        .bind(fixture.library_id)
        .execute(pool)
        .await?;
        assert!(acquire().await?.is_none(), "a failed rebuild keeps its retry deadline");
        sqlx::query(
            "update maintenance_job_run
             set attempts = 0,
                 last_completed_at = now() - interval '9 minutes',
                 last_success_at = now() - interval '11 minutes'
             where class = $1 and scope_id = $2",
        )
        .bind(class.as_str())
        .bind(fixture.library_id)
        .execute(pool)
        .await?;
        assert!(acquire().await?.is_none(), "a deferred rebuild keeps its retry deadline");
        sqlx::query(
            "update maintenance_job_run
             set attempts = 0,
                 last_completed_at = now() - interval '9 minutes',
                 last_success_at = now() - interval '9 minutes'
             where class = $1 and scope_id = $2",
        )
        .bind(class.as_str())
        .bind(fixture.library_id)
        .execute(pool)
        .await?;
        let leased = acquire().await?.context("quiet stale projection must not wait for GC")?;
        assert_eq!(leased.scope(), scope);
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[cfg(feature = "test-support")]
#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn gc_after_visibility_denial_invalidates_topology_and_preserves_extraction() -> Result<()> {
    let fixture = GraphAtomicityFixture::create("gc-denied-source").await?;
    let result = async {
        let attempt = fixture
            .create_graph_attempt(
                fixture.revision_id,
                fixture.chunk_id,
                "gc-published",
                &["GC Source Entity", "GC Second Entity"],
            )
            .await?;
        assert!(fixture.reconcile_and_publish(&attempt).await? > 0);
        let before = fixture.snapshot().await?;
        assert!(before.node_count > 0);
        let history = fixture.extraction_history_digest(fixture.document_id).await?;
        let mut worker = fixture.state.clone();
        worker.persistence.postgres = PgPoolOptions::new()
            .max_connections(1)
            .connect(&fixture.database.database_url)
            .await?;
        let healthy = ironrag_backend::services::maintenance::gc::run_runtime_graph_scheduler_batch_with_budget_for_test(
            &worker, fixture.library_id, None, 4,
        ).await?;
        assert_eq!(healthy.physical_rows_removed, 0);
        assert_eq!(fixture.snapshot().await?.projection_identity(), before.projection_identity());

        fixture.deny_source(fixture.document_id, fixture.revision_id).await?;
        let job_id: Uuid = sqlx::query_scalar(
            "insert into ingest_job (workspace_id, library_id, knowledge_document_id, job_kind, queue_state, priority)
             values ($1, $2, $3, 'graph_refresh', 'queued', 100) returning id",
        )
        .bind(fixture.workspace_id)
        .bind(fixture.library_id)
        .bind(fixture.document_id)
        .fetch_one(fixture.pool())
        .await?;
        let first_phase = || ironrag_backend::services::maintenance::gc::run_runtime_graph_scheduler_batch_with_budget_for_test(
            &worker, fixture.library_id, None, 4,
        );
        assert_eq!(first_phase().await.expect_err("queued import must block deletion").code(), "active_ingest");
        let mut barrier = fixture.pool().begin().await?;
        sqlx::query("lock table runtime_graph_evidence in access exclusive mode")
            .execute(&mut *barrier).await?;
        let pid: i32 = sqlx::query_scalar("select pg_backend_pid()").fetch_one(&mut *barrier).await?;
        let pool = fixture.pool();
        let cancel = async move {
            crate::postgres_activity::wait_for_blocked_query(pool, pid, "runtime_graph_evidence").await?;
            sqlx::query("select id from catalog_library where id = (select library_id from ingest_job where id = $1) for no key update nowait")
                .bind(job_id).fetch_one(&mut *barrier).await?;
            let canceled = sqlx::query(
                "update ingest_job set queue_state = 'canceled', completed_at = now()
                 where id = $1 and queue_state = 'queued'",
            ).bind(job_id).execute(&mut *barrier).await?;
            assert_eq!(canceled.rows_affected(), 1);
            barrier.commit().await?;
            Ok::<_, anyhow::Error>(())
        };
        let (first, canceled) = tokio::join!(first_phase(), cancel);
        canceled?;
        let first = first?;
        assert!(first.evidence_removed > 0 && first.physical_rows_removed <= 4);
        let mut cursor = first.next_cursor_for_test().cloned();
        let mut completed = false;
        let mut removed = first.physical_rows_removed;
        for _ in 1..32 {
            let batch = ironrag_backend::services::maintenance::gc::run_runtime_graph_scheduler_batch_with_budget_for_test(
                &worker, fixture.library_id, cursor.as_ref(), 4,
            ).await?;
            assert!(batch.physical_rows_removed <= 4, "GC must retain its physical-delete budget");
            removed += batch.physical_rows_removed;
            cursor = batch.next_cursor_for_test().cloned();
            if !batch.work_remaining {
                completed = true;
                break;
            }
        }
        worker.persistence.postgres.close().await;
        assert!(completed && removed > 0, "the finite denied-source GC sequence must complete");
        let stored: (i64, i64) = sqlx::query_as(
            "select (select count(*) from runtime_graph_node where library_id=$1 and projection_version=$2),
                    (select count(*) from runtime_graph_edge where library_id=$1 and projection_version=$2)",
        )
        .bind(fixture.library_id)
        .bind(before.projection_version)
        .fetch_one(fixture.pool())
        .await?;
        assert_eq!(stored, (0, 0), "all targets owned only by the denied source must be removed");
        assert_eq!(fixture.extraction_history_digest(fixture.document_id).await?, history);
        let after = fixture.snapshot().await?;
        assert!(after.topology_generation > before.topology_generation, "GC must retire cached bytes for deleted topology");
        assert!(
            !matches!(after.graph_status.as_str(), "ready" | "empty"),
            "deletion-only GC cannot publish a replacement graph or leave the previous ready snapshot"
        );
        fixture.reconcile_projection_through_scheduler().await?;
        let repaired = fixture.snapshot().await?;
        assert_eq!(repaired.graph_status, "empty");
        fixture.assert_summary_status(ironrag_contracts::graph::GraphStatus::Empty).await?;
        assert_eq!((repaired.node_count, repaired.edge_count), (0, 0));
        assert!(content_fingerprint_repository::graph_projection_is_current(
            fixture.pool(), repaired.projection_identity(),
        ).await?);
        assert_eq!(fixture.extraction_history_digest(fixture.document_id).await?, history);
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[cfg(feature = "test-support")]
async fn seed_candidate_embedding(
    fixture: &GraphAtomicityFixture,
    candidate: &crate::ingest_publication::PublicationContentIds,
) -> Result<String> {
    use ironrag_backend::infra::{
        knowledge_plane::SearchStore,
        knowledge_rows::{KNOWLEDGE_CHUNK_VECTOR_KIND, KnowledgeChunkVectorRow},
        postgres::pg_search_store::PgSearchStore,
        repositories::ai_repository,
    };
    ironrag_backend::app::seed_clean_v1_ai_catalog(fixture.pool()).await?;
    let provider = ai_repository::list_provider_catalog(fixture.pool())
        .await?
        .into_iter()
        .find(|row| row.provider_kind == "openai")
        .context("seeded provider")?;
    let model = ai_repository::list_model_catalog(fixture.pool(), Some(provider.id))
        .await?
        .into_iter()
        .find(|row| row.allowed_binding_purposes.iter().any(|purpose| purpose == "embed_chunk"))
        .context("seeded embedding model")?;
    // Resolve a real local binding with a disposable credential, without any
    // provider request. Guarded publication validates its exact profile.
    let account_id = Uuid::now_v7();
    let credential = fixture.state.credential_cipher.encrypt(
        ironrag_backend::shared::secret_encryption::SecretPurpose::AiAccountApiKey,
        account_id,
        &Uuid::now_v7().to_string(),
    )?;
    let account = ai_repository::create_account(
        fixture.pool(),
        ai_repository::NewAiAccount {
            account_id,
            scope_kind: "workspace",
            workspace_id: Some(fixture.workspace_id),
            library_id: None,
            provider_catalog_id: provider.id,
            label: "offline graph profile",
            base_url: None,
            created_by_principal_id: None,
        },
        Some(&credential),
    )
    .await?;
    ai_repository::create_binding(
        fixture.pool(),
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
            extra_parameters_json: json!({"dimensions": 3}),
            binding_state: "active",
            updated_by_principal_id: None,
        },
    )
    .await?;
    let binding = fixture
        .state
        .application_services
        .ai_catalog
        .resolve_active_runtime_binding(
            &fixture.state,
            fixture.library_id,
            ironrag_backend::domains::ai::AiBindingPurpose::EmbedChunk,
        )
        .await?
        .context("offline embedding profile")?;
    let profile = binding.embedding_execution_profile_key();
    PgSearchStore { pool: fixture.pool().clone() }
        .upsert_chunk_vector(&KnowledgeChunkVectorRow {
            vector_id: Uuid::now_v7(),
            workspace_id: fixture.workspace_id,
            library_id: fixture.library_id,
            chunk_id: candidate.chunk_id,
            revision_id: candidate.revision_id,
            embedding_model_key: profile.clone(),
            vector_kind: KNOWLEDGE_CHUNK_VECTOR_KIND.to_owned(),
            dimensions: 3,
            vector: vec![0.1, 0.2, 0.3],
            freshness_generation: i64::from(candidate.revision_number),
            created_at: ironrag_contracts::Timestamp::now(),
            occurred_at: None,
            occurred_until: None,
        })
        .await?;
    Ok(profile)
}

#[cfg(feature = "test-support")]
#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn ineligible_content_completion_retains_results_without_publishing_graph() -> Result<()> {
    for (denied, new_entity_count) in [(true, 1), (true, 501), (false, 1)] {
        Box::pin(assert_content_completion_summary_boundary(denied, new_entity_count)).await?;
    }
    Ok(())
}

#[cfg(feature = "test-support")]
async fn canonical_summary_seal(fixture: &GraphAtomicityFixture) -> Result<(i64, String)> {
    sqlx::query_as(
        "select count(*)::bigint,
                md5(coalesce(jsonb_agg(jsonb_build_array(summary.xmin::text, to_jsonb(summary)) order by summary.id)::text, '[]'))
         from runtime_graph_canonical_summary summary where library_id=$1",
    ).bind(fixture.library_id).fetch_one(fixture.pool()).await.map_err(Into::into)
}

#[cfg(feature = "test-support")]
async fn assert_content_completion_summary_boundary(
    denied: bool,
    new_entity_count: usize,
) -> Result<()> {
    let fixture = GraphAtomicityFixture::create("healthy-published").await?;
    let result = async {
        let healthy = fixture.create_graph_attempt(fixture.revision_id, fixture.chunk_id,
            "healthy-published", &["Healthy Entity"]).await?;
        fixture.reconcile_and_publish(&healthy).await?;
        let source_version: i64 = sqlx::query_scalar("select source_truth_version from catalog_library where id=$1")
            .bind(fixture.library_id).fetch_one(fixture.pool()).await?;
        GraphService::new().apply_published_summary_refresh(
            &fixture.state, fixture.library_id, source_version,
            &ironrag_backend::services::graph::PendingGraphSummaryRefresh::broad(),
        ).await?;
        let summaries_before = canonical_summary_seal(&fixture).await?;
        assert!(summaries_before.0 > 0, "published summaries must exist before the withheld candidate");
        let candidate = crate::ingest_publication::seed_publication_content(
            fixture.pool(), fixture.workspace_id, fixture.library_id, "text_readable", false,
            "unpublished-candidate",
        ).await?;
        // A later revision may already have prepared facts when this worker
        // completes, regardless of whether its own publication is visible.
        let later = create_prepared_revision(
            fixture.pool(), fixture.workspace_id, fixture.library_id,
            candidate.document_id, "later-prepared",
        ).await?;
        let now = ironrag_contracts::Timestamp::now();
        let fact = ironrag_backend::infra::knowledge_rows::KnowledgeTechnicalFactRow {
            fact_id: Uuid::now_v7(),
            workspace_id: fixture.workspace_id,
            library_id: fixture.library_id,
            document_id: candidate.document_id,
            revision_id: later.revision_id,
            fact_kind: "identifier".to_owned(),
            normalized_value_text: "later".to_owned(),
            normalized_value_exact: "later".to_owned(),
            normalized_value_json: json!({"value": "later"}),
            display_value: "later".to_owned(),
            qualifiers_json: json!([]),
            support_block_ids: vec![],
            support_chunk_ids: vec![later.chunk_id],
            confidence: Some(1.0),
            extraction_kind: "deterministic".to_owned(),
            conflict_group_id: None,
            created_at: now,
            updated_at: now,
        };
        fixture.state.document_store.replace_technical_facts(later.revision_id, &[fact]).await?;
        sqlx::query("update knowledge_structured_revision set typed_fact_count = 1 where revision_id = $1")
            .bind(later.revision_id).execute(fixture.pool()).await?;
        let profile = seed_candidate_embedding(&fixture, &candidate).await?;
        let entities = std::iter::once("Healthy Entity".to_owned())
            .chain((0..new_entity_count).map(|index| format!("Withheld Entity {index}"))).collect::<Vec<_>>();
        let entity_refs = entities.iter().map(String::as_str).collect::<Vec<_>>();
        let attempt = create_graph_attempt(GraphAttemptFixture {
            pool: fixture.pool(), workspace_id: fixture.workspace_id, library_id: fixture.library_id,
            document_id: candidate.document_id, revision_id: candidate.revision_id,
            chunk_id: candidate.chunk_id, label: "unpublished-candidate", entities: &entity_refs,
        }).await?;
        sqlx::query("update ingest_job set job_kind='content_mutation', mutation_id=$2, mutation_item_id=$3 where id=$1")
            .bind(attempt.job_id).bind(candidate.mutation_id).bind(candidate.mutation_item_id)
            .execute(fixture.pool()).await?;
        if denied {
            fixture.deny_source(candidate.document_id, candidate.revision_id).await?;
        }
        let history = fixture.extraction_history_digest(candidate.document_id).await?;
        let before = graph_digest(&fixture, attempt.job_id, attempt.attempt_id, candidate.revision_id).await?;
        assert!(content_fingerprint_repository::graph_projection_is_current(fixture.pool(), fixture.snapshot().await?.projection_identity()).await?);
        let denied_head: Value = sqlx::query_scalar("select to_jsonb(head) from content_document_head head where document_id=$1")
            .bind(candidate.document_id).fetch_one(fixture.pool()).await?;
        let job = ingest_repository::get_ingest_job_by_id(fixture.pool(), attempt.job_id).await?.context("candidate job")?;
        let healthy_node: Uuid = sqlx::query_scalar("select id from runtime_graph_node where library_id=$1 and label='Healthy Entity'")
            .bind(fixture.library_id).fetch_one(fixture.pool()).await?;
        let authorized = match GraphService::new().reconcile_revision_graph(
            &fixture.state, attempt.authority, candidate.document_id, &CancellationToken::new(),
        ).await? {
            IngestAttemptMutationOutcome::Applied(authorized) => authorized,
            _ => bail!("candidate lost authority"),
        };
        let outcome = authorized.outcome.as_ref().map_err(|error| anyhow::anyhow!("{error}"))?;
        assert!(outcome.graph_contribution_count > 0, "the retained result must produce staged topology");
        let pending = outcome.pending_summary_refresh.as_ref().context("staged candidate summary refresh")?;
        assert!(pending.node_ids.contains(&healthy_node), "candidate must target a shared published summary");
        if new_entity_count > 500 {
            assert!(pending.node_ids.len() + pending.edge_ids.len() > 500, "exercise deletion without inline regeneration");
        }
        let now = ironrag_contracts::Timestamp::now();
        ironrag_backend::services::ingest::worker::finalize_content_readiness_for_test(
            &fixture.state,
            &job,
            &ingest_repository::PublishContentIngestSuccess {
                workspace_id: fixture.workspace_id, library_id: fixture.library_id,
                document_id: candidate.document_id, revision_id: candidate.revision_id,
                mutation_id: candidate.mutation_id, mutation_item_id: candidate.mutation_item_id,
                attempt_id: attempt.attempt_id, expected_source_truth_version: before.source_truth_version,
                embedding_profile_key: Some(profile), text_state: "text_readable".to_owned(),
                graph_state: "ready".to_owned(), text_readable_at: Some(now), graph_ready_at: Some(now), completed_at: now,
            },
            ingest_repository::ContentIngestPublicationEffects {
                document_summary: Some("Retained candidate summary".to_owned()),
                terminal_stage_events: vec![terminal_graph_event(attempt.attempt_id, outcome.graph_contribution_count, now)],
            },
            authorized,
        ).await?;
        assert_eq!(
            fixture.state.document_store.list_technical_facts_by_revision(later.revision_id).await?.len(),
            1,
            "completion must not delete another revision's prepared facts"
        );
        let summaries_after = canonical_summary_seal(&fixture).await?;
        let after = graph_digest(&fixture, attempt.job_id, attempt.attempt_id, candidate.revision_id).await?;
        if denied {
            assert_eq!(summaries_after, summaries_before, "worker deferred summaries must preserve rows and xmin after denied completion");
            assert_eq!(after.nodes, before.nodes);
            assert_eq!(after.edges, before.edges);
            assert_eq!(after.evidence, before.evidence);
            assert_eq!(after.snapshot, before.snapshot);
        } else {
            assert!(summaries_after.0 > summaries_before.0, "eligible worker completion must still generate summaries for its published targets");
            assert!(after.nodes.len() > before.nodes.len());
        }
        assert_eq!(after.graph_state, "ready");
        assert_eq!(after.attempt_state, "succeeded");
        assert_eq!(after.job_state, "completed");
        assert_eq!(fixture.extraction_history_digest(candidate.document_id).await?, history);
        let current_head: Value = sqlx::query_scalar("select to_jsonb(head) from content_document_head head where document_id=$1")
            .bind(candidate.document_id).fetch_one(fixture.pool()).await?;
        if denied {
            assert_eq!(current_head, denied_head);
        }
        assert_eq!(content_fingerprint_repository::get_current_revision_id(fixture.pool(), candidate.document_id).await?, (!denied).then_some(candidate.revision_id));
        assert!(content_fingerprint_repository::graph_projection_is_current(fixture.pool(), fixture.snapshot().await?.projection_identity()).await?);
        Ok(())
    }.await;
    fixture.cleanup().await?;
    result
}

#[cfg(feature = "test-support")]
#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn scheduled_rebuild_yields_to_visibility_changes_before_publication() -> Result<()> {
    use ironrag_backend::services::maintenance::{graph_projection, lease, scheduler};

    let fixture = GraphAtomicityFixture::create("projection-writer").await?;
    let result = async {
        let pool = fixture.pool();
        let library = fixture.library_id;
        let (document, revision) =
            fixture.publish_sibling_graph("withdrawn", &["Withdrawn Entity"]).await?;
        let attempt = fixture
            .create_graph_attempt(
                fixture.revision_id,
                fixture.chunk_id,
                "retained",
                &["Retained Entity", "Shared Entity"],
            )
            .await?;
        assert!(fixture.reconcile_and_publish(&attempt).await? > 0);
        let class = lease::MaintenanceClass::GraphProjection;
        let scope = lease::Scope::Library(library);
        lease::ensure_row(pool, class, scope, None).await?;
        let ((), committed) = fixture
            .race_scheduled_rebuild(
                &attempt,
                async |worker| {
                    scheduler::process_graph_projection_class_once_for_test(
                        worker,
                        "projection-writer",
                    )
                    .await;
                },
                fixture.deny_source(document, revision),
            )
            .await?;
        let run = lease::load(pool, class, scope).await?.context("missing projection lease")?;
        assert_eq!(run.attempts, 0, "write contention must not exhaust retries");
        assert!(run.last_completed_at.is_some() && run.error_code.is_none());

        // A writer still holding the row must not wait behind the staged snapshot.
        let mut writer = pool.begin().await?;
        sqlx::query("select id from catalog_library where id = $1 for no key update")
            .bind(library)
            .execute(&mut *writer)
            .await?;
        let busy = tokio::time::timeout(
            StdDuration::from_secs(5),
            graph_projection::reconcile(&fixture.state, library),
        )
        .await
        .context("publication waited for a concurrent writer")?;
        writer.rollback().await?;
        assert!(
            matches!(
                busy,
                Err(GraphServiceError::Repository(sqlx::Error::Database(ref error)))
                    if error.code().as_deref() == Some("55P03")
            ),
            "expected a nonblocking publication conflict, got {busy:?}"
        );
        let after =
            graph_digest(&fixture, attempt.job_id, attempt.attempt_id, fixture.revision_id).await?;
        assert_graph_projection_unchanged(&committed, &after);

        graph_projection::reconcile(&fixture.state, library).await?;
        let repaired = fixture.snapshot().await?;
        assert_eq!(repaired.graph_status, "ready");
        assert!(
            content_fingerprint_repository::graph_projection_is_current(
                pool,
                repaired.projection_identity(),
            )
            .await?
        );
        assert_eq!(
            content_fingerprint_repository::get_current_revision_id(pool, document).await?,
            None
        );
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[cfg(feature = "test-support")]
#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn scheduled_rebuild_rejects_retired_extractions_of_the_same_revision() -> Result<()> {
    use ironrag_backend::services::maintenance::graph_projection;

    let fixture = GraphAtomicityFixture::create("projection-retired").await?;
    let result = async {
        let revision = fixture.revision_id;
        let published = fixture
            .create_graph_attempt(
                revision,
                fixture.chunk_id,
                "published",
                &["Published Entity", "Shared Entity"],
            )
            .await?;
        assert!(fixture.reconcile_and_publish(&published).await? > 0);
        let refresh = fixture
            .create_graph_attempt(
                revision,
                fixture.chunk_id,
                "refresh",
                &["Replacement Entity", "Shared Entity"],
            )
            .await?;
        let (outcome, _) = fixture
            .race_scheduled_rebuild(
                &published,
                async |worker| graph_projection::reconcile(worker, fixture.library_id).await,
                async {
                    let retired = runtime_graph_repository::retire_superseded_revision_graph_extractions_fenced(
                        fixture.pool(),
                        refresh.authority,
                        fixture.document_id,
                    )
                    .await?;
                    assert!(matches!(retired, IngestAttemptMutationOutcome::Applied(1)));
                    Ok(())
                },
            )
            .await?;
        assert!(
            matches!(
                outcome,
                Err(GraphServiceError::Repository(sqlx::Error::Database(ref error)))
                    if error.code().as_deref() == Some("40001")
            ),
            "expected serialization failure after extraction retirement, got {outcome:?}"
        );
        assert!(fixture.reconcile_and_publish(&refresh).await? > 0);
        assert_eq!(fixture.snapshot().await?.graph_status, "stale");
        graph_projection::reconcile(&fixture.state, fixture.library_id).await?;
        assert_eq!(fixture.snapshot().await?.graph_status, "ready");
        let current = semantic_graph_projection(fixture.pool(), fixture.library_id).await?;
        assert_attempt_entities(&current, "Published Entity", "Shared Entity", "Replacement Entity");
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[cfg(feature = "test-support")]
#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn projection_scheduler_coverage_failure_rolls_back_without_model_work() -> Result<()> {
    use ironrag_backend::services::maintenance::{lease, scheduler};
    let fixture = GraphAtomicityFixture::create("unknown-completion").await?;
    let result = async {
        // The primary revision is readable but has no certified extraction
        // completion. A stale sibling triggers reconstruction of the library.
        let (denied_document, denied_revision) =
            fixture.publish_sibling_graph("denied-coverage-source", &["Denied Entity"]).await?;
        fixture.deny_source(denied_document, denied_revision).await?;
        let history = fixture.extraction_history_digest(denied_document).await?;
        let before = fixture.snapshot().await?;
        let topology = semantic_graph_projection(fixture.pool(), fixture.library_id).await?;
        let jobs: i64 = sqlx::query_scalar("select count(*) from ingest_job where library_id=$1")
            .bind(fixture.library_id)
            .fetch_one(fixture.pool())
            .await?;
        lease::ensure_row(
            fixture.pool(),
            lease::MaintenanceClass::GraphProjection,
            lease::Scope::Library(fixture.library_id),
            None,
        )
        .await?;
        scheduler::process_graph_projection_class_once_for_test(&fixture.state, "coverage-failure")
            .await;
        let run = lease::load(
            fixture.pool(),
            lease::MaintenanceClass::GraphProjection,
            lease::Scope::Library(fixture.library_id),
        )
        .await?
        .context("failed projection lease")?;
        assert_eq!(run.attempts, 1);
        assert!(run.error_code.is_some());
        assert!(run.last_completed_at.is_none());
        assert_eq!(fixture.snapshot().await?.projection_identity(), before.projection_identity());
        assert_eq!(semantic_graph_projection(fixture.pool(), fixture.library_id).await?, topology);
        assert_eq!(fixture.extraction_history_digest(denied_document).await?, history);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("select count(*) from ingest_job where library_id=$1")
                .bind(fixture.library_id)
                .fetch_one(fixture.pool())
                .await?,
            jobs
        );
        assert!(
            !content_fingerprint_repository::graph_projection_is_current(
                fixture.pool(),
                before.projection_identity()
            )
            .await?
        );
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn same_revision_retry_replaces_evidence_prunes_orphans_and_is_idempotent() -> Result<()> {
    let fixture = GraphAtomicityFixture::create("same-revision").await?;
    let result = async {
        let _execution_id = fixture.append_query_reference(fixture.chunk_id).await?;
        let attempt_a = fixture
            .create_graph_attempt(
                fixture.revision_id,
                fixture.chunk_id,
                "attempt-a",
                &["Attempt Alpha Unique", "Shared Entity"],
            )
            .await?;
        assert!(fixture.reconcile_and_publish(&attempt_a).await? > 0);
        assert_eq!(fixture.query_reference_count().await?, 1);

        let attempt_b = fixture
            .create_graph_attempt(
                fixture.revision_id,
                fixture.chunk_id,
                "attempt-b",
                &["Attempt Beta Unique", "Shared Entity"],
            )
            .await?;
        assert!(fixture.reconcile_and_publish(&attempt_b).await? > 0);
        let after_b = semantic_graph_projection(fixture.pool(), fixture.library_id).await?;
        assert_attempt_entities(
            &after_b,
            "Attempt Alpha Unique",
            "Shared Entity",
            "Attempt Beta Unique",
        );
        assert_eq!(
            fixture.query_reference_count().await?,
            1,
            "same-revision retry must preserve pre-existing query chunk references"
        );

        let retry_b = fixture
            .create_graph_attempt(
                fixture.revision_id,
                fixture.chunk_id,
                "attempt-b-retry",
                &["Attempt Beta Unique", "Shared Entity"],
            )
            .await?;
        assert!(fixture.reconcile_and_publish(&retry_b).await? > 0);
        let after_retry_b = semantic_graph_projection(fixture.pool(), fixture.library_id).await?;
        assert_eq!(
            after_retry_b, after_b,
            "semantic B retry must be idempotent across nodes, edges, evidence, and support"
        );
        assert_eq!(fixture.query_reference_count().await?, 1);
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn publication_error_after_terminal_snapshot_rolls_back_graph_and_lifecycle() -> Result<()> {
    let fixture = GraphAtomicityFixture::create("publication-rollback").await?;
    let result = async {
        let attempt = fixture
            .create_graph_attempt(
                fixture.revision_id,
                fixture.chunk_id,
                "publication-rollback",
                &["Rollback Entity"],
            )
            .await?;
        let before = graph_digest(
            &fixture,
            attempt.job_id,
            attempt.attempt_id,
            fixture.revision_id,
        )
        .await?;
        let authorized = fixture.reconcile(&attempt, &CancellationToken::new()).await?;
        let reconcile = authorized.outcome?;
        assert!(
            reconcile.projection.has_materialized_graph(),
            "the test must reach a terminal ready snapshot write before injecting failure"
        );
        let mut publication_guard = authorized.publication_guard;
        let staged_snapshot = runtime_graph_repository::get_runtime_graph_snapshot_with_executor(
            publication_guard.connection(),
            fixture.library_id,
        )
        .await?
        .context("terminal graph snapshot must exist inside the guarded transaction")?;
        assert_eq!(staged_snapshot.graph_status, "ready");
        assert!(staged_snapshot.node_count > 0);

        let completed_at = ironrag_contracts::Timestamp::now();
        let publication = ingest_repository::publish_graph_refresh_success_with_graph_guard(
            publication_guard,
            &graph_publication_command(&fixture, &attempt, completed_at),
            &ingest_repository::GraphRefreshPublicationEffects {
                terminal_stage_events: vec![terminal_graph_event(
                    Uuid::now_v7(),
                    reconcile.graph_contribution_count,
                    completed_at,
                )],
            },
        )
        .await;
        let error = match publication {
            Err(error) => error,
            Ok(_) => bail!("mismatched terminal event must abort guarded publication"),
        };
        assert!(error.to_string().contains("attempt mismatch"));

        let after = graph_digest(
            &fixture,
            attempt.job_id,
            attempt.attempt_id,
            fixture.revision_id,
        )
        .await?;
        assert_eq!(
            after, before,
            "nodes, edges, evidence, snapshot, source generation, lifecycle, and event must roll back together"
        );
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn cancellation_after_reconcile_explicitly_rolls_back_before_worker_exit() -> Result<()> {
    let fixture = GraphAtomicityFixture::create("cancellation-rollback").await?;
    let result = async {
        let attempt = fixture
            .create_graph_attempt(
                fixture.revision_id,
                fixture.chunk_id,
                "cancellation-rollback",
                &["Cancellation Entity"],
            )
            .await?;
        let before =
            graph_digest(&fixture, attempt.job_id, attempt.attempt_id, fixture.revision_id).await?;
        let cancellation_token = CancellationToken::new();
        let authorized = fixture.reconcile(&attempt, &cancellation_token).await?;
        let reconcile = authorized.outcome?;
        assert!(reconcile.projection.has_materialized_graph());
        let mut publication_guard = authorized.publication_guard;
        let staged_snapshot = runtime_graph_repository::get_runtime_graph_snapshot_with_executor(
            publication_guard.connection(),
            fixture.library_id,
        )
        .await?
        .context("cancellation fixture must stage a terminal graph snapshot")?;
        assert_eq!(staged_snapshot.graph_status, "ready");

        cancellation_token.cancel();
        assert!(cancellation_token.is_cancelled(), "post-reconcile cancellation did not land");
        publication_guard
            .rollback()
            .await
            .context("explicitly roll back canceled graph publication guard")?;

        let after =
            graph_digest(&fixture, attempt.job_id, attempt.attempt_id, fixture.revision_id).await?;
        assert_eq!(after, before, "cancellation must be durable before the worker returns");
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn database_cancel_beats_guarded_graph_publication_and_rolls_back_graph() -> Result<()> {
    let fixture = GraphAtomicityFixture::create("database-cancel").await?;
    let result = assert_database_transition_beats_guarded_publication(
        &fixture,
        "database-cancel",
        "Canceled Entity",
        ConcurrentJobTransition::Cancel,
    )
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn database_pause_beats_guarded_graph_publication_and_rolls_back_graph() -> Result<()> {
    let fixture = GraphAtomicityFixture::create("database-pause").await?;
    let result = assert_database_transition_beats_guarded_publication(
        &fixture,
        "database-pause",
        "Paused Entity",
        ConcurrentJobTransition::Pause,
    )
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn stale_graph_refresh_cannot_touch_current_readable_revision_projection() -> Result<()> {
    let fixture = GraphAtomicityFixture::create("stale-a").await?;
    let result = async {
        let stale_revision_id = fixture.revision_id;
        let stale_chunk_id = fixture.chunk_id;
        let current = fixture.create_replacement_revision("current-b").await?;
        let current_attempt = fixture
            .create_graph_attempt(
                current.revision_id,
                current.chunk_id,
                "current-b",
                &["Current Readable Entity"],
            )
            .await?;
        assert!(fixture.reconcile_and_publish(&current_attempt).await? > 0);
        let _execution_id = fixture.append_query_reference(current.chunk_id).await?;

        let stale_attempt = fixture
            .create_graph_attempt(
                stale_revision_id,
                stale_chunk_id,
                "stale-a",
                &["Stale Revision Entity"],
            )
            .await?;
        let before = graph_digest(
            &fixture,
            stale_attempt.job_id,
            stale_attempt.attempt_id,
            current.revision_id,
        )
        .await?;
        let outcome = GraphService::new()
            .reconcile_revision_graph(
                &fixture.state,
                stale_attempt.authority,
                fixture.document_id,
                &CancellationToken::new(),
            )
            .await;
        let error = match outcome {
            Err(error) => error,
            Ok(_) => bail!("stale graph refresh must be rejected before graph mutation"),
        };
        assert!(matches!(
            error,
            GraphServiceError::RevisionSuperseded { revision_id }
                if revision_id == stale_revision_id
        ));
        let after = graph_digest(
            &fixture,
            stale_attempt.job_id,
            stale_attempt.attempt_id,
            current.revision_id,
        )
        .await?;
        assert_eq!(
            after, before,
            "stale A must not alter B head, graph, evidence, query references, snapshot, source, or lifecycle"
        );
        assert!(after.nodes.iter().any(|(_, label, _, _, _)| label == "Current Readable Entity"));
        assert!(after.nodes.iter().all(|(_, label, _, _, _)| label != "Stale Revision Entity"));
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

async fn acquire_graph_guard(
    pool: &PgPool,
    attempt: &GraphAttempt,
    document_id: Uuid,
) -> Result<runtime_graph_repository::IngestRevisionGraphPublicationGuard> {
    match runtime_graph_repository::acquire_ingest_revision_graph_reconcile_guard(
        pool,
        attempt.authority,
        document_id,
    )
    .await?
    {
        runtime_graph_repository::IngestRevisionGraphGuardAcquireOutcome::Acquired(guard) => {
            Ok(guard)
        }
        runtime_graph_repository::IngestRevisionGraphGuardAcquireOutcome::AuthorityLost => {
            bail!("graph guard unexpectedly lost authority")
        }
        runtime_graph_repository::IngestRevisionGraphGuardAcquireOutcome::Superseded => {
            bail!("graph guard unexpectedly saw a superseded revision")
        }
        runtime_graph_repository::IngestRevisionGraphGuardAcquireOutcome::Busy => {
            bail!("graph guard unexpectedly encountered contention")
        }
    }
}

async fn backend_pid(connection: &mut PgConnection) -> Result<i32> {
    sqlx::query_scalar::<_, i32>("select pg_backend_pid()")
        .fetch_one(connection)
        .await
        .map_err(Into::into)
}

#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn graph_savepoint_native_deadline_rolls_back_probe_and_preserves_outer_authority()
-> Result<()> {
    let fixture = GraphAtomicityFixture::create("savepoint-native-deadline").await?;
    let result = async {
        let attempt = fixture
            .create_graph_attempt(
                fixture.revision_id,
                fixture.chunk_id,
                "savepoint-native-deadline",
                &[],
            )
            .await?;
        let before =
            graph_digest(&fixture, attempt.job_id, attempt.attempt_id, fixture.revision_id).await?;
        let mut guard = acquire_graph_guard(fixture.pool(), &attempt, fixture.document_id).await?;
        sqlx::query("create temporary table graph_deadline_probe (value integer) on commit drop")
            .execute(guard.connection())
            .await?;
        sqlx::query("set local statement_timeout = '2s'").execute(guard.connection()).await?;
        let started = tokio::time::Instant::now();
        let result = guard
            .run_graph_savepoint(started + StdDuration::from_millis(250), |connection| {
                Box::pin(async move {
                    sqlx::query("insert into graph_deadline_probe values (1)")
                        .execute(&mut *connection)
                        .await?;
                    sqlx::query("select pg_sleep(10)").execute(&mut *connection).await?;
                    Ok::<_, sqlx::Error>(())
                })
            })
            .await;
        let error = match result {
            Err(runtime_graph_repository::GraphSavepointError::Operation(error)) => error,
            Err(runtime_graph_repository::GraphSavepointError::Sqlx(error)) => {
                bail!(
                    "savepoint control failed instead of rolling back the callback timeout: {error}"
                );
            }
            Ok(()) => bail!("native statement timeout did not interrupt the callback"),
        };
        let database_error =
            error.as_database_error().context("deadline must fail natively in PostgreSQL")?;
        assert_eq!(database_error.code().as_deref(), Some("57014"));
        assert!(database_error.message().contains("statement timeout"));
        assert!(
            started.elapsed() < StdDuration::from_millis(1500),
            "the callback must use its deadline, not the previous two-second cap"
        );
        let staged: i64 = sqlx::query_scalar("select count(*) from graph_deadline_probe")
            .fetch_one(guard.connection())
            .await?;
        assert_eq!(staged, 0, "callback mutations must be explicitly rolled back");
        let restored: String =
            sqlx::query_scalar("select setting from pg_settings where name = 'statement_timeout'")
                .fetch_one(guard.connection())
                .await?;
        assert_eq!(restored, "2000", "rollback must restore the outer cap");
        let continued = guard
            .run_graph_savepoint(
                tokio::time::Instant::now() + StdDuration::from_secs(1),
                |connection| {
                    Box::pin(async move {
                        sqlx::query("insert into graph_deadline_probe values (2)")
                            .execute(connection)
                            .await?;
                        Ok::<_, sqlx::Error>(())
                    })
                },
            )
            .await;
        assert!(continued.is_ok(), "outer authority guard must remain usable after rollback");
        guard.rollback().await?;
        let after =
            graph_digest(&fixture, attempt.job_id, attempt.attempt_id, fixture.revision_id).await?;
        assert_eq!(
            after, before,
            "deadline failure must not alter accepted lifecycle or graph state"
        );
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn graph_savepoint_success_restores_shorter_cap_before_lifecycle_publication() -> Result<()> {
    let fixture = GraphAtomicityFixture::create("savepoint-cap-restore").await?;
    let result = async {
        let attempt = fixture.create_graph_attempt(
            fixture.revision_id, fixture.chunk_id, "savepoint-cap-restore", &[],
        ).await?;
        let mut guard = acquire_graph_guard(fixture.pool(), &attempt, fixture.document_id).await?;
        sqlx::query("set local statement_timeout = '120ms'").execute(guard.connection()).await?;
        let result = guard.run_graph_savepoint(
            tokio::time::Instant::now() + StdDuration::from_secs(2),
            |connection| Box::pin(async move {
                sqlx::query_scalar::<_, String>("select setting from pg_settings where name = 'statement_timeout'")
                    .fetch_one(connection).await
            }),
        ).await;
        let inside = match result {
            Ok(setting) => setting,
            Err(_) => bail!("successful savepoint unexpectedly failed"),
        };
        assert_eq!(inside, "120", "a reconcile deadline must not extend a shorter session cap");
        let restored: String = sqlx::query_scalar("select setting from pg_settings where name = 'statement_timeout'")
            .fetch_one(guard.connection()).await?;
        assert_eq!(restored, "120");

        // A shorter reconcile cap must also be removed on success, so later
        // lifecycle work retains its own previously configured allowance.
        sqlx::query("set local statement_timeout = '2s'").execute(guard.connection()).await?;
        let result = guard.run_graph_savepoint(
            tokio::time::Instant::now() + StdDuration::from_millis(120),
            |connection| Box::pin(async move {
                let cap: i64 = sqlx::query_scalar("select setting::bigint from pg_settings where name = 'statement_timeout'")
                    .fetch_one(connection).await?;
                Ok::<_, sqlx::Error>(cap)
            }),
        ).await;
        match result {
            Ok(cap) => assert!((1..=120).contains(&cap)),
            Err(_) => bail!("short successful reconcile savepoint failed"),
        }
        let restored: String = sqlx::query_scalar("select setting from pg_settings where name = 'statement_timeout'")
            .fetch_one(guard.connection()).await?;
        assert_eq!(restored, "2000");
        sqlx::query("select pg_sleep(0.2)").execute(guard.connection()).await?;
        let completed_at = ironrag_contracts::Timestamp::now();
        let publication = ingest_repository::publish_graph_refresh_success_with_graph_guard(
            guard,
            &graph_publication_command(&fixture, &attempt, completed_at),
            &ingest_repository::GraphRefreshPublicationEffects {
                terminal_stage_events: vec![terminal_graph_event(attempt.attempt_id, 0, completed_at)],
            },
        ).await?;
        assert!(matches!(publication, ingest_repository::PublishGraphRefreshSuccessOutcome::Applied { .. }));
        assert_terminal_stage_state(fixture.pool(), &attempt, &[1]).await?;
        Ok(())
    }.await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn graph_sql_deadline_expiry_never_disables_preexisting_timeout() -> Result<()> {
    let fixture = GraphAtomicityFixture::create("deadline-expired").await?;
    let result = async {
        let mut transaction = fixture.pool().begin().await?;
        sqlx::query("set local statement_timeout = '75ms'").execute(&mut *transaction).await?;
        let deadline = runtime_graph_repository::RuntimeGraphSqlDeadline::at(
            tokio::time::Instant::now() + StdDuration::from_secs(1),
        );
        let previous = deadline.install(&mut transaction).await?;
        assert_eq!(previous, "75");
        let current: String =
            sqlx::query_scalar("select setting from pg_settings where name = 'statement_timeout'")
                .fetch_one(&mut *transaction)
                .await?;
        assert_eq!(current, "75");
        let expired =
            runtime_graph_repository::RuntimeGraphSqlDeadline::at(tokio::time::Instant::now());
        assert!(expired.install(&mut transaction).await.is_err());
        let unchanged: String =
            sqlx::query_scalar("select setting from pg_settings where name = 'statement_timeout'")
                .fetch_one(&mut *transaction)
                .await?;
        assert_eq!(unchanged, "75", "an expired budget must fail before setting zero");
        transaction.rollback().await?;
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

async fn lock_attempt_row(
    pool: &PgPool,
    attempt_id: Uuid,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>> {
    let mut transaction = pool.begin().await?;
    sqlx::query("select id from ingest_attempt where id = $1 for update")
        .bind(attempt_id)
        .execute(&mut *transaction)
        .await?;
    Ok(transaction)
}

async fn assert_terminal_stage_state(
    pool: &PgPool,
    attempt: &GraphAttempt,
    expected_ordinals: &[i32],
) -> Result<Vec<ingest_repository::IngestStageEventRow>> {
    let persisted_attempt = ingest_repository::get_ingest_attempt_by_id(pool, attempt.attempt_id)
        .await?
        .context("terminal graph attempt missing")?;
    let persisted_job = ingest_repository::get_ingest_job_by_id(pool, attempt.job_id)
        .await?
        .context("terminal graph job missing")?;
    assert_eq!(persisted_attempt.attempt_state, "succeeded");
    assert_eq!(persisted_attempt.current_stage.as_deref(), Some("finalizing"));
    assert_eq!(persisted_attempt.progress_percent, 100);
    assert_eq!(persisted_job.queue_state, "completed");
    let events =
        ingest_repository::list_ingest_stage_events_by_attempt(pool, attempt.attempt_id).await?;
    let ordinals = events.iter().map(|event| event.ordinal).collect::<Vec<_>>();
    assert_eq!(ordinals, expected_ordinals, "stage ordinals must be unique and repository-owned");
    assert_eq!(
        events.iter().filter(|event| event.stage_state == "completed").count(),
        1,
        "exactly one guarded terminal graph event must commit"
    );
    Ok(events)
}

/// Outcome of an ordinary stage-event append racing a guarded terminal publication.
type OrdinaryStageWriterOutcome = Result<
    Option<(ingest_repository::IngestStageEventRow, ingest_repository::IngestAttemptRow)>,
    sqlx::Error,
>;

struct StageWriterRace {
    ordinary_pool: PgPool,
    ordinary_pid: i32,
    ordinary_task: tokio::task::JoinHandle<OrdinaryStageWriterOutcome>,
}

async fn spawn_ordinary_stage_writer(
    fixture: &GraphAtomicityFixture,
    attempt_id: Uuid,
) -> Result<StageWriterRace> {
    let ordinary_pool =
        PgPoolOptions::new().max_connections(1).connect(&fixture.database.database_url).await?;
    let ordinary_pid =
        sqlx::query_scalar::<_, i32>("select pg_backend_pid()").fetch_one(&ordinary_pool).await?;
    let ordinary_event = ordinary_graph_event(attempt_id);
    let ordinary_task = tokio::spawn({
        let ordinary_pool = ordinary_pool.clone();
        async move {
            ingest_repository::append_ingest_stage_event_and_update_attempt(
                &ordinary_pool,
                &ordinary_event,
                "extract_graph",
                ironrag_contracts::Timestamp::now(),
                None,
                95,
            )
            .await
        }
    });
    Ok(StageWriterRace { ordinary_pool, ordinary_pid, ordinary_task })
}

fn spawn_guarded_terminal_publication(
    guard: runtime_graph_repository::IngestRevisionGraphPublicationGuard,
    command: ingest_repository::PublishGraphRefreshSuccess,
    terminal: ingest_repository::NewIngestStageEvent,
) -> tokio::task::JoinHandle<Result<ingest_repository::PublishGraphRefreshSuccessOutcome>> {
    tokio::spawn(async move {
        ingest_repository::publish_graph_refresh_success_with_graph_guard(
            guard,
            &command,
            &ingest_repository::GraphRefreshPublicationEffects {
                terminal_stage_events: vec![terminal],
            },
        )
        .await
    })
}

#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn ordinary_stage_writer_first_does_not_deadlock_guarded_terminal_publication() -> Result<()>
{
    let fixture = GraphAtomicityFixture::create("stage-ordinary-first").await?;
    let result = async {
        let attempt = fixture
            .create_graph_attempt(
                fixture.revision_id,
                fixture.chunk_id,
                "stage-ordinary-first",
                &[],
            )
            .await?;
        let attempt_blocker = lock_attempt_row(fixture.pool(), attempt.attempt_id).await?;
        let mut guard = acquire_graph_guard(fixture.pool(), &attempt, fixture.document_id).await?;
        let publisher_pid = backend_pid(guard.connection()).await?;

        let ordinary = spawn_ordinary_stage_writer(&fixture, attempt.attempt_id).await?;
        // The blocker owns FOR UPDATE on the parent attempt row. The ordinary
        // writer already owns the stage-event advisory lock when its child-row
        // insert waits for the foreign-key KEY SHARE check, which establishes
        // the intended ordinary-writer-first lock order before publication.
        wait_for_backend_lock(
            fixture.pool(),
            ordinary.ordinary_pid,
            "insert into ingest_stage_event",
        )
        .await?;

        let completed_at = ironrag_contracts::Timestamp::now();
        let command = graph_publication_command(&fixture, &attempt, completed_at);
        let terminal = terminal_graph_event(attempt.attempt_id, 0, completed_at);
        let publisher_task = spawn_guarded_terminal_publication(guard, command, terminal);
        wait_for_backend_lock(fixture.pool(), publisher_pid, "pg_advisory_xact_lock").await?;

        attempt_blocker.rollback().await?;
        let ordinary_outcome =
            tokio::time::timeout(StdDuration::from_secs(5), ordinary.ordinary_task)
                .await
                .context("ordinary-first writer did not finish")???;
        assert!(
            ordinary_outcome.is_some(),
            "ordinary writer must commit before terminal publication"
        );
        let publication = tokio::time::timeout(StdDuration::from_secs(5), publisher_task)
            .await
            .context("ordinary-first guarded publisher did not finish")???;
        assert!(matches!(
            publication,
            ingest_repository::PublishGraphRefreshSuccessOutcome::Applied { .. }
        ));
        let events = assert_terminal_stage_state(fixture.pool(), &attempt, &[1, 2]).await?;
        assert_eq!(events[0].stage_state, "started");
        assert_eq!(events[1].stage_state, "completed");
        ordinary.ordinary_pool.close().await;
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn guarded_terminal_publication_first_prevents_ordinary_attempt_resurrection() -> Result<()> {
    let fixture = GraphAtomicityFixture::create("stage-publisher-first").await?;
    let result = async {
        let attempt = fixture
            .create_graph_attempt(
                fixture.revision_id,
                fixture.chunk_id,
                "stage-publisher-first",
                &[],
            )
            .await?;
        let attempt_blocker = lock_attempt_row(fixture.pool(), attempt.attempt_id).await?;
        let mut guard = acquire_graph_guard(fixture.pool(), &attempt, fixture.document_id).await?;
        let publisher_pid = backend_pid(guard.connection()).await?;
        let completed_at = ironrag_contracts::Timestamp::now();
        let command = graph_publication_command(&fixture, &attempt, completed_at);
        let terminal = terminal_graph_event(attempt.attempt_id, 0, completed_at);
        let publisher_task = spawn_guarded_terminal_publication(guard, command, terminal);
        wait_for_backend_lock(fixture.pool(), publisher_pid, "select attempt.id").await?;

        let ordinary = spawn_ordinary_stage_writer(&fixture, attempt.attempt_id).await?;
        wait_for_backend_lock(fixture.pool(), ordinary.ordinary_pid, "pg_advisory_xact_lock")
            .await?;

        attempt_blocker.rollback().await?;
        let publication = tokio::time::timeout(StdDuration::from_secs(5), publisher_task)
            .await
            .context("publisher-first guarded publication did not finish")???;
        assert!(matches!(
            publication,
            ingest_repository::PublishGraphRefreshSuccessOutcome::Applied { .. }
        ));
        let ordinary_outcome =
            tokio::time::timeout(StdDuration::from_secs(5), ordinary.ordinary_task)
                .await
                .context("publisher-first ordinary writer did not finish")???;
        assert!(
            ordinary_outcome.is_none(),
            "ordinary writer must observe terminal state and no-op"
        );
        let events = assert_terminal_stage_state(fixture.pool(), &attempt, &[1]).await?;
        assert_eq!(events[0].stage_state, "completed");
        ordinary.ordinary_pool.close().await;
        Ok(())
    }
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires local postgres with the pgvector extensions"]
async fn maximum_heartbeat_guards_leave_main_and_control_reads_unstarved() -> Result<()> {
    const IN_FLIGHT_JOBS: usize = 3;

    let settings = Settings::from_env().context("load graph pool starvation settings")?;
    let database =
        TempPostgresDatabase::create(&settings.database_url, "graph_guard_starvation").await?;
    let setup_pool =
        PgPoolOptions::new().max_connections(4).connect(&database.database_url).await?;
    sqlx::migrate!("./migrations").run(&setup_pool).await?;
    let suffix = Uuid::now_v7().simple().to_string();
    let workspace = catalog_repository::create_workspace(
        &setup_pool,
        &format!("graph-guard-starvation-{suffix}"),
        "Graph Guard Starvation",
        None,
    )
    .await?;

    let mut scopes = Vec::new();
    for index in 0..IN_FLIGHT_JOBS {
        let library = catalog_repository::create_library(
            &setup_pool,
            workspace.id,
            &format!("graph-guard-starvation-{index}-{suffix}"),
            "Graph Guard Starvation",
            None,
            None,
        )
        .await?;
        let document = content_knowledge_projection_repository::create_document_with_projection(
            &setup_pool,
            &content_document_repository::NewContentDocument {
                workspace_id: workspace.id,
                library_id: library.id,
                external_key: &format!("graph-guard-starvation-document-{index}-{suffix}"),
                document_state: "active",
                created_by_principal_id: None,
                parent_external_key: None,
                parent_document_id: None,
                document_role: "primary",
            },
            Some("graph-guard-starvation.txt"),
        )
        .await?;
        let revision = create_prepared_revision(
            &setup_pool,
            workspace.id,
            library.id,
            document.id,
            &format!("guard-{index}"),
        )
        .await?;
        publish_readable_head(&setup_pool, document.id, revision.revision_id).await?;
        let attempt = create_graph_attempt(GraphAttemptFixture {
            pool: &setup_pool,
            workspace_id: workspace.id,
            library_id: library.id,
            document_id: document.id,
            revision_id: revision.revision_id,
            chunk_id: revision.chunk_id,
            label: &format!("guard-{index}"),
            entities: &[],
        })
        .await?;
        scopes.push((document.id, attempt));
    }

    let main_pool = PgPoolOptions::new().max_connections(1).connect(&database.database_url).await?;
    let heartbeat_pool = PgPoolOptions::new()
        .max_connections(u32::try_from(IN_FLIGHT_JOBS + 1).unwrap_or(u32::MAX))
        .connect(&database.database_url)
        .await?;
    let mut guards = Vec::new();
    for (document_id, attempt) in &scopes {
        guards.push(acquire_graph_guard(&heartbeat_pool, attempt, *document_id).await?);
    }
    assert_eq!(
        heartbeat_pool.num_idle(),
        0,
        "every job guard must occupy one heartbeat connection before the spare-lane probe"
    );

    let main_reads = async {
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..6 {
            let main_pool = main_pool.clone();
            tasks.spawn(async move {
                sqlx::query_scalar::<_, i64>("select count(*)::bigint from catalog_library")
                    .fetch_one(&main_pool)
                    .await
            });
        }
        while let Some(result) = tasks.join_next().await {
            assert_eq!(result??, i64::try_from(IN_FLIGHT_JOBS).unwrap_or(i64::MAX));
        }
        Ok::<_, anyhow::Error>(())
    };
    let control_read = sqlx::query_scalar::<_, i32>("select 1").fetch_one(&heartbeat_pool);
    let (main_result, control_result) = tokio::time::timeout(StdDuration::from_secs(5), async {
        tokio::join!(main_reads, control_read)
    })
    .await
    .context("guarded workers starved the main or reserved heartbeat lane")?;
    main_result?;
    assert_eq!(control_result?, 1);
    assert_eq!(
        guards.len(),
        IN_FLIGHT_JOBS,
        "the starvation probe must hold the configured maximum job guards"
    );

    for guard in guards {
        guard.rollback().await?;
    }
    heartbeat_pool.close().await;
    main_pool.close().await;
    setup_pool.close().await;
    database.drop().await
}
