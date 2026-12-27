use super::*;
use crate::infra::repositories::query_repository;
use crate::mcp_types::{McpWordCountResponse, McpWordCountWitness};
use ironrag_contracts::assistant::semantic_verification::WordCountDocument;
use std::collections::BTreeSet;

/// Canonical private identity of one count scope: the exact authenticated
/// principal plus the canonical MCP authorized-document scope for one library.
/// This is the only calculation used to record a portal binding and to decide
/// whether a stored count may still be read.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CountScopeBinding {
    principal_id: Uuid,
    scope_digest: String,
}

fn word_count_scope_digest(ids: Option<&[Uuid]>) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    match ids {
        None => hash.update([0]),
        Some(ids) => {
            hash.update([1]);
            let mut ids = ids.to_vec();
            ids.sort_unstable();
            ids.dedup();
            for id in ids {
                hash.update(id.as_bytes());
            }
        }
    }
    hex::encode(hash.finalize())
}

fn count_scope_binding(
    auth: &AuthContext,
    workspace_id: Uuid,
    library_id: Uuid,
) -> CountScopeBinding {
    let ids = super::super::catalog::document_inventory_scope(auth, workspace_id, library_id);
    CountScopeBinding {
        principal_id: auth.principal_id,
        scope_digest: word_count_scope_digest(ids.as_deref()),
    }
}

/// Compare a stored count scope against the caller's current exact authority.
/// A principal that still holds `query_run` but lost document/library read
/// access must not match, even when the stored digest was computed over an
/// empty granted-document set.
fn current_count_scope_matches(
    auth: &AuthContext,
    workspace_id: Uuid,
    library_id: Uuid,
    principal_id: Uuid,
    scope_digest: &str,
) -> bool {
    auth.has_document_or_library_read_scope_for_library(
        workspace_id,
        library_id,
        POLICY_MCP_MEMORY_READ,
    ) && {
        let current = count_scope_binding(auth, workspace_id, library_id);
        current.principal_id == principal_id && current.scope_digest == scope_digest
    }
}

async fn execution_count_scopes(
    state: &AppState,
    execution_ids: &[Uuid],
) -> Result<Vec<query_repository::QueryExecutionCountScopeRow>, ApiError> {
    query_repository::list_execution_count_scopes(&state.persistence.postgres, execution_ids)
        .await
        .map_err(|error| ApiError::internal_with_log(error, "count scope binding lookup failed"))
}

/// Prior count-derived prose cannot enter a new execution's unbound transcript.
pub(crate) async fn non_replayable_count_execution_ids(
    state: &AppState,
    execution_ids: &[Uuid],
) -> Result<BTreeSet<Uuid>, ApiError> {
    excluded_count_execution_ids(state, execution_ids, |_| false).await
}

/// One batch for an execution detail or a complete session, including bindings
/// inherited at child execution creation.
pub(crate) async fn hidden_count_execution_ids(
    auth: &AuthContext,
    state: &AppState,
    execution_ids: &[Uuid],
) -> Result<BTreeSet<Uuid>, ApiError> {
    excluded_count_execution_ids(state, execution_ids, |scope| {
        scope.principal_id.zip(scope.scope_digest.as_deref()).is_some_and(
            |(principal_id, digest)| {
                current_count_scope_matches(
                    auth,
                    scope.workspace_id,
                    scope.library_id,
                    principal_id,
                    digest,
                )
            },
        )
    })
    .await
}

async fn excluded_count_execution_ids(
    state: &AppState,
    execution_ids: &[Uuid],
    allow_bound: impl Fn(&query_repository::QueryExecutionCountScopeRow) -> bool,
) -> Result<BTreeSet<Uuid>, ApiError> {
    // A concurrent retention delete must not make already-read content unbound.
    let mut excluded = execution_ids.iter().copied().collect::<BTreeSet<_>>();
    for scope in execution_count_scopes(state, execution_ids).await? {
        if (scope.principal_id.is_none() && scope.scope_digest.is_none()) || allow_bound(&scope) {
            excluded.remove(&scope.execution_id);
        }
    }
    Ok(excluded)
}

pub(crate) async fn execution_count_scope_is_visible(
    auth: &AuthContext,
    state: &AppState,
    execution_id: Uuid,
) -> Result<bool, ApiError> {
    Ok(hidden_count_execution_ids(auth, state, &[execution_id]).await?.is_empty())
}

async fn record_execution_count_scope_binding(
    state: &AppState,
    execution_id: Uuid,
    workspace_id: Uuid,
    library_id: Uuid,
    binding: &CountScopeBinding,
) -> Result<(), ApiError> {
    use query_repository::CountScopeBindingWriteOutcome;
    match query_repository::record_execution_count_scope_binding(
        &state.persistence.postgres,
        execution_id,
        workspace_id,
        library_id,
        binding.principal_id,
        &binding.scope_digest,
    )
    .await
    .map_err(|error| ApiError::internal_with_log(error, "count scope binding failed"))?
    {
        CountScopeBindingWriteOutcome::Recorded | CountScopeBindingWriteOutcome::Unchanged => {
            Ok(())
        }
        CountScopeBindingWriteOutcome::Conflict => Err(ApiError::Conflict(
            "count scope changed during this execution; discard the count and retry the turn"
                .to_string(),
        )),
        CountScopeBindingWriteOutcome::Missing => Err(ApiError::Unauthorized),
    }
}

#[cfg(test)]
mod word_count_scope_tests {
    use super::*;

    fn auth_with_document_read(
        principal_id: Uuid,
        workspace_id: Uuid,
        library_id: Uuid,
        document_id: Uuid,
    ) -> AuthContext {
        AuthContext {
            token_id: Uuid::from_u128(10),
            principal_id,
            parent_principal_id: None,
            workspace_id: Some(workspace_id),
            token_kind: crate::interfaces::http::auth::AuthTokenKind::Principal(
                crate::domains::iam::PrincipalKind::ApiToken,
                1,
            ),
            scopes: vec!["document_read".to_string()],
            grants: vec![crate::interfaces::http::auth::AuthGrant {
                id: Uuid::from_u128(11),
                resource_kind: "document".to_string(),
                resource_id: document_id,
                permission_kind: "document_read".to_string(),
                workspace_id: Some(workspace_id),
                library_id: Some(library_id),
                document_id: Some(document_id),
            }],
            workspace_memberships: Vec::new(),
            visible_workspace_ids: std::collections::BTreeSet::new(),
            is_system_admin: false,
            system_role: None,
        }
    }

    #[test]
    fn count_scope_match_requires_exact_principal_and_current_document_scope() {
        let workspace_id = Uuid::from_u128(1);
        let library_id = Uuid::from_u128(2);
        let document_id = Uuid::from_u128(3);
        let principal_id = Uuid::from_u128(4);
        let auth = auth_with_document_read(principal_id, workspace_id, library_id, document_id);
        let binding = count_scope_binding(&auth, workspace_id, library_id);

        assert!(current_count_scope_matches(
            &auth,
            workspace_id,
            library_id,
            binding.principal_id,
            &binding.scope_digest,
        ));
        assert!(!current_count_scope_matches(
            &auth,
            workspace_id,
            library_id,
            Uuid::from_u128(9),
            &binding.scope_digest,
        ));

        let mut revoked = auth;
        revoked.grants.clear();
        revoked.scopes.clear();
        revoked.scopes.push("query_run".to_string());
        revoked.grants.push(crate::interfaces::http::auth::AuthGrant {
            id: Uuid::from_u128(12),
            resource_kind: "library".to_string(),
            resource_id: library_id,
            permission_kind: "query_run".to_string(),
            workspace_id: Some(workspace_id),
            library_id: Some(library_id),
            document_id: None,
        });
        assert!(!current_count_scope_matches(
            &revoked,
            workspace_id,
            library_id,
            binding.principal_id,
            &binding.scope_digest,
        ));
    }

    #[test]
    fn grant_scope_witness_distinguishes_scope_and_ignores_order() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        assert_ne!(word_count_scope_digest(None), word_count_scope_digest(Some(&[])));
        assert_ne!(word_count_scope_digest(Some(&[a])), word_count_scope_digest(Some(&[a, b])));
        assert_eq!(
            word_count_scope_digest(Some(&[a, b])),
            word_count_scope_digest(Some(&[b, a, a]))
        );
    }
}

pub(crate) async fn count_word_occurrences(
    auth: &AuthContext,
    state: &AppState,
    library_ref: &str,
    word: &crate::infra::repositories::content_document_list_repository::ExactWord,
    limit: Option<u64>,
    continuation: Option<&str>,
    portal_query_execution_id: Option<Uuid>,
) -> Result<McpWordCountResponse, ApiError> {
    use crate::mcp_types::MAX_WORD_COUNT_PAGE_SIZE;

    let limit = limit.unwrap_or(MAX_WORD_COUNT_PAGE_SIZE);
    if !(1..=MAX_WORD_COUNT_PAGE_SIZE).contains(&limit) {
        return Err(ApiError::invalid_mcp_tool_call("invalid word count evidence limit"));
    }
    let invalid =
        || ApiError::invalid_continuation_token("invalid or stale word count continuation");
    let start = match continuation {
        None => 0,
        Some(token) => token
            .split_once('.')
            .filter(|(index, digest)| {
                index.len() <= 20
                    && index.bytes().all(|b| b.is_ascii_digit())
                    && digest.len() == 64
                    && digest.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .and_then(|(index, _)| index.parse::<u64>().ok())
            .filter(|index| *index > 0)
            .ok_or_else(invalid)?,
    };
    let end = start.checked_add(limit).ok_or_else(invalid)?;
    let (library, mut page) = scan_word_count(auth, state, library_ref, word, start..end).await?;
    if let Some(token) = continuation
        && (page.evidence.is_empty()
            || page.witness.as_ref().is_none_or(|w| w.continuation(start) != token))
    {
        return Err(invalid());
    }
    let next = start + page.evidence.len() as u64;
    if let Some(witness) = &page.witness
        && page.exact_matching_documents().is_some_and(|matching| next < matching)
    {
        page.continuation_token = Some(witness.continuation(next));
    }
    // Bind partial counts too, before any result reaches a portal transcript.
    if let Some(execution_id) = portal_query_execution_id {
        record_execution_count_scope_binding(
            state,
            execution_id,
            library.workspace_id,
            library.id,
            &count_scope_binding(auth, library.workspace_id, library.id),
        )
        .await?;
    }
    Ok(page)
}

async fn scan_word_count(
    auth: &AuthContext,
    state: &AppState,
    library_ref: &str,
    word: &crate::infra::repositories::content_document_list_repository::ExactWord,
    evidence_range: std::ops::Range<u64>,
) -> Result<(catalog_repository::CatalogLibraryRow, McpWordCountResponse), ApiError> {
    use crate::infra::repositories::content_document_list_repository::count_exact_word;

    auth.require_any_scope(POLICY_MCP_MEMORY_READ)?;
    let library =
        super::super::catalog::load_library_for_document_inventory(auth, state, library_ref)
            .await?;
    let ids =
        super::super::catalog::document_inventory_scope(auth, library.workspace_id, library.id);
    if ids.as_ref().is_some_and(|ids| ids.len() > 10_000) {
        return Err(ApiError::knowledge_not_ready("authorized document scope exceeds count limit"));
    }
    let evidence_offset = evidence_range.start;
    let result = count_exact_word(
        &state.persistence.postgres,
        library.workspace_id,
        library.id,
        ids.as_deref(),
        word,
        evidence_range,
        |source| async move {
            crate::services::content::storage::validate_revision_storage_key(
                library.workspace_id,
                library.id,
                &source.storage_key,
            )
            .ok()?;
            state
                .content_storage
                .read_verified_revision_source(
                    &source.storage_key,
                    &source.checksum,
                    source.byte_size,
                )
                .await
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
        },
    )
    .await
    .map_err(|error| match error {
        sqlx::Error::RowNotFound => {
            ApiError::knowledge_not_ready("library is inactive or deleting")
        }
        error => ApiError::internal_with_log(error, "word count failed"),
    })?;
    let page = McpWordCountResponse {
        library: library_ref.to_owned(),
        word: word.literal().to_owned(),
        complete: result.incomplete_documents == 0,
        total: result.total,
        matching_documents: result.matching_documents,
        countable_documents: result.countable_documents,
        incomplete_documents: result.incomplete_documents,
        document_grants_only: ids.is_some(),
        evidence: result
            .evidence
            .into_iter()
            .map(|item| WordCountDocument {
                document_id: item.document_id,
                revision_id: item.revision_id,
                document_title: item.document_title,
                title_unique_in_scope: item.title_unique_in_scope,
                count: item.count,
            })
            .collect(),
        evidence_offset,
        continuation_token: None,
        evidence_truncated: result.evidence_truncated,
        witness: result.snapshot_digest.map(|snapshot_digest| McpWordCountWitness {
            principal_id: auth.principal_id,
            workspace_id: library.workspace_id,
            library_id: library.id,
            word: word.literal().to_owned(),
            scope_digest: word_count_scope_digest(ids.as_deref()),
            snapshot_digest,
            source_truth_version: result.source_truth_version,
        }),
    };
    Ok((library, page))
}

/// Reauthorize and compare the entire active scope and current readable text.
/// Equality relies on SHA-256 collision resistance and the original witness
/// being retained unmodified by the trusted caller. The caller must supply a
/// freshly authenticated context: grants are resolved before the SQL snapshot
/// and are not locked with it. Equality proves the document snapshot at that
/// query, not an absence of intervening changes or a lock.
pub(crate) async fn word_count_witness_is_current(
    auth: &AuthContext,
    state: &AppState,
    library_ref: &str,
    observation: &McpWordCountResponse,
) -> Result<bool, ApiError> {
    let (Some(witness), Some(total), Some(matching_documents)) =
        (&observation.witness, observation.exact_total(), observation.exact_matching_documents())
    else {
        return Ok(false);
    };
    let word = crate::infra::repositories::content_document_list_repository::ExactWord::parse(
        &witness.word,
    )
    .map_err(ApiError::invalid_mcp_tool_call)?;
    if observation.evidence_offset != 0 {
        return Ok(false);
    }
    let (_, current) =
        scan_word_count(auth, state, library_ref, &word, 0..observation.evidence.len() as u64)
            .await?;
    Ok(current.witness.as_ref() == Some(witness)
        && current.exact_total() == Some(total)
        && current.exact_matching_documents() == Some(matching_documents)
        && current.countable_documents == observation.countable_documents
        && current.document_grants_only == observation.document_grants_only
        && current.evidence == observation.evidence
        && current.evidence_truncated == observation.evidence_truncated)
}

pub(crate) fn word_count_scope_matches(
    auth: &AuthContext,
    observation: &McpWordCountResponse,
) -> bool {
    let Some(witness) = &observation.witness else {
        return false;
    };
    current_count_scope_matches(
        auth,
        witness.workspace_id,
        witness.library_id,
        witness.principal_id,
        &witness.scope_digest,
    ) && observation.document_grants_only
        == super::super::catalog::document_inventory_scope(
            auth,
            witness.workspace_id,
            witness.library_id,
        )
        .is_some()
}

pub(crate) async fn authorize_library_for_mcp(
    auth: &AuthContext,
    state: &AppState,
    library_ref: &str,
) -> Result<crate::infra::repositories::catalog_repository::CatalogLibraryRow, ApiError> {
    load_library_by_catalog_ref(auth, state, library_ref, POLICY_MCP_MEMORY_READ).await
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentInventoryCursor {
    principal_id: Uuid,
    library_id: Uuid,
    status_filter: Option<ironrag_contracts::documents::DocumentStatus>,
    readable_only: Option<bool>,
    scope_fingerprint: String,
    created_at: ironrag_contracts::Timestamp,
    document_id: Uuid,
    snapshot_at: ironrag_contracts::Timestamp,
}

impl DocumentInventoryCursor {
    fn decode(
        token: &str,
        principal_id: Uuid,
        library_id: Uuid,
        request: &crate::mcp_types::McpListDocumentsRequest,
    ) -> Result<Self, ApiError> {
        use base64::Engine as _;
        if token.len() > 4096 {
            return Err(ApiError::invalid_continuation_token("invalid document list continuation"));
        }
        let bytes =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(token).map_err(|_| {
                ApiError::invalid_continuation_token("invalid document list continuation")
            })?;
        let cursor: Self = serde_json::from_slice(&bytes).map_err(|_| {
            ApiError::invalid_continuation_token("invalid document list continuation")
        })?;
        if cursor.principal_id != principal_id
            || cursor.library_id != library_id
            || cursor.status_filter != request.status_filter
            || cursor.readable_only != request.readable_only
        {
            return Err(ApiError::invalid_continuation_token(
                "document list continuation does not match this principal, library or filter",
            ));
        }
        Ok(cursor)
    }

    fn encode(&self) -> Result<String, ApiError> {
        use base64::Engine as _;
        let bytes = serde_json::to_vec(self).map_err(|error| {
            ApiError::internal_with_log(error, "document list continuation failed")
        })?;
        Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
    }
}

pub(crate) async fn list_documents(
    auth: &AuthContext,
    state: &AppState,
    library_id: Uuid,
    request: &crate::mcp_types::McpListDocumentsRequest,
) -> Result<serde_json::Value, ApiError> {
    use crate::{
        infra::repositories::content_document_list_repository::{
            DocumentListFilters, DocumentListPageCursor, DocumentListSearchRanges,
            DocumentListSortColumn,
        },
        services::content::service::ListDocumentsPageCommand,
    };

    auth.require_any_scope(POLICY_MCP_MEMORY_READ)?;
    let library = catalog_repository::get_library_by_id(&state.persistence.postgres, library_id)
        .await
        .map_err(|error| ApiError::internal_with_log(error, "library lookup failed"))?
        .ok_or_else(|| ApiError::resource_not_found("library", library_id))?;
    if !auth.has_document_or_library_read_scope_for_library(
        library.workspace_id,
        library.id,
        POLICY_MCP_MEMORY_READ,
    ) {
        return Err(ApiError::Unauthorized);
    }
    let id_filter =
        super::super::catalog::document_inventory_scope(auth, library.workspace_id, library.id);
    let cursor = request
        .continuation_token
        .as_deref()
        .map(|token| DocumentInventoryCursor::decode(token, auth.principal_id, library_id, request))
        .transpose()?;
    let snapshot_at =
        cursor.as_ref().map_or_else(ironrag_contracts::Timestamp::now, |value| value.snapshot_at);
    let limit = u32::try_from(request.limit.unwrap_or(50).clamp(1, 200))
        .map_err(|_| ApiError::invalid_mcp_tool_call("invalid document list limit"))?;
    let page = state
        .application_services
        .content
        .list_documents_page(
            state,
            ListDocumentsPageCommand {
                library_id,
                include_deleted: false,
                cursor: cursor.as_ref().map(|value| DocumentListPageCursor {
                    created_at: value.created_at,
                    document_id: value.document_id,
                    text_value: None,
                    number_value: None,
                    finished_value: None,
                    value_is_null: false,
                }),
                limit,
                search: None,
                normalized_search: None,
                search_statuses: Vec::new(),
                filters: DocumentListFilters {
                    readable: request.readable_only,
                    ..DocumentListFilters::default()
                },
                search_ranges: DocumentListSearchRanges::default(),
                snapshot_at,
                sort: DocumentListSortColumn::CreatedAt,
                sort_desc: true,
                status_filter: request.status_filter.into_iter().collect(),
                id_filter,
                include_status_counts: false,
            },
        )
        .await?;
    if cursor.as_ref().is_some_and(|value| value.scope_fingerprint != page.scope_fingerprint) {
        return Err(ApiError::knowledge_not_ready(
            "document inventory changed; discard continuation and restart the list once",
        ));
    }

    let documents = page
        .items
        .iter()
        .map(|entry| {
            json!({
                "documentId": entry.id,
                "title": entry.file_name.as_deref().unwrap_or(&entry.external_key),
                "status": entry.status,
                "readinessKind": entry.readiness,
                "readable": entry.readable_revision_id.is_some(),
                "sourceUri": entry.source_uri,
                "byteSize": entry.file_size,
                "createdAt": entry.uploaded_at,
            })
        })
        .collect::<Vec<_>>();
    let continuation_token = page
        .next_cursor
        .map(|next| {
            DocumentInventoryCursor {
                principal_id: auth.principal_id,
                library_id,
                status_filter: request.status_filter,
                readable_only: request.readable_only,
                scope_fingerprint: page.scope_fingerprint,
                created_at: next.created_at,
                document_id: next.document_id,
                snapshot_at,
            }
            .encode()
        })
        .transpose()?;

    Ok(json!({
        "libraryId": library_id,
        "documents": documents,
        "count": documents.len(),
        "totalCount": page.total_count,
        "limit": limit,
        "hasMore": page.has_more,
        "continuationToken": continuation_token,
    }))
}

pub(crate) async fn delete_document(
    auth: &AuthContext,
    state: &AppState,
    document_id: Uuid,
) -> Result<serde_json::Value, ApiError> {
    let document =
        content_document_repository::get_document_by_id(&state.persistence.postgres, document_id)
            .await
            .map_err(|error| ApiError::internal_with_log(error, "internal"))?
            .ok_or_else(|| ApiError::resource_not_found("document", document_id))?;

    authorize_document_permission(
        auth,
        document.workspace_id,
        document.library_id,
        document_id,
        POLICY_DOCUMENTS_WRITE,
    )?;

    let admission = state
        .application_services
        .content
        .admit_mutation(
            state,
            crate::services::content::service::AdmitMutationCommand {
                workspace_id: document.workspace_id,
                library_id: document.library_id,
                document_id,
                operation_kind: "delete".to_string(),
                idempotency_key: None,
                requested_by_principal_id: Some(auth.principal_id),
                request_surface: "mcp".to_string(),
                source_identity: None,
                revision: None,
                parent_async_operation_id: None,
                enrichment_scope: None,
            },
        )
        .await?;

    Ok(json!({
        "documentId": document_id,
        "libraryId": document.library_id,
        "workspaceId": document.workspace_id,
        "mutationId": admission.mutation.id,
        "status": "accepted",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_types::McpListDocumentsRequest;
    use ironrag_contracts::documents::DocumentStatus;

    #[test]
    fn inventory_continuation_rejects_changed_principal_library_or_filter() {
        let principal_id = Uuid::from_u128(1);
        let library_id = Uuid::from_u128(2);
        let mut request = McpListDocumentsRequest {
            library: None,
            limit: Some(1),
            status_filter: Some(DocumentStatus::Failed),
            readable_only: None,
            continuation_token: None,
        };
        let cursor = DocumentInventoryCursor {
            principal_id,
            library_id,
            status_filter: request.status_filter,
            readable_only: request.readable_only,
            scope_fingerprint: "same-snapshot".to_owned(),
            created_at: ironrag_contracts::Timestamp::now(),
            document_id: Uuid::from_u128(3),
            snapshot_at: ironrag_contracts::Timestamp::now(),
        };
        let token = cursor.encode().expect("encode inventory continuation");
        let decoded = DocumentInventoryCursor::decode(&token, principal_id, library_id, &request)
            .expect("same scope resumes");
        assert_eq!(decoded.document_id, cursor.document_id);
        assert_eq!(decoded.scope_fingerprint, cursor.scope_fingerprint);
        assert!(
            DocumentInventoryCursor::decode(&token, Uuid::from_u128(4), library_id, &request)
                .is_err()
        );
        assert!(
            DocumentInventoryCursor::decode(&token, principal_id, Uuid::from_u128(5), &request)
                .is_err()
        );
        request.status_filter = Some(DocumentStatus::Ready);
        assert!(
            DocumentInventoryCursor::decode(&token, principal_id, library_id, &request).is_err()
        );
        request.status_filter = cursor.status_filter;
        request.readable_only = Some(true);
        assert!(
            DocumentInventoryCursor::decode(&token, principal_id, library_id, &request).is_err()
        );
    }

    #[test]
    fn inventory_request_separates_operational_status_from_readability() {
        let request: McpListDocumentsRequest = serde_json::from_value(json!({
            "statusFilter": "failed",
            "readableOnly": true,
        }))
        .expect("failed enrichment can preserve readable content");
        assert_eq!(request.status_filter, Some(DocumentStatus::Failed));
        assert_eq!(request.readable_only, Some(true));
        assert!(
            serde_json::from_value::<McpListDocumentsRequest>(json!({
                "statusFilter": "readable",
            }))
            .is_err()
        );
    }
}
