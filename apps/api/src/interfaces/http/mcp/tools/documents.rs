use serde_json::{Value, json};

use crate::interfaces::http::{
    auth::reload_request_authority,
    authorization::{
        POLICY_QUERY_RUN, authorize_library_permission, ensure_query_count_scope_visible,
    },
    router_support::ApiError,
};
use crate::mcp_types::{
    McpDeleteDocumentRequest, McpGetOperationRequest, McpListDocumentsRequest,
    McpReadDocumentRequest, McpReadDocumentResponse, McpSearchDocumentsRequest,
    McpSearchDocumentsResponse, McpSearchExcerptKind, McpUpdateDocumentRequest,
    McpUploadDocumentsRequest, McpWordCountResponse,
};

use super::super::{
    McpToolCallOutput, McpToolDescriptor, McpToolResult,
    audit::{self, build_mcp_mutation_subjects, build_mcp_search_subjects, record_mcp_audit},
    ok_tool_result, parse_tool_args, tool_error_result,
};
use super::ToolCallContext;

pub(crate) const SEARCH_DOCUMENTS_TOOL_NAME: &str = "search_documents";
pub(crate) const READ_DOCUMENT_TOOL_NAME: &str = "read_document";
pub(crate) const COUNT_WORD_OCCURRENCES_TOOL_NAME: &str = "count_word_occurrences";

const SEARCH_RESULT_TEXT_HIT_LIMIT: usize = 5;
const SEARCH_RESULT_TEXT_EXCERPT_CHARS: usize = 700;
const TOOL_RESULT_TEXT_INLINE_CHARS: usize = 240;
const INCLUDE_REFERENCES_DESCRIPTION: &str = "Include chunk, fact, entity, relation and evidence references (default: false). Evidence references apply to the revision, not just the excerpt.";

pub(crate) fn descriptor(name: &str) -> Option<McpToolDescriptor> {
    match name {
        SEARCH_DOCUMENTS_TOOL_NAME => Some(McpToolDescriptor {
            name: SEARCH_DOCUMENTS_TOOL_NAME,
            description: "Find ranked documents in authorized libraries. A hit with excerptKind=document_content identifies an exact passage by latestRevisionId and excerptStartOffset..excerptEndOffset (Unicode characters). Metadata is only a navigation hint. A bounded search cannot prove absence, a complete inventory, or an exact count. For missing context, call read_document with documentId and expectedRevisionId=latestRevisionId. Use startOffset=suggestedStartOffset for nearby text, not a whole-document check. Request includeReferences for graph and chunk references, but read source text to establish what a relation means. Keep limit small and leave includeUnreadable false outside diagnostics.",
            input_schema: json!({
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Natural-language question or keyword query to match against IronRAG memory."
                    },
                    "libraries": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional fully-qualified library refs like '<workspace>/<library>'. Narrowing to the most likely library reduces noise."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional hit limit. Small values such as 3-10 keep the candidate set focused."
                    },
                    "includeReferences": {
                        "type": "boolean",
                        "description": INCLUDE_REFERENCES_DESCRIPTION
                    },
                    "includeUnreadable": {
                        "type": "boolean",
                        "description": "Include failed/processing/unavailable documents in the candidate set. Default false; keep it false for normal user-facing answers."
                    }
                }
            }),
        }),
        READ_DOCUMENT_TOOL_NAME => Some(McpToolDescriptor {
            name: READ_DOCUMENT_TOOL_NAME,
            description: "Read a window of the document's published text, not the original file. After search_documents, pass documentId and expectedRevisionId=latestRevisionId. Refresh the hit on stale_revision. For an excerpt use startOffset=suggestedStartOffset when present. To check the entire document, use mode=full and startOffset=0, then advance continuationToken while hasMore is true. Check that the windows cover 0..totalContentLength without gaps. A table of contents is not the body. For image-backed documents, visualDescription and sourceAccess are separate from the text window.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "documentId": {
                        "type": "string",
                        "format": "uuid",
                        "description": "Document UUID from search_documents, create_documents, or another trusted source."
                    },
                    "expectedRevisionId": {
                        "type": "string",
                        "format": "uuid",
                        "description": "Use the search hit's latestRevisionId with its suggestedStartOffset. Rejects a changed publication instead of reading a different revision. Does not select a historical revision."
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["full", "excerpt"],
                        "description": "Prefer full for grounded answers; excerpt is useful for incremental reads."
                    },
                    "startOffset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Start character offset."
                    },
                    "length": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional character count for excerpt reads."
                    },
                    "continuationToken": {
                        "type": "string",
                        "description": "Opaque token returned by a previous read when hasMore is true."
                    },
                    "includeReferences": {
                        "type": "boolean",
                        "description": INCLUDE_REFERENCES_DESCRIPTION
                    }
                }
            }),
        }),
        "list_documents" => Some(McpToolDescriptor {
            name: "list_documents",
            description: "List authorized document records and metadata in a library. totalCount counts matching records after readableOnly and statusFilter; count is this page's length. Use it for inventory or to select source reads. It neither searches body text nor establishes that a fact or literal is absent from the library.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "library": {
                        "type": "string",
                        "description": "Target fully-qualified library ref. Omit if your token is scoped to a single library — it will be inferred automatically."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 200,
                        "description": "Maximum number of documents to return. Defaults to 50."
                    },
                    "statusFilter": {
                        "type": "string",
                        "enum": ironrag_contracts::documents::DocumentStatus::ALL,
                        "description": "Optional operational document status. Use readableOnly to select current readable content independently of queued, paused or failed enrichment."
                    },
                    "readableOnly": {
                        "type": "boolean",
                        "description": "true selects documents with a current readable revision; false selects documents without one. Omit for all authorized document records."
                    },
                    "continuationToken": {
                        "type": "string",
                        "description": "Continuation returned with hasMore. Keep the same library and filters. If the inventory changes, discard the token and restart once; do not repeat a conflicting token."
                    }
                }
            }),
        }),
        COUNT_WORD_OCCURRENCES_TOOL_NAME => Some(McpToolDescriptor {
            name: COUNT_WORD_OCCURRENCES_TOOL_NAME,
            description: "Count one Unicode whole word across authorized active documents in one library. Text files and structured records use the verified UTF-8 original, including syntax. HTML, office documents, PDFs and images use extracted text. `complete=true` certifies the text scan, not visual coverage: OCR can miss words. Otherwise `total` and `matchingDocuments` are null. `matchingDocuments` counts distinct documents with at least one occurrence across the full scan; `evidenceTruncated` affects only the breakdown. Write occurrence assertions as `<label>: <n> occurrences of <word> (<scope>)`, or `<label>: <n> вхождений слова <word> (<scope>)`. Write document-metric assertions separately as `<label>: <n> documents with <word> (<scope>)`, or `<label>: <n> документов со словом <word> (<scope>)`; they accept only the Total/Итого scopes library/библиотека or authorized documents/доступные документы. For an occurrence breakdown row, use its title, a heading read from the beginning of that revision, or Document/Документ, and scope `document: <title or ID>` (RU `документ:`); that scope applies only to the occurrence count in one document, not to a document-metric assertion. Titles require titleUniqueInScope=true; UUIDs match only by ID. Occurrences, matching documents and messages are different metrics; do not substitute them. Matching uses Unicode simple case folding without stemming or normalization.",
            input_schema: json!({
                "type": "object",
                "required": ["library", "word"],
                "additionalProperties": false,
                "properties": {
                    "library": { "type": "string", "description": "Fully-qualified workspace/library ref." },
                    "word": { "type": "string", "minLength": 1, "maxLength": 256, "description": "One Unicode word, at most 256 UTF-8 bytes." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": crate::mcp_types::MAX_WORD_COUNT_PAGE_SIZE, "description": "Maximum matching documents to show on this page. Never limits the count." },
                    "continuationToken": { "type": "string", "description": "For a full list, keep library and word unchanged and follow each continuationToken. Each page repeats the same totals. Require complete=true and contiguous evidenceOffset values from zero covering matchingDocuments distinct IDs. Discard the list if the snapshot changes." }
                }
            }),
        }),
        "create_documents" => Some(McpToolDescriptor {
            name: "create_documents",
            description: "Create one or more new logical documents in an authorized library. PREFER `fetchUrl` for any file larger than a couple of kilobytes — the LLM tool-call output is capped at a few thousand tokens, so a 20 kB file's base64 payload gets silently truncated inside your `tool_calls.arguments_json` and the upload fails. `fetchUrl` makes the backend download the file directly, which bypasses that limit entirely. Use `body` for short agent-authored text notes, `contentBase64` only for files smaller than ~4 kB. Always poll `get_operation` before treating ingestion as complete.",
            input_schema: json!({
                "type": "object",
                "required": ["library", "documents"],
                "properties": {
                    "library": {
                        "type": "string",
                        "description": "Target fully-qualified library ref from list_libraries or create_library."
                    },
                    "idempotencyKey": {
                        "type": "string",
                        "description": "Caller-chosen dedupe key."
                    },
                    "documents": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "anyOf": [
                                { "required": ["fetchUrl"] },
                                { "required": ["contentBase64"] },
                                { "required": ["body"] }
                            ],
                            "properties": {
                                "fileName": {
                                    "type": "string",
                                    "description": "Original file name. Optional for inline body uploads and fetchUrl uploads (derived from URL path); required for contentBase64 uploads when a meaningful name is not otherwise available."
                                },
                                "fetchUrl": {
                                    "type": "string",
                                    "description": "Public http(s) URL for the backend to download the file from. Preferred over contentBase64 for anything larger than ~4 kB. The backend resolves the host, blocks loopback/private/link-local addresses, follows up to 5 redirects, enforces the library's upload-size cap, and reads the body directly — no LLM token budget is spent on file contents. Use this whenever the user pointed you at a URL, or whenever your host runtime can hand you a direct download link for an attachment."
                                },
                                "contentBase64": {
                                    "type": "string",
                                    "description": "Base64-encoded file payload. Only use for tiny files (~4 kB or less); larger payloads exceed the model's tool-call output budget and will be truncated. Prefer fetchUrl."
                                },
                                "body": {
                                    "type": "string",
                                    "description": "Inline UTF-8 text body for agent-authored notes and snippets. Target libraries still need the required active AI bindings for extraction and search."
                                },
                                "sourceType": {
                                    "type": "string",
                                    "description": "Optional hint: use inline for text body uploads, file for binary base64 or fetchUrl uploads."
                                },
                                "sourceUri": {
                                    "type": "string",
                                    "description": "Optional logical source URI used to derive a default file name for inline uploads (informational; not fetched)."
                                },
                                "mimeType": {
                                    "type": "string",
                                    "description": "Optional MIME type."
                                },
                                "title": {
                                    "type": "string",
                                    "description": "Optional display title shown in search and read responses."
                                }
                            }
                        }
                    }
                }
            }),
        }),
        "create_document_revision" => Some(McpToolDescriptor {
            name: "create_document_revision",
            description: "Append to or replace one logical document while preserving document identity. The call returns an operation receipt; poll get_operation until a terminal state before depending on the new revision. For mode=append pass appendedText; for mode=replace pass replacementFileName together with replacementContentBase64. The handler validates these pairings server-side and rejects malformed combinations — the schema itself must stay a flat object because OpenAI-compatible structured-output tool schemas forbid top-level `allOf`/`oneOf`/`anyOf`/`if`/`then`.",
            input_schema: json!({
                "type": "object",
                "required": ["library", "documentId", "mode"],
                "additionalProperties": false,
                "properties": {
                    "library": {
                        "type": "string",
                        "description": "Fully-qualified library ref that owns the target document."
                    },
                    "documentId": {
                        "type": "string",
                        "format": "uuid",
                        "description": "Target document UUID from search_documents, read_document, or a prior mutation receipt."
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["append", "replace"],
                        "description": "Revision kind."
                    },
                    "idempotencyKey": {
                        "type": "string",
                        "description": "Caller-chosen dedupe key."
                    },
                    "appendedText": {
                        "type": "string",
                        "description": "Required when mode=append. Good for small incremental notes."
                    },
                    "baseRevisionId": {
                        "type": "string",
                        "format": "uuid",
                        "description": "Required when mode=append. Exact source revision UUID; never inferred from the current head."
                    },
                    "replacementFileName": {
                        "type": "string",
                        "description": "Required when mode=replace."
                    },
                    "replacementContentBase64": {
                        "type": "string",
                        "description": "Required when mode=replace."
                    },
                    "replacementMimeType": {
                        "type": ["string", "null"],
                        "description": "Optional when mode=replace."
                    },
                    "title": {
                        "type": ["string", "null"],
                        "description": "Nullable replacement title; only accepted when mode=replace."
                    },
                    "languageCode": {
                        "type": ["string", "null"],
                        "description": "Nullable replacement language; only accepted when mode=replace."
                    },
                    "sourceUri": {
                        "type": ["string", "null"],
                        "description": "Nullable replacement source URI; only accepted when mode=replace."
                    },
                    "documentHint": {
                        "type": ["string", "null"],
                        "description": "Nullable replacement extraction hint; only accepted when mode=replace."
                    },
                    "visibilityIntentId": {
                        "type": ["string", "null"],
                        "format": "uuid",
                        "description": "Bind this replacement to an accepted visibilityintent/1 obligation. Only accepted when mode=replace; metadata and bytes must match the obligation exactly."
                    }
                }
            }),
        }),
        "delete_document" => Some(McpToolDescriptor {
            name: "delete_document",
            description: "Delete a document from its library. This removes the document, its revisions, chunks, and graph contributions.",
            input_schema: json!({
                "type": "object",
                "required": ["documentId"],
                "properties": {
                    "documentId": {
                        "type": "string",
                        "format": "uuid",
                        "description": "Document UUID to delete."
                    }
                }
            }),
        }),
        "get_operation" => Some(McpToolDescriptor {
            name: "get_operation",
            description: "Check the lifecycle of a previously accepted create_documents or create_document_revision operation. Reads the same shared async-operation store as GET /v1/ops/operations/{operationId}. Use this to confirm backend completion; read/search visibility can arrive slightly before or after the terminal operation state.",
            input_schema: json!({
                "type": "object",
                "required": ["operationId"],
                "properties": {
                    "operationId": {
                        "type": "string",
                        "format": "uuid",
                        "description": "Async operation UUID returned as operationId by create_documents/create_document_revision."
                    }
                }
            }),
        }),
        _ => None,
    }
}

pub(crate) async fn call_tool(
    name: &str,
    context: ToolCallContext<'_>,
    arguments: &Value,
) -> Option<McpToolCallOutput> {
    let result = match name {
        SEARCH_DOCUMENTS_TOOL_NAME => search_documents(context, arguments).await,
        READ_DOCUMENT_TOOL_NAME => read_document(context, arguments).await.into(),
        "list_documents" => list_documents(context, arguments).await.into(),
        COUNT_WORD_OCCURRENCES_TOOL_NAME => count_word_occurrences(context, arguments).await.into(),
        "create_documents" => create_documents(context, arguments).await.into(),
        "create_document_revision" => {
            Box::pin(create_document_revision(context, arguments)).await.into()
        }
        "delete_document" => delete_document(context, arguments).await.into(),
        "get_operation" => get_operation(context, arguments).await.into(),
        _ => return None,
    };
    Some(result)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CountWordOccurrencesRequest {
    library: String,
    word: String,
    limit: Option<u64>,
    continuation_token: Option<String>,
}

async fn count_word_occurrences(context: ToolCallContext<'_>, arguments: &Value) -> McpToolResult {
    let args = match parse_tool_args::<CountWordOccurrencesRequest>(arguments.clone()) {
        Ok(args) => args,
        Err(error) => return tool_error_result(error),
    };
    let word = match crate::infra::repositories::content_document_list_repository::ExactWord::parse(
        &args.word,
    ) {
        Ok(word) => word,
        Err(error) => return tool_error_result(ApiError::invalid_mcp_tool_call(error)),
    };
    let result = async {
        let fresh;
        let parent = context.ui.map(|call| call.parent);
        let auth = if let Some(parent) = parent {
            fresh = reload_request_authority(context.state, context.auth).await?;
            authorize_library_permission(
                &fresh,
                parent.workspace_id,
                parent.library_id,
                POLICY_QUERY_RUN,
            )?;
            &fresh
        } else {
            context.auth
        };
        let payload = crate::services::mcp::access::count_word_occurrences(
            auth,
            context.state,
            &args.library,
            &word,
            args.limit,
            args.continuation_token.as_deref(),
            parent.map(|parent| parent.query_execution_id),
        )
        .await?;
        if let Some(parent) = parent {
            let fresh = reload_request_authority(context.state, auth).await?;
            authorize_library_permission(
                &fresh,
                parent.workspace_id,
                parent.library_id,
                POLICY_QUERY_RUN,
            )?;
            ensure_query_count_scope_visible(&fresh, context.state, parent.query_execution_id)
                .await?;
        }
        Ok::<_, ApiError>(payload)
    }
    .await;
    match result {
        Ok(payload) => ok_tool_result(&word_count_result_text(&payload), json!(payload)),
        Err(error) => tool_error_result(error),
    }
}

fn word_count_result_text(payload: &McpWordCountResponse) -> String {
    match (payload.exact_total(), payload.exact_matching_documents()) {
        (Some(total), Some(matching_documents)) => format!(
            "Case-insensitive whole-word count for `{}`: {total} {} in {matching_documents} matching {}. \
             HTML, office documents, PDFs and images are counted by extracted text. OCR can miss visible words.",
            payload.word,
            if total == 1 { "occurrence" } else { "occurrences" },
            if matching_documents == 1 { "document" } else { "documents" },
        ),
        _ => "Exact count unavailable: the authorized corpus was not fully readable.".to_string(),
    }
}

fn search_documents_result_text(payload: &McpSearchDocumentsResponse) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "Document memory search returned {} hit(s) for query: {}",
        payload.hits.len(),
        compact_tool_result_inline(&payload.query, TOOL_RESULT_TEXT_INLINE_CHARS)
    ));
    if !payload.libraries.is_empty() {
        lines.push(format!("libraryScopes: {}", payload.libraries.join(", ")));
    }
    if payload.hits.is_empty() {
        lines.push("No matching documents were returned.".to_string());
        return lines.join("\n");
    }

    for (index, hit) in payload.hits.iter().take(SEARCH_RESULT_TEXT_HIT_LIMIT).enumerate() {
        lines.push(format!("Hit {}:", index + 1));
        lines.push(format!("documentId: {}", hit.document_id));
        lines.push(format!(
            "title: {}",
            compact_tool_result_inline(&hit.document_title, TOOL_RESULT_TEXT_INLINE_CHARS)
        ));
        lines.push(format!("score: {:.4}", hit.score));
        lines.push(format!(
            "readability: {:?}; readiness: {}; graphCoverage: {}",
            hit.readability_state, hit.readiness_kind, hit.graph_coverage_kind
        ));
        if let Some(revision_id) = hit.latest_revision_id {
            lines.push(format!(
                "latestRevisionId: {revision_id} (use as read_document.expectedRevisionId)"
            ));
        }
        if let Some(offset) = hit.suggested_start_offset {
            lines
                .push(format!("suggestedStartOffset: {offset} (use as read_document.startOffset)"));
        }
        if hit.excerpt_kind == Some(McpSearchExcerptKind::DocumentContent)
            && let (Some(start), Some(end)) = (hit.excerpt_start_offset, hit.excerpt_end_offset)
        {
            lines.push(format!("excerptOffsets (published text): {start}..{end}"));
        }
        if let (Some(kind), Some(excerpt)) = (hit.excerpt_kind, hit.excerpt.as_deref()) {
            let label = match kind {
                McpSearchExcerptKind::DocumentContent => "document excerpt:",
                McpSearchExcerptKind::Metadata => "matched metadata (not document evidence):",
            };
            lines.push(label.to_string());
            lines.push(compact_tool_result_text(excerpt, SEARCH_RESULT_TEXT_EXCERPT_CHARS));
        }
    }

    if payload.hits.len() > SEARCH_RESULT_TEXT_HIT_LIMIT {
        lines.push(format!(
            "{} additional hit(s) omitted from text; inspect structuredContent if needed.",
            payload.hits.len() - SEARCH_RESULT_TEXT_HIT_LIMIT
        ));
    }

    lines.join("\n")
}

fn read_document_result_text(payload: &McpReadDocumentResponse) -> String {
    let mut lines = Vec::new();
    lines.push("Document read returned this source window:".to_string());
    lines.push(format!("documentId: {}", payload.document_id));
    if let Some(revision_id) = payload.latest_revision_id {
        lines.push(format!("latestRevisionId: {revision_id}"));
    }
    lines.push(format!(
        "title: {}",
        compact_tool_result_inline(&payload.document_title, TOOL_RESULT_TEXT_INLINE_CHARS)
    ));
    lines.push(format!(
        "readMode: {:?}; readability: {:?}; readiness: {}; graphCoverage: {}",
        payload.read_mode,
        payload.readability_state,
        payload.readiness_kind,
        payload.graph_coverage_kind
    ));
    lines.push(format!(
        "sliceOffsets: {}..{}",
        payload.slice_start_offset, payload.slice_end_offset
    ));
    if let Some(total) = payload.total_content_length {
        lines.push(format!("totalContentLength: {total}"));
    }
    lines.push(format!("hasMore: {}", payload.has_more));
    if let Some(token) = payload.continuation_token.as_deref() {
        lines.push(format!("continuationToken: {token}"));
    }
    if let Some(access) = payload.source_access.as_ref() {
        lines.push(format!("sourceAccess: {} {}", access.kind, access.href));
    }
    if let Some(hint) = &payload.document_hint {
        lines.push(format!(
            "documentHint (navigation only): {}",
            compact_tool_result_inline(hint, TOOL_RESULT_TEXT_INLINE_CHARS)
        ));
    }
    if payload.content.is_none() && payload.visual_description.is_none() {
        lines.push("No readable text content was returned in this window.".to_string());
    }

    lines.join("\n")
}

fn compact_tool_result_inline(value: &str, max_chars: usize) -> String {
    let compacted = compact_tool_result_text(value, max_chars);
    compacted.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn compact_tool_result_text(value: &str, max_chars: usize) -> String {
    let normalized = value
        .chars()
        .filter_map(|ch| match ch {
            '\r' => None,
            '\n' | '\t' => Some(ch),
            _ if ch.is_control() => Some(' '),
            _ => Some(ch),
        })
        .collect::<String>();
    truncate_chars(normalized.trim(), max_chars)
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let char_count = value.chars().count();
    if char_count <= max_chars {
        return value.to_string();
    }
    if max_chars <= 3 {
        return value.chars().take(max_chars).collect();
    }
    let mut output = value.chars().take(max_chars - 3).collect::<String>();
    output.push_str("...");
    output
}

async fn search_documents(context: ToolCallContext<'_>, arguments: &Value) -> McpToolCallOutput {
    match parse_tool_args::<McpSearchDocumentsRequest>(arguments.clone()) {
        Ok(args) => match crate::services::mcp::access::search_documents(
            context.auth,
            context.state,
            args.clone(),
            context.ui,
        )
        .await
        {
            Ok(mut payload) => {
                record_mcp_audit(
                    context.state,
                    context.auth,
                    context.request_id,
                    audit::McpAuditEvent {
                        action_kind: "agent.memory.search",
                        result_kind: "succeeded",
                        redacted_message: Some(format!(
                            "completed MCP document search with {} hit(s)",
                            payload.hits.len()
                        )),
                        internal_message: Some(format!(
                            "principal {} completed MCP document search across {} library scope(s)",
                            context.auth.principal_id,
                            payload.libraries.len()
                        )),
                        subjects: build_mcp_search_subjects(context.state, &payload),
                    },
                )
                .await;
                let exact_chunk_windows = std::mem::take(&mut payload.exact_chunk_windows);
                let output: McpToolCallOutput =
                    ok_tool_result(&search_documents_result_text(&payload), json!(payload)).into();
                McpToolCallOutput { exact_chunk_windows, ..output }
            }
            Err(error) => tool_error_result(error).into(),
        },
        Err(error) => tool_error_result(error).into(),
    }
}

async fn read_document(context: ToolCallContext<'_>, arguments: &Value) -> McpToolResult {
    match parse_tool_args::<McpReadDocumentRequest>(arguments.clone()) {
        Ok(args) => match crate::services::mcp::access::read_document(
            context.auth,
            context.state,
            args.clone(),
            context.ui,
        )
        .await
        {
            Ok(payload) => {
                record_mcp_audit(
                    context.state,
                    context.auth,
                    context.request_id,
                    audit::McpAuditEvent {
                        action_kind: "agent.memory.read",
                        result_kind: "succeeded",
                        redacted_message: Some("MCP document read completed".to_string()),
                        internal_message: Some(format!(
                            "principal {} read knowledge document {} via MCP",
                            context.auth.principal_id, payload.document_id
                        )),
                        subjects: vec![
                            context.state.application_services.audit.knowledge_document_subject(
                                payload.document_id,
                                payload.workspace_id,
                                payload.library_id,
                            ),
                        ],
                    },
                )
                .await;
                ok_tool_result(&read_document_result_text(&payload), json!(payload))
            }
            Err(error) => tool_error_result(error),
        },
        Err(error) => tool_error_result(error),
    }
}

async fn list_documents(context: ToolCallContext<'_>, arguments: &Value) -> McpToolResult {
    match parse_tool_args::<McpListDocumentsRequest>(arguments.clone()) {
        Ok(args) => {
            let library_id = match args.library.as_deref() {
                Some(library_ref) => {
                    match crate::services::mcp::access::load_library_for_document_inventory(
                        context.auth,
                        context.state,
                        library_ref,
                    )
                    .await
                    {
                        Ok(library) => library.id,
                        Err(error) => return tool_error_result(error),
                    }
                }
                None => match context.auth.sole_library_id() {
                    Some(id) => id,
                    None => {
                        return tool_error_result(ApiError::BadRequest(
                            "library is required — your token has access to multiple libraries, \
                             so the target must be specified explicitly"
                                .into(),
                        ));
                    }
                },
            };
            match crate::services::mcp::access::list_documents(
                context.auth,
                context.state,
                library_id,
                &args,
            )
            .await
            {
                Ok(payload) => {
                    record_mcp_audit(
                        context.state,
                        context.auth,
                        context.request_id,
                        audit::McpAuditEvent {
                            action_kind: "agent.memory.list_documents",
                            result_kind: "succeeded",
                            redacted_message: Some("listed library documents".to_string()),
                            internal_message: Some(format!(
                                "principal {} listed documents for library {}",
                                context.auth.principal_id, library_id
                            )),
                            subjects: Vec::new(),
                        },
                    )
                    .await;
                    ok_tool_result("Documents listed.", payload)
                }
                Err(error) => tool_error_result(error),
            }
        }
        Err(error) => tool_error_result(error),
    }
}

async fn create_documents(context: ToolCallContext<'_>, arguments: &Value) -> McpToolResult {
    match parse_tool_args::<McpUploadDocumentsRequest>(arguments.clone()) {
        Ok(args) => match crate::services::mcp::mutations::upload_documents(
            context.auth,
            context.state,
            args.clone(),
        )
        .await
        {
            Ok(payload) => {
                let normalized_subjects = build_mcp_mutation_subjects(context.state, &payload);
                record_mcp_audit(
                    context.state,
                    context.auth,
                    context.request_id,
                    audit::McpAuditEvent {
                        action_kind: "agent.memory.upload",
                        result_kind: "succeeded",
                        redacted_message: Some(format!(
                            "accepted {} MCP upload mutation(s)",
                            payload.len()
                        )),
                        internal_message: Some(format!(
                            "principal {} accepted {} MCP upload mutation(s) in library {}",
                            context.auth.principal_id,
                            payload.len(),
                            args.library
                        )),
                        subjects: normalized_subjects,
                    },
                )
                .await;
                ok_tool_result("Document uploads accepted.", json!({ "receipts": payload }))
            }
            Err(error) => tool_error_result(error),
        },
        Err(error) => tool_error_result(error),
    }
}

async fn create_document_revision(
    context: ToolCallContext<'_>,
    arguments: &Value,
) -> McpToolResult {
    if let Err(error) = validate_revision_mode_properties(arguments) {
        return tool_error_result(error);
    }
    match parse_tool_args::<McpUpdateDocumentRequest>(arguments.clone()) {
        Ok(args) => match Box::pin(crate::services::mcp::mutations::update_document(
            context.auth,
            context.state,
            args.clone(),
        ))
        .await
        {
            Ok(payload) => {
                let normalized_subjects =
                    build_mcp_mutation_subjects(context.state, std::slice::from_ref(&payload));
                record_mcp_audit(
                    context.state,
                    context.auth,
                    context.request_id,
                    audit::McpAuditEvent {
                        action_kind: "agent.memory.update",
                        result_kind: "succeeded",
                        redacted_message: Some(format!(
                            "accepted MCP document {:?} mutation",
                            payload.operation_kind
                        )),
                        internal_message: Some(format!(
                            "principal {} accepted MCP operation {} for document {:?}",
                            context.auth.principal_id, payload.operation_id, payload.document_id
                        )),
                        subjects: normalized_subjects,
                    },
                )
                .await;
                ok_tool_result("Document mutation accepted.", json!(payload))
            }
            Err(error) => tool_error_result(error),
        },
        Err(error) => tool_error_result(error),
    }
}

fn validate_revision_mode_properties(arguments: &Value) -> Result<(), ApiError> {
    let forbidden: &[&str] = match arguments["mode"].as_str() {
        Some("append") => &[
            "replacementFileName",
            "replacementContentBase64",
            "replacementMimeType",
            "title",
            "languageCode",
            "sourceUri",
            "documentHint",
            "visibilityIntentId",
        ],
        Some("replace") => &["baseRevisionId", "appendedText"],
        _ => return Err(ApiError::invalid_mcp_tool_call("mode must be append or replace")),
    };
    if forbidden.iter().any(|field| arguments.get(field).is_some()) {
        return Err(ApiError::invalid_mcp_tool_call("mode does not accept these properties"));
    }
    Ok(())
}

async fn delete_document(context: ToolCallContext<'_>, arguments: &Value) -> McpToolResult {
    match parse_tool_args::<McpDeleteDocumentRequest>(arguments.clone()) {
        Ok(args) => {
            let document_id = args.document_id;
            match crate::services::mcp::access::delete_document(
                context.auth,
                context.state,
                document_id,
            )
            .await
            {
                Ok(payload) => {
                    record_mcp_audit(
                        context.state,
                        context.auth,
                        context.request_id,
                        audit::McpAuditEvent {
                            action_kind: "agent.memory.delete_document",
                            result_kind: "succeeded",
                            redacted_message: Some(format!("deleted document {document_id}")),
                            internal_message: Some(format!(
                                "principal {} deleted document {} via MCP",
                                context.auth.principal_id, document_id
                            )),
                            subjects: Vec::new(),
                        },
                    )
                    .await;
                    ok_tool_result("Document deletion accepted.", payload)
                }
                Err(error) => tool_error_result(error),
            }
        }
        Err(error) => tool_error_result(error),
    }
}

async fn get_operation(context: ToolCallContext<'_>, arguments: &Value) -> McpToolResult {
    match parse_tool_args::<McpGetOperationRequest>(arguments.clone()) {
        Ok(args) => match crate::services::mcp::mutations::get_operation(
            context.auth,
            context.state,
            args.operation_id,
        )
        .await
        {
            Ok(payload) => ok_tool_result("Operation status loaded.", json!(payload)),
            Err(error) => tool_error_result(error),
        },
        Err(error) => tool_error_result(error),
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use crate::mcp_types::{McpDocumentHit, McpReadMode, McpReadabilityState};

    use super::*;

    fn test_uuid(value: u128) -> Uuid {
        Uuid::from_u128(value)
    }

    #[test]
    fn replacement_schema_and_mode_properties_are_strict_including_null() {
        let tool = descriptor("create_document_revision").unwrap();
        for field in ["title", "languageCode", "sourceUri", "documentHint", "visibilityIntentId"] {
            assert_eq!(tool.input_schema["properties"][field]["type"], json!(["string", "null"]));
            let mut args = json!({"mode":"append"});
            args[field] = Value::Null;
            assert!(validate_revision_mode_properties(&args).is_err(), "{field}");
        }
        for field in ["baseRevisionId", "appendedText"] {
            let mut args = json!({"mode":"replace"});
            args[field] = Value::Null;
            assert!(validate_revision_mode_properties(&args).is_err(), "{field}");
        }
        for mode in [json!("retired"), Value::Null, json!(42)] {
            assert!(validate_revision_mode_properties(&json!({"mode":mode})).is_err());
        }
        for field in ["visibilityPolicy", "visibility_policy"] {
            let mut args = json!({"library":"ws/lib", "documentId":test_uuid(1), "mode":"replace"});
            args[field] = Value::Null;
            assert!(parse_tool_args::<McpUpdateDocumentRequest>(args).is_err());
        }
    }

    #[test]
    fn visibility_contract_append_tool_documents_explicit_base() {
        let tool = descriptor("create_document_revision").expect("revision tool");
        let property = &tool.input_schema["properties"]["baseRevisionId"];
        assert_eq!(property["format"], "uuid");
        assert!(property["description"].as_str().unwrap().contains("Required when mode=append"));
        let request: McpUpdateDocumentRequest = serde_json::from_value(json!({
            "library":"ws/lib","documentId":test_uuid(1),"mode":"append",
            "baseRevisionId":test_uuid(2),"appendedText":"tail"
        }))
        .unwrap();
        assert_eq!(request.base_revision_id, Some(test_uuid(2)));
    }

    #[test]
    fn search_result_text_exposes_readable_hit_context() {
        let payload = McpSearchDocumentsResponse {
            query: "subject S parameter P".to_string(),
            limit: 3,
            libraries: vec!["workspace/library".to_string()],
            degradations: Vec::new(),
            hits: vec![McpDocumentHit {
                document_id: test_uuid(1),
                library_id: test_uuid(2),
                workspace_id: test_uuid(3),
                document_title: "Alpha Suite Operations".to_string(),
                latest_revision_id: Some(test_uuid(4)),
                score: 0.97,
                excerpt: Some("Parameter P is configured in section C.".to_string()),
                excerpt_kind: Some(McpSearchExcerptKind::DocumentContent),
                excerpt_start_offset: Some(120),
                excerpt_end_offset: Some(160),
                suggested_start_offset: Some(112),
                readability_state: McpReadabilityState::Readable,
                readiness_kind: "graph_ready".to_string(),
                graph_coverage_kind: "ready".to_string(),
                status_reason: None,
                chunk_references: Vec::new(),
                technical_fact_references: Vec::new(),
                entity_references: Vec::new(),
                relation_references: Vec::new(),
                evidence_references: Vec::new(),
            }],
            exact_chunk_windows: Vec::new(),
        };

        let text = search_documents_result_text(&payload);

        assert!(text.contains("Document memory search returned 1 hit(s)"));
        assert!(text.contains("Alpha Suite Operations"));
        assert!(text.contains(&format!("latestRevisionId: {}", test_uuid(4))));
        assert!(text.contains("suggestedStartOffset: 112"));
        assert!(text.contains("Parameter P is configured"));
    }

    #[test]
    fn read_result_text_exposes_content_and_continuation() {
        let token = "c".repeat(512);
        let payload = McpReadDocumentResponse {
            document_hint: Some("https://wiki.example.test/pages/42".into()),
            document_id: test_uuid(10),
            document_title: "Beta Module Reference".to_string(),
            library_id: test_uuid(11),
            workspace_id: test_uuid(12),
            latest_revision_id: Some(test_uuid(13)),
            read_mode: McpReadMode::Full,
            readability_state: McpReadabilityState::Readable,
            readiness_kind: "graph_ready".to_string(),
            graph_coverage_kind: "ready".to_string(),
            status_reason: None,
            mime_type: None,
            source_uri: None,
            source_access: None,
            visual_description: None,
            content: Some("path=/opt/service\nvalue=true\nnext=token".to_string()),
            slice_start_offset: 200,
            slice_end_offset: 260,
            total_content_length: Some(500),
            continuation_token: Some(token.clone()),
            has_more: true,
            chunk_references: Vec::new(),
            technical_fact_references: Vec::new(),
            entity_references: Vec::new(),
            relation_references: Vec::new(),
            evidence_references: Vec::new(),
        };

        let result = ok_tool_result(&read_document_result_text(&payload), json!(payload));
        let text = &result.content[0].text;

        assert!(text.contains("Document read returned this source window"));
        assert!(text.contains("Beta Module Reference"));
        assert!(
            text.contains("documentHint (navigation only): https://wiki.example.test/pages/42")
        );
        assert!(text.contains(&format!("latestRevisionId: {}", test_uuid(13))));
        assert!(text.contains("sliceOffsets: 200..260"));
        assert!(text.lines().any(|line| line == format!("continuationToken: {token}")));
        assert!(text.contains("path=/opt/service"));
    }

    #[test]
    fn tool_result_text_truncates_on_character_boundaries() {
        let text = compact_tool_result_text("abcdef", 5);

        assert_eq!(text, "ab...");
    }
}
