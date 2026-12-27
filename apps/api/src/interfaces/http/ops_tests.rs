use crate::{
    domains::{
        content::EnrichmentScope,
        ops::{
            OpsAsyncOperation, OpsAsyncOperationProgress, OpsAsyncOperationStatus,
            OpsFailureDisposition, OpsLibraryState, OpsLibraryWarning,
        },
    },
    infra::repositories::{
        admission_repository, content_mutation_repository::ContentMutationAdmissionIdentityRow,
    },
    interfaces::http::ops::{
        AsyncOperationDetailResponse, RevisionAdmissionResponse, build_attention_items_bounded,
        map_attention_item, revision_admission_from_identity, revision_admission_subject,
    },
};

use ironrag_contracts::{
    documents::{DocumentReadiness, DocumentStatus, DocumentSummary},
    graph::{GraphStatus, GraphSurface},
};
use serde_json::json;
use uuid::Uuid;

#[test]
fn async_operation_serializes_using_expected_camel_case_fields() -> Result<(), serde_json::Error> {
    let operation = OpsAsyncOperation {
        id: Uuid::now_v7(),
        workspace_id: Uuid::now_v7(),
        library_id: Some(Uuid::now_v7()),
        operation_kind: "content_mutation".to_string(),
        status: OpsAsyncOperationStatus::Ready,
        surface_kind: Some("rest".to_string()),
        subject_kind: Some("content_mutation".to_string()),
        subject_id: Some(Uuid::now_v7()),
        parent_async_operation_id: None,
        failure_code: None,
        failure_disposition: Some(OpsFailureDisposition::ContentUnsupported),
        created_at: ironrag_contracts::Timestamp::now(),
        completed_at: Some(ironrag_contracts::Timestamp::now()),
        result_json: Some(json!({ "blobsRestored": 0 })),
    };

    let serialized = serde_json::to_value(&operation)?;

    assert!(serialized.get("completedAt").is_some());
    assert!(serialized.get("completed_at").is_none());
    assert_eq!(serialized.get("status"), Some(&json!("ready")));
    // The connector consumes exactly this field; its wire value and casing are
    // part of the contract, so assert the JSON, not a Rust-side helper.
    assert_eq!(serialized.get("failureDisposition"), Some(&json!("content_unsupported")));
    assert!(serialized.get("failure_disposition").is_none());
    // The result payload rides on the same envelope, under the same casing.
    assert_eq!(serialized.get("resultJson"), Some(&json!({ "blobsRestored": 0 })));
    assert!(serialized.get("result_json").is_none());
    Ok(())
}

#[test]
fn get_async_operation_response_serializes_failure_disposition_as_camel_case()
-> Result<(), serde_json::Error> {
    // This is the exact body `GET /v1/ops/operations/{operationId}` returns:
    // the operation is flattened into the response, so the field the connector
    // reads lives at the top level with camelCase keys.
    let response = AsyncOperationDetailResponse {
        operation: OpsAsyncOperation {
            id: Uuid::now_v7(),
            workspace_id: Uuid::now_v7(),
            library_id: Some(Uuid::now_v7()),
            operation_kind: "content_mutation".to_string(),
            status: OpsAsyncOperationStatus::Failed,
            surface_kind: Some("rest".to_string()),
            subject_kind: Some("content_mutation".to_string()),
            subject_id: Some(Uuid::now_v7()),
            parent_async_operation_id: None,
            failure_code: Some("upload_extraction_failed".to_string()),
            failure_disposition: Some(OpsFailureDisposition::ContentUnsupported),
            created_at: ironrag_contracts::Timestamp::now(),
            completed_at: Some(ironrag_contracts::Timestamp::now()),
            result_json: None,
        },
        progress: OpsAsyncOperationProgress { total: 0, completed: 0, failed: 0, in_flight: 0 },
        revision_admission: None,
    };

    let serialized = serde_json::to_value(&response)?;

    assert_eq!(serialized.get("failureDisposition"), Some(&json!("content_unsupported")));
    assert!(
        serialized.get("revisionAdmission").is_none(),
        "an operation without recorded evidence must not grow the field",
    );
    assert_eq!(serialized.get("failureCode"), Some(&json!("upload_extraction_failed")));
    Ok(())
}

#[test]
fn async_operation_without_terminal_proof_serializes_null_failure_disposition()
-> Result<(), serde_json::Error> {
    let operation = OpsAsyncOperation {
        id: Uuid::now_v7(),
        workspace_id: Uuid::now_v7(),
        library_id: None,
        operation_kind: "delete_library".to_string(),
        status: OpsAsyncOperationStatus::Failed,
        surface_kind: Some("rest".to_string()),
        subject_kind: Some("library".to_string()),
        subject_id: Some(Uuid::now_v7()),
        parent_async_operation_id: None,
        failure_code: Some("library_deleting".to_string()),
        failure_disposition: None,
        created_at: ironrag_contracts::Timestamp::now(),
        completed_at: Some(ironrag_contracts::Timestamp::now()),
        result_json: None,
    };

    let serialized = serde_json::to_value(&operation)?;

    assert_eq!(serialized.get("failureDisposition"), Some(&serde_json::Value::Null));
    assert_eq!(serialized.get("failureCode"), Some(&json!("library_deleting")));
    Ok(())
}

#[test]
fn unknown_failure_disposition_is_surfaced_as_absent_in_a_successful_read() {
    // A value this binary does not know — written by a newer binary or by hand
    // — must not turn the whole operation read into a 500. The row-to-domain
    // mapping keeps the response shape and reports no terminal disposition.
    let operation = crate::services::ops::service::map_async_operation_row(
        crate::infra::repositories::ops_repository::OpsAsyncOperationRow {
            id: Uuid::now_v7(),
            workspace_id: Uuid::now_v7(),
            library_id: Some(Uuid::now_v7()),
            operation_kind: "content_mutation".to_string(),
            surface_kind: "rest".to_string(),
            status: "failed".to_string(),
            subject_kind: "content_mutation".to_string(),
            subject_id: Some(Uuid::now_v7()),
            parent_async_operation_id: None,
            created_at: ironrag_contracts::Timestamp::now(),
            completed_at: Some(ironrag_contracts::Timestamp::now()),
            failure_code: Some("future_code".to_string()),
            failure_disposition: Some("future_value".to_string()),
            result_json: None,
        },
    )
    .expect("an unknown failure disposition must not fail the read");
    assert_eq!(operation.failure_disposition, None);
}

fn ops_state(overrides: impl FnOnce(&mut OpsLibraryState)) -> OpsLibraryState {
    let mut state = OpsLibraryState {
        library_id: Uuid::now_v7(),
        queue_depth: 0,
        running_attempts: 0,
        readable_document_count: 0,
        failed_document_count: 0,
        degraded_state: "ready".to_string(),
        latest_knowledge_generation_id: None,
        knowledge_generation_state: None,
        last_recomputed_at: ironrag_contracts::Timestamp::now(),
    };
    overrides(&mut state);
    state
}

fn graph_surface(overrides: impl FnOnce(&mut GraphSurface)) -> GraphSurface {
    let mut graph = GraphSurface {
        library_id: Uuid::now_v7(),
        status: GraphStatus::Ready,
        convergence_status: None,
        warning: None,
        node_count: 0,
        relation_count: 0,
        edge_count: 0,
        graph_ready_document_count: 0,
        graph_sparse_document_count: 0,
        typed_fact_document_count: 0,
        updated_at: Some(ironrag_contracts::Timestamp::now()),
        nodes: Vec::new(),
        edges: Vec::new(),
        readiness_summary: None,
    };
    overrides(&mut graph);
    graph
}

#[test]
fn dashboard_graph_preserves_generation_and_distinguishes_snapshot_from_read_time() {
    use crate::{
        domains::knowledge::KnowledgeLibrarySummary,
        infra::knowledge_rows::KnowledgeLibraryGenerationRow,
        services::knowledge::service::map_library_generation_row,
    };

    let library_id = Uuid::now_v7();
    let generation_at = ironrag_contracts::Timestamp::UNIX_EPOCH;
    let published_at = generation_at + time::SignedDuration::minutes(1);
    let mut summary = KnowledgeLibrarySummary {
        library_id,
        document_counts_by_status: Default::default(),
        graph_status: GraphStatus::Empty,
        graph_updated_at: None,
        node_count: 0,
        edge_count: 0,
        relation_count: 0,
        graph_ready_document_count: 0,
        graph_sparse_document_count: 0,
        typed_fact_document_count: 0,
        updated_at: published_at + time::SignedDuration::minutes(1),
        latest_generation: None,
    };
    let empty = super::map_graph_surface(summary.clone(), None);
    assert_eq!(empty.updated_at, None);
    assert_eq!(empty.readiness_summary.expect("coverage").latest_generation, None);

    for (number, state, expected) in
        [(0, "degraded", Some("degraded")), (7, "ready", None), (8, "degraded", Some("degraded"))]
    {
        let id = Uuid::now_v7();
        let generation = map_library_generation_row(KnowledgeLibraryGenerationRow {
            generation_id: id,
            workspace_id: Uuid::now_v7(),
            library_id,
            active_text_generation: 7,
            active_vector_generation: if state == "ready" { number } else { 0 },
            active_graph_generation: number,
            degraded_state: state.into(),
            updated_at: generation_at,
        });
        let public = json!(generation);
        assert!(public.get("active_graph_generation").is_none());
        assert!(public.get("degraded_state").is_none());
        summary.latest_generation = Some(generation);
        if number > 0 {
            summary.graph_status = GraphStatus::Ready;
            summary.graph_updated_at = Some(published_at);
            summary.node_count = 4;
            summary.edge_count = 3;
            summary.relation_count = 2;
        }
        for _ in 0..2 {
            summary.updated_at += time::SignedDuration::minutes(1);
            let graph = super::map_graph_surface(summary.clone(), None);
            let counts = (graph.node_count, graph.edge_count, graph.relation_count);
            assert_eq!(counts, if number > 0 { (4, 3, 2) } else { (0, 0, 0) });
            assert_eq!(graph.updated_at, (number > 0).then_some(published_at));
            let readiness = graph.readiness_summary.expect("coverage");
            assert_eq!(readiness.updated_at, Some(summary.updated_at));
            let latest = readiness.latest_generation.expect("generation");
            assert_eq!(latest.generation_id, Some(id));
            assert_eq!(latest.active_graph_generation, number);
            assert_eq!(latest.degraded_state.as_deref(), expected);
            assert_eq!(latest.updated_at, Some(generation_at));
        }
    }
}

fn recent_document(overrides: impl FnOnce(&mut DocumentSummary)) -> DocumentSummary {
    let mut document = DocumentSummary {
        id: Uuid::now_v7(),
        workspace_id: Some(Uuid::now_v7()),
        library_id: Some(Uuid::now_v7()),
        file_name: Some("document.pdf".to_string()),
        file_type: Some("application/pdf".to_string()),
        file_size: Some(1024),
        uploaded_at: ironrag_contracts::Timestamp::now(),
        status: DocumentStatus::Failed,
        readiness: DocumentReadiness::Failed,
        stage_label: None,
        progress_percent: None,
        cost_usd: None,
        failure_message: None,
        can_retry: false,
        prepared_segment_count: None,
        technical_fact_count: None,
        source_format: None,
    };
    overrides(&mut document);
    document
}

fn warning(kind: &str, severity: &str) -> OpsLibraryWarning {
    OpsLibraryWarning {
        id: Uuid::now_v7(),
        library_id: Uuid::now_v7(),
        warning_kind: kind.to_string(),
        severity: severity.to_string(),
        created_at: ironrag_contracts::Timestamp::now(),
        resolved_at: None,
    }
}

#[test]
fn dashboard_attention_generated_items_link_to_their_recovery_actions() {
    let state = ops_state(|state| state.failed_document_count = 3);
    let graph = graph_surface(|graph| {
        graph.status = GraphStatus::Partial;
        graph.graph_sparse_document_count = 4;
    });
    let retryable_document = recent_document(|document| document.can_retry = true);
    let retryable_document_id = retryable_document.id;
    let recent = vec![retryable_document];

    let attention = build_attention_items_bounded(&state, &[], &graph, &recent);

    let expected = [
        (
            "failed_documents",
            "Failed documents need review",
            "Open the 3 failed documents, review each error, and retry processing or replace the source file."
                .to_string(),
            "/documents?status=failed".to_string(),
        ),
        (
            "graph_coverage_gap",
            "Graph coverage remains partial",
            "4 ready documents are missing graph coverage. Open them and reprocess the affected files."
                .to_string(),
            "/documents?status=graphgap".to_string(),
        ),
        (
            "retryable_document",
            "A document can be retried",
            "Open this document and retry its processing.".to_string(),
            format!("/documents?documentId={retryable_document_id}"),
        ),
    ];

    for (code, title, detail, route_path) in expected {
        let item = attention
            .iter()
            .find(|item| item.code == code)
            .unwrap_or_else(|| panic!("missing dashboard attention item {code}"));
        assert_eq!(item.title, title, "unexpected title for {code}");
        assert_eq!(item.detail, detail, "unexpected detail for {code}");
        assert_eq!(item.route_path, route_path, "unexpected route for {code}");
    }
}

#[test]
fn dashboard_attention_warning_items_link_to_their_recovery_actions() {
    let expected = [
        (
            "vector_index_gap",
            "warning",
            "Ready documents are missing their vectors",
            "Open the documents whose vectors are missing and reprocess them.",
            "/documents?status=vectorgap",
        ),
        (
            "queue_not_progressing",
            "error",
            "Ingest queue is not progressing",
            "Open the ingest queue and resume, retry, or cancel the jobs that are blocking progress.",
            "/admin/queue",
        ),
        (
            "failed_rebuilds",
            "error",
            "Recent rebuild failed",
            "Open failed documents, review the processing error, and retry or replace the affected file.",
            "/documents?status=failed",
        ),
        (
            "bundle_assembly_failures",
            "error",
            "Context bundle assembly failed",
            "Open the Assistant and retry the failed question. If it fails again, review the library AI configuration.",
            "/assistant",
        ),
        (
            "unknown_warning",
            "info",
            "Operator warning",
            "Open the document list and review the library for failed or stalled processing.",
            "/documents",
        ),
    ];

    for (kind, severity, title, detail, route_path) in expected {
        let item = map_attention_item(&warning(kind, severity));
        assert_eq!(item.code, kind, "unexpected code for {kind}");
        assert_eq!(item.title, title, "unexpected title for {kind}");
        assert_eq!(item.detail, detail, "unexpected detail for {kind}");
        assert_eq!(item.route_path, route_path, "unexpected route for {kind}");
    }
}

fn content_mutation_operation() -> OpsAsyncOperation {
    OpsAsyncOperation {
        id: Uuid::now_v7(),
        workspace_id: Uuid::now_v7(),
        library_id: Some(Uuid::now_v7()),
        operation_kind: "content_mutation".to_string(),
        status: OpsAsyncOperationStatus::Ready,
        surface_kind: Some("rest".to_string()),
        subject_kind: Some("content_mutation".to_string()),
        subject_id: Some(Uuid::now_v7()),
        parent_async_operation_id: None,
        failure_code: None,
        failure_disposition: None,
        created_at: ironrag_contracts::Timestamp::now(),
        completed_at: Some(ironrag_contracts::Timestamp::now()),
        result_json: None,
    }
}

fn replace_identity(
    operation: &OpsAsyncOperation,
    enrichment_scope: Option<&serde_json::Value>,
) -> serde_json::Value {
    let mut identity = json!({
        "workspaceId": operation.workspace_id,
        "libraryId": operation.library_id.expect("test operation targets a library"),
        "operationKind": "replace",
        "sourceIdentity": null,
        "materializationToken": null,
        "target": {"kind": "existing", "documentId": Uuid::now_v7()},
        "revision": {
            "contentSourceKind": "replace",
            "visibilityIntentId": null,
            "baseRevisionId": null,
        },
        "replacement": {
            "checksum": format!("sha256:{}", "a".repeat(64)),
            "byteSize": 14,
            "mimeType": "text/plain",
            "fileName": "generic.txt",
            "title": "Example",
            "languageCode": null,
            "sourceUri": null,
            "documentHint": null,
        },
    });
    if let Some(scope) = enrichment_scope {
        identity["enrichmentScope"] = scope.clone();
    }
    identity
}

fn admission_evidence(
    operation: &OpsAsyncOperation,
    enrichment_scope: Option<&serde_json::Value>,
) -> ContentMutationAdmissionIdentityRow {
    let identity = replace_identity(operation, enrichment_scope);
    let request_fingerprint =
        admission_repository::fingerprint(&identity).expect("test identity must be canonical");
    ContentMutationAdmissionIdentityRow {
        request_identity: Some(identity),
        request_fingerprint: Some(request_fingerprint),
    }
}

#[test]
fn revision_admission_keeps_an_absent_plan_distinct_from_an_explicit_full() {
    let operation = content_mutation_operation();

    let absent = revision_admission_from_identity(&operation, admission_evidence(&operation, None))
        .expect("a valid stored identity is evidence");
    assert_eq!(absent.enrichment_scope, None);

    let full = revision_admission_from_identity(
        &operation,
        admission_evidence(&operation, Some(&json!("full"))),
    )
    .expect("a valid stored identity is evidence");
    assert_eq!(full.enrichment_scope, Some(EnrichmentScope::Full));

    let bounded = revision_admission_from_identity(
        &operation,
        admission_evidence(&operation, Some(&json!("text_and_embedding"))),
    )
    .expect("a valid stored identity is evidence");
    assert_eq!(bounded.enrichment_scope, Some(EnrichmentScope::TextAndEmbedding));

    let serialized = serde_json::to_value(&absent).expect("response serializes");
    assert_eq!(
        serialized,
        json!({
            "requestFingerprint": absent.request_fingerprint,
            "enrichmentScope": null,
        })
    );
    let serialized_full = serde_json::to_value(&full).expect("response serializes");
    assert_eq!(serialized_full.get("enrichmentScope"), Some(&json!("full")));

    // The endpoint flattens the operation and adds the admission alongside
    // `progress`; the connector reads it at the top level under this exact key.
    let response = AsyncOperationDetailResponse {
        operation: operation.clone(),
        progress: OpsAsyncOperationProgress { total: 0, completed: 0, failed: 0, in_flight: 0 },
        revision_admission: Some(RevisionAdmissionResponse {
            request_fingerprint: absent.request_fingerprint.clone(),
            enrichment_scope: absent.enrichment_scope,
        }),
    };
    let serialized = serde_json::to_value(&response).expect("response serializes");
    assert_eq!(
        serialized.get("revisionAdmission"),
        Some(&json!({
            "requestFingerprint": absent.request_fingerprint,
            "enrichmentScope": null,
        }))
    );
}

#[test]
fn revision_admission_is_omitted_when_the_stored_proof_does_not_match() {
    let operation = content_mutation_operation();

    let mut mismatched = admission_evidence(&operation, Some(&json!("full")));
    mismatched.request_fingerprint = Some(format!("v1:sha256:{}", "0".repeat(64)));
    assert!(revision_admission_from_identity(&operation, mismatched).is_none());

    let mut empty = admission_evidence(&operation, None);
    empty.request_fingerprint = Some(String::new());
    assert!(revision_admission_from_identity(&operation, empty).is_none());

    let mut missing = admission_evidence(&operation, None);
    missing.request_fingerprint = None;
    assert!(revision_admission_from_identity(&operation, missing).is_none());

    let mut missing_identity = admission_evidence(&operation, None);
    missing_identity.request_identity = None;
    assert!(revision_admission_from_identity(&operation, missing_identity).is_none());

    let mut invalid_scope = admission_evidence(&operation, Some(&json!("full")));
    invalid_scope.request_identity.as_mut().expect("identity present")["enrichmentScope"] =
        json!("not_a_plan");
    assert!(revision_admission_from_identity(&operation, invalid_scope).is_none());
}

#[test]
fn revision_admission_is_queried_only_for_a_content_mutation_subject() {
    let operation = content_mutation_operation();
    assert_eq!(revision_admission_subject(&operation), operation.subject_id);

    let mut other_operation = content_mutation_operation();
    other_operation.operation_kind = "batch_delete_documents".to_string();
    assert!(revision_admission_subject(&other_operation).is_none());

    let mut other_subject = content_mutation_operation();
    other_subject.subject_kind = Some("library".to_string());
    assert!(revision_admission_subject(&other_subject).is_none());

    let mut missing_subject = content_mutation_operation();
    missing_subject.subject_id = None;
    assert!(revision_admission_subject(&missing_subject).is_none());
}
