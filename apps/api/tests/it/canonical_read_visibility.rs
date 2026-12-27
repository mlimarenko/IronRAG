use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use anyhow::{Context, Result};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{Method, Request, StatusCode, header},
    response::IntoResponse,
};
use ironrag_backend::{
    infra::repositories::{
        admission_repository::{
            self, ContentAdmissionBundle, ContentAdmissionRequest, ContentAdmissionTarget,
            RevisionAdmission, VisibilityAdmissionRequest,
        },
        content_fingerprint_repository, content_metadata_search_repository, iam_repository,
    },
    interfaces::http::{
        auth::AuthContext,
        content::{
            self,
            source_download::{SourceDownloadQuery, download_document_source},
        },
        mcp::{
            MCP_PROTOCOL_HEADER, MCP_PROTOCOL_VERSION, MCP_SESSION_HEADER,
            handle_diagnostics_jsonrpc,
        },
    },
    services::content::storage::ContentStorageService,
};
use ironrag_contracts::documents::{CreateVisibilityIntentRequest, ReplacementIdentity};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use uuid::Uuid;

use crate::content_lifecycle_support::ContentLifecycleFixture;

async fn published_summary_a(fixture: &ContentLifecycleFixture) -> Result<ContentAdmissionBundle> {
    let bundle = admission_repository::admit_content_with_failpoint(
        &fixture.state.persistence.postgres,
        &request(fixture, "summary-a", b"restricted A bytes").await?,
        None,
    )
    .await?
    .into_bundle();
    let revision_id = publish(fixture, &bundle, "restricted A bytes").await?;
    sqlx::query("update content_document_head set document_summary=$2 where document_id=$1 and readable_revision_id=$3")
        .bind(bundle.document.id).bind("restricted A summary must not escape").bind(revision_id)
        .execute(&fixture.state.persistence.postgres).await?;
    Ok(bundle)
}

async fn summary_replacement(
    fixture: &ContentLifecycleFixture,
    document_id: Uuid,
) -> Result<ContentAdmissionRequest> {
    let mut replacement = request(fixture, "summary-c", b"public C bytes").await?;
    replacement.operation_kind = "replace".to_owned();
    replacement.target = ContentAdmissionTarget::Existing { document_id };
    let revision = replacement.revision.as_mut().context("replacement revision")?;
    revision.content_source_kind = "replace".to_owned();
    revision.replacement.file_name = "current-c.txt".to_owned();
    Ok(replacement)
}

#[cfg(feature = "test-support")]
#[tokio::test]
#[ignore = "requires isolated postgres and redis services"]
async fn document_detail_never_attaches_retained_a_summary_to_newly_published_c() -> Result<()> {
    use std::time::Duration;
    let fixture = ContentLifecycleFixture::create().await?;
    let result = Box::pin(async {
        let pg = &fixture.state.persistence.postgres;
        let a = published_summary_a(&fixture).await?;
        let document_id = a.document.id;
        let auth = auth(&fixture).await?;
        let initial = Box::pin(content::get_document(
            auth.clone(), State(fixture.state.clone()), Path(document_id),
        )).await?.0;
        assert_eq!(initial.head.context("initial head")?.document_summary.as_deref(),
            Some("restricted A summary must not escape"));
        let (reached, release) = fixture.state.application_services.content
            .pause_next_document_detail_read(document_id).await;
        let state = fixture.state.clone();
        let reader_auth = auth.clone();
        let reader = tokio::spawn(async move {
            Box::pin(content::get_document(reader_auth, State(state), Path(document_id))).await
        });
        let mut reader = ironrag_backend::shared::cancellation::AbortOnDrop::new(reader);
        tokio::time::timeout(Duration::from_secs(10), reached).await
            .context("document reader did not retain A's head")??;
        let mut c_request = summary_replacement(&fixture, document_id).await?;
        let intent = admission_repository::admit_visibility_intent_with_failpoint(
            pg,
            &VisibilityAdmissionRequest {
                workspace_id: fixture.workspace_id, library_id: fixture.library_id, document_id,
                requested_by_principal_id: None, request_surface: "rest".to_owned(),
                intent: CreateVisibilityIntentRequest {
                    idempotency_key: "summary-withdraw-a".to_owned(),
                    source_identity: "canonical-read-source".to_owned(), materialization_token: None,
                    replacement: c_request.revision.as_ref().context("C replacement")?.replacement.clone(),
                },
            }, None,
        ).await?.into_bundle();
        c_request.revision.as_mut().context("C revision")?.visibility_intent_id =
            Some(intent.receipt.visibility_intent_id);
        let c = admission_repository::admit_content_with_failpoint(pg, &c_request, None).await?.into_bundle();
        let c_id = publish(&fixture, &c, "public C bytes").await?;
        sqlx::query("update content_document_head set document_summary='public C summary' where document_id=$1 and readable_revision_id=$2")
            .bind(document_id).bind(c_id).execute(pg).await?;
        release.send(()).map_err(|_| anyhow::anyhow!("document read gate disappeared"))?;
        let response = tokio::time::timeout(Duration::from_secs(10), reader.handle_mut().context("document read task missing")?).await
            .context("document reader did not finish")?.context("document reader panicked")?;
        assert_eq!(response.expect_err("C must not authorize retained A summary/item").into_response().status(), StatusCode::NOT_FOUND);
        let current = Box::pin(content::get_document(auth, State(fixture.state.clone()), Path(document_id))).await?.0;
        assert_eq!(current.active_revision.as_ref().map(|revision| revision.id), Some(c_id));
        assert_eq!(current.file_name.as_deref(), Some("current-c.txt"));
        let head = current.head.as_ref().context("C head")?;
        assert_eq!(head.readable_revision_id, Some(c_id));
        assert_eq!(head.document_summary.as_deref(), Some("public C summary"));
        assert!(!serde_json::to_string(&current)?.contains("restricted A summary must not escape"));
        Ok(())
    }).await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires isolated postgres and redis services"]
async fn unpublished_inspector_and_download_share_one_visible_revision() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = Box::pin(async {
        let pg = &fixture.state.persistence.postgres;
        let first = admission_repository::admit_content_with_failpoint(
            pg,
            &request(&fixture, "first-source", b"first source").await?,
            None,
        )
        .await?
        .into_bundle();
        let document_id = first.document.id;
        let first_id = first.revision.context("first stored revision")?.id;
        record_extraction_failure(pg, first.mutation.id).await?;

        let replacement = summary_replacement(&fixture, document_id).await?;
        let newest = admission_repository::admit_content_with_failpoint(pg, &replacement, None)
            .await?
            .into_bundle();
        let newest_id = newest.revision.context("newest stored revision")?.id;
        record_extraction_failure(pg, newest.mutation.id).await?;
        let auth = auth(&fixture).await?;
        let detail = Box::pin(content::get_document(
            auth.clone(),
            State(fixture.state.clone()),
            Path(document_id),
        ))
        .await?
        .0;
        assert_eq!(detail.active_revision.context("inspected revision")?.id, newest_id);
        assert_eq!(detail.file_name.as_deref(), Some("current-c.txt"));
        assert_eq!(
            detail.pipeline.latest_mutation.context("failed mutation")?.failure_code.as_deref(),
            Some("upload_extraction_failed")
        );
        let revisions =
            content::list_revisions(auth.clone(), State(fixture.state.clone()), Path(document_id))
                .await?
                .0;
        assert_eq!(
            revisions.into_iter().map(|revision| revision.id).collect::<Vec<_>>(),
            [newest_id]
        );

        let download = |revision_id| {
            Box::pin(download_document_source(
                auth.clone(),
                State(fixture.state.clone()),
                Path(document_id),
                Query(SourceDownloadQuery { revision_id, representation: None }),
            ))
        };
        for revision_id in [None, Some(newest_id)] {
            let response = download(revision_id).await?;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers()[header::CONTENT_DISPOSITION],
                "attachment; filename=\"current-c.txt\""
            );
            assert_eq!(
                axum::body::to_bytes(response.into_body(), 1024).await?,
                Bytes::from_static(b"public C bytes")
            );
        }
        let hidden =
            download(Some(first_id)).await.expect_err("an unlisted revision is not visible");
        assert_eq!(hidden.into_response().status(), StatusCode::NOT_FOUND);
        Ok(())
    })
    .await;
    fixture.cleanup().await?;
    result
}

async fn record_extraction_failure(pg: &sqlx::PgPool, mutation_id: Uuid) -> Result<()> {
    sqlx::query(
        "update content_mutation set mutation_state = 'failed', completed_at = now(),
             failure_code = 'upload_extraction_failed' where id = $1",
    )
    .bind(mutation_id)
    .execute(pg)
    .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated postgres and redis services"]
async fn changing_publication_owner_discards_the_previous_revision_summary() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = Box::pin(async {
        let a = published_summary_a(&fixture).await?;
        let c_request = summary_replacement(&fixture, a.document.id).await?;
        let c = admission_repository::admit_content_with_failpoint(
            &fixture.state.persistence.postgres, &c_request, None,
        ).await?.into_bundle();
        let c_id = publish(&fixture, &c, "public C bytes").await?;
        let head = ironrag_backend::infra::repositories::content_document_head_repository::get_document_head(
            &fixture.state.persistence.postgres, a.document.id,
        ).await?.context("published C head")?;
        assert_eq!(head.readable_revision_id, Some(c_id));
        assert_eq!(head.document_summary, None, "C with no generated summary must not inherit A's summary");
        Ok(())
    }).await;
    fixture.cleanup().await?;
    result
}

async fn cached_execution(
    fixture: &ContentLifecycleFixture,
    ranked_revision: Option<Uuid>,
    report: Option<
        &ironrag_contracts::assistant::semantic_verification::SemanticVerificationReport,
    >,
) -> Result<(Uuid, Uuid, Uuid)> {
    use ironrag_backend::infra::{
        knowledge_rows::KnowledgeContextBundleRow,
        repositories::{query_repository, runtime_repository},
    };
    let pg = &fixture.state.persistence.postgres;
    let conversation = query_repository::create_conversation(
        pg,
        &query_repository::NewQueryConversation {
            workspace_id: fixture.workspace_id,
            library_id: fixture.library_id,
            created_by_principal_id: None,
            title: Some("canonical cache"),
            conversation_state: "active",
            request_surface: "ui",
        },
        100,
    )
    .await?;
    let execution_id = Uuid::now_v7();
    let runtime_id = Uuid::now_v7();
    let bundle_id = Uuid::now_v7();
    runtime_repository::create_runtime_execution(
        pg,
        &runtime_repository::NewRuntimeExecution {
            id: runtime_id,
            owner_kind: "query_execution",
            owner_id: execution_id,
            task_kind: "query_answer",
            surface_kind: "rest",
            contract_name: "query_answer",
            contract_version: "1",
            lifecycle_state: "completed",
            active_stage: None,
            turn_budget: 4,
            turn_count: 4,
            parallel_action_limit: 1,
            failure_code: None,
            failure_summary_redacted: None,
            parent_execution_id: None,
        },
    )
    .await?;
    query_repository::create_execution(
        pg,
        &query_repository::NewQueryExecution {
            execution_id,
            context_bundle_id: bundle_id,
            workspace_id: fixture.workspace_id,
            library_id: fixture.library_id,
            conversation_id: conversation.id,
            request_turn_id: None,
            response_turn_id: None,
            binding_id: None,
            runtime_execution_id: runtime_id,
            query_text: "read cached source",
            failure_code: None,
        },
    )
    .await?;
    let response = query_repository::create_turn(
        pg,
        &query_repository::NewQueryTurn {
            conversation_id: conversation.id,
            turn_kind: "assistant",
            author_principal_id: None,
            content_text: "restricted A cached answer",
            execution_id: Some(execution_id),
        },
    )
    .await?;
    query_repository::update_execution(
        pg,
        execution_id,
        &query_repository::UpdateQueryExecution {
            request_turn_id: None,
            response_turn_id: Some(response.id),
        },
    )
    .await?;
    let now = ironrag_contracts::Timestamp::now();
    let mut candidate_summary = serde_json::json!({"answerDisposition":"factual_ready"});
    if let Some(report) = report {
        candidate_summary["semanticVerification"] = serde_json::to_value(report)?;
    }
    fixture
        .state
        .context_store
        .upsert_bundle(&KnowledgeContextBundleRow {
            bundle_id,
            workspace_id: fixture.workspace_id,
            library_id: fixture.library_id,
            query_execution_id: Some(execution_id),
            bundle_state: "ready".to_owned(),
            bundle_strategy: "canonical-read".to_owned(),
            requested_mode: "mix".to_owned(),
            resolved_mode: "mix".to_owned(),
            selected_fact_ids: vec![],
            verification_state: "verified".to_owned(),
            verification_warnings: serde_json::json!([]),
            freshness_snapshot: serde_json::json!({}),
            candidate_summary,
            assembly_diagnostics: serde_json::json!({}),
            created_at: now,
            updated_at: now,
        })
        .await?;
    let Some(revision_id) = ranked_revision else {
        return Ok((execution_id, conversation.id, bundle_id));
    };
    let chunk_id: Uuid =
        sqlx::query_scalar("select chunk_id from knowledge_chunk where revision_id=$1 limit 1")
            .bind(revision_id)
            .fetch_one(pg)
            .await?;
    query_repository::append_chunk_references(
        pg,
        execution_id,
        &[query_repository::NewQueryChunkReference { chunk_id, rank: 1, score: 1.0 }],
    )
    .await?;
    sqlx::query(
        "insert into knowledge_bundle_chunk (bundle_id,chunk_id,library_id,rank,score,created_at)
        values ($1,$2,$3,1,1.0,now())",
    )
    .bind(bundle_id)
    .bind(chunk_id)
    .bind(fixture.library_id)
    .execute(pg)
    .await?;
    Ok((execution_id, conversation.id, bundle_id))
}

#[cfg(feature = "test-support")]
#[tokio::test]
#[ignore = "requires isolated postgres and redis services"]
async fn sourced_semantic_report_without_response_is_denied_after_source_withdrawal() -> Result<()>
{
    use ironrag_backend::infra::repositories::query_repository;
    let fixture = ContentLifecycleFixture::create().await?;
    let result = Box::pin(async {
        let pg = &fixture.state.persistence.postgres;
        let a = admission_repository::admit_content_with_failpoint(
            pg, &request(&fixture, "semantic-a", b"restricted A bytes").await?, None,
        ).await?.into_bundle();
        let revision_id = publish(&fixture, &a, "restricted A bytes").await?;
        let chunk_id: Uuid = sqlx::query_scalar("select chunk_id from knowledge_chunk where revision_id=$1 limit 1")
            .bind(revision_id).fetch_one(pg).await?;
        let chunk = fixture.state.document_store.list_chunks_by_ids(&[chunk_id]).await?
            .pop().context("published canonical source chunk")?;
        let auth = auth(&fixture).await?;
        let mut executions = Vec::new();
        for disposition in ["safe_fallback", "non_terminal"] {
            let (execution_id, _, _) = cached_execution(&fixture, Some(revision_id), None).await?;
            query_repository::update_execution(pg, execution_id, &query_repository::UpdateQueryExecution {
                request_turn_id: None, response_turn_id: None,
            }).await?;
            let report = fixture.state.application_services.query.semantic_failure_report_for_test(
                "read cached source", "Unchecked candidate", Some(&chunk),
            )?;
            let mut bundle = fixture.state.context_store.get_bundle_by_query_execution(execution_id).await?
                .context("existing selected reference bundle")?;
            bundle.candidate_summary = serde_json::json!({"answerDisposition":disposition,"semanticVerification":report});
            bundle.verification_state = "failed".to_owned();
            fixture.state.context_store.upsert_bundle(&bundle).await?;
            let initial = ironrag_backend::interfaces::http::query::get_execution(
                auth.clone(), State(fixture.state.clone()), Path(execution_id),
            ).await?.0;
            assert!(initial.response_turn.is_none());
            assert!(serde_json::to_string(&initial.semantic_verification)?.contains("restricted A bytes"));
            executions.push(execution_id);
        }
        withdraw_semantic_source(&fixture, a.document.id).await?;
        for execution_id in executions {
            let denied = ironrag_backend::interfaces::http::query::get_execution(
                auth.clone(), State(fixture.state.clone()), Path(execution_id),
            ).await;
            assert_eq!(denied.expect_err("sourced report must not bypass current-source admission without a response turn")
                .into_response().status(), StatusCode::NOT_FOUND);
            let mut bundle = fixture.state.context_store.get_bundle_by_query_execution(execution_id).await?
                .context("retained nonfactual bundle")?;
            let source_free = fixture.state.application_services.query.semantic_failure_report_for_test(
                "read cached source", "A source-free nonfactual statement", None,
            )?;
            bundle.candidate_summary = serde_json::json!({"answerDisposition":"safe_fallback","semanticVerification":source_free});
            fixture.state.context_store.upsert_bundle(&bundle).await?;
            let stale_references = ironrag_backend::interfaces::http::query::get_execution(
                auth.clone(), State(fixture.state.clone()), Path(execution_id),
            ).await;
            assert_eq!(stale_references.expect_err("ordinary source references also require current-source admission")
                .into_response().status(), StatusCode::NOT_FOUND);
            bundle.candidate_summary["answerKind"] = serde_json::json!("missing_explicit_document");
            fixture.state.context_store.upsert_bundle(&bundle).await?;
            let permitted = ironrag_backend::interfaces::http::query::get_execution(
                auth.clone(), State(fixture.state.clone()), Path(execution_id),
            ).await?.0;
            assert!(permitted.semantic_verification.context("source-free metadata")?.sources.is_empty());
            assert!(permitted.chunk_references.is_empty());
        }
        Ok(())
    }).await;
    fixture.cleanup().await?;
    result
}

#[cfg(feature = "test-support")]
async fn withdraw_semantic_source(
    fixture: &ContentLifecycleFixture,
    document_id: Uuid,
) -> Result<()> {
    let replacement = request(fixture, "semantic-c", b"public C bytes").await?;
    admission_repository::admit_visibility_intent_with_failpoint(
        &fixture.state.persistence.postgres,
        &VisibilityAdmissionRequest {
            workspace_id: fixture.workspace_id,
            library_id: fixture.library_id,
            document_id,
            requested_by_principal_id: None,
            request_surface: "rest".to_owned(),
            intent: CreateVisibilityIntentRequest {
                idempotency_key: "semantic-withdraw-a".to_owned(),
                source_identity: "canonical-read-source".to_owned(),
                materialization_token: None,
                replacement: replacement.revision.context("replacement")?.replacement,
            },
        },
        None,
    )
    .await?;
    Ok(())
}

#[cfg(feature = "test-support")]
#[tokio::test]
#[ignore = "requires isolated postgres and redis services"]
async fn cited_chunk_outside_retrieval_requires_its_own_current_revision() -> Result<()> {
    use ironrag_backend::interfaces::http::knowledge::{
        KnowledgeListPageQuery,
        library::{get_context_bundle, list_context_bundles},
    };
    use ironrag_backend::interfaces::http::query::get_execution;
    use ironrag_contracts::assistant::semantic_verification::{
        SemanticAssessment, SemanticByteSpan, SemanticClaimSupport, SemanticCompleteness,
        SemanticEvidenceLink, SemanticResponseClassification, SemanticUnitVerdict,
        SemanticVerificationOutcome,
    };
    let fixture = ContentLifecycleFixture::create().await?;
    let result = Box::pin(async {
        let pg = &fixture.state.persistence.postgres;
        let a = published_summary_a(&fixture).await?;
        let b = admission_repository::admit_content_with_failpoint(
            pg,
            &request(&fixture, "ranked-b", b"ranked B").await?,
            None,
        )
        .await?
        .into_bundle();
        let ranked = publish(&fixture, &b, "ranked B").await?;
        let chunk_id: Uuid =
            sqlx::query_scalar("select chunk_id from knowledge_chunk where document_id=$1")
                .bind(a.document.id)
                .fetch_one(pg)
                .await?;
        let chunk = fixture
            .state
            .document_store
            .list_chunks_by_ids(&[chunk_id])
            .await?
            .pop()
            .context("source A")?;
        let mut report =
            fixture.state.application_services.query.semantic_failure_report_for_test(
                "read cached source",
                "restricted A cached answer",
                Some(&chunk),
            )?;
        report.visible_answer_sha256 = Some(report.checked_answer_sha256.clone());
        report.outcome = SemanticVerificationOutcome::Completed {
            assessment: SemanticAssessment {
                claim_support: SemanticClaimSupport::Supported,
                completeness: SemanticCompleteness::Complete,
                response_classification: SemanticResponseClassification::FactualAnswer,
                missing_caveats: vec![],
                units: vec![SemanticUnitVerdict {
                    unit_id: report.answer_units[0].unit_id.clone(),
                    support: SemanticClaimSupport::Supported,
                    asserts_document_absence: false,
                    evidence: vec![SemanticEvidenceLink {
                        source_id: report.sources[0].source_id.clone(),
                        span: SemanticByteSpan { start: 0, end: chunk.content_text.len() },
                        quote: chunk.content_text.clone(),
                    }],
                    word_count_claims: vec![],
                    word_document_count_claims: vec![],
                }],
            },
        };
        let (execution_id, _, bundle_id) =
            cached_execution(&fixture, Some(ranked), Some(&report)).await?;
        let auth = auth(&fixture).await?;
        let detail =
            get_execution(auth.clone(), State(fixture.state.clone()), Path(execution_id)).await?.0;
        assert_eq!(detail.chunk_references.len(), 2);
        let reference = detail
            .chunk_references
            .iter()
            .find(|r| r.chunk_id == chunk_id)
            .context("missing unranked citation")?;
        assert_eq!((reference.rank, reference.score), (None, None));
        assert_eq!(reference.document_id, Some(a.document.id));
        assert_eq!(reference.revision_id, Some(chunk.revision_id));
        assert_eq!(reference.excerpt.as_deref(), Some("restricted A bytes"));
        let access = reference.source_access.as_ref().context("missing original for A")?;
        assert_eq!(access.kind, "stored_document");
        assert_eq!(
            access.href,
            format!(
                "/v1/content/documents/{}/source?revisionId={}",
                a.document.id, chunk.revision_id
            )
        );
        let response = Box::pin(download_document_source(
            auth.clone(),
            State(fixture.state.clone()),
            Path(reference.document_id.context("missing document")?),
            Query(SourceDownloadQuery { revision_id: reference.revision_id, representation: None }),
        ))
        .await?;
        assert_eq!(
            axum::body::to_bytes(response.into_body(), 1024).await?.as_ref(),
            b"restricted A bytes"
        );
        let original = detail
            .chunk_references
            .iter()
            .find(|r| r.revision_id == Some(ranked))
            .context("ranked reference B")?;
        assert_eq!((original.rank, original.score), (Some(1), Some(1.0)));
        assert_eq!(
            original.source_access.as_ref().context("missing original for B")?.href,
            format!("/v1/content/documents/{}/source?revisionId={ranked}", b.document.id)
        );
        let (only_id, _, _) = cached_execution(&fixture, None, Some(&report)).await?;
        let only =
            get_execution(auth.clone(), State(fixture.state.clone()), Path(only_id)).await?.0;
        assert_eq!(only.chunk_references.len(), 1);
        assert_eq!(only.chunk_references[0].chunk_id, chunk_id);
        assert_eq!(only.chunk_references[0].rank, None);
        let store = &fixture.state.context_store;
        let mut stored =
            store.get_bundle_by_query_execution(execution_id).await?.context("missing bundle")?;
        stored.verification_warnings = serde_json::json!([{
            "code": "unsupported_literal",
            "message": "Literal `restricted A` is not grounded in selected evidence."
        }]);
        stored.assembly_diagnostics["verificationWarnings"] = stored.verification_warnings.clone();
        store.upsert_bundle(&stored).await?;
        withdraw_semantic_source(&fixture, a.document.id).await?;
        let withdrawn =
            get_execution(auth.clone(), State(fixture.state.clone()), Path(execution_id)).await;
        assert_eq!(
            withdrawn
                .expect_err("the ranked source alone cannot authorize A")
                .into_response()
                .status(),
            StatusCode::NOT_FOUND
        );
        let bundle =
            get_context_bundle(auth.clone(), State(fixture.state.clone()), Path(bundle_id)).await?;
        let list = list_context_bundles(
            auth,
            State(fixture.state.clone()),
            Path(fixture.library_id),
            Query(KnowledgeListPageQuery { cursor: None, limit: None }),
        )
        .await?;
        let detail = serde_json::to_value(bundle.0)?;
        let page = serde_json::to_value(list.0)?;
        let items = page["items"].as_array().context("missing bundle list")?;
        assert_eq!(items.len(), 2);
        for row in items.iter().chain([&detail["bundle"]]) {
            let summary = &row["candidate_summary"];
            assert_eq!(summary["answerDisposition"], "factual_ready");
            assert!(summary.get("semanticVerification").is_none());
            assert!(row["assembly_diagnostics"].get("verificationWarnings").is_none());
            if row["bundle_id"] == bundle_id.to_string() {
                assert_eq!(
                    row["verification_warnings"],
                    serde_json::json!([{"code": "unsupported_literal"}])
                );
            }
            assert!(!row.to_string().contains("restricted A"));
        }
        let original =
            store.get_bundle_by_query_execution(execution_id).await?.context("lost bundle")?;
        assert_eq!(original.candidate_summary, stored.candidate_summary);
        assert_eq!(original.verification_warnings, stored.verification_warnings);
        assert_eq!(original.assembly_diagnostics, stored.assembly_diagnostics);
        Ok(())
    })
    .await;
    fixture.cleanup().await?;
    result
}

async fn request(
    fixture: &ContentLifecycleFixture,
    key: &str,
    bytes: &[u8],
) -> Result<ContentAdmissionRequest> {
    let checksum = format!("sha256:{}", hex::encode(Sha256::digest(bytes)));
    let storage_key = fixture
        .state
        .content_storage
        .persist_revision_source(
            fixture.workspace_id,
            fixture.library_id,
            "read-family.txt",
            &checksum,
            bytes,
        )
        .await?;
    Ok(ContentAdmissionRequest {
        workspace_id: fixture.workspace_id,
        library_id: fixture.library_id,
        operation_kind: "upload".to_owned(),
        requested_by_principal_id: None,
        request_surface: "rest".to_owned(),
        idempotency_key: Some(key.to_owned()),
        source_identity: Some("canonical-read-source".to_owned()),
        target: ContentAdmissionTarget::New {
            external_key: Some(key.to_owned()),
            file_name: Some("read-family.txt".to_owned()),
            parent_external_key: None,
        },
        revision: Some(RevisionAdmission {
            content_source_kind: "upload".to_owned(),
            replacement: ReplacementIdentity {
                file_name: "read-family.txt".to_owned(),
                checksum,
                mime_type: "text/plain".to_owned(),
                byte_size: i64::try_from(bytes.len())?,
                title: Some(key.to_owned()),
                language_code: None,
                source_uri: None,
                document_hint: None,
            },
            visibility_intent_id: None,
            base_revision_id: None,
            storage_key: Some(storage_key),
        }),
        parent_async_operation_id: None,
        priority: 100,
        enrichment_scope: None,
    })
}

async fn publish(
    fixture: &ContentLifecycleFixture,
    bundle: &ContentAdmissionBundle,
    text: &str,
) -> Result<Uuid> {
    let pg = &fixture.state.persistence.postgres;
    let revision_id = bundle.revision.as_ref().context("revision")?.id;
    let item_id = bundle.item.as_ref().context("published item")?.id;
    sqlx::query("update content_mutation set mutation_state='applied' where id=$1")
        .bind(bundle.mutation.id)
        .execute(pg)
        .await?;
    sqlx::query("update content_mutation_item set item_state='applied' where id=$1")
        .bind(item_id)
        .execute(pg)
        .await?;
    sqlx::query("update knowledge_revision set text_state='text_readable',text_readable_at=now(),
        vector_state='ready',vector_ready_at=now(),graph_state='ready',graph_ready_at=now(),normalized_text=$2,text_checksum=$3 where revision_id=$1")
        .bind(revision_id).bind(text).bind(hex::encode(Sha256::digest(text.as_bytes()))).execute(pg).await?;
    ironrag_backend::infra::repositories::content_document_head_repository::upsert_document_head(
        pg,
        &ironrag_backend::infra::repositories::content_document_head_repository::NewContentDocumentHead {
            document_id: bundle.document.id,
            active_revision_id: Some(revision_id),
            readable_revision_id: Some(revision_id),
            publishing_mutation_item_id: Some(item_id),
            latest_mutation_id: Some(bundle.mutation.id),
            latest_successful_attempt_id: None,
        },
    ).await?;
    sqlx::query(
        "update knowledge_document set active_revision_id=$2,readable_revision_id=$2,
        document_state='active' where document_id=$1",
    )
    .bind(bundle.document.id)
    .bind(revision_id)
    .execute(pg)
    .await?;
    sqlx::query("insert into knowledge_structured_revision (revision_id,workspace_id,library_id,document_id,
        preparation_state,normalization_profile,source_format,block_count,chunk_count,typed_fact_count,
        outline_json,prepared_at,updated_at) values ($1,$2,$3,$4,'prepared','canonical-read','text',0,1,0,'{}',now(),now())")
        .bind(revision_id).bind(fixture.workspace_id).bind(fixture.library_id).bind(bundle.document.id).execute(pg).await?;
    let chunk = ironrag_backend::infra::repositories::content_chunk_repository::create_chunk(
        pg,
        &ironrag_backend::infra::repositories::content_chunk_repository::NewContentChunk {
            revision_id,
            chunk_index: 0,
            start_offset: 0,
            end_offset: i32::try_from(text.len())?,
            token_count: None,
            normalized_text: text,
            text_checksum: &hex::encode(Sha256::digest(text.as_bytes())),
            occurred_at: None,
            occurred_until: None,
        },
    )
    .await?;
    sqlx::query("insert into knowledge_chunk (chunk_id,workspace_id,library_id,document_id,revision_id,
        chunk_index,content_text,normalized_text,chunk_state) values ($1,$2,$3,$4,$5,0,$6,$6,'ready')")
        .bind(chunk.id).bind(fixture.workspace_id).bind(fixture.library_id).bind(bundle.document.id)
        .bind(revision_id).bind(text).execute(pg).await?;
    assert_eq!(
        content_fingerprint_repository::get_current_revision_id(pg, bundle.document.id).await?,
        Some(revision_id)
    );
    Ok(revision_id)
}

async fn auth(fixture: &ContentLifecycleFixture) -> Result<AuthContext> {
    let principal = iam_repository::create_principal(
        &fixture.state.persistence.postgres,
        "api_token",
        "canonical read test",
        None,
    )
    .await?;
    let permissions = [
        "document_read",
        "document_write",
        "library_read",
        "knowledge_read",
        "operation_read",
        "query_read",
    ];
    Ok(crate::iam_token_support::scoped_workspace_auth(
        principal.id,
        fixture.workspace_id,
        &permissions,
    ))
}

#[tokio::test]
#[ignore = "requires isolated postgres and redis services"]
async fn source_download_preserves_byte_identity_and_refuses_missing_originals() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = Box::pin(async {
        let auth = auth(&fixture).await?;
        for (key, source_kind, mime, missing_key, expect_text) in [
            ("pdf-blob", "upload", "application/pdf", false, false),
            ("pdf-missing", "upload", "application/pdf", true, false),
            ("pdf-null", "upload", "application/pdf", false, false),
            ("upload-text-missing", "upload", "text/plain", true, false),
            ("edit-text-missing", "edit", "text/plain", true, true),
            ("invalid-storage-key", "upload", "application/pdf", false, false),
            ("storage-error", "upload", "application/pdf", false, false),
        ] {
            let bytes = b"%PDF-test-original";
            let expected_text = if expect_text { "edited inline text" } else { "normalized text" };
            let mut admission = request(&fixture, key, bytes).await?;
            if let ContentAdmissionTarget::New { file_name, .. } = &mut admission.target {
                *file_name = Some("original.pdf".to_owned());
            }
            let revision = admission.revision.as_mut().context("revision")?;
            revision.replacement.file_name = "original.pdf".to_owned();
            revision.replacement.mime_type = mime.to_owned();
            if missing_key {
                revision.storage_key = Some(format!("missing/{key}"));
            } else if key == "pdf-null" {
                revision.storage_key = None;
                revision.replacement.checksum =
                    format!("sha256:{}", hex::encode(Sha256::digest(b"never stored")));
            } else if key == "invalid-storage-key" {
                revision.storage_key = Some(".".to_owned());
            } else if key == "storage-error" {
                // Child of the persisted regular file, so validation passes and
                // the open fails with NotADirectory: this case must arrive at
                // the filesystem error branch, not the relative-path guard.
                let persisted = revision.storage_key.clone().context("persisted source key")?;
                revision.storage_key = Some(format!("{persisted}/original.pdf"));
            }
            if source_kind == "edit" {
                // Changing an upload's kind after admission would leave its
                // immutable knowledge identity as upload, not a native edit.
                let base = admission_repository::admit_content_with_failpoint(
                    &fixture.state.persistence.postgres,
                    &request(&fixture, "edit-base", b"original base text").await?,
                    None,
                )
                .await?
                .into_bundle();
                let base_revision_id = publish(&fixture, &base, "original base text").await?;
                let inline_text = expected_text.as_bytes();
                admission.target = ContentAdmissionTarget::Existing { document_id: base.document.id };
                admission.operation_kind = "edit".to_owned();
                let revision = admission.revision.as_mut().context("edit revision")?;
                revision.content_source_kind = "edit".to_owned();
                revision.base_revision_id = Some(base_revision_id);
                revision.replacement.checksum =
                    format!("sha256:{}", hex::encode(Sha256::digest(inline_text)));
                revision.replacement.byte_size = i64::try_from(inline_text.len())?;
                revision.replacement.file_name = "original.txt".to_owned();
                revision.replacement.source_uri = Some("edit://original.txt".to_owned());
            }
            let bundle = admission_repository::admit_content_with_failpoint(
                &fixture.state.persistence.postgres,
                &admission,
                None,
            )
            .await?
            .into_bundle();
            let revision_id = publish(&fixture, &bundle, expected_text).await?;
            let response = Box::pin(download_document_source(
                auth.clone(),
                State(fixture.state.clone()),
                Path(bundle.document.id),
                Query(SourceDownloadQuery { revision_id: Some(revision_id), representation: None }),
            ))
            .await;
            if key == "pdf-blob" {
                let response = response.with_context(|| {
                    format!(
                        "case {key}: stored original must download (document {}, revision {revision_id})",
                        bundle.document.id
                    )
                })?;
                assert_eq!(response.headers()["content-type"], "application/pdf");
                assert!(
                    response.headers()["content-disposition"].to_str()?.contains("original.pdf")
                );
                assert_eq!(axum::body::to_bytes(response.into_body(), 1024).await?.as_ref(), bytes);
            } else if expect_text {
                let response = response.with_context(|| {
                    format!(
                        "case {key}: native inline text must download (document {}, revision {revision_id})",
                        bundle.document.id
                    )
                })?;
                assert_eq!(response.headers()["content-type"], "text/plain; charset=utf-8");
                assert!(
                    response.headers()["content-disposition"].to_str()?.contains("original.txt")
                );
                assert_eq!(
                    axum::body::to_bytes(response.into_body(), 1024).await?.as_ref(),
                    expected_text.as_bytes()
                );
            } else {
                let expected_status = match key {
                    "invalid-storage-key" => StatusCode::BAD_REQUEST,
                    "storage-error" => StatusCode::INTERNAL_SERVER_ERROR,
                    _ => StatusCode::NOT_FOUND,
                };
                assert_eq!(
                    response
                        .expect_err("unavailable original must not become a fallback")
                        .into_response()
                        .status(),
                    expected_status,
                    "case {key}"
                );
            }
        }
        Ok(())
    })
    .await;
    fixture.cleanup().await?;
    result
}

/// Serves exactly one pinned object over loopback so a source download can be
/// observed end to end without an object-storage service or operator settings.
struct LoopbackS3Source {
    endpoint: String,
    bucket: String,
    accesses: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for LoopbackS3Source {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl LoopbackS3Source {
    async fn spawn(bucket: &str, storage_key: &str, bytes: &[u8]) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .context("failed to bind loopback S3 source stub")?;
        let address =
            listener.local_addr().context("failed to read loopback S3 source stub address")?;
        let expected_path = format!("/{bucket}/{storage_key}");
        let payload = Bytes::copy_from_slice(bytes);
        let accesses = Arc::new(AtomicUsize::new(0));
        let app = Router::new().fallback({
            let accesses = Arc::clone(&accesses);
            move |request: Request<Body>| {
                accesses.fetch_add(1, Ordering::SeqCst);
                let response = if request.method() == Method::GET
                    && request.uri().path() == expected_path
                    && !request.headers().contains_key(header::RANGE)
                {
                    ([(header::CONTENT_TYPE, "application/octet-stream")], payload.clone())
                        .into_response()
                } else {
                    StatusCode::NOT_FOUND.into_response()
                };
                async move { response }
            }
        });
        let task = tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, app).await {
                tracing::warn!(%error, "loopback S3 source stub stopped");
            }
        });
        Ok(Self {
            endpoint: format!("http://127.0.0.1:{}", address.port()),
            bucket: bucket.to_owned(),
            accesses,
            task,
        })
    }

    fn accesses(&self) -> usize {
        self.accesses.load(Ordering::SeqCst)
    }
}

#[tokio::test]
#[ignore = "requires isolated postgres and redis services"]
async fn s3_pinned_source_streams_same_origin() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = Box::pin(async {
        let bytes: &[u8] = b"%PDF-1.7\nIRG-456 pinned revision source\n";
        let admission = request(&fixture, "s3-pinned", bytes).await?;
        let bundle = admission_repository::admit_content_with_failpoint(
            &fixture.state.persistence.postgres,
            &admission,
            None,
        )
        .await?
        .into_bundle();
        let storage_key = bundle
            .revision
            .as_ref()
            .context("admitted revision")?
            .storage_key
            .clone()
            .context("admitted revision storage key")?;
        let revision_id = publish(&fixture, &bundle, "IRG-456 pinned revision source").await?;
        let document_id = bundle.document.id;
        let auth = auth(&fixture).await?;

        let stub =
            LoopbackS3Source::spawn("canonical-read-visibility", &storage_key, bytes).await?;
        // The fixture normally uses a filesystem backend; this download runs
        // against a local S3-shaped backend with synthetic values only.
        let mut storage_settings = fixture.state.settings.clone();
        storage_settings.content_storage_provider = "s3".to_owned();
        storage_settings.content_storage_topology = "shared_cluster".to_owned();
        storage_settings.content_storage_key_prefix = String::new();
        storage_settings.content_storage_s3_endpoint = Some(stub.endpoint.clone());
        storage_settings.content_storage_s3_bucket = Some(stub.bucket.clone());
        storage_settings.content_storage_s3_region = Some("us-east-1".to_owned());
        storage_settings.content_storage_s3_access_key_id =
            Some(Uuid::now_v7().simple().to_string());
        storage_settings.content_storage_s3_secret_access_key =
            Some(Uuid::now_v7().simple().to_string());
        storage_settings.content_storage_s3_session_token = None;
        storage_settings.content_storage_s3_force_path_style = true;
        let mut state = fixture.state.clone();
        state.content_storage = ContentStorageService::from_settings(&storage_settings)?;
        state.settings = storage_settings;

        let before = stub.accesses();
        let response = Box::pin(download_document_source(
            auth.clone(),
            State(state.clone()),
            Path(document_id),
            Query(SourceDownloadQuery { revision_id: Some(revision_id), representation: None }),
        ))
        .await
        .context("authorized exact revision must stream its original bytes")?;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "source download must not redirect the browser to the object backend"
        );
        assert!(
            response.headers().get(header::LOCATION).is_none(),
            "same-origin source stream must not carry a Location header"
        );
        assert_eq!(response.headers()[header::CONTENT_TYPE], "text/plain");
        let disposition = response.headers()[header::CONTENT_DISPOSITION].to_str()?;
        assert!(
            disposition.starts_with("attachment;"),
            "download must stay an attachment: {disposition}"
        );
        assert!(
            disposition.contains("read-family.txt"),
            "attachment must keep the source file name: {disposition}"
        );
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024).await?;
        assert_eq!(body.as_ref(), bytes, "streamed bytes must equal the pinned revision source");
        assert_eq!(stub.accesses(), before + 1, "the handler must fetch the pinned object once");

        let before_stale = stub.accesses();
        let stale = Box::pin(download_document_source(
            auth.clone(),
            State(state.clone()),
            Path(document_id),
            Query(SourceDownloadQuery { revision_id: Some(Uuid::now_v7()), representation: None }),
        ))
        .await;
        assert_eq!(
            stale.expect_err("a stale exact revision must be refused").into_response().status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            stub.accesses(),
            before_stale,
            "a refused revision must not reach object storage"
        );

        let denied = crate::iam_token_support::scoped_workspace_auth(
            auth.principal_id,
            fixture.workspace_id,
            &[],
        );
        let before_denied = stub.accesses();
        let denied_response = Box::pin(download_document_source(
            denied,
            State(state),
            Path(document_id),
            Query(SourceDownloadQuery { revision_id: Some(revision_id), representation: None }),
        ))
        .await;
        let denied_status = denied_response
            .expect_err("a principal without document read must be refused")
            .into_response()
            .status();
        assert_eq!(denied_status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            stub.accesses(),
            before_denied,
            "a refused caller must not reach object storage"
        );
        Ok(())
    })
    .await;
    fixture.cleanup().await?;
    result
}

async fn mcp_read(
    fixture: &ContentLifecycleFixture,
    auth: &AuthContext,
    document_id: Uuid,
    window: Option<(Uuid, usize, usize)>,
) -> Result<serde_json::Value> {
    let initialize = Request::post("/v1/mcp/diagnostics").header("content-type", "application/json")
        .body(Body::from(serde_json::json!({"jsonrpc":"2.0","id":"init","method":"initialize",
            "params":{"protocolVersion":MCP_PROTOCOL_VERSION,"capabilities":{},"clientInfo":{"name":"canonical-read","version":"1"}}}).to_string()))?;
    let initialized =
        handle_diagnostics_jsonrpc(auth.clone(), State(fixture.state.clone()), initialize).await;
    assert_eq!(initialized.status(), StatusCode::OK);
    let session = if let Some(header) = initialized.headers().get(MCP_SESSION_HEADER) {
        header.to_str()?.to_owned()
    } else {
        let bytes = axum::body::to_bytes(initialized.into_body(), 16 * 1024).await?;
        let payload: serde_json::Value = serde_json::from_slice(&bytes)?;
        anyhow::bail!("native MCP initialization returned no session: {:?}", payload.get("error"));
    };
    let arguments = match window {
        Some((revision_id, start, length)) => serde_json::json!({
            "documentId": document_id, "expectedRevisionId": revision_id,
            "mode": "excerpt", "startOffset": start, "length": length
        }),
        None => serde_json::json!({"documentId": document_id, "mode": "full"}),
    };
    let call = Request::post("/v1/mcp/diagnostics")
        .header("content-type", "application/json")
        .header(MCP_PROTOCOL_HEADER, MCP_PROTOCOL_VERSION)
        .header(MCP_SESSION_HEADER, session)
        .body(Body::from(
            serde_json::json!({"jsonrpc":"2.0","id":"read","method":"tools/call",
             "params":{"name":"read_document","arguments":arguments}})
            .to_string(),
        ))?;
    let response =
        handle_diagnostics_jsonrpc(auth.clone(), State(fixture.state.clone()), call).await;
    serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 128 * 1024).await?)
        .context("MCP response")
}

#[cfg(feature = "test-support")]
#[tokio::test]
#[ignore = "requires isolated postgres and redis services"]
async fn native_document_read_preserves_canonical_offsets_for_semantic_preparation() -> Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_test_writer()
        .try_init();
    let fixture = ContentLifecycleFixture::create().await?;
    let result = Box::pin(async {
        use ironrag_contracts::assistant::semantic_verification::{
            SemanticEvidenceScope, SemanticSourceLocator,
        };

        let canonical = "\nβ🙂Разрешено.\n";
        let a = admission_repository::admit_content_with_failpoint(
            &fixture.state.persistence.postgres,
            &request(&fixture, "canonical-offsets", canonical.as_bytes()).await?,
            None,
        )
        .await?
        .into_bundle();
        let revision_id = publish(&fixture, &a, canonical).await?;
        let (execution_id, _, bundle_id) =
            cached_execution(&fixture, Some(revision_id), None).await?;
        let auth = auth(&fixture).await?;
        let response = mcp_read(&fixture, &auth, a.document.id, None).await?;
        let native =
            response.pointer("/result/structuredContent").context("native read payload")?.clone();
        assert_eq!(native["content"], canonical);
        assert_eq!(native["sliceStartOffset"], 0);
        assert_eq!(native["sliceEndOffset"], canonical.chars().count());
        assert_eq!(native["totalContentLength"], canonical.chars().count());
        let report = fixture
            .state
            .application_services
            .query
            .semantic_report_from_native_read_for_test(&fixture.state, execution_id, native)
            .await?;
        let complete = report
            .sources
            .iter()
            .find(|source| source.scope == SemanticEvidenceScope::CompleteDocument)
            .context("actual full canonical scope")?;
        assert_eq!(complete.text, canonical);
        assert_eq!(complete.document_revision_id, revision_id);

        let response = mcp_read(&fixture, &auth, a.document.id, Some((revision_id, 2, 4))).await?;
        let native = response
            .pointer("/result/structuredContent")
            .context("native excerpt payload")?
            .clone();
        assert_eq!(native["content"], "🙂Раз");
        let report = fixture
            .state
            .application_services
            .query
            .semantic_report_from_native_read_for_test(&fixture.state, execution_id, native)
            .await?;
        let semantic_source_id = report
            .sources
            .iter()
            .find(|source| {
                source.locator == (SemanticSourceLocator::DocumentSlice { start: 3, end: 13 })
            })
            .context("semantic window has UTF-8 byte coordinates")?
            .source_id
            .clone();
        let window = serde_json::json!({
            "documentId": a.document.id,
            "revisionId": revision_id,
            "documentTitle": "Canonical offsets",
            "sliceStartOffset": 2,
            "sliceEndOffset": 6,
            "excerpt": "🙂Раз",
            "rank": 1,
            "sourceAccess": {"kind": "stored_document", "href": "/outdated-source"}
        });
        let mut wrong_text = window.clone();
        wrong_text["sliceStartOffset"] = serde_json::json!(1);
        wrong_text["sliceEndOffset"] = serde_json::json!(2);
        wrong_text["excerpt"] = serde_json::json!("я");
        let pg = &fixture.state.persistence.postgres;
        sqlx::query(
            "update knowledge_context_bundle set assembly_diagnostics=$1, candidate_summary=$2
             where bundle_id=$3",
        )
        .bind(serde_json::json!({
            "assistantGrounding": {"documentReferences": [window.clone(), wrong_text, window]}
        }))
        .bind(
            serde_json::json!({"answerDisposition":"non_terminal", "semanticVerification":report}),
        )
        .bind(bundle_id)
        .execute(pg)
        .await?;
        let detail = fixture
            .state
            .application_services
            .query
            .get_execution(&fixture.state, execution_id)
            .await
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;

        let [reference] = detail.document_window_references.as_slice() else {
            anyhow::bail!("expected exactly one proven character window");
        };
        assert_eq!(reference.document_id, a.document.id);
        assert_eq!(reference.revision_id, revision_id);
        assert_eq!((reference.slice_start_offset, reference.slice_end_offset), (2, 6));
        assert_eq!(reference.excerpt, "🙂Раз");
        assert_eq!(reference.semantic_source_id.as_deref(), Some(semantic_source_id.as_str()));
        assert!(reference.source_access.is_none(), "must not replay the outdated source path");
        let block_ids: Vec<Uuid> = sqlx::query_scalar(
            "select block_id from knowledge_structured_block where revision_id=$1",
        )
        .bind(revision_id)
        .fetch_all(pg)
        .await?;
        assert!(
            detail
                .prepared_segment_references
                .iter()
                .all(|block| block_ids.contains(&block.segment_id))
        );
        Ok(())
    })
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires isolated postgres and redis services"]
async fn canonical_read_family_denies_old_a_with_preaccepted_b_and_permits_bound_c() -> Result<()> {
    let fixture = ContentLifecycleFixture::create().await?;
    let result = Box::pin(async {
        let pg = &fixture.state.persistence.postgres;
        let a = admission_repository::admit_content_with_failpoint(
            pg,
            &request(&fixture, "restricted-a", b"restricted A bytes").await?,
            None,
        )
        .await?
        .into_bundle();
        let document_id = a.document.id;
        let a_id = publish(&fixture, &a, "restricted A bytes").await?;
        let auth = auth(&fixture).await?;
        let source = |revision_id| SourceDownloadQuery { revision_id, representation: None };
        let initial = Box::pin(download_document_source(
            auth.clone(),
            State(fixture.state.clone()),
            Path(document_id),
            Query(source(Some(a_id))),
        ))
        .await?;
        assert_eq!(
            axum::body::to_bytes(initial.into_body(), 128 * 1024).await?.as_ref(),
            b"restricted A bytes"
        );
        let initial_mcp = mcp_read(&fixture, &auth, document_id, None).await?;
        assert_ne!(initial_mcp["result"]["isError"], true, "{initial_mcp}");
        assert_eq!(initial_mcp["result"]["structuredContent"]["content"], "restricted A bytes");

        let mut b_request = request(&fixture, "preaccepted-b", b"pending B bytes").await?;
        b_request.operation_kind = "edit".to_owned();
        b_request.target = ContentAdmissionTarget::Existing { document_id };
        b_request.revision.as_mut().context("B")?.content_source_kind = "edit".to_owned();
        let b = admission_repository::admit_content_with_failpoint(pg, &b_request, None)
            .await?
            .into_bundle();
        let b_id = b.revision.as_ref().context("B revision")?.id;
        let mut c_request = request(&fixture, "published-c", b"public C bytes").await?;
        c_request.operation_kind = "replace".to_owned();
        c_request.target = ContentAdmissionTarget::Existing { document_id };
        c_request.revision.as_mut().context("C")?.content_source_kind = "replace".to_owned();
        c_request.revision.as_mut().context("C")?.replacement.file_name = "safe-c.txt".to_owned();
        let intent = admission_repository::admit_visibility_intent_with_failpoint(
            pg,
            &VisibilityAdmissionRequest {
                workspace_id: fixture.workspace_id,
                library_id: fixture.library_id,
                document_id,
                requested_by_principal_id: None,
                request_surface: "rest".to_owned(),
                intent: CreateVisibilityIntentRequest {
                    idempotency_key: "read-denial".to_owned(),
                    source_identity: "canonical-read-source".to_owned(),
                    materialization_token: None,
                    replacement: c_request
                        .revision
                        .as_ref()
                        .context("C replacement")?
                        .replacement
                        .clone(),
                },
            },
            None,
        )
        .await?
        .into_bundle();
        assert_eq!(
            content_fingerprint_repository::get_current_revision_id(pg, document_id).await?,
            None
        );
        let metadata = Box::pin(content::get_document_by_external_key(
            auth.clone(),
            State(fixture.state.clone()),
            Path(fixture.library_id),
            Query(content::ExternalKeyQuery { external_key: "restricted-a".to_owned() }),
        ))
        .await?
        .0;
        assert_eq!(metadata.id, document_id);
        assert_eq!(metadata.visibility_intent_id, Some(intent.receipt.visibility_intent_id));
        assert_eq!(metadata.readable_revision_id, None);
        for selected in [None, Some(a_id), Some(b_id)] {
            let response = Box::pin(download_document_source(
                auth.clone(),
                State(fixture.state.clone()),
                Path(document_id),
                Query(source(selected)),
            ))
            .await;
            assert_eq!(
                response.expect_err("old source must be denied").into_response().status(),
                StatusCode::NOT_FOUND
            );
        }
        assert!(
            content::get_document(auth.clone(), State(fixture.state.clone()), Path(document_id))
                .await
                .is_err()
        );
        assert!(
            content::get_document_head(
                auth.clone(),
                State(fixture.state.clone()),
                Path(document_id)
            )
            .await
            .is_err()
        );
        assert!(
            content::list_revisions(auth.clone(), State(fixture.state.clone()), Path(document_id))
                .await?
                .0
                .is_empty()
        );
        assert!(
            content::list_chunks(
                auth.clone(),
                State(fixture.state.clone()),
                Query(serde_json::from_value(serde_json::json!({"documentId":document_id}))?)
            )
            .await
            .is_err()
        );
        assert!(
            content::get_document_prepared_segments(
                auth.clone(),
                State(fixture.state.clone()),
                Path(document_id),
                Query(serde_json::from_value(serde_json::json!({}))?)
            )
            .await
            .is_err()
        );
        assert!(
            content::get_document_technical_facts(
                auth.clone(),
                State(fixture.state.clone()),
                Path(document_id),
                Query(serde_json::from_value(serde_json::json!({}))?)
            )
            .await
            .is_err()
        );
        let hidden = mcp_read(&fixture, &auth, document_id, None).await?;
        assert_eq!(hidden["result"]["isError"], true, "{hidden}");
        assert!(!hidden.to_string().contains("restricted A bytes"));
        assert!(
            content_metadata_search_repository::search_document_metadata_rows(
                pg,
                fixture.library_id,
                "restricted-a",
                10
            )
            .await?
            .is_empty()
        );

        // Reader fixtures seed successful-but-invisible B independently of the
        // publication-writer suite. No head or projection is promoted here.
        sqlx::query(
            "update content_mutation set mutation_state='applied',completed_at=now() where id=$1",
        )
        .bind(b.mutation.id)
        .execute(pg)
        .await?;
        sqlx::query("update content_mutation_item set item_state='applied' where id=$1")
            .bind(b.item.as_ref().context("B item")?.id)
            .execute(pg)
            .await?;
        assert_eq!(
            content_fingerprint_repository::get_current_revision_id(pg, document_id).await?,
            None
        );
        c_request.revision.as_mut().context("bound C")?.visibility_intent_id =
            Some(intent.receipt.visibility_intent_id);
        let c = admission_repository::admit_content_with_failpoint(pg, &c_request, None)
            .await?
            .into_bundle();
        let c_id = publish(&fixture, &c, "public C bytes").await?;
        for selected in [None, Some(c_id)] {
            let response = Box::pin(download_document_source(
                auth.clone(),
                State(fixture.state.clone()),
                Path(document_id),
                Query(source(selected)),
            ))
            .await?;
            assert!(response.headers()["content-disposition"].to_str()?.contains("safe-c.txt"));
            assert_eq!(
                axum::body::to_bytes(response.into_body(), 128 * 1024).await?.as_ref(),
                b"public C bytes"
            );
        }
        assert!(
            Box::pin(download_document_source(
                auth.clone(),
                State(fixture.state.clone()),
                Path(document_id),
                Query(source(Some(a_id)))
            ))
            .await
            .is_err()
        );
        let public = mcp_read(&fixture, &auth, document_id, None).await?;
        assert_ne!(public["result"]["isError"], true, "{public}");
        assert_eq!(public["result"]["structuredContent"]["content"], "public C bytes");
        assert_eq!(
            public["result"]["structuredContent"]["latestRevisionId"],
            serde_json::json!(c_id)
        );
        assert!(!public.to_string().contains("restricted A bytes"));
        assert!(
            content::get_document(auth.clone(), State(fixture.state.clone()), Path(document_id))
                .await
                .is_ok()
        );
        assert!(
            content::get_document_head(
                auth.clone(),
                State(fixture.state.clone()),
                Path(document_id)
            )
            .await
            .is_ok()
        );
        let revisions =
            content::list_revisions(auth.clone(), State(fixture.state.clone()), Path(document_id))
                .await?;
        assert_eq!(revisions.0.len(), 1);
        assert_eq!(revisions.0[0].id, c_id);
        assert!(
            content_metadata_search_repository::search_document_metadata_rows(
                pg,
                fixture.library_id,
                "read-family.txt",
                10
            )
            .await?
            .is_empty()
        );
        assert_eq!(
            content_metadata_search_repository::search_document_metadata_rows(
                pg,
                fixture.library_id,
                "safe-c.txt",
                10
            )
            .await?
            .len(),
            1
        );
        sqlx::query(
            "update content_document set source_file_name='restricted-renamed-a.txt' where id=$1",
        )
        .bind(document_id)
        .execute(pg)
        .await?;
        let download = Box::pin(download_document_source(
            auth.clone(),
            State(fixture.state.clone()),
            Path(document_id),
            Query(SourceDownloadQuery { revision_id: Some(c_id), representation: None }),
        ))
        .await?;
        assert_eq!(
            download.headers()[header::CONTENT_DISPOSITION],
            "attachment; filename=\"safe-c.txt\""
        );
        assert!(
            content_metadata_search_repository::search_document_metadata_rows(
                pg,
                fixture.library_id,
                "restricted-renamed-a.txt",
                10
            )
            .await?
            .is_empty()
        );
        let patch = content::patch_document_metadata(
            auth.clone(),
            State(fixture.state.clone()),
            Path(document_id),
            axum::Json(serde_json::from_value(
                serde_json::json!({"documentHint":"changed protected metadata"}),
            )?),
        )
        .await;
        assert_eq!(
            patch
                .expect_err("protected metadata cannot rewrite its admitted descriptor")
                .into_response()
                .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            content_fingerprint_repository::get_current_revision_id(pg, document_id).await?,
            Some(c_id)
        );
        let chunks = content::list_chunks(
            auth.clone(),
            State(fixture.state.clone()),
            Query(serde_json::from_value(serde_json::json!({"documentId":document_id}))?),
        )
        .await?;
        assert_eq!(chunks.0.len(), 1);
        let chunks_json = serde_json::to_string(&chunks.0)?;
        assert!(chunks_json.contains("public C bytes"));
        assert!(!chunks_json.contains("restricted A bytes"));
        assert!(
            content::get_document_prepared_segments(
                auth.clone(),
                State(fixture.state.clone()),
                Path(document_id),
                Query(serde_json::from_value(serde_json::json!({}))?)
            )
            .await
            .is_ok()
        );
        assert!(
            content::get_document_technical_facts(
                auth,
                State(fixture.state.clone()),
                Path(document_id),
                Query(serde_json::from_value(serde_json::json!({}))?)
            )
            .await
            .is_ok()
        );
        Ok(())
    })
    .await;
    fixture.cleanup().await?;
    result
}

#[tokio::test]
#[ignore = "requires isolated postgres and redis services"]
async fn canonical_cache_revalidates_all_sources_after_deterministic_intent_barrier() -> Result<()>
{
    use ironrag_backend::infra::repositories::{
        catalog_repository, query_repository, query_result_cache_repository,
    };
    let fixture = ContentLifecycleFixture::create().await?;
    let result = Box::pin(async {
        let pg = &fixture.state.persistence.postgres;
        let a = admission_repository::admit_content_with_failpoint(
            pg,
            &request(&fixture, "cached-a", b"restricted A bytes").await?,
            None,
        )
        .await?
        .into_bundle();
        let a_id = publish(&fixture, &a, "restricted A bytes").await?;
        let (execution_id, conversation_id, _bundle_id) =
            cached_execution(&fixture, Some(a_id), None).await?;
        let auth = auth(&fixture).await?;
        assert!(
            ironrag_backend::interfaces::http::query::get_execution(
                auth.clone(),
                State(fixture.state.clone()),
                Path(execution_id)
            )
            .await
            .is_ok()
        );
        assert!(
            query_result_cache_repository::execution_sources_are_current(
                pg,
                execution_id,
                fixture.workspace_id,
                fixture.library_id
            )
            .await?
        );
        let request_turn = query_repository::create_turn(
            pg,
            &query_repository::NewQueryTurn {
                conversation_id,
                turn_kind: "user",
                author_principal_id: None,
                content_text: "replay",
                execution_id: None,
            },
        )
        .await?;
        let generation =
            catalog_repository::get_library_source_truth_version(pg, fixture.library_id).await?;
        let cache_key = "canonical-read-cache";
        query_result_cache_repository::upsert_query_result_cache_winner(
            pg,
            &query_result_cache_repository::UpsertQueryResultCacheInput {
                cache_key,
                workspace_id: fixture.workspace_id,
                library_id: fixture.library_id,
                source_execution_id: execution_id,
                expected_source_truth_version: generation,
                readable_content_fingerprint: "canonical",
                graph_projection_version: 1,
                graph_topology_generation: 1,
                binding_fingerprint: "provider-free",
                ttl_seconds: 300,
            },
        )
        .await?
        .context("cache winner")?;
        let replay = query_result_cache_repository::CreateQueryExecutionReplayInput {
            workspace_id: fixture.workspace_id,
            library_id: fixture.library_id,
            conversation_id,
            request_turn_id: request_turn.id,
            source_execution_id: execution_id,
            expected_source_truth_version: generation,
            cache_key,
            ttl_seconds: 300,
        };
        assert!(
            query_result_cache_repository::create_query_execution_replay(pg, &replay)
                .await?
                .is_some()
        );

        let replacement = request(&fixture, "cached-c", b"public C bytes").await?;
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let reader_pg = pg.clone();
        let reader_barrier = barrier.clone();
        let workspace_id = fixture.workspace_id;
        let library_id = fixture.library_id;
        let reader = tokio::spawn(async move {
            let before = query_result_cache_repository::execution_sources_are_current(
                &reader_pg,
                execution_id,
                workspace_id,
                library_id,
            )
            .await?;
            reader_barrier.wait().await;
            reader_barrier.wait().await;
            let after = query_result_cache_repository::execution_sources_are_current(
                &reader_pg,
                execution_id,
                workspace_id,
                library_id,
            )
            .await?;
            Ok::<_, sqlx::Error>((before, after))
        });
        barrier.wait().await;
        let admission = admission_repository::admit_visibility_intent_with_failpoint(
            pg,
            &VisibilityAdmissionRequest {
                workspace_id,
                library_id,
                document_id: a.document.id,
                requested_by_principal_id: None,
                request_surface: "rest".to_owned(),
                intent: CreateVisibilityIntentRequest {
                    idempotency_key: "cache-denial".to_owned(),
                    source_identity: "canonical-read-source".to_owned(),
                    materialization_token: None,
                    replacement: replacement
                        .revision
                        .as_ref()
                        .context("replacement")?
                        .replacement
                        .clone(),
                },
            },
            None,
        )
        .await;
        barrier.wait().await;
        admission?;
        assert_eq!(
            reader.await??,
            (true, false),
            "late cache reader must revalidate membership, not reuse its first snapshot"
        );
        // Refresh the row and deliberately use the current generation: freshness
        // and a matching cache key must not substitute for source membership.
        sqlx::query("update query_result_cache set updated_at=now() where cache_key=$1")
            .bind(cache_key)
            .execute(pg)
            .await?;
        let mut fresh = replay;
        fresh.expected_source_truth_version =
            catalog_repository::get_library_source_truth_version(pg, library_id).await?;
        assert!(
            query_result_cache_repository::create_query_execution_replay(pg, &fresh)
                .await?
                .is_none()
        );
        assert!(
            fixture
                .state
                .application_services
                .query
                .get_execution(&fixture.state, execution_id)
                .await
                .is_err()
        );
        let denied = ironrag_backend::interfaces::http::query::get_execution(
            auth,
            State(fixture.state.clone()),
            Path(execution_id),
        )
        .await;
        assert_eq!(
            denied.expect_err("cached HTTP answer must be denied").into_response().status(),
            StatusCode::NOT_FOUND
        );
        Ok(())
    })
    .await;
    fixture.cleanup().await?;
    result
}
