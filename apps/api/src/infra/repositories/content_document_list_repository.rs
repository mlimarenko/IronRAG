use std::future::Future;

use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use ironrag_contracts::documents::RevisionAdmissionIdentity;
use sha2::{Digest, Sha256};
use sqlx::{Executor, FromRow, PgPool, Postgres};
use uuid::Uuid;

use crate::shared::extraction::{
    file_extract::{
        UploadFileKind, detect_declared_upload_file_kind, detect_upload_file_kind,
        is_html_text_payload, projection_file_name,
    },
    html_main_content::HTML_EXTRACTION_KIND,
    record_jsonl::{RECORD_JSONL_SOURCE_FORMAT, structured_record_hint},
};

/// A positive count tied to the canonical revision seen in the query snapshot.
#[derive(Debug)]
pub struct ExactWordEvidence {
    pub document_id: Uuid,
    pub revision_id: Uuid,
    pub document_title: Option<String>,
    /// The title identifies no other authorized document in the complete snapshot.
    pub title_unique_in_scope: bool,
    pub count: u64,
}

#[derive(Debug)]
pub struct ExactWordCount {
    /// Absent if any active document in scope lacks admissible complete text.
    pub total: Option<u64>,
    /// Distinct documents with at least one occurrence, before evidence truncation.
    /// Absent if any active document in scope lacks admissible complete text.
    pub matching_documents: Option<u64>,
    pub incomplete_documents: u64,
    pub countable_documents: u64,
    pub evidence: Vec<ExactWordEvidence>,
    /// Positive documents were omitted before or after this page.
    pub evidence_truncated: bool,
    /// SHA-256 over every ordered document, current revision and full text.
    /// Present only when the scan is complete.
    pub snapshot_digest: Option<String>,
    pub source_truth_version: i64,
}

#[derive(FromRow)]
#[cfg_attr(test, derive(Default))]
struct ExactWordRow {
    source_truth_version: i64,
    document_id: Option<Uuid>,
    revision_id: Option<Uuid>,
    document_title: Option<String>,
    normalized_text: Option<String>,
    projection_source_uri: Option<String>,
    projection_mime_type: Option<String>,
    source_format: Option<String>,
    source_file_name: Option<String>,
    storage_key: Option<String>,
    source_uri: Option<String>,
    source_checksum: Option<String>,
    source_byte_size: Option<i64>,
    source_mime_type: Option<String>,
    source_kind: Option<String>,
    source_title: Option<String>,
    source_language: Option<String>,
    source_hint: Option<String>,
    admission_identity: Option<serde_json::Value>,
}

pub struct WordCountSource {
    pub storage_key: String,
    pub checksum: String,
    pub byte_size: i64,
}

impl ExactWordRow {
    fn matches_admission(&self, admission: &RevisionAdmissionIdentity) -> bool {
        let replacement = admission.replacement();
        self.source_file_name.as_ref() == Some(&replacement.file_name)
            && self.source_checksum.as_ref() == Some(&replacement.checksum)
            && self.source_byte_size == Some(replacement.byte_size)
            && self.source_mime_type.as_ref() == Some(&replacement.mime_type)
            && self.source_uri == replacement.source_uri
            && self.source_title == replacement.title
            && self.source_language == replacement.language_code
            && self.source_hint == replacement.document_hint
            && !self
                .source_uri
                .as_deref()
                .is_some_and(|uri| uri.to_ascii_lowercase().starts_with("derived-"))
            && admission.clone().normalize().as_ref() == Ok(admission)
    }

    fn has_record_projection(&self, text: &str) -> bool {
        let projection = projection_file_name(
            self.projection_source_uri.as_deref(),
            self.document_title.as_deref(),
        );
        structured_record_hint(self.source_file_name.as_deref(), self.source_mime_type.as_deref())
            .is_some()
            || structured_record_hint(projection, self.projection_mime_type.as_deref()).is_some()
            || text
                .trim_start()
                .strip_prefix("[source_profile ")
                .and_then(|header| header.split_once(']'))
                .is_some_and(|(header, _)| {
                    header.split_whitespace().any(|entry| {
                        entry.strip_prefix("source_format=") == Some(RECORD_JSONL_SOURCE_FORMAT)
                            || entry == "sequence_kind=record_stream"
                    })
                })
    }

    async fn countable_text<F, Fut>(&mut self, read_source: &mut F) -> Option<String>
    where
        F: FnMut(WordCountSource) -> Fut,
        Fut: Future<Output = Option<String>>,
    {
        let text = self.normalized_text.take().filter(|text| !text.trim().is_empty())?;
        let format = self.source_format.as_deref().filter(|s| !s.trim().is_empty())?;
        let name = Some(self.source_file_name.as_deref()?);
        let mime = Some(self.source_mime_type.as_deref()?);
        let record = format == RECORD_JSONL_SOURCE_FORMAT;
        let html = format == HTML_EXTRACTION_KIND;
        if !record && self.has_record_projection(&text) {
            return None;
        }
        if !record && !html && format != UploadFileKind::TextLike.as_str() {
            let declared = detect_declared_upload_file_kind(name, mime)?;
            return (declared != UploadFileKind::TextLike).then_some(text);
        }

        let admission: RevisionAdmissionIdentity =
            serde_json::from_value(self.admission_identity.take()?).ok()?;
        if !self.matches_admission(&admission) {
            return None;
        }
        // HTML extraction counts visible text, not markup. An undeclared
        // HTML projection needs the same byte evidence as ingestion.
        if html && is_html_text_payload(UploadFileKind::TextLike, name, mime, &[]) {
            return Some(text);
        }
        match self.source_kind.as_deref()? {
            "upload" | "replace" | "append" | "connector_sync" | "import" => {}
            "edit" | "web_page" if !record => {}
            _ => return None,
        }
        let replacement = admission.replacement();
        let original = if let Some(key) = self.storage_key.take() {
            if key.trim().is_empty() {
                return None;
            }
            let projection = html.then_some(text);
            let source = read_source(WordCountSource {
                storage_key: key,
                checksum: self.source_checksum.take()?,
                byte_size: replacement.byte_size,
            })
            .await?;
            if let Some(projection) = projection {
                let kind = detect_upload_file_kind(name, mime, source.as_bytes());
                return is_html_text_payload(kind, name, mime, source.as_bytes())
                    .then_some(projection);
            }
            source
        } else {
            // Inline text has no separate blob. Only an exact byte-for-byte
            // match can prove that layout repair did not join or split words.
            if record
                || html
                || i64::try_from(text.len()).ok()? != replacement.byte_size
                || format!("sha256:{}", hex::encode(Sha256::digest(text.as_bytes())))
                    != replacement.checksum
            {
                return None;
            }
            text
        };
        let kind = detect_upload_file_kind(name, mime, original.as_bytes());
        if original.trim().is_empty()
            || kind != UploadFileKind::TextLike
            || (!record && is_html_text_payload(kind, name, mime, original.as_bytes()))
        {
            return None;
        }
        Some(original)
    }
}

/// One literal Unicode word, compiled once for the repository scan.
pub struct ExactWord {
    literal: String,
    pattern: regex::Regex,
}

impl ExactWord {
    pub fn parse(word: &str) -> Result<Self, &'static str> {
        if word.is_empty()
            || word.len() > 256
            || !regex::Regex::new(r"^\w+$").expect("constant regex").is_match(word)
        {
            return Err("word must be a single Unicode word of at most 256 UTF-8 bytes");
        }
        regex::Regex::new(&format!(r"(?i:\b{}\b)", regex::escape(word)))
            .map(|pattern| Self { literal: word.to_string(), pattern })
            .map_err(|_| "word cannot be compiled")
    }

    #[must_use]
    pub fn literal(&self) -> &str {
        &self.literal
    }

    #[must_use]
    pub fn matches(&self, text: &str) -> bool {
        self.pattern.is_match(text)
    }
}

/// Count a single Unicode word using regex's Unicode simple case folding and
/// Unicode `\w` boundaries. The caller must authorize the library and resolve
/// document grants before calling: `None` grants the library, `Some` only the
/// listed IDs, including the empty set. All rows come from one SQL snapshot.
/// `evidence_range` selects only the matching rows to display, in UUID order.
pub async fn count_exact_word<F, Fut>(
    postgres: &PgPool,
    workspace_id: Uuid,
    library_id: Uuid,
    authorized_document_ids: Option<&[Uuid]>,
    word: &ExactWord,
    evidence_range: std::ops::Range<u64>,
    mut read_source: F,
) -> Result<ExactWordCount, sqlx::Error>
where
    F: FnMut(WordCountSource) -> Fut,
    Fut: Future<Output = Option<String>>,
{
    if authorized_document_ids.is_some_and(|ids| ids.len() > 10_000) {
        return Err(sqlx::Error::Protocol("authorized document scope exceeds 10000".into()));
    }
    let mut rows = sqlx::query_as::<_, ExactWordRow>(
        "select coalesce(l.source_truth_version, 1) as source_truth_version,
                d.id as document_id, current_revision.revision_id, kr.title as document_title,
                kr.normalized_text, kr.source_uri as projection_source_uri,
                kr.mime_type as projection_mime_type, sr.source_format, cr.storage_key, cr.source_uri,
                cr.checksum as source_checksum, cr.byte_size as source_byte_size,
                cr.mime_type as source_mime_type, cr.content_source_kind::text as source_kind,
                cr.title as source_title, cr.language_code as source_language, cr.document_hint as source_hint,
                current_revision.source_file_name,
                case when sr.source_format in ($5, $6, $7) then cr.admission_identity end as admission_identity
         from catalog_library l
         join catalog_workspace w on w.id = l.workspace_id
         left join content_document d on d.workspace_id = l.workspace_id and d.library_id = l.id
           and d.document_state = 'active' and d.deleted_at is null
           and (not $3::bool or d.id = any($4::uuid[]))
         left join content_current_revision current_revision
           on current_revision.document_id = d.id
          and current_revision.workspace_id = d.workspace_id
          and current_revision.library_id = d.library_id
         left join knowledge_revision kr
           on kr.revision_id = current_revision.revision_id
          and kr.document_id = d.id and kr.workspace_id = d.workspace_id
          and kr.library_id = d.library_id
         left join knowledge_structured_revision sr
           on sr.revision_id = current_revision.revision_id
          and sr.document_id = d.id and sr.workspace_id = d.workspace_id
          and sr.library_id = d.library_id
         left join content_revision cr
           on cr.id = current_revision.revision_id
          and cr.document_id = d.id and cr.workspace_id = d.workspace_id
          and cr.library_id = d.library_id
         where l.workspace_id = $1 and l.id = $2
           and l.lifecycle_state = 'active' and w.lifecycle_state = 'active'
           and not exists (
             select 1 from ops_async_operation op
             where op.status in ('accepted', 'processing') and (
               (op.subject_kind = 'catalog_library' and op.subject_id = l.id and op.operation_kind = 'delete_library')
               or (op.subject_kind = 'catalog_workspace' and op.subject_id = w.id and op.operation_kind = 'delete_workspace')
             )
           )
         order by d.id",
    )
    .bind(workspace_id)
    .bind(library_id)
    .bind(authorized_document_ids.is_some())
    .bind(authorized_document_ids.unwrap_or(&[]))
    .bind(RECORD_JSONL_SOURCE_FORMAT)
    .bind(UploadFileKind::TextLike.as_str())
    .bind(HTML_EXTRACTION_KIND)
    .fetch(postgres);

    let mut total = 0_u64;
    let mut matching_documents = 0_u64;
    let mut incomplete_documents = 0_u64;
    let mut countable_documents = 0_u64;
    let mut evidence = Vec::new();
    let mut source_truth_version = None;
    let mut snapshot = Sha256::new();
    // Title identity comes from the complete authorized snapshot, including
    // zero-count documents. Accumulating while the existing single scan streams
    // avoids a second pass or a window that materializes all text just for titles.
    let mut title_occurrences = std::collections::HashMap::<String, u64>::new();
    while let Some(mut row) = rows.try_next().await? {
        source_truth_version = Some(row.source_truth_version);
        tokio::task::yield_now().await;
        let Some(document_id) = row.document_id else { continue };
        if let Some(title) = row.document_title.as_deref() {
            *title_occurrences.entry(title.to_owned()).or_insert(0) += 1;
        }
        let Some(revision_id) = row.revision_id else {
            incomplete_documents += 1;
            continue;
        };
        let Some(text) = row.countable_text(&mut read_source).await else {
            incomplete_documents += 1;
            continue;
        };
        snapshot.update(document_id.as_bytes());
        snapshot.update(revision_id.as_bytes());
        snapshot.update((text.len() as u64).to_be_bytes());
        snapshot.update(text.as_bytes());
        countable_documents += 1;
        let count = u64::try_from(word.pattern.find_iter(&text).count())
            .map_err(|_| sqlx::Error::Protocol("word count overflow".into()))?;
        total = total
            .checked_add(count)
            .ok_or_else(|| sqlx::Error::Protocol("word count overflow".into()))?;
        if count > 0 {
            if evidence_range.contains(&matching_documents) {
                evidence.push(ExactWordEvidence {
                    document_id,
                    revision_id,
                    document_title: row.document_title,
                    title_unique_in_scope: false,
                    count,
                });
            }
            matching_documents = matching_documents
                .checked_add(1)
                .ok_or_else(|| sqlx::Error::Protocol("matching document count overflow".into()))?;
        }
    }
    for item in &mut evidence {
        item.title_unique_in_scope = incomplete_documents == 0
            && item
                .document_title
                .as_deref()
                .is_some_and(|title| title_occurrences.get(title) == Some(&1));
    }
    let evidence_truncated = evidence.len() as u64 != matching_documents;
    Ok(ExactWordCount {
        total: (incomplete_documents == 0).then_some(total),
        matching_documents: (incomplete_documents == 0).then_some(matching_documents),
        incomplete_documents,
        countable_documents,
        evidence,
        evidence_truncated,
        snapshot_digest: (incomplete_documents == 0).then(|| hex::encode(snapshot.finalize())),
        source_truth_version: source_truth_version.ok_or(sqlx::Error::RowNotFound)?,
    })
}

/// Shared CASE expression that derives the eight status buckets the
/// documents surface exposes (`canceled` / `empty` / `failed` /
/// `paused` / `pending_materialization` / `processing` / `queued` /
/// `ready`) from Postgres-only signals. One source of truth so the list
/// page, the status-count aggregate, and every ad-hoc caller stay
/// aligned; `DocumentStatus::ALL` is the transport-side vocabulary for
/// the exact same set.
///
/// Priority (top row wins):
/// 1. Mutation is terminally failed → `failed`.
///    The head itself is broken; the operator must see this.
/// 2. A background graph/vector refresh failed over an already readable
///    revision → `ready`. The optional enhancement failed, not the material.
/// 3. Latest `ingest_job` is `failed` → `failed`.
/// 4. Latest `ingest_job` is `leased` → `processing`. A worker is
///    actively running this document; surface it regardless of
///    whether a previous readable revision exists, so the operator
///    can see the pipeline moving even during bulk re-ingest.
/// 5. `content_current_revision.revision_id` is set → `ready`.
///    The document has a usable revision the user can consume
///    right now. `ready` wins over `canceled` / `queued` / `paused`:
///    withdrawn, waiting or held work over a still-readable
///    document should not hide it from the ready bucket. Otherwise
///    canceled fan-out jobs can dominate the pick during bulk
///    re-ingest.
/// 6. Latest `ingest_job` or mutation is `canceled` → `canceled` (no
///    readable, work was canceled before finishing).
/// 7. Latest `ingest_job` is `queued` → `queued` (new document
///    waiting for its first ingest; no readable yet).
/// 8. Mutation state is `accepted` / `running` → `processing`. Checked
///    before the `paused` branch below: pausing an `ingest_job`
///    (`pause_ingest_job`) never touches `content_mutation`, so a job
///    paused mid-run still has its mutation `running` — that document
///    is actively being worked, not merely held.
/// 9. Latest `ingest_job` is `paused` → `paused`. Held, not waiting:
///    no worker will claim it and only an explicit, permission-gated
///    resume moves it. Reporting it as `queued` claimed a worker-side
///    wait that does not exist.
/// 10. Latest `ingest_job` is `completed` but no readable → `failed`
///     (post-completion head update did not land; surface the anomaly).
/// 11. An unresolved publication commitment → `pending_materialization`:
///     the head carries a visibility intent and no current readable
///     revision exists. This is exactly `unresolved_head_suppression!(current_revision)`,
///     the fact `ContentDocumentReadSnapshot.suppressed` publishes — the
///     connector owns the intent's phase in its own journal, so the
///     catalog names the pending materialization instead of inventing an
///     ingest or reporting a finished `empty` document.
/// 12. Everything else → `empty`. By construction this is only reached
///     with no `ingest_job` row at all (every `ingest_job.queue_state`
///     value is matched above), a mutation that is neither actively
///     working (`accepted` / `running`) nor terminally failed /
///     canceled — i.e. `applied` (metadata-only admission,
///     `settle_metadata_only_admission`, IRG-107), `conflicted`, or
///     absent (`latest_mutation_id is null`, pre-2026-07-15 legacy
///     rows predating the atomic-admission head write) — and no pending
///     publication commitment. None of these is "waiting for a worker":
///     nothing will move without a new mutation supplying content.
///
/// Requires the hosting query to expose `h.visibility_intent_id`,
/// `ij.job_kind`, `ij.queue_state`, `m.mutation_state`, and
/// `current_revision.revision_id` under exactly those aliases (every
/// caller does). `ij.queue_state` must be picked from this document's
/// newest mutation, with state priority only as a retry tie-breaker
/// inside that mutation — see `list_document_page_rows` for the
/// reference implementation.
///
/// This ordering must stay in lockstep with `document_status()` in
/// `services/content/service/document/mod.rs`, which computes the
/// same buckets per-row from Rust-side signals for the API
/// response. Both fall through the same `accepted`/`running` check
/// before the `paused` check for the reason in step 8, both treat an
/// enrichment-only failure (`DOCUMENT_ENRICHMENT_JOB_KINDS`) over
/// readable content as `ready`, and both close with the same
/// suppression-then-`empty` residual.
pub(crate) const DERIVED_STATUS_CASE_SQL: &str = concat!(
    "case
    when m.mutation_state = 'failed' then 'failed'
    when ij.queue_state = 'failed'
         and ij.job_kind in ('graph_refresh','reembed')
          and current_revision.revision_id is not null then 'ready'
    when ij.queue_state = 'failed' then 'failed'
    when ij.queue_state = 'leased' then 'processing'
    when current_revision.revision_id is not null then 'ready'
    when ij.queue_state = 'canceled' then 'canceled'
    when m.mutation_state = 'canceled' then 'canceled'
    when ij.queue_state = 'queued' then 'queued'
    when m.mutation_state in ('accepted','running') then 'processing'
    when ij.queue_state = 'paused' then 'paused'
    when ij.queue_state = 'completed' then 'failed'
    when ",
    super::content_document_head_repository::unresolved_head_suppression!(current_revision),
    " then 'pending_materialization'
    else 'empty'
end"
);

/// Job kinds that only enrich material already published by an earlier
/// revision. A failure or pause of one of these never invalidates readable
/// content, so the status derivation keeps such a document `ready`.
///
/// `DERIVED_STATUS_CASE_SQL` embeds the same two literals in its `in (...)`
/// list; this array is the Rust half of that one vocabulary and is consumed by
/// `document_status()` so the SQL filter and the API payload cannot classify
/// the same document differently.
pub(crate) const DOCUMENT_ENRICHMENT_JOB_KINDS: [&str; 2] = ["graph_refresh", "reembed"];

#[must_use]
pub(crate) fn is_document_enrichment_job_kind(job_kind: Option<&str>) -> bool {
    job_kind.is_some_and(|kind| DOCUMENT_ENRICHMENT_JOB_KINDS.contains(&kind))
}

/// Publication supplies metadata, never operational document membership.
/// Scope all callers of the shared status decision to the same canonical view.
/// A lateral lookup keeps generic prepared plans from materializing the whole
/// library view and running a quadratic nested loop over active documents.
pub(crate) const CURRENT_DOCUMENT_REVISION_JOIN_SQL: &str = "left join lateral (
                select cr.revision_id, cr.source_file_name
                from content_current_revision cr
                where cr.document_id = d.id
                  and cr.workspace_id = d.workspace_id
                  and cr.library_id = d.library_id
                limit 1
            ) current_revision on true";

fn literal_like_pattern(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('%');
    for character in value.to_lowercase().chars() {
        if matches!(character, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped.push('%');
    escaped
}

/// Selects the newest ingest job for one document, preferring an active retry
/// over older terminal attempts from the same mutation. Every document-list
/// query must use this exact ordering or status buckets and graph coverage can
/// disagree about the same document. Also reused by the ops failed-attempt query
/// so its notice fires only for documents the list would still show as `failed`.
pub(crate) const LATEST_DOCUMENT_INGEST_JOB_SQL: &str = "select
                    ij_inner.id,
                    ij_inner.job_kind,
                    ij_inner.queue_state,
                    ij_inner.queued_at,
                    ij_inner.completed_at
                from ingest_job ij_inner
                 left join content_mutation m_inner on m_inner.id = ij_inner.mutation_id
                 where ij_inner.knowledge_document_id = d.id
                   and (ij_inner.mutation_id is null or m_inner.id is not null)
                 order by coalesce(m_inner.requested_at, ij_inner.queued_at) desc,
                    case ij_inner.queue_state::text
                        when 'leased' then 1
                        when 'failed' then 2
                        when 'canceled' then 3
                        when 'queued' then 4
                        when 'completed' then 5
                        else 6
                    end,
                    ij_inner.queued_at desc
                limit 1";
// ============================================================================
// Primary slim-list query for /v1/content/documents (list_documents_page).
// ============================================================================

/// One row of the paginated document-list query. Joins the minimum set of
/// tables required to render the document list card server-side (status,
/// readiness, nullable publication name, source access) without any per-document
/// round-trips. Knowledge-plane readiness signals (`knowledge_revision.text_state`
/// etc.) are merged in by the caller.
#[derive(Debug, Clone, FromRow)]
pub struct ContentDocumentListRow {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub library_id: Uuid,
    pub external_key: String,
    pub projection_file_name: Option<String>,
    pub document_state: String,
    pub created_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,

    // head pointers — may be absent while the document is still in flight
    pub active_revision_id: Option<Uuid>,
    pub readable_revision_id: Option<Uuid>,
    pub visibility_intent_id: Option<Uuid>,

    // active revision metadata (Postgres copy)
    pub revision_title: Option<String>,
    pub revision_mime_type: Option<String>,
    pub revision_byte_size: Option<i64>,
    pub revision_source_uri: Option<String>,
    pub revision_document_hint: Option<String>,
    pub revision_content_source_kind: Option<String>,
    pub revision_storage_key: Option<String>,
    /// Enrichment channel state of that exact current revision, from
    /// `knowledge_revision`. Readable text is already proven by
    /// `readable_revision_id` (the canonical view fences `text_readable`), so
    /// only optional capability is carried here. `None` while the projection row
    /// is absent or lagging: that never removes readable presence.
    pub knowledge_vector_state: Option<String>,
    pub knowledge_graph_state: Option<String>,

    // latest mutation
    pub mutation_id: Option<Uuid>,
    pub mutation_state: Option<String>,
    pub mutation_failure_code: Option<String>,
    pub mutation_requested_at: Option<DateTime<Utc>>,

    // latest ingest job (only one per mutation)
    pub job_id: Option<Uuid>,
    /// `ingest_job.job_kind`: the Rust status mirror needs the exact kind to
    /// tell an enrichment refresh over readable content from a materializing
    /// ingest, the same distinction the SQL CASE makes.
    pub job_kind: Option<String>,
    pub job_queue_state: Option<String>,
    pub job_queued_at: Option<DateTime<Utc>>,
    pub job_completed_at: Option<DateTime<Utc>>,

    // latest attempt on that job
    pub attempt_current_stage: Option<String>,
    pub attempt_started_at: Option<DateTime<Utc>>,
    pub attempt_finished_at: Option<DateTime<Utc>>,
    pub attempt_failure_code: Option<String>,
    pub attempt_retryable: Option<bool>,
    pub attempt_heartbeat_at: Option<DateTime<Utc>>,
    pub attempt_failure_message: Option<String>,
    pub attempt_progress_percent: Option<i32>,

    // Derived ordering projections, hoisted into the shared base CTE so the
    // list can sort/filter on them without a second pass. Kept identical to
    // the values the frontend reads off `processingStartedAt` /
    // `processingFinishedAt`.
    /// `coalesce(latest ingest_job.completed_at, latest attempt.finished_at)`.
    /// `NULL` while no attempt has finished.
    pub finished_at: Option<DateTime<Utc>>,
    /// Worker-holding duration in milliseconds. Mirrors the frontend
    /// `getDocumentProcessingDurationMs`: for a document whose worker is still
    /// holding the job (`processing` / `queued`) the elapsed time is measured
    /// against the request snapshot, otherwise against the terminal finish.
    /// `NULL` when no attempt ever started.
    pub pipeline_time_ms: Option<i64>,

    // per-document billing rollup — summed across every execution
    // attributed to this document (ingest_attempt + graph_extraction_attempt).
    // Surfaced on the primary list response so the frontend never has
    // to issue a library-wide `/billing/library-document-costs` fetch to
    // fill in the cost column.
    /// `None` when the document has no measured provider price — no evidenced
    /// execution cost row, every call unpriced, or a fail-closed mixed-currency
    /// aggregate. A document with no measurement is never shown as a free `0`,
    /// and the cost filter excludes it unless the caller asks for null values.
    pub cost_total: Option<rust_decimal::Decimal>,
    /// Currency of the measured total; `None` whenever `cost_total` is `None`.
    pub cost_currency_code: Option<String>,
    /// `true` when this document's derived execution costs span more than one
    /// currency. That is a fail-closed sentinel: the page is rejected instead of
    /// presenting a dimensionally invalid sum. It is distinct from an unmeasured
    /// document, whose cost fields are simply `None`.
    pub billing_cost_mixed_currency: bool,
    /// Scope health is selected in the same Postgres statement snapshot as
    /// the per-document cost, preventing a clean-check/stale-total race.
    pub billing_rollup_dirty: bool,
    pub billing_rollup_terminal_error_code: Option<String>,
}

/// Ordering key for the document-list keyset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentListSortColumn {
    /// Default: upload time, matching the frontend "Uploaded" column.
    CreatedAt,
    /// Lexicographic on the exact-scoped current publication name shown
    /// by the UI. The legacy variant name is internal only; external keys stay
    /// separate document identities and must not affect visible ordering.
    ExternalKey,
    /// Sort by `content_revision.mime_type` (file type column).
    MimeType,
    /// Sort by `content_revision.byte_size` (file size column).
    ByteSize,
    /// Sort by `derived_status` — same CASE expression used for the
    /// status pills, so operators can group ready/failed/processing.
    DerivedStatus,
    /// Sort by the per-document cost rollup. A dirty rollup or a
    /// mixed-currency sum is `NULL` and therefore lands in the NULL bucket,
    /// never a fabricated `0`.
    Cost,
    /// Sort by the worker-holding duration (`pipeline_time_ms`).
    PipelineTime,
    /// Sort by the terminal finish timestamp (`finished_at`).
    FinishedAt,
}

/// Facet columns the documents data grid can request distinct values for.
/// Identifiers are the exact column ids `DocumentListSortColumn` and the HTTP
/// sort key use, so one grid column maps to one canonical key on every surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentFacetColumn {
    UploadedAt,
    FileName,
    FileType,
    FileSize,
    Status,
    Cost,
    PipelineTime,
    FinishedAt,
}

/// One typed grid-column filter. `present` is false when the caller sent no
/// constraint for the column (absent key, whole-key `null`, or an empty array).
/// `include_null` matches the column's own NULL bucket, and `values` are the
/// finite typed values OR'd together: a column present with only
/// `include_null` selects exactly the NULL bucket, and one present with only
/// `values` selects the non-NULL bucket.
#[derive(Debug, Clone)]
pub struct FilterValues<T> {
    pub present: bool,
    pub include_null: bool,
    pub values: Vec<T>,
}

impl<T> Default for FilterValues<T> {
    fn default() -> Self {
        Self { present: false, include_null: false, values: Vec::new() }
    }
}

/// Strictly typed per-column grid filters. Empty/absent columns impose no
/// constraint; a column with several values is OR within, AND across columns.
#[derive(Debug, Clone, Default)]
pub struct DocumentListFilters {
    pub file_name: FilterValues<String>,
    pub file_type: FilterValues<String>,
    pub file_size: FilterValues<i64>,
    pub uploaded_at: FilterValues<DateTime<Utc>>,
    pub status: FilterValues<String>,
    pub cost: FilterValues<rust_decimal::Decimal>,
    pub pipeline_time: FilterValues<i64>,
    pub finished_at: FilterValues<DateTime<Utc>>,
    /// Readable-content predicate, not a grid column: `Some(true)` keeps only
    /// documents with a current readable revision (the same canonical
    /// `content_current_revision` identity the status CASE reads),
    /// `Some(false)` keeps only documents without one, and `None` imposes no
    /// constraint. Applied inside the shared base CTE so the page, its total
    /// and the status counts always describe the same row set.
    pub readable: Option<bool>,
}

/// Typed extra search hints. Each present range is an OR alternative to the
/// literal / normalized / status search terms (never an AND with them): a row
/// matches when any active hint matches. Bounds are half-open `[min, max)`.
/// These are search hints, not grid-column value filters.
#[derive(Debug, Clone, Default)]
pub struct DocumentListSearchRanges {
    /// `revision.byte_size` — the same projection the Size column displays.
    pub file_size: Option<(i64, i64)>,
    /// `pipeline_time_ms` — the same projection the Time column displays.
    pub pipeline_time: Option<(i64, i64)>,
    /// Matches the upload instant OR the displayed finish instant.
    pub date: Option<(DateTime<Utc>, DateTime<Utc>)>,
}

#[derive(Debug, Clone)]
pub struct DocumentListPageCursor {
    pub created_at: DateTime<Utc>,
    pub document_id: Uuid,
    pub text_value: Option<String>,
    pub number_value: Option<i64>,
    /// Primary timestamp value for the `finished_at` sort — carried
    /// separately from `created_at`, which is only the tie-breaker.
    pub finished_value: Option<DateTime<Utc>>,
    pub value_is_null: bool,
}

/// One page worth of document-list rows. `cursor_*` fields describe the
/// `(created_at, id)` tuple of the last row returned, allowing the caller to
/// construct an opaque continuation token without re-reading the result.
pub struct ContentDocumentListPage {
    pub rows: Vec<ContentDocumentListRow>,
    pub has_more: bool,
}

/// Library-scoped filters and keyset ordering for one document-list page.
#[derive(Debug, Clone)]
pub struct DocumentListPageQuery<'a> {
    pub library_id: Uuid,
    pub include_deleted: bool,
    pub cursor: Option<&'a DocumentListPageCursor>,
    pub limit: u32,
    pub search: Option<&'a str>,
    /// Additional search pattern produced by the caller's Intl-aware
    /// normalization; OR'd alongside `search` over the same canonical fields.
    pub normalized_search: Option<&'a str>,
    /// Canonical status buckets a `searchStatus` hint matches. OR'd alongside
    /// the text search over the canonical fields.
    pub search_statuses: &'a [String],
    /// Strictly typed per-column grid filters.
    pub filters: &'a DocumentListFilters,
    /// Typed range hints, OR alternatives to the text/status search.
    pub search_ranges: &'a DocumentListSearchRanges,
    /// Snapshot instant captured once for the whole cursor chain so sorting a
    /// worker-holding duration is deterministic across pages.
    pub snapshot_at: DateTime<Utc>,
    pub sort: DocumentListSortColumn,
    pub sort_desc: bool,
    pub status_filter: &'a [String],
    pub id_filter: Option<&'a [Uuid]>,
}

/// Library-scoped filters and aggregate scope for the status-count pass.
#[derive(Debug, Clone)]
pub struct DocumentListCountQuery<'a> {
    pub library_id: Uuid,
    pub include_deleted: bool,
    pub search: Option<&'a str>,
    pub normalized_search: Option<&'a str>,
    pub search_statuses: &'a [String],
    pub filters: &'a DocumentListFilters,
    /// Typed range hints, OR alternatives to the text/status search.
    pub search_ranges: &'a DocumentListSearchRanges,
    /// The list page's status pill, applied to the counts too so the badges
    /// describe exactly the set the page is showing.
    pub status_filter: &'a [String],
    /// The resolved id filter (deep link / indexing invariant) the page uses.
    pub id_filter: Option<&'a [Uuid]>,
    pub snapshot_at: DateTime<Utc>,
}

/// Library-scoped request for one page of distinct facet values.
#[derive(Debug)]
pub struct DocumentListFacetQuery<'a> {
    pub library_id: Uuid,
    pub include_deleted: bool,
    pub column: DocumentFacetColumn,
    pub search: Option<&'a str>,
    pub normalized_search: Option<&'a str>,
    pub search_statuses: &'a [String],
    /// Extra substring filter applied to the facet value itself.
    pub facet_search: Option<&'a str>,
    /// Exact canonical values a facet-status-value hint matches (Status only).
    pub facet_search_statuses: &'a [String],
    /// A single typed facet-value range `(min, max)` bound as text and cast in
    /// SQL to the selected column's type (Size/Duration `::bigint`,
    /// Uploaded/Finished `::timestamptz`). `None` = no facet range hint.
    pub facet_search_range: Option<(String, String)>,
    pub filters: &'a DocumentListFilters,
    /// Typed range hints, OR alternatives to the text/status search.
    pub search_ranges: &'a DocumentListSearchRanges,
    /// The list page's status pill. It is not the grid column's own filter, so
    /// it stays applied even when the facet self-excludes `filters.status`.
    pub status_filter: &'a [String],
    pub snapshot_at: DateTime<Utc>,
    pub cursor: Option<&'a DocumentFacetCursorValue>,
    pub limit: u32,
    pub id_filter: Option<&'a [Uuid]>,
}

/// Typed keyset value for a facet page. The variant is fixed by the facet
/// column, so a cursor from another column is a decode mismatch the HTTP layer
/// rejects.
#[derive(Debug, Clone)]
pub enum DocumentFacetCursorValue {
    Text(String),
    Number(i64),
    Timestamp(DateTime<Utc>),
    Decimal(rust_decimal::Decimal),
    Null,
}

/// One distinct facet value with its row count. Exactly one of the typed
/// value slots is populated (or none for the NULL group).
#[derive(Debug, Clone, Default, FromRow)]
pub struct DocumentFacetRow {
    pub value_text: Option<String>,
    pub value_number: Option<i64>,
    pub value_timestamp: Option<DateTime<Utc>>,
    pub value_decimal: Option<rust_decimal::Decimal>,
    pub facet_count: i64,
}

/// One page of distinct facet values.
pub struct DocumentFacetPage {
    pub rows: Vec<DocumentFacetRow>,
    pub has_more: bool,
}

/// Canonical LIKE pattern for a user search: trimmed, lowercased and with
/// `\`, `%`, `_` escaped so the term matches literally.
fn normalize_search_pattern(value: Option<&str>) -> Option<String> {
    value.map(str::trim).filter(|value| !value.is_empty()).map(literal_like_pattern)
}

/// Every canonical data value a literal search term is matched against:
/// display name, external key, MIME type, derived status, byte size, cost,
/// pipeline duration and both ISO timestamps. All non-text values are cast to
/// canonical text and NULLs collapse to `''` so they never match a term.
const DOCUMENT_LIST_SEARCH_FIELD_EXPRESSIONS: [&str; 9] = [
    "lower(j.external_key)",
    "lower(j.projection_file_name)",
    "lower(coalesce(j.revision_mime_type, ''))",
    "lower(j.derived_status)",
    "coalesce(j.revision_byte_size::text, '')",
    "coalesce(j.cost_total::text, '')",
    "coalesce(j.pipeline_time_ms::text, '')",
    "to_char(j.created_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
    "coalesce(to_char(j.finished_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), '')",
];

fn document_list_search_fields_sql(param: &str) -> String {
    DOCUMENT_LIST_SEARCH_FIELD_EXPRESSIONS
        .iter()
        .map(|expression| format!("{expression} like {param} escape '\\'"))
        .collect::<Vec<_>>()
        .join(" or ")
}

/// The eight strictly-typed grid-column filter fragments, applied over the `j`
/// alias of the shared base CTE. Placeholders are fixed at $6..$29: per column,
/// `present` (bool), `values` (typed array) and `include_null` (bool). A
/// fragment whose `present` is false never narrows — that is what lets the
/// facet query disable exactly the selected column while keeping the statement
/// parameter-count stable.
const DOCUMENT_LIST_FILTERS_SQL: &str = "
              and (not $6::bool or j.projection_file_name = any($7::text[]) or ($8::bool and j.projection_file_name is null))
              and (not $9::bool or j.revision_mime_type = any($10::text[]) or ($11::bool and j.revision_mime_type is null))
              and (not $12::bool or j.revision_byte_size = any($13::bigint[]) or ($14::bool and j.revision_byte_size is null))
              and (not $15::bool or j.created_at = any($16::timestamptz[]) or ($17::bool and j.created_at is null))
              and (not $18::bool or j.derived_status = any($19::text[]) or ($20::bool and j.derived_status is null))
              and (not $21::bool or j.cost_total = any($22::numeric[]) or ($23::bool and j.cost_total is null))
              and (not $24::bool or j.pipeline_time_ms = any($25::bigint[]) or ($26::bool and j.pipeline_time_ms is null))
              and (not $27::bool or j.finished_at = any($28::timestamptz[]) or ($29::bool and j.finished_at is null))";

/// Library-scoped billing rollup health, shared by the document-list base CTE
/// and the standalone readability probe so both ask the database the same two
/// questions ($1 = library id). The list path fails closed on this health, and
/// the cost facet must fail closed on exactly the same rows.
const DOCUMENT_LIST_BILLING_HEALTH_CTE_SQL: &str = "billing_health as materialized (
            select
                exists (
                    select 1
                    from billing_execution_cost_rollup_state rollup_state
                    where rollup_state.library_id = $1
                      and rollup_state.is_dirty
                ) as rollup_dirty,
                (
                    select rollup_state.terminal_error_code
                    from billing_execution_cost_rollup_state rollup_state
                    where rollup_state.library_id = $1
                      and rollup_state.terminal_error_code is not null
                    order by rollup_state.owning_execution_id
                    limit 1
                ) as terminal_error_code
        )";

/// The single shared base CTE for the list, the status counts and the facet
/// aggregate: one projection, one scope predicate, one filter/search set.
///
/// Parameter layout, identical for every consumer:
/// `$1` library, `$2` include_deleted, `$3` search, `$4` normalized search,
/// `$5` searchStatus buckets, `$6..$29` column filters, `$30` snapshot,
/// `$31` id-filter-active, `$32` id filter, `$33/$34` file-size `[min,max)`,
/// `$35/$36` pipeline-time `[min,max)`, `$37/$38` date `[min,max)` (all NULL
/// when the caller sent no such range).
///
/// `filters.readable` is a three-state row constraint, not a typed value
/// filter, so it is rendered into the statement text instead of taking a bind:
/// the fixed `$1..$38` layout stays valid for every consumer and no caller has
/// to renumber its own parameters. Every caller passes the same `filters` value
/// it binds through `bind_document_list_base!`, so rows, total and status
/// counts always describe the same readable membership.
fn document_list_base_cte_sql(filters: &DocumentListFilters) -> String {
    let readable_sql = match filters.readable {
        None => "",
        Some(true) => "and j.readable_revision_id is not null",
        Some(false) => "and j.readable_revision_id is null",
    };
    let search_sql = format!(
        "and (
                ($3::text is null and $4::text is null and cardinality($5::text[]) = 0
                 and $33::bigint is null and $35::bigint is null and $37::timestamptz is null)
                or ($3::text is not null and ({}))
                or ($4::text is not null and ({}))
                or (cardinality($5::text[]) > 0 and lower(j.derived_status) = any($5))
                or ($33::bigint is not null
                    and j.revision_byte_size >= $33 and j.revision_byte_size < $34)
                or ($35::bigint is not null
                    and j.pipeline_time_ms >= $35 and j.pipeline_time_ms < $36)
                or ($37::timestamptz is not null and (
                      (j.created_at >= $37 and j.created_at < $38)
                      or (j.finished_at >= $37 and j.finished_at < $38)
                   ))
              )",
        document_list_search_fields_sql("$3"),
        document_list_search_fields_sql("$4"),
    );
    format!(
        "with {DOCUMENT_LIST_BILLING_HEALTH_CTE_SQL}, joined as (
            select
                d.id,
                d.workspace_id,
                d.library_id,
                d.external_key,
                current_revision.source_file_name as projection_file_name,
                d.document_state::text as document_state,
                d.created_at,
                d.deleted_at,
                current_revision.revision_id as active_revision_id,
                current_revision.revision_id as readable_revision_id,
                h.visibility_intent_id,
                h.latest_mutation_id,
                m.mutation_state::text as mutation_state,
                m.failure_code as mutation_failure_code,
                m.requested_at as mutation_requested_at,
                m.id as mutation_id,
                r.title as revision_title,
                r.mime_type as revision_mime_type,
                r.byte_size as revision_byte_size,
                r.source_uri as revision_source_uri,
                r.document_hint as revision_document_hint,
                r.content_source_kind::text as revision_content_source_kind,
                r.storage_key as revision_storage_key,
                kr.vector_state as knowledge_vector_state,
                kr.graph_state as knowledge_graph_state,
                ij.id as job_id,
                ij.job_kind::text as job_kind,
                ij.queue_state::text as job_queue_state,
                ij.queued_at as job_queued_at,
                ij.completed_at as job_completed_at,
                a.current_stage as attempt_current_stage,
                a.started_at as attempt_started_at,
                a.finished_at as attempt_finished_at,
                a.failure_code as attempt_failure_code,
                a.retryable as attempt_retryable,
                a.heartbeat_at as attempt_heartbeat_at,
                a.failure_message as attempt_failure_message,
                a.progress_percent as attempt_progress_percent,
                case
                    when billing_health.rollup_dirty
                      or billing_health.terminal_error_code is not null then null
                    else c.cost_total
                end as cost_total,
                case
                    when billing_health.rollup_dirty
                      or billing_health.terminal_error_code is not null then null
                    else c.cost_currency_code
                end as cost_currency_code,
                coalesce(c.cost_mixed_currency, false) as billing_cost_mixed_currency,
                billing_health.rollup_dirty as billing_rollup_dirty,
                billing_health.terminal_error_code as billing_rollup_terminal_error_code,
                case
                    when {DERIVED_STATUS_CASE_SQL} = 'processing' then null
                    else coalesce(ij.completed_at, a.finished_at)
                end as finished_at,
                case
                    when a.started_at is null then null
                    when {DERIVED_STATUS_CASE_SQL} = 'processing'
                        then greatest(0, floor(extract(epoch from ($30::timestamptz - a.started_at)) * 1000))::bigint
                    when {DERIVED_STATUS_CASE_SQL} = 'queued'
                        then greatest(0, floor(extract(epoch from (coalesce(ij.completed_at, a.finished_at, $30::timestamptz) - a.started_at)) * 1000))::bigint
                    when coalesce(ij.completed_at, a.finished_at) is null then null
                    else greatest(0, floor(extract(epoch from (coalesce(ij.completed_at, a.finished_at) - a.started_at)) * 1000))::bigint
                end as pipeline_time_ms,
                {DERIVED_STATUS_CASE_SQL} as derived_status
            from content_document d
            {CURRENT_DOCUMENT_REVISION_JOIN_SQL}
            left join content_document_head h on h.document_id = d.id
            left join content_revision r
                on r.id = current_revision.revision_id
            left join knowledge_revision kr
                on kr.revision_id = current_revision.revision_id
               and kr.document_id = d.id
               and kr.workspace_id = d.workspace_id
               and kr.library_id = d.library_id
            left join content_mutation m on m.id = h.latest_mutation_id
            left join lateral (
                {LATEST_DOCUMENT_INGEST_JOB_SQL}
            ) ij on true
            left join lateral (
                select ia.*
                from ingest_attempt ia
                where ia.job_id = ij.id
                order by ia.attempt_number desc
                limit 1
            ) a on true
            cross join billing_health
            -- A derived execution-cost row is not evidence that a provider price was
            -- observed: rows without a settled or an unpriced call record nothing, and
            -- unpriced calls carry no charge. This grid DTO has no coverage field, so it
            -- must not label a partially or unreliably measured sum as a total: the cost
            -- is exposed only when the document holds at least one settled call, no
            -- unpriced or unresolved call, and a single currency. That keeps a genuinely
            -- priced zero visible while withholding every sum the billing detail
            -- surfaces would serve alongside partial/unknown coverage. A lateral lookup
            -- uses idx_billing_execution_cost_library_document and prevents generic plans
            -- from running a quadratic nested loop over a materialized whole-library CTE.
            left join lateral (
                select
                    document_cost.cost_mixed_currency,
                    case when document_cost.measured then document_cost.cost_total end
                        as cost_total,
                    case when document_cost.measured then document_cost.cost_currency_code end
                        as cost_currency_code
                from (
                    select
                        count(distinct bec.currency_code) > 1 as cost_mixed_currency,
                        count(distinct bec.currency_code) <= 1
                          and coalesce(sum(bec.unpriced_provider_call_count), 0) = 0
                          and coalesce(sum(bec.provider_call_count), 0) > 0 as measured,
                        coalesce(sum(bec.total_cost), 0) as cost_total,
                        min(bec.currency_code) as cost_currency_code
                    from billing_execution_cost bec
                    where not billing_health.rollup_dirty
                      and billing_health.terminal_error_code is null
                      and bec.library_id = $1
                      and bec.knowledge_document_id = d.id
                      and (bec.provider_call_count > 0 or bec.unpriced_provider_call_count > 0)
                ) document_cost
            ) c on true
            where d.library_id = $1
              and ($2::bool or (d.document_state = 'active' and d.deleted_at is null))
              and (not $31::bool or d.id = any($32::uuid[]))
        ), base as (
            select * from joined j
            where true
              {search_sql}
              {DOCUMENT_LIST_FILTERS_SQL}
              {readable_sql}
        )",
    )
}

/// Binds the fixed `$1..$38` base-CTE parameters in the one canonical order
/// every consumer shares. `exclude` disables exactly the selected facet
/// column's filter by binding its `present` flag false.
macro_rules! bind_document_list_base {
    ($query:expr, $library_id:expr, $include_deleted:expr, $search:expr, $normalized_search:expr,
     $search_statuses:expr, $filters:expr, $search_ranges:expr, $snapshot_at:expr, $id_filter:expr,
     $exclude:expr) => {{
        let filters = $filters;
        let excluded = $exclude;
        let ranges = $search_ranges;
        $query
            .bind($library_id)
            .bind($include_deleted)
            .bind($search)
            .bind($normalized_search)
            .bind($search_statuses)
            .bind(filters.file_name.present && excluded != Some(DocumentFacetColumn::FileName))
            .bind(filters.file_name.values.as_slice())
            .bind(filters.file_name.include_null)
            .bind(filters.file_type.present && excluded != Some(DocumentFacetColumn::FileType))
            .bind(filters.file_type.values.as_slice())
            .bind(filters.file_type.include_null)
            .bind(filters.file_size.present && excluded != Some(DocumentFacetColumn::FileSize))
            .bind(filters.file_size.values.as_slice())
            .bind(filters.file_size.include_null)
            .bind(filters.uploaded_at.present && excluded != Some(DocumentFacetColumn::UploadedAt))
            .bind(filters.uploaded_at.values.as_slice())
            .bind(filters.uploaded_at.include_null)
            .bind(filters.status.present && excluded != Some(DocumentFacetColumn::Status))
            .bind(filters.status.values.as_slice())
            .bind(filters.status.include_null)
            .bind(filters.cost.present && excluded != Some(DocumentFacetColumn::Cost))
            .bind(filters.cost.values.as_slice())
            .bind(filters.cost.include_null)
            .bind(
                filters.pipeline_time.present
                    && excluded != Some(DocumentFacetColumn::PipelineTime),
            )
            .bind(filters.pipeline_time.values.as_slice())
            .bind(filters.pipeline_time.include_null)
            .bind(filters.finished_at.present && excluded != Some(DocumentFacetColumn::FinishedAt))
            .bind(filters.finished_at.values.as_slice())
            .bind(filters.finished_at.include_null)
            .bind($snapshot_at)
            .bind($id_filter.is_some())
            .bind($id_filter.unwrap_or(&[]))
            .bind(ranges.file_size.map(|(min, _)| min))
            .bind(ranges.file_size.map(|(_, max)| max))
            .bind(ranges.pipeline_time.map(|(min, _)| min))
            .bind(ranges.pipeline_time.map(|(_, max)| max))
            .bind(ranges.date.map(|(min, _)| min))
            .bind(ranges.date.map(|(_, max)| max))
    }};
}

/// Typed facet-value range predicate for the selected column. Bounds are bound
/// as text and cast explicitly (`::text::bigint` / `::text::timestamptz`) so no
/// text parameter is ever inferred as a numeric wire type. `false` for columns
/// that accept no range hint.
fn document_facet_range_sql(column: DocumentFacetColumn) -> &'static str {
    match column {
        DocumentFacetColumn::FileSize => {
            "(j.revision_byte_size >= $45::text::bigint and j.revision_byte_size < $46::text::bigint)"
        }
        DocumentFacetColumn::PipelineTime => {
            "(j.pipeline_time_ms >= $45::text::bigint and j.pipeline_time_ms < $46::text::bigint)"
        }
        DocumentFacetColumn::UploadedAt => {
            "(j.created_at >= $45::text::timestamptz and j.created_at < $46::text::timestamptz)"
        }
        DocumentFacetColumn::FinishedAt => {
            "(j.finished_at >= $45::text::timestamptz and j.finished_at < $46::text::timestamptz)"
        }
        _ => "false",
    }
}

/// Per-column SQL for the facet aggregate: which canonical value slot is
/// populated, the value expression `facetSearch` matches, the deterministic
/// value ordering and the typed keyset predicate ($40 cursor, $41 null-bucket,
/// $39 facet search, $42 limit; $43 status pill, $44 facet statuses, $45/$46
/// facet range bounds).
struct DocumentFacetSql {
    value_text: &'static str,
    value_number: &'static str,
    value_timestamp: &'static str,
    value_decimal: &'static str,
    value_expr: &'static str,
    order_sql: &'static str,
    keyset_sql: &'static str,
}

fn document_facet_sql(column: DocumentFacetColumn) -> DocumentFacetSql {
    const TEXT_KEYSET: &str = "and (case when $41 then false when $40::text is null then true else (f.value_text is null or f.value_text > $40::text) end)";
    const NUMBER_KEYSET: &str = "and (case when $41 then false when $40::bigint is null then true else (f.value_number is null or f.value_number > $40::bigint) end)";
    const TIMESTAMP_KEYSET: &str = "and (case when $41 then false when $40::timestamptz is null then true else (f.value_timestamp is null or f.value_timestamp > $40::timestamptz) end)";
    const DECIMAL_KEYSET: &str = "and (case when $41 then false when $40::numeric is null then true else (f.value_decimal is null or f.value_decimal > $40::numeric) end)";
    match column {
        DocumentFacetColumn::FileName => DocumentFacetSql {
            value_text: "j.projection_file_name",
            value_number: "null::bigint",
            value_timestamp: "null::timestamptz",
            value_decimal: "null::numeric",
            value_expr: "j.projection_file_name",
            order_sql: "f.value_text asc nulls last",
            keyset_sql: TEXT_KEYSET,
        },
        DocumentFacetColumn::FileType => DocumentFacetSql {
            value_text: "j.revision_mime_type",
            value_number: "null::bigint",
            value_timestamp: "null::timestamptz",
            value_decimal: "null::numeric",
            value_expr: "j.revision_mime_type",
            order_sql: "f.value_text asc nulls last",
            keyset_sql: TEXT_KEYSET,
        },
        DocumentFacetColumn::Status => DocumentFacetSql {
            value_text: "j.derived_status",
            value_number: "null::bigint",
            value_timestamp: "null::timestamptz",
            value_decimal: "null::numeric",
            value_expr: "j.derived_status",
            order_sql: "f.value_text asc nulls last",
            keyset_sql: TEXT_KEYSET,
        },
        DocumentFacetColumn::FileSize => DocumentFacetSql {
            value_text: "null::text",
            value_number: "j.revision_byte_size",
            value_timestamp: "null::timestamptz",
            value_decimal: "null::numeric",
            value_expr: "j.revision_byte_size::text",
            order_sql: "f.value_number asc nulls last",
            keyset_sql: NUMBER_KEYSET,
        },
        DocumentFacetColumn::PipelineTime => DocumentFacetSql {
            value_text: "null::text",
            value_number: "j.pipeline_time_ms",
            value_timestamp: "null::timestamptz",
            value_decimal: "null::numeric",
            value_expr: "j.pipeline_time_ms::text",
            order_sql: "f.value_number asc nulls last",
            keyset_sql: NUMBER_KEYSET,
        },
        DocumentFacetColumn::UploadedAt => DocumentFacetSql {
            value_text: "null::text",
            value_number: "null::bigint",
            value_timestamp: "j.created_at",
            value_decimal: "null::numeric",
            value_expr: "to_char(j.created_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
            order_sql: "f.value_timestamp asc nulls last",
            keyset_sql: TIMESTAMP_KEYSET,
        },
        DocumentFacetColumn::FinishedAt => DocumentFacetSql {
            value_text: "null::text",
            value_number: "null::bigint",
            value_timestamp: "j.finished_at",
            value_decimal: "null::numeric",
            value_expr: "coalesce(to_char(j.finished_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), '')",
            order_sql: "f.value_timestamp asc nulls last",
            keyset_sql: TIMESTAMP_KEYSET,
        },
        DocumentFacetColumn::Cost => DocumentFacetSql {
            value_text: "null::text",
            value_number: "null::bigint",
            value_timestamp: "null::timestamptz",
            value_decimal: "j.cost_total",
            value_expr: "j.cost_total::text",
            order_sql: "f.value_decimal asc nulls last",
            keyset_sql: DECIMAL_KEYSET,
        },
    }
}

/// Whether one document-list or document-facet read genuinely consumes
/// per-document cost, and so must be withheld while the library rollup
/// reconciles. One owner shared by the list and facet paths so neither can
/// approximate the other with a narrower predicate.
///
/// * `sort` — a cost-ordered list orders rows by the withheld value.
/// * `search` / `normalized_search` — a literal or Intl-normalized term matches
///   the canonical CTO cost expression over the same rows (see
///   `DOCUMENT_LIST_SEARCH_FIELD_EXPRESSIONS`), so the matching set itself
///   depends on the rollup generation.
/// * `filters` — a selected cost column filter values rows by the withheld
///   cost. The facet caller passes the raw filters; for the cost facet the
///   column check below is the full answer and the self-exclusion of that
///   column's filter is irrelevant.
/// * `facet_column` — `Some(Cost)` is cost-dependent by construction even
///   though the facet self-excludes its own filter: its values *are* the
///   withheld cost.
///
/// Duration/status/range/status-pill/indexing and id filters are not
/// cost-dependent, so a metadata read still serves real rows while pending.
pub fn document_scope_reads_cost(
    sort: Option<DocumentListSortColumn>,
    search: Option<&str>,
    normalized_search: Option<&str>,
    filters: &DocumentListFilters,
    facet_column: Option<DocumentFacetColumn>,
) -> bool {
    let text_search_present =
        |value: Option<&str>| value.is_some_and(|value| !value.trim().is_empty());
    facet_column == Some(DocumentFacetColumn::Cost)
        || sort == Some(DocumentListSortColumn::Cost)
        || filters.cost.present
        || text_search_present(search)
        || text_search_present(normalized_search)
}

/// Keyset-paginated fetch for the document list surface.
///
/// * `limit` is clamped to 1..=200 by the caller.
/// * `cursor` carries the complete ordering tuple for the selected sort:
///   primary value/null bucket plus `(created_at, id)` tie-breakers. Rows
///   strictly after that tuple in the requested direction are returned.
/// * `include_deleted` mirrors the query parameter on the HTTP surface.
/// * `search` applies a case-insensitive, literal substring filter to either
///   the persisted `external_key` or the rendered display file name.
/// * The join strategy is:
///   ```text
///   content_document
///     LEFT JOIN content_document_head ON (document_id)
///     LEFT JOIN content_revision       ON (active or readable)
///     LEFT JOIN content_mutation       ON (latest_mutation_id)
///     LEFT JOIN ingest_job             ON (mutation_id)
///     LEFT JOIN LATERAL ingest_attempt ON (job_id, attempt_number DESC)
///   ```
///   Every join is LEFT so documents without a head/mutation/job still show.
/// * A `None` `id_filter` leaves every document eligible; `Some(ids)` restricts
///   the page to exactly those documents, `Some(&[])` included — that one is an
///   empty page. An empty slice used to mean "no filter", which turned a caller
///   that had resolved a genuinely empty set into a request for the whole
///   library.
pub async fn list_document_page_rows(
    postgres: &PgPool,
    query: DocumentListPageQuery<'_>,
) -> Result<ContentDocumentListPage, sqlx::Error> {
    list_document_page_rows_with_executor(postgres, query).await
}

/// Row read shared by the public list and the snapshot-coherent
/// `read_document_list_page`. Takes an executor so the consolidated read can
/// run it inside its REPEATABLE READ transaction.
async fn list_document_page_rows_with_executor<'e, E>(
    executor: E,
    query: DocumentListPageQuery<'_>,
) -> Result<ContentDocumentListPage, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    let DocumentListPageQuery {
        library_id,
        include_deleted,
        cursor,
        limit,
        search,
        normalized_search,
        search_statuses,
        filters,
        search_ranges,
        snapshot_at,
        sort,
        sort_desc,
        status_filter,
        id_filter,
    } = query;
    // Fetch `limit + 1` rows so we can report `has_more` without a COUNT(*).
    let fetch_limit = i64::from(limit) + 1;
    let search_pattern = normalize_search_pattern(search);
    let normalized_search_pattern = normalize_search_pattern(normalized_search);

    // Separate ORDER BY strings for the inner CTE (on `j.` alias inside
    // `joined`) and the outer SELECT (on `p.` alias inside `page`). They
    // share the same column set but live in different alias namespaces.
    // Every alternate sort falls back through `j.created_at desc,
    // j.id desc` as the secondary key so pagination stays deterministic
    // even when the primary column is NULL / tied.
    let (joined_order_sql, page_order_sql) = match (sort, sort_desc) {
        (DocumentListSortColumn::CreatedAt, true) => {
            ("j.created_at desc, j.id desc", "p.created_at desc, p.id desc")
        }
        (DocumentListSortColumn::CreatedAt, false) => {
            ("j.created_at asc, j.id asc", "p.created_at asc, p.id asc")
        }
        (DocumentListSortColumn::ExternalKey, true) => (
            "lower(j.projection_file_name) desc nulls last, j.created_at desc, j.id desc",
            "lower(p.projection_file_name) desc nulls last, p.created_at desc, p.id desc",
        ),
        (DocumentListSortColumn::ExternalKey, false) => (
            "lower(j.projection_file_name) asc nulls last, j.created_at desc, j.id desc",
            "lower(p.projection_file_name) asc nulls last, p.created_at desc, p.id desc",
        ),
        (DocumentListSortColumn::MimeType, true) => (
            "j.revision_mime_type desc nulls last, j.created_at desc, j.id desc",
            "p.revision_mime_type desc nulls last, p.created_at desc, p.id desc",
        ),
        (DocumentListSortColumn::MimeType, false) => (
            "j.revision_mime_type asc nulls last, j.created_at desc, j.id desc",
            "p.revision_mime_type asc nulls last, p.created_at desc, p.id desc",
        ),
        (DocumentListSortColumn::ByteSize, true) => (
            "j.revision_byte_size desc nulls last, j.created_at desc, j.id desc",
            "p.revision_byte_size desc nulls last, p.created_at desc, p.id desc",
        ),
        (DocumentListSortColumn::ByteSize, false) => (
            "j.revision_byte_size asc nulls last, j.created_at desc, j.id desc",
            "p.revision_byte_size asc nulls last, p.created_at desc, p.id desc",
        ),
        (DocumentListSortColumn::DerivedStatus, true) => (
            "j.derived_status desc, j.created_at desc, j.id desc",
            "p.derived_status desc, p.created_at desc, p.id desc",
        ),
        (DocumentListSortColumn::DerivedStatus, false) => (
            "j.derived_status asc, j.created_at desc, j.id desc",
            "p.derived_status asc, p.created_at desc, p.id desc",
        ),
        (DocumentListSortColumn::Cost, true) => (
            "j.cost_total desc nulls last, j.created_at desc, j.id desc",
            "p.cost_total desc nulls last, p.created_at desc, p.id desc",
        ),
        (DocumentListSortColumn::Cost, false) => (
            "j.cost_total asc nulls last, j.created_at desc, j.id desc",
            "p.cost_total asc nulls last, p.created_at desc, p.id desc",
        ),
        (DocumentListSortColumn::PipelineTime, true) => (
            "j.pipeline_time_ms desc nulls last, j.created_at desc, j.id desc",
            "p.pipeline_time_ms desc nulls last, p.created_at desc, p.id desc",
        ),
        (DocumentListSortColumn::PipelineTime, false) => (
            "j.pipeline_time_ms asc nulls last, j.created_at desc, j.id desc",
            "p.pipeline_time_ms asc nulls last, p.created_at desc, p.id desc",
        ),
        (DocumentListSortColumn::FinishedAt, true) => (
            "j.finished_at desc nulls last, j.created_at desc, j.id desc",
            "p.finished_at desc nulls last, p.created_at desc, p.id desc",
        ),
        (DocumentListSortColumn::FinishedAt, false) => (
            "j.finished_at asc nulls last, j.created_at desc, j.id desc",
            "p.finished_at asc nulls last, p.created_at desc, p.id desc",
        ),
    };

    // Every supported sort uses a complete keyset: primary value (with an
    // explicit NULL bucket where applicable), then created_at and id as stable
    // tie-breakers. This avoids OFFSET drift when rows change between requests.
    let keyset_sql = match (sort, sort_desc) {
        (DocumentListSortColumn::CreatedAt, true) => {
            "and ($39::timestamptz is null or (j.created_at, j.id) < ($39, $40))"
        }
        (DocumentListSortColumn::CreatedAt, false) => {
            "and ($39::timestamptz is null or (j.created_at, j.id) > ($39, $40))"
        }
        (DocumentListSortColumn::ExternalKey, true) => {
            "and ($39::timestamptz is null or case when $44 then j.projection_file_name is null and (j.created_at, j.id) < ($39, $40) else j.projection_file_name is null or (lower(j.projection_file_name), j.created_at, j.id) < ($41, $39, $40) end)"
        }
        (DocumentListSortColumn::ExternalKey, false) => {
            "and ($39::timestamptz is null or case when $44 then j.projection_file_name is null and (j.created_at, j.id) < ($39, $40) else j.projection_file_name is null or lower(j.projection_file_name) > $41 or (lower(j.projection_file_name) = $41 and (j.created_at, j.id) < ($39, $40)) end)"
        }
        (DocumentListSortColumn::MimeType, true) => {
            "and ($39::timestamptz is null or case when $44 then j.revision_mime_type is null and (j.created_at, j.id) < ($39, $40) else j.revision_mime_type is null or (j.revision_mime_type, j.created_at, j.id) < ($41, $39, $40) end)"
        }
        (DocumentListSortColumn::MimeType, false) => {
            "and ($39::timestamptz is null or case when $44 then j.revision_mime_type is null and (j.created_at, j.id) < ($39, $40) else j.revision_mime_type is null or j.revision_mime_type > $41 or (j.revision_mime_type = $41 and (j.created_at, j.id) < ($39, $40)) end)"
        }
        (DocumentListSortColumn::ByteSize, true) => {
            "and ($39::timestamptz is null or case when $44 then j.revision_byte_size is null and (j.created_at, j.id) < ($39, $40) else j.revision_byte_size is null or (j.revision_byte_size, j.created_at, j.id) < ($42, $39, $40) end)"
        }
        (DocumentListSortColumn::ByteSize, false) => {
            "and ($39::timestamptz is null or case when $44 then j.revision_byte_size is null and (j.created_at, j.id) < ($39, $40) else j.revision_byte_size is null or j.revision_byte_size > $42 or (j.revision_byte_size = $42 and (j.created_at, j.id) < ($39, $40)) end)"
        }
        (DocumentListSortColumn::DerivedStatus, true) => {
            "and ($39::timestamptz is null or (j.derived_status, j.created_at, j.id) < ($41, $39, $40))"
        }
        (DocumentListSortColumn::DerivedStatus, false) => {
            "and ($39::timestamptz is null or j.derived_status > $41 or (j.derived_status = $41 and (j.created_at, j.id) < ($39, $40)))"
        }
        (DocumentListSortColumn::Cost, true) => {
            "and ($39::timestamptz is null or case when $44 then j.cost_total is null and (j.created_at, j.id) < ($39, $40) else j.cost_total is null or (j.cost_total, j.created_at, j.id) < ($41::text::numeric, $39, $40) end)"
        }
        (DocumentListSortColumn::Cost, false) => {
            "and ($39::timestamptz is null or case when $44 then j.cost_total is null and (j.created_at, j.id) < ($39, $40) else j.cost_total is null or j.cost_total > $41::text::numeric or (j.cost_total = $41::text::numeric and (j.created_at, j.id) < ($39, $40)) end)"
        }
        (DocumentListSortColumn::PipelineTime, true) => {
            "and ($39::timestamptz is null or case when $44 then j.pipeline_time_ms is null and (j.created_at, j.id) < ($39, $40) else j.pipeline_time_ms is null or (j.pipeline_time_ms, j.created_at, j.id) < ($42::bigint, $39, $40) end)"
        }
        (DocumentListSortColumn::PipelineTime, false) => {
            "and ($39::timestamptz is null or case when $44 then j.pipeline_time_ms is null and (j.created_at, j.id) < ($39, $40) else j.pipeline_time_ms is null or j.pipeline_time_ms > $42::bigint or (j.pipeline_time_ms = $42::bigint and (j.created_at, j.id) < ($39, $40)) end)"
        }
        (DocumentListSortColumn::FinishedAt, true) => {
            "and ($39::timestamptz is null or case when $44 then j.finished_at is null and (j.created_at, j.id) < ($39, $40) else j.finished_at is null or (j.finished_at, j.created_at, j.id) < ($43, $39, $40) end)"
        }
        (DocumentListSortColumn::FinishedAt, false) => {
            "and ($39::timestamptz is null or case when $44 then j.finished_at is null and (j.created_at, j.id) < ($39, $40) else j.finished_at is null or j.finished_at > $43 or (j.finished_at = $43 and (j.created_at, j.id) < ($39, $40)) end)"
        }
    };

    // `derived_status` mirrors apps/web/src/pages/documents/mappers.ts priority
    // chain on the Postgres-only signals we have in the list path. The 5
    // buckets the frontend filter surface exposes are:
    //   canceled / failed / processing / queued / ready
    // The graph_ready vs readable vs graph_sparse split is NOT part of this
    // derivation — that requires the knowledge revision state which isn't in
    // the CTE. `ready` here means "readable revision exists and no terminal
    // failure signal" — the inspector panel surfaces the finer split.
    // Same LATERAL protection as `aggregate_document_list_status_counts`:
    // a content_mutation can own many ingest_job rows (retry, requeue,
    // one bulk-import mutation can carry many document jobs), so
    // the join must return at most one job per document. The selected job
    // is from the newest mutation for this document; state priority is a
    // retry tie-breaker inside that mutation. The active revision is also
    // joined in the inner CTE so `ORDER BY revision_mime_type` /
    // `revision_byte_size` (the file-type / file-size column headers)
    // can push down into keyset sort.
    let sql = format!(
        "{base},
        page as (
            select * from base j
            where true
              {keyset_sql}
              and (cardinality($45::text[]) = 0 or j.derived_status = any($45))
            order by {joined_order_sql}
            limit $46
        )
        select
            p.id,
            p.workspace_id,
            p.library_id,
            p.external_key,
            p.projection_file_name,
            p.document_state,
            p.created_at,
            p.deleted_at,
            p.active_revision_id,
            p.readable_revision_id,
            p.visibility_intent_id,
            p.revision_title,
            p.revision_mime_type,
            p.revision_byte_size,
            p.revision_source_uri,
            p.revision_document_hint,
            p.revision_content_source_kind,
            p.revision_storage_key,
            p.knowledge_vector_state,
            p.knowledge_graph_state,
            p.mutation_id,
            p.mutation_state,
            p.mutation_failure_code,
            p.mutation_requested_at,
            p.job_id,
            p.job_kind,
            p.job_queue_state,
            p.job_queued_at,
            p.job_completed_at,
            p.attempt_current_stage,
            p.attempt_started_at,
            p.attempt_finished_at,
            p.attempt_failure_code,
            p.attempt_retryable,
            p.attempt_heartbeat_at,
            p.attempt_failure_message,
            p.attempt_progress_percent,
            p.finished_at,
            p.pipeline_time_ms,
            p.cost_total,
            p.cost_currency_code,
            p.billing_cost_mixed_currency,
            p.billing_rollup_dirty,
            p.billing_rollup_terminal_error_code
        from page p
        order by {page_order_sql}",
        base = document_list_base_cte_sql(filters),
    );

    // Bind order: the fixed base layout $1..$38
    // (see `document_list_base_cte_sql`), then the page-specific
    //             $39 cursor_ts, $40 cursor_id, $41 cursor_text,
    //             $42 cursor_number, $43 cursor_finished, $44 cursor_is_null,
    //             $45 status_filter, $46 fetch_limit.
    //
    // `persistent(false)` forces each execution to re-plan using
    // concrete parameter values. Postgres caches prepared-statement
    // plans per connection and, after ~5 executions, switches to a
    // "generic plan" that ignores parameter values — on this query
    // (with highly selective `status_filter` / sort-column variants)
    // the generic plan collapses to a full sequential scan and ran
    // at ~4 s on the reference library even though the custom plan
    // finishes in 3 ms. Re-planning per call costs a few hundred µs
    // and keeps latency deterministic.
    let cursor_ts = cursor.map(|value| value.created_at);
    let cursor_id = cursor.map(|value| value.document_id);
    let cursor_text = cursor.and_then(|value| value.text_value.as_deref());
    let cursor_number = cursor.and_then(|value| value.number_value);
    let cursor_finished = cursor.and_then(|value| value.finished_value);
    let cursor_is_null = cursor.is_some_and(|value| value.value_is_null);
    let query =
        sqlx::query_as::<_, ContentDocumentListRow>(sqlx::AssertSqlSafe(&*sql)).persistent(false);
    let query = bind_document_list_base!(
        query,
        library_id,
        include_deleted,
        search_pattern,
        normalized_search_pattern,
        search_statuses,
        filters,
        search_ranges,
        snapshot_at,
        id_filter,
        None
    );
    let query = query
        .bind(cursor_ts)
        .bind(cursor_id)
        .bind(cursor_text)
        .bind(cursor_number)
        .bind(cursor_finished)
        .bind(cursor_is_null)
        .bind(status_filter)
        .bind(fetch_limit);

    let mut rows = query.fetch_all(executor).await?;
    let has_more = rows.len() > limit as usize;
    if has_more {
        rows.truncate(limit as usize);
    }
    Ok(ContentDocumentListPage { rows, has_more })
}

/// Per-bucket counts matching the `derived_status` column the list CTE
/// emits. Used by the documents page filter strip to populate pill
/// badges without an extra endpoint round-trip. `readable` is the one
/// non-status number: documents in this same filtered set that carry a
/// current readable revision, whatever operational bucket they landed in.
#[derive(Debug, Clone, Default, FromRow)]
pub struct DocumentListStatusCountsRow {
    pub total: Option<i64>,
    pub ready: Option<i64>,
    pub processing: Option<i64>,
    pub queued: Option<i64>,
    pub paused: Option<i64>,
    pub failed: Option<i64>,
    pub canceled: Option<i64>,
    pub pending_materialization: Option<i64>,
    pub empty: Option<i64>,
    pub readable: Option<i64>,
}

/// One pass over the same CASE derivation used by `list_document_page_rows`
/// producing the eight bucket counts plus the overall total and the readable
/// intersection. Called only when the caller opts in via `includeTotal=true` —
/// otherwise every page-flip would pay for an unbounded aggregate.
pub async fn aggregate_document_list_status_counts(
    postgres: &PgPool,
    query: DocumentListCountQuery<'_>,
) -> Result<DocumentListStatusCountsRow, sqlx::Error> {
    aggregate_document_list_status_counts_with_executor(postgres, query).await
}

async fn aggregate_document_list_status_counts_with_executor<'e, E>(
    executor: E,
    query: DocumentListCountQuery<'_>,
) -> Result<DocumentListStatusCountsRow, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    let DocumentListCountQuery {
        library_id,
        include_deleted,
        search,
        normalized_search,
        search_statuses,
        filters,
        search_ranges,
        status_filter,
        id_filter,
        snapshot_at,
    } = query;
    let search_pattern = normalize_search_pattern(search);
    let normalized_search_pattern = normalize_search_pattern(normalized_search);
    // The base CTE is shared with `list_document_page_rows` and the facet
    // aggregate so the pill counts, the page and the facet counts can never
    // disagree about which rows carry a given `derived_status`. The status pill
    // and the resolved id filter are applied here exactly as the page applies
    // them, so `includeTotal` describes the page's own set.
    let sql = format!(
        "{base}
        select
            count(*)::bigint as total,
            count(*) filter (where derived_status = 'ready')::bigint as ready,
            count(*) filter (where derived_status = 'processing')::bigint as processing,
            count(*) filter (where derived_status = 'queued')::bigint as queued,
            count(*) filter (where derived_status = 'paused')::bigint as paused,
            count(*) filter (where derived_status = 'failed')::bigint as failed,
            count(*) filter (where derived_status = 'canceled')::bigint as canceled,
            count(*) filter (where derived_status = 'pending_materialization')::bigint as pending_materialization,
            count(*) filter (where derived_status = 'empty')::bigint as empty,
            count(*) filter (where (cardinality($39::text[]) = 0 or derived_status = any($39)) and readable_revision_id is not null)::bigint as readable
        from base
        where (cardinality($39::text[]) = 0 or derived_status = any($39))",
        base = document_list_base_cte_sql(filters),
    );
    let query = sqlx::query_as::<_, DocumentListStatusCountsRow>(sqlx::AssertSqlSafe(&*sql));
    let query = bind_document_list_base!(
        query,
        library_id,
        include_deleted,
        search_pattern,
        normalized_search_pattern,
        search_statuses,
        filters,
        search_ranges,
        snapshot_at,
        id_filter,
        None
    );
    let query = query.bind(status_filter);
    query.fetch_one(executor).await
}

/// One statement's worth of scope facts for a document-list or facet read:
/// the library rollup health, the whole-scope NULL-cost probe, the eight
/// derived-status bucket counts, the readable intersection, and the ephemeral
/// `scope_fingerprint` of every allowed row identity. Read in the same
/// REPEATABLE READ snapshot as the rows it describes, so health is observable
/// even when the page has zero rows and a concurrent dirty generation cannot be
/// observed by only part of one response.
///
/// `scope_fingerprint` is a snapshot identity, not persisted state and not a
/// second read model: a continuation token can carry it to prove that the
/// population it was created against is still the population being paged.
#[derive(Debug, Clone, FromRow)]
pub struct DocumentListScopeRead {
    pub rollup_dirty: bool,
    pub terminal_error_code: Option<String>,
    pub has_mixed_currency_cost: bool,
    pub total: Option<i64>,
    pub ready: Option<i64>,
    pub processing: Option<i64>,
    pub queued: Option<i64>,
    pub paused: Option<i64>,
    pub failed: Option<i64>,
    pub canceled: Option<i64>,
    pub pending_materialization: Option<i64>,
    pub empty: Option<i64>,
    pub readable: Option<i64>,
    pub scope_fingerprint: String,
}

impl DocumentListScopeRead {
    #[must_use]
    pub fn status_counts(&self) -> DocumentListStatusCountsRow {
        DocumentListStatusCountsRow {
            total: self.total,
            ready: self.ready,
            processing: self.processing,
            queued: self.queued,
            paused: self.paused,
            failed: self.failed,
            canceled: self.canceled,
            pending_materialization: self.pending_materialization,
            empty: self.empty,
            readable: self.readable,
        }
    }
}

/// Runs the scope aggregate through an executor. `exclude` disables exactly
/// the selected facet column's own filter (as the facet read does); the list
/// path passes `None` so the cost filter is honored in its total and the
/// returned page can never be advertised with a total that ignored it.
async fn document_list_scope_read_with_executor<'e, E>(
    executor: E,
    query: DocumentListCountQuery<'_>,
    exclude: Option<DocumentFacetColumn>,
) -> Result<DocumentListScopeRead, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    let DocumentListCountQuery {
        library_id,
        include_deleted,
        search,
        normalized_search,
        search_statuses,
        filters,
        search_ranges,
        status_filter,
        id_filter,
        snapshot_at,
    } = query;
    let search_pattern = normalize_search_pattern(search);
    let normalized_search_pattern = normalize_search_pattern(normalized_search);
    // `document_list_base_cte_sql` already embeds `billing_health`. The
    // aggregate selects that health, the derived status buckets (the status
    // pill narrows them exactly as it narrows the page) and the whole-scope
    // NULL-cost probe in one statement. `exclude` keeps the selected facet
    // column's filter out of its own NULL-cost scan.
    let sql = format!(
        "{base},
        scope_health as (
            select rollup_dirty, terminal_error_code from billing_health
        ),
        scope_facts as (
            select
                count(*) filter (where cardinality($39::text[]) = 0 or derived_status = any($39))::bigint as total,
                count(*) filter (where (cardinality($39::text[]) = 0 or derived_status = any($39)) and derived_status = 'ready')::bigint as ready,
                count(*) filter (where (cardinality($39::text[]) = 0 or derived_status = any($39)) and derived_status = 'processing')::bigint as processing,
                count(*) filter (where (cardinality($39::text[]) = 0 or derived_status = any($39)) and derived_status = 'queued')::bigint as queued,
                count(*) filter (where (cardinality($39::text[]) = 0 or derived_status = any($39)) and derived_status = 'paused')::bigint as paused,
                count(*) filter (where (cardinality($39::text[]) = 0 or derived_status = any($39)) and derived_status = 'failed')::bigint as failed,
                count(*) filter (where (cardinality($39::text[]) = 0 or derived_status = any($39)) and derived_status = 'canceled')::bigint as canceled,
                count(*) filter (where (cardinality($39::text[]) = 0 or derived_status = any($39)) and derived_status = 'pending_materialization')::bigint as pending_materialization,
                count(*) filter (where (cardinality($39::text[]) = 0 or derived_status = any($39)) and derived_status = 'empty')::bigint as empty,
                count(*) filter (where (cardinality($39::text[]) = 0 or derived_status = any($39)) and readable_revision_id is not null)::bigint as readable,
                md5(coalesce(string_agg(
                    concat_ws(
                        ':',
                        id::text,
                        derived_status,
                        coalesce(readable_revision_id::text, ''),
                        coalesce(visibility_intent_id::text, '')
                    ),
                    ',' order by id
                ), '')) as scope_fingerprint,
                exists (select 1 from base j where j.billing_cost_mixed_currency)
                    as has_mixed_currency_cost
            from base
        )
        select
            scope_health.rollup_dirty,
            scope_health.terminal_error_code,
            scope_facts.has_mixed_currency_cost,
            scope_facts.total,
            scope_facts.ready,
            scope_facts.processing,
            scope_facts.queued,
            scope_facts.paused,
            scope_facts.failed,
            scope_facts.canceled,
            scope_facts.pending_materialization,
            scope_facts.empty,
            scope_facts.readable,
            scope_facts.scope_fingerprint
        from scope_health cross join scope_facts",
        base = document_list_base_cte_sql(filters),
    );
    let query = sqlx::query_as::<_, DocumentListScopeRead>(sqlx::AssertSqlSafe(&*sql));
    let query = bind_document_list_base!(
        query,
        library_id,
        include_deleted,
        search_pattern,
        normalized_search_pattern,
        search_statuses,
        filters,
        search_ranges,
        snapshot_at,
        id_filter,
        exclude
    );
    let query = query.bind(status_filter);
    query.fetch_one(executor).await
}

/// One page of documents with its scope facts read in a single REPEATABLE READ
/// snapshot. The page cannot be served from a different generation than the
/// health marker, and health is observable even when the page has zero rows.
pub struct DocumentListPageRead {
    pub page: ContentDocumentListPage,
    pub scope: DocumentListScopeRead,
}

pub async fn read_document_list_page(
    postgres: &PgPool,
    page_query: DocumentListPageQuery<'_>,
    count_query: DocumentListCountQuery<'_>,
) -> Result<DocumentListPageRead, sqlx::Error> {
    read_document_list_page_after_scope_read(postgres, page_query, count_query, || async {}).await
}

/// Snapshot-coherent list read with a barrier between the scope aggregate and
/// the page. Only the snapshot-isolation integration test drives the barrier:
/// it commits a dirty rollup generation on a second connection there and
/// proves the page still describes the snapshot the scope facts came from.
pub async fn read_document_list_page_after_scope_read<F, Fut>(
    postgres: &PgPool,
    page_query: DocumentListPageQuery<'_>,
    count_query: DocumentListCountQuery<'_>,
    after_scope_read: F,
) -> Result<DocumentListPageRead, sqlx::Error>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = ()>,
{
    let mut transaction = postgres.begin().await?;
    sqlx::query("set transaction isolation level repeatable read, read only")
        .execute(&mut *transaction)
        .await?;
    // The list path applies every effective filter, including the cost column
    // filter, so its total/count domain matches the rows and the status pill.
    let scope =
        document_list_scope_read_with_executor(&mut *transaction, count_query, None).await?;
    after_scope_read().await;
    let page = list_document_page_rows_with_executor(&mut *transaction, page_query).await?;
    transaction.commit().await?;
    Ok(DocumentListPageRead { page, scope })
}

/// One page of facet values with the library rollup health from the same
/// REPEATABLE READ snapshot. `has_mixed_currency_cost` is the whole-scope
/// mixed-currency probe the cost facet still fails closed on; an unmeasured
/// document is not part of it.
pub struct DocumentFacetRead {
    pub page: DocumentFacetPage,
    pub rollup_dirty: bool,
    pub terminal_error_code: Option<String>,
    pub has_mixed_currency_cost: bool,
}

pub async fn read_document_facet_page(
    postgres: &PgPool,
    facet_query: DocumentListFacetQuery<'_>,
    count_query: DocumentListCountQuery<'_>,
) -> Result<DocumentFacetRead, sqlx::Error> {
    let column = facet_query.column;
    let mut transaction = postgres.begin().await?;
    sqlx::query("set transaction isolation level repeatable read, read only")
        .execute(&mut *transaction)
        .await?;
    // The facet self-excludes its own column before the scope aggregate, so a
    // selected cost filter narrows the NULL-cost probe of every *other* facet.
    let scope =
        document_list_scope_read_with_executor(&mut *transaction, count_query, Some(column))
            .await?;
    let page = list_document_facet_rows_with_executor(&mut *transaction, facet_query).await?;
    transaction.commit().await?;
    Ok(DocumentFacetRead {
        page,
        rollup_dirty: scope.rollup_dirty,
        terminal_error_code: scope.terminal_error_code,
        has_mixed_currency_cost: scope.has_mixed_currency_cost,
    })
}

/// One page of distinct values for a single grid column, keyset-paginated on
/// the canonical value. Self-excludes the selected column's own filter and
/// applies every other filter/search/scope predicate over the same base CTE as
/// the list, so a facet count and the page it opens cannot disagree.
pub async fn list_document_facet_rows(
    postgres: &PgPool,
    query: DocumentListFacetQuery<'_>,
) -> Result<DocumentFacetPage, sqlx::Error> {
    list_document_facet_rows_with_executor(postgres, query).await
}

/// Facet read shared by the public facet surface and the snapshot-coherent
/// `read_document_facet_page`. Takes an executor so the consolidated read can
/// run it inside its REPEATABLE READ transaction.
async fn list_document_facet_rows_with_executor<'e, E>(
    executor: E,
    query: DocumentListFacetQuery<'_>,
) -> Result<DocumentFacetPage, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    let DocumentListFacetQuery {
        library_id,
        include_deleted,
        column,
        search,
        normalized_search,
        search_statuses,
        facet_search,
        facet_search_statuses,
        facet_search_range,
        filters,
        search_ranges,
        status_filter,
        snapshot_at,
        cursor,
        limit,
        id_filter,
    } = query;
    let fetch_limit = i64::from(limit) + 1;
    let search_pattern = normalize_search_pattern(search);
    let normalized_search_pattern = normalize_search_pattern(normalized_search);
    let facet_search_pattern = normalize_search_pattern(facet_search);
    let (facet_range_min, facet_range_max) = match facet_search_range.as_ref() {
        Some((min, max)) => (Some(min.as_str()), Some(max.as_str())),
        None => (None, None),
    };

    let facet = document_facet_sql(column);
    let sql = format!(
        "{base},
        facet as (
            select
                {value_text} as value_text,
                {value_number} as value_number,
                {value_timestamp} as value_timestamp,
                {value_decimal} as value_decimal,
                count(*)::bigint as facet_count
            from base j
            where (cardinality($43::text[]) = 0 or j.derived_status = any($43))
              and (
                    ($39::text is null and cardinality($44::text[]) = 0 and $45::text is null)
                    or ($39::text is not null and lower(({value_expr})::text) like $39 escape '\\')
                    or (cardinality($44::text[]) > 0 and ({value_expr}) = any($44))
                    or ($45::text is not null and {range_sql})
                  )
            group by 1, 2, 3, 4
        )
        select f.value_text, f.value_number, f.value_timestamp, f.value_decimal, f.facet_count
        from facet f
        where true
          {keyset_sql}
        order by {order_sql}
        limit $42",
        base = document_list_base_cte_sql(filters),
        value_text = facet.value_text,
        value_number = facet.value_number,
        value_timestamp = facet.value_timestamp,
        value_decimal = facet.value_decimal,
        value_expr = facet.value_expr,
        keyset_sql = facet.keyset_sql,
        order_sql = facet.order_sql,
        range_sql = document_facet_range_sql(column),
    );

    let (cursor_text, cursor_number, cursor_timestamp, cursor_decimal) = match cursor {
        Some(DocumentFacetCursorValue::Text(value)) => (Some(value.as_str()), None, None, None),
        Some(DocumentFacetCursorValue::Number(value)) => (None, Some(*value), None, None),
        Some(DocumentFacetCursorValue::Timestamp(value)) => (None, None, Some(*value), None),
        Some(DocumentFacetCursorValue::Decimal(value)) => (None, None, None, Some(*value)),
        Some(DocumentFacetCursorValue::Null) | None => (None, None, None, None),
    };
    let cursor_is_null = matches!(cursor, Some(DocumentFacetCursorValue::Null));

    let query = sqlx::query_as::<_, DocumentFacetRow>(sqlx::AssertSqlSafe(&*sql));
    let query = bind_document_list_base!(
        query,
        library_id,
        include_deleted,
        search_pattern,
        normalized_search_pattern,
        search_statuses,
        filters,
        search_ranges,
        snapshot_at,
        id_filter,
        Some(column)
    );
    let query = query.bind(facet_search_pattern);
    let query = match column {
        DocumentFacetColumn::FileName
        | DocumentFacetColumn::FileType
        | DocumentFacetColumn::Status => query.bind(cursor_text),
        DocumentFacetColumn::FileSize | DocumentFacetColumn::PipelineTime => {
            query.bind(cursor_number)
        }
        DocumentFacetColumn::UploadedAt | DocumentFacetColumn::FinishedAt => {
            query.bind(cursor_timestamp)
        }
        DocumentFacetColumn::Cost => query.bind(cursor_decimal),
    };
    let query = query
        .bind(cursor_is_null)
        .bind(fetch_limit)
        .bind(status_filter)
        .bind(facet_search_statuses)
        .bind(facet_range_min)
        .bind(facet_range_max);

    let mut rows = query.fetch_all(executor).await?;
    let has_more = rows.len() > limit as usize;
    if has_more {
        rows.truncate(limit as usize);
    }
    Ok(DocumentFacetPage { rows, has_more })
}

/// Counts published active documents that are both `ready` on the document
/// list surface and represented by a document node in one graph projection
/// with evidence from the exact currently readable revision.
///
/// This is an identity intersection rather than a comparison of two unrelated
/// aggregate counts. A stale graph node for a deleted or no-longer-ready
/// document therefore cannot compensate for a ready document that is missing
/// from the projection.
pub async fn count_library_ready_documents_in_graph_projection(
    postgres: &PgPool,
    library_id: Uuid,
    projection_version: i64,
) -> Result<i64, sqlx::Error> {
    count_library_ready_documents_in_graph_projection_with_executor(
        postgres,
        library_id,
        projection_version,
        None,
    )
    .await
}

/// Returns the dashboard-ready denominator and exact-revision projected
/// numerator using the caller's existing database snapshot.
///
/// This helper deliberately does not begin or commit a transaction. Callers
/// that require a stable cross-query view must supply a connection whose
/// transaction isolation has already been established.
pub async fn count_library_ready_and_projected_documents_with_executor(
    connection: &mut sqlx::PgConnection,
    library_id: Uuid,
    projection_version: i64,
) -> Result<(i64, i64), sqlx::Error> {
    count_library_ready_and_projected_documents_after_ready_read_with_executor(
        connection,
        library_id,
        projection_version,
        std::future::ready(()),
    )
    .await
}

/// Returns the ready-document denominator and exact-revision projected
/// numerator from one repeatable-read snapshot.
///
/// Graph rebuild publication must never combine counts observed before and
/// after a concurrent document publication. Besides producing impossible
/// percentages, that race could incorrectly pass the graph quality guard.
pub async fn count_library_ready_and_projected_documents_in_snapshot(
    postgres: &PgPool,
    library_id: Uuid,
    projection_version: i64,
) -> Result<(i64, i64), sqlx::Error> {
    count_library_ready_and_projected_documents_in_snapshot_inner(
        postgres,
        library_id,
        projection_version,
        std::future::ready(()),
    )
    .await
}

/// Test seam that pauses after the denominator establishes its MVCC snapshot.
#[cfg(feature = "test-support")]
pub async fn count_library_ready_and_projected_documents_after_ready_read_for_test<F>(
    postgres: &PgPool,
    library_id: Uuid,
    projection_version: i64,
    after_ready_read: F,
) -> Result<(i64, i64), sqlx::Error>
where
    F: Future<Output = ()>,
{
    count_library_ready_and_projected_documents_in_snapshot_inner(
        postgres,
        library_id,
        projection_version,
        after_ready_read,
    )
    .await
}

async fn count_library_ready_and_projected_documents_in_snapshot_inner<F>(
    postgres: &PgPool,
    library_id: Uuid,
    projection_version: i64,
    after_ready_read: F,
) -> Result<(i64, i64), sqlx::Error>
where
    F: Future<Output = ()>,
{
    let mut transaction = postgres.begin().await?;
    sqlx::query("set transaction isolation level repeatable read, read only")
        .execute(&mut *transaction)
        .await?;
    let counts = count_library_ready_and_projected_documents_after_ready_read_with_executor(
        &mut transaction,
        library_id,
        projection_version,
        after_ready_read,
    )
    .await?;
    transaction.commit().await?;
    Ok(counts)
}

async fn count_library_ready_and_projected_documents_after_ready_read_with_executor<F>(
    connection: &mut sqlx::PgConnection,
    library_id: Uuid,
    projection_version: i64,
    after_ready_read: F,
) -> Result<(i64, i64), sqlx::Error>
where
    F: Future<Output = ()>,
{
    let empty_filters = DocumentListFilters::default();
    let empty_ranges = DocumentListSearchRanges::default();
    let status = aggregate_document_list_status_counts_with_executor(
        &mut *connection,
        DocumentListCountQuery {
            library_id,
            include_deleted: false,
            search: None,
            normalized_search: None,
            search_statuses: &[],
            filters: &empty_filters,
            search_ranges: &empty_ranges,
            status_filter: &[],
            id_filter: None,
            snapshot_at: Utc::now(),
        },
    )
    .await?;
    after_ready_read.await;
    let ready = status.ready.unwrap_or_default();
    let projected = count_library_ready_documents_in_graph_projection_with_executor(
        &mut *connection,
        library_id,
        projection_version,
        None,
    )
    .await?
    .clamp(0, ready);
    Ok((ready, projected))
}

/// Current-revision graph capability, read from the channel-state owner
/// (`knowledge_revision`) of the exact canonical current revision. Vector
/// readiness is part of it: a revision whose vectors are pending or failed can
/// serve no graph lane, so it is not a graph gap and must never be counted as
/// one by complementary arithmetic. `graph_degraded` is capable but partial.
const CURRENT_REVISION_GRAPH_CAPABILITY_SQL: &str =
    "(k.vector_state = 'ready' and k.graph_state in ('ready','graph_degraded'))";

/// Full graph readiness of the same revision: complete graph extraction behind
/// ready vectors. A `graph_degraded` revision serves graph lanes but is never
/// fully graph-ready, even when the projection carries a document node with
/// evidence from its exact revision — `current_revision_capability` reports it
/// as `GraphSparse`, and the counters must not disagree with it.
const CURRENT_REVISION_FULL_GRAPH_READINESS_SQL: &str =
    "(k.vector_state = 'ready' and k.graph_state = 'ready')";

/// The ready-document population shared by the graph-ready counter and the
/// documents-list `indexing=graph_ready|graph_gap` filters. One CTE so the
/// counter the dashboard shows and the set an operator is sent to cannot
/// disagree: active, canonically published, and derived `ready` under the same policy
/// `aggregate_document_list_status_counts` uses. `graph_capable` carries the
/// current revision's partial graph capability and `graph_fully_ready` its full
/// graph readiness alongside the identity, so a caller can report a gap only for
/// documents that have capability and full readiness only for complete graphs.
///
/// `document_scope_sql` is an optional `and (...)` clause over the `d` alias
/// that narrows the population to an authorized document set; the caller that
/// supplies one binds the parameter it names. An empty string keeps the
/// whole-library population and the `$1/$2` parameter layout.
fn library_ready_documents_cte_sql(document_scope_sql: &str) -> String {
    format!(
        "select d.id, current_revision.revision_id as readable_revision_id,
                coalesce({CURRENT_REVISION_GRAPH_CAPABILITY_SQL}, false) as graph_capable,
                coalesce({CURRENT_REVISION_FULL_GRAPH_READINESS_SQL}, false) as graph_fully_ready
         from content_document d
         {CURRENT_DOCUMENT_REVISION_JOIN_SQL}
         left join content_document_head h on h.document_id = d.id
         left join content_mutation m on m.id = h.latest_mutation_id
         left join lateral (
             {LATEST_DOCUMENT_INGEST_JOB_SQL}
         ) ij on true
         left join knowledge_revision k
             on k.revision_id = current_revision.revision_id
            and k.document_id = d.id
            and k.workspace_id = d.workspace_id
            and k.library_id = d.library_id
         where d.library_id = $1
           and d.document_state = 'active'
           and d.deleted_at is null
           and ({DERIVED_STATUS_CASE_SQL}) = 'ready'
           {document_scope_sql}"
    )
}

/// Scope clause for the ready-population CTE: `None` keeps the whole library,
/// `Some(ids)` keeps exactly those documents (an empty slice keeps none). The
/// parameter is always `$3` of the statement that embeds the clause.
const READY_DOCUMENT_SCOPE_SQL: &str = "and ($3::uuid[] is null or d.id = any($3))";

/// Document/revision pairs the active graph projection covers with a document
/// node and matching evidence row. Materializing this once avoids running a
/// correlated `EXISTS` twice per row under generic plans when computing both
/// `in_projection` and `graph_gap`.
const PROJECTED_DOCUMENT_REVISIONS_CTE_SQL: &str = "projected_docs as materialized (
            select distinct node.document_id, evidence.revision_id
            from runtime_graph_node node
            join runtime_graph_evidence evidence
              on evidence.library_id = node.library_id
             and evidence.target_kind = 'node'
             and evidence.target_id = node.id
             and evidence.document_id = node.document_id
            where $2 > 0
              and node.library_id = $1
              and node.projection_version = $2
              and node.node_type = 'document'
              and node.document_id is not null
        )";

/// The active projection version for the graph-coverage predicates, or `0`
/// when no non-empty projection exists. `0` matches no node, so an absent
/// projection yields an empty `graph_ready` set and a `graph_gap` of every
/// ready document — the same numbers the metric derives from
/// `snapshot.projection_version.max(1)`.
async fn active_graph_projection_version(
    postgres: &PgPool,
    library_id: Uuid,
) -> Result<i64, sqlx::Error> {
    let snapshot =
        crate::infra::repositories::get_runtime_graph_snapshot_with_executor(postgres, library_id)
            .await?;
    Ok(match snapshot {
        Some(snapshot) if snapshot.graph_status != "empty" && snapshot.node_count > 0 => {
            snapshot.projection_version.max(1)
        }
        _ => 0,
    })
}

async fn count_library_ready_documents_in_graph_projection_with_executor<'e, E>(
    executor: E,
    library_id: Uuid,
    projection_version: i64,
    document_ids: Option<&[Uuid]>,
) -> Result<i64, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    // Keep the readiness derivation and per-document latest-job selection
    // identical to `aggregate_document_list_status_counts`. In particular, a
    // leased or failed retry must not be reported as graph-ready merely because
    // the previous readable revision still has a projection node. Coverage also
    // requires full current graph readiness: a degraded graph or a projection
    // node without a complete current revision is not full coverage. A
    // document-limited read narrows the population to the authorized ids inside
    // that same CTE, so the counter can never describe rows the caller may not
    // see.
    let document_scope_sql = if document_ids.is_some() { READY_DOCUMENT_SCOPE_SQL } else { "" };
    let sql = format!(
        "with ready_documents as materialized ({cte}),
        {projected_docs}
        select count(*)::bigint
        from ready_documents ready
        join projected_docs pd
          on pd.document_id = ready.id
         and pd.revision_id = ready.readable_revision_id
        where ready.graph_fully_ready",
        cte = library_ready_documents_cte_sql(document_scope_sql),
        projected_docs = PROJECTED_DOCUMENT_REVISIONS_CTE_SQL,
    );
    let query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(&*sql))
        .bind(library_id)
        .bind(projection_version);
    let query =
        if document_ids.is_some() { query.bind(document_ids.unwrap_or(&[])) } else { query };
    query.fetch_one(executor).await
}

/// Counts both full graph projection coverage and partial-coverage graph gaps
/// in a single scan over `ready_documents`.
async fn count_library_ready_documents_graph_coverage_with_executor<'e, E>(
    executor: E,
    library_id: Uuid,
    projection_version: i64,
    document_ids: Option<&[Uuid]>,
) -> Result<(i64, i64), sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    let document_scope_sql = if document_ids.is_some() { READY_DOCUMENT_SCOPE_SQL } else { "" };
    let sql = format!(
        "with ready_documents as materialized ({cte}),
        {projected_docs}
        select
            count(*) filter (where ready.graph_fully_ready and pd.document_id is not null)::bigint,
            count(*) filter (
                where ready.graph_capable
                  and not (ready.graph_fully_ready and pd.document_id is not null)
            )::bigint
        from ready_documents ready
        left join projected_docs pd
          on pd.document_id = ready.id
         and pd.revision_id = ready.readable_revision_id",
        cte = library_ready_documents_cte_sql(document_scope_sql),
        projected_docs = PROJECTED_DOCUMENT_REVISIONS_CTE_SQL,
    );
    let query = sqlx::query_as::<_, (i64, i64)>(sqlx::AssertSqlSafe(&*sql))
        .bind(library_id)
        .bind(projection_version);
    let query =
        if document_ids.is_some() { query.bind(document_ids.unwrap_or(&[])) } else { query };
    query.fetch_one(executor).await
}

/// Ready documents the active graph projection covers with current graph
/// capability, by document id. The exact set behind the dashboard's
/// `graphReady` counter — one identity per metric row.
pub async fn list_library_documents_graph_ready(
    postgres: &PgPool,
    library_id: Uuid,
) -> Result<Vec<Uuid>, sqlx::Error> {
    let projection_version = active_graph_projection_version(postgres, library_id).await?;
    Ok(load_library_graph_coverage_rows(postgres, library_id, projection_version)
        .await?
        .into_iter()
        .filter_map(|(document_id, graph_ready)| graph_ready.then_some(document_id))
        .collect())
}

/// Ready documents the active projection does not fully cover, by document id:
/// the exact `ready - graph_ready` deficit the ops coverage warning reports.
/// Broader than the `graph_sparse` metric by design — a ready document whose
/// current revision still lacks graph capability is part of the deficit and must
/// appear here, while the metric keeps counting only degraded capability.
pub async fn list_library_documents_with_graph_gap(
    postgres: &PgPool,
    library_id: Uuid,
) -> Result<Vec<Uuid>, sqlx::Error> {
    let projection_version = active_graph_projection_version(postgres, library_id).await?;
    Ok(load_library_graph_coverage_rows(postgres, library_id, projection_version)
        .await?
        .into_iter()
        .filter_map(|(document_id, graph_ready)| (!graph_ready).then_some(document_id))
        .collect())
}

/// Graph coverage of the exact ready population, by document id.
///
/// `graph_ready` is the identity intersection the dashboard's `graphReady`
/// metric counts: full current graph readiness plus a document node with
/// evidence from the exact current readable revision — a `graph_degraded`
/// revision is never in this set, even with a node. Everything else in this
/// population is the coverage deficit `graphSparse`-style warnings owe their
/// destination — `ready - graph_ready` — which includes ready documents whose
/// current revision has no graph capability yet. The `graph_sparse` *metric*
/// stays the narrower capability-grounded number; the selector is broad because
/// an operator sent to a gap must see every ready document that is not fully
/// covered.
async fn load_library_graph_coverage_rows<'e, E>(
    executor: E,
    library_id: Uuid,
    projection_version: i64,
) -> Result<Vec<(Uuid, bool)>, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    let sql = format!(
        "with ready_documents as materialized ({cte}),
        {projected_docs}
        select ready.id, (ready.graph_fully_ready and pd.document_id is not null) as graph_ready
        from ready_documents ready
        left join projected_docs pd
          on pd.document_id = ready.id
         and pd.revision_id = ready.readable_revision_id
        order by ready.id",
        cte = library_ready_documents_cte_sql(""),
        projected_docs = PROJECTED_DOCUMENT_REVISIONS_CTE_SQL,
    );
    sqlx::query_as::<_, (Uuid, bool)>(sqlx::AssertSqlSafe(&*sql))
        .bind(library_id)
        .bind(projection_version)
        .fetch_all(executor)
        .await
}

/// Transaction-bound coverage counts used by guarded graph publication.
///
/// The supplied document/revision is counted as ready even though the same
/// outer transaction has not yet moved its job to `completed`; every other
/// identity uses the exact document-list derived-status policy, including its
/// latest-job selection. Projected coverage is the identity intersection with
/// document nodes in the active projection carrying evidence from each exact
/// readable revision.
pub async fn count_library_graph_coverage_for_publication_with_executor<'e, E>(
    executor: E,
    library_id: Uuid,
    projection_version: i64,
    publishing_document_id: Uuid,
    publishing_revision_id: Uuid,
) -> Result<(i64, i64), sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    let sql = format!(
        "with ready_documents as (
            select d.id, case
                when d.id = $3 and h.active_revision_id = $4 and h.readable_revision_id = $4
                then $4 else current_revision.revision_id
            end as readable_revision_id
            from content_document d
            {CURRENT_DOCUMENT_REVISION_JOIN_SQL}
            left join content_document_head h on h.document_id = d.id
            left join content_mutation m on m.id = h.latest_mutation_id
            left join lateral (
                {LATEST_DOCUMENT_INGEST_JOB_SQL}
            ) ij on true
            where d.library_id = $1
              and d.document_state = 'active'
              and d.deleted_at is null
              and (
                   ({DERIVED_STATUS_CASE_SQL}) = 'ready'
                   or (
                       d.id = $3
                       and h.active_revision_id = $4
                       and h.readable_revision_id = $4
                   )
              )
        )
        select
            count(*)::bigint,
            count(*) filter (where exists (
                select 1
                from runtime_graph_node as node
                join runtime_graph_evidence as evidence
                  on evidence.library_id = node.library_id
                 and evidence.target_kind = 'node'
                 and evidence.target_id = node.id
                 and evidence.document_id = ready.id
                 and evidence.revision_id = ready.readable_revision_id
                where node.library_id = $1
                  and node.projection_version = $2
                  and node.node_type = 'document'
                  and node.document_id = ready.id
            ))::bigint
        from ready_documents as ready"
    );
    sqlx::query_as::<_, (i64, i64)>(sqlx::AssertSqlSafe(sql))
        .bind(library_id)
        .bind(projection_version)
        .bind(publishing_document_id)
        .bind(publishing_revision_id)
        .fetch_one(executor)
        .await
}

/// Counts active documents whose current effective revision has at least one
/// typed fact. The effective revision matches the document-summary read path:
/// prefer the readable revision, then fall back to the active revision while a
/// document is still being prepared. `document_ids` narrows the population to
/// an authorized set; `None` is the whole library and `Some(&[])` is zero.
async fn count_library_documents_with_typed_facts_with_executor<'e, E>(
    executor: E,
    library_id: Uuid,
    document_ids: Option<&[Uuid]>,
) -> Result<i64, sqlx::Error>
where
    E: Executor<'e, Database = Postgres>,
{
    sqlx::query_scalar::<_, i64>(
        "select count(*)::bigint
         from knowledge_document d
         join knowledge_structured_revision sr
           on sr.revision_id = coalesce(d.readable_revision_id, d.active_revision_id)
          and sr.document_id = d.document_id
          and sr.workspace_id = d.workspace_id
          and sr.library_id = d.library_id
          and sr.preparation_state = 'prepared'
         where d.library_id = $1
           and d.document_state <> 'deleted'
           and d.deleted_at is null
           and ($2::uuid[] is null or d.document_id = any($2))
           and sr.typed_fact_count > 0",
    )
    .bind(library_id)
    .bind(document_ids)
    .fetch_one(executor)
    .await
}

/// Cross-surface library facts observed from one MVCC snapshot.
#[derive(Debug, Clone)]
pub struct LibraryDashboardSnapshot {
    /// Document status and graph coverage from the same snapshot as the
    /// dashboard.
    ///
    /// Contract:
    ///   * `total == ready + processing + queued + paused + failed + canceled
    ///     + pending_materialization + empty`
    ///   * `graph_ready + graph_sparse <= ready`: `graph_ready` requires a complete
    ///     current graph (`graph_state = 'ready'`) plus exact projection evidence;
    ///     `graph_sparse` counts graph-capable documents without that full coverage
    ///     (a `graph_degraded` graph, with or without a node, or a complete graph the
    ///     projection does not cover) and never overlaps `graph_ready`. A ready
    ///     document whose vectors are still pending or failed is in neither number.
    ///   * `readable` counts documents with a current readable revision in the
    ///     same scope, independently of their bucket (`ready <= readable <= total`)
    ///
    /// Scoped to `document_state = 'active'` (deleted documents are not
    /// reflected in any of the metrics). Search filtering and
    /// include-deleted live only on the list surface — metrics are a
    /// library-wide summary.
    pub metrics: ironrag_contracts::documents::LibraryDocumentMetrics,
    /// Library-level runtime graph projection row. This is deliberately NOT
    /// document-scoped: a caller that reads the snapshot for an authorized
    /// document subset must present `metrics`/`typed_fact_document_count` and
    /// omit the projection's node/edge counts.
    pub graph_snapshot: Option<crate::infra::repositories::RuntimeGraphSnapshotRow>,
    pub typed_fact_document_count: i64,
    /// Oldest claimable `ingest_job` in this library, read from the same
    /// repeatable-read snapshot as the metrics above; `None` when nothing is
    /// waiting. Feeds the ops coverage notice's stalled-queue check so it cannot
    /// be combined with counts observed at a different instant. Library-level,
    /// like `graph_snapshot`.
    pub oldest_available_queued_job_at: Option<DateTime<Utc>>,
}

/// Only whole-library summaries need topology counts. Document inventories
/// must neither pay for nor expose the library-wide aggregate.
pub struct LibrarySummarySnapshot {
    pub dashboard: LibraryDashboardSnapshot,
    pub graph_counts: super::RuntimeGraphProjectionCountsRow,
}

pub async fn load_library_summary_snapshot(
    postgres: &PgPool,
    library_id: Uuid,
    counts: &super::GraphProjectionCountsCache,
) -> Result<LibrarySummarySnapshot, sqlx::Error> {
    load_library_summary_snapshot_inner(postgres, library_id, counts, std::future::ready(())).await
}

async fn load_library_summary_snapshot_inner(
    postgres: &PgPool,
    library_id: Uuid,
    counts: &super::GraphProjectionCountsCache,
    after_status_read: impl Future<Output = ()>,
) -> Result<LibrarySummarySnapshot, sqlx::Error> {
    let mut transaction = begin_dashboard_read(postgres).await?;
    let dashboard =
        read_dashboard_snapshot(&mut transaction, library_id, None, after_status_read).await?;
    let graph_counts = counts.read(&mut transaction, dashboard.graph_snapshot.as_ref()).await?;
    transaction.commit().await?;
    Ok(LibrarySummarySnapshot { dashboard, graph_counts })
}

pub async fn load_library_dashboard_snapshot(
    postgres: &PgPool,
    library_id: Uuid,
) -> Result<LibraryDashboardSnapshot, sqlx::Error> {
    load_library_dashboard_snapshot_for_documents(postgres, library_id, None).await
}

/// Same snapshot, restricted to an authorized document set.
///
/// `document_ids`: `None` means the whole library; `Some(&[])` means an
/// explicitly empty set and therefore zero documents in every number below.
/// Status buckets, the readable intersection, graph coverage and the typed-fact
/// count are all computed inside this set, from one REPEATABLE READ snapshot —
/// so a document-limited principal never reads a whole-library count and the
/// descriptor never needs a second, staler read model.
pub async fn load_library_dashboard_snapshot_for_documents(
    postgres: &PgPool,
    library_id: Uuid,
    document_ids: Option<&[Uuid]>,
) -> Result<LibraryDashboardSnapshot, sqlx::Error> {
    let mut transaction = begin_dashboard_read(postgres).await?;
    let snapshot =
        read_dashboard_snapshot(&mut transaction, library_id, document_ids, std::future::ready(()))
            .await?;
    transaction.commit().await?;
    Ok(snapshot)
}

/// Reads query-library context metrics from one `REPEATABLE READ` snapshot,
/// without the dashboard-only typed-fact and oldest-job aggregates.
pub async fn load_query_library_context_metrics(
    postgres: &PgPool,
    library_id: Uuid,
) -> Result<ironrag_contracts::documents::LibraryDocumentMetrics, sqlx::Error> {
    load_query_library_context_metrics_inner(postgres, library_id, std::future::ready(())).await
}

async fn load_query_library_context_metrics_inner(
    postgres: &PgPool,
    library_id: Uuid,
    after_status_read: impl Future<Output = ()>,
) -> Result<ironrag_contracts::documents::LibraryDocumentMetrics, sqlx::Error> {
    let mut transaction = begin_dashboard_read(postgres).await?;
    let snapshot = read_dashboard_metrics_snapshot(
        &mut *transaction,
        library_id,
        None,
        Utc::now(),
        after_status_read,
    )
    .await?;
    transaction.commit().await?;
    Ok(snapshot.metrics)
}

/// Pause after the status aggregate establishes the query-context snapshot.
#[cfg(feature = "test-support")]
pub async fn load_query_library_context_metrics_after_status_read_for_test(
    postgres: &PgPool,
    library_id: Uuid,
    after_status_read: impl Future<Output = ()>,
) -> Result<ironrag_contracts::documents::LibraryDocumentMetrics, sqlx::Error> {
    load_query_library_context_metrics_inner(postgres, library_id, after_status_read).await
}

/// Pause after the first aggregate establishes the reader's MVCC snapshot.
#[cfg(feature = "test-support")]
pub async fn load_library_summary_snapshot_after_status_read_for_test(
    postgres: &PgPool,
    library_id: Uuid,
    counts: &super::GraphProjectionCountsCache,
    after_status_read: impl Future<Output = ()>,
) -> Result<LibrarySummarySnapshot, sqlx::Error> {
    load_library_summary_snapshot_inner(postgres, library_id, counts, after_status_read).await
}

async fn begin_dashboard_read(
    postgres: &PgPool,
) -> Result<sqlx::Transaction<'static, Postgres>, sqlx::Error> {
    let mut transaction = postgres.begin().await?;
    sqlx::query("set transaction isolation level repeatable read, read only")
        .execute(&mut *transaction)
        .await?;
    Ok(transaction)
}

// Keep every aggregate on this connection, including when the pool has a single slot.
struct DashboardMetricsSnapshot {
    metrics: ironrag_contracts::documents::LibraryDocumentMetrics,
    graph_snapshot: Option<crate::infra::repositories::RuntimeGraphSnapshotRow>,
}

async fn read_dashboard_metrics_snapshot(
    transaction: &mut sqlx::PgConnection,
    library_id: Uuid,
    document_ids: Option<&[Uuid]>,
    snapshot_at: DateTime<Utc>,
    after_status_read: impl Future<Output = ()>,
) -> Result<DashboardMetricsSnapshot, sqlx::Error> {
    let empty_filters = DocumentListFilters::default();
    let empty_ranges = DocumentListSearchRanges::default();
    let status_row = aggregate_document_list_status_counts_with_executor(
        &mut *transaction,
        DocumentListCountQuery {
            library_id,
            include_deleted: false,
            search: None,
            normalized_search: None,
            search_statuses: &[],
            filters: &empty_filters,
            search_ranges: &empty_ranges,
            status_filter: &[],
            id_filter: document_ids,
            snapshot_at,
        },
    )
    .await?;
    after_status_read.await;
    let mut snapshot_row = crate::infra::repositories::get_runtime_graph_snapshot_with_executor(
        &mut *transaction,
        library_id,
    )
    .await?;
    if let Some(snapshot) = snapshot_row.as_mut()
        && matches!(snapshot.graph_status.as_str(), "ready" | "empty")
        && !super::content_fingerprint_repository::graph_projection_is_current_with_executor(
            &mut *transaction,
            snapshot.projection_identity(),
        )
        .await?
    {
        // Denial admission does not wait on graph cleanup. Report effective
        // readiness from this same MVCC view, without mutating a read path.
        snapshot.graph_status = "stale".to_owned();
    }
    // Document coverage is independent of whole-projection publication.
    // No snapshot and an empty snapshot both lack usable graph coverage.
    let graph_projection_version = snapshot_row
        .as_ref()
        .filter(|snapshot| snapshot.graph_status != "empty" && snapshot.node_count > 0)
        .map_or(0, |snapshot| snapshot.projection_version.max(1));
    let (graph_ready_raw, graph_gap_raw) =
        count_library_ready_documents_graph_coverage_with_executor(
            &mut *transaction,
            library_id,
            graph_projection_version,
            document_ids,
        )
        .await?;
    let total = status_row.total.unwrap_or(0);
    let ready = status_row.ready.unwrap_or(0);
    let processing = status_row.processing.unwrap_or(0);
    let queued = status_row.queued.unwrap_or(0);
    let paused = status_row.paused.unwrap_or(0);
    let failed = status_row.failed.unwrap_or(0);
    let canceled = status_row.canceled.unwrap_or(0);
    let pending_materialization = status_row.pending_materialization.unwrap_or(0);
    let empty = status_row.empty.unwrap_or(0);
    let readable = status_row.readable.unwrap_or(0).clamp(0, total);
    // The SQL already counts a subset of the exact ready identities. Keep the
    // defensive clamp at the wire boundary so corrupted legacy rows cannot
    // violate the published invariant. `graph_sparse` is counted, never derived
    // as `ready - graph_ready`: a ready document whose current revision has no
    // graph capability is not a gap.
    let graph_ready = graph_ready_raw.clamp(0, ready);
    let graph_sparse = graph_gap_raw.clamp(0, ready.saturating_sub(graph_ready));
    Ok(DashboardMetricsSnapshot {
        metrics: ironrag_contracts::documents::LibraryDocumentMetrics {
            total,
            ready,
            processing,
            queued,
            paused,
            failed,
            canceled,
            pending_materialization,
            empty,
            graph_ready,
            graph_sparse,
            readable,
            recomputed_at: chrono::Utc::now(),
        },
        graph_snapshot: snapshot_row,
    })
}

async fn read_dashboard_snapshot(
    transaction: &mut sqlx::PgConnection,
    library_id: Uuid,
    document_ids: Option<&[Uuid]>,
    after_status_read: impl Future<Output = ()>,
) -> Result<LibraryDashboardSnapshot, sqlx::Error> {
    let snapshot = read_dashboard_metrics_snapshot(
        &mut *transaction,
        library_id,
        document_ids,
        Utc::now(),
        after_status_read,
    )
    .await?;
    let typed_fact_document_count = count_library_documents_with_typed_facts_with_executor(
        &mut *transaction,
        library_id,
        document_ids,
    )
    .await?;
    let oldest_available_queued_job_at =
        crate::infra::repositories::ops_repository::oldest_available_queued_job_at_with_executor(
            &mut *transaction,
            library_id,
        )
        .await?;
    Ok(LibraryDashboardSnapshot {
        metrics: snapshot.metrics,
        graph_snapshot: snapshot.graph_snapshot,
        typed_fact_document_count,
        oldest_available_queued_job_at,
    })
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn unknown_binary_label_does_not_authorize_a_lossy_projection() {
        let mut row = super::ExactWordRow {
            normalized_text: Some("twojoined words".into()),
            source_format: Some("pdf".into()),
            source_file_name: Some("notes.bin".into()),
            source_mime_type: Some("application/octet-stream".into()),
            ..Default::default()
        };
        assert!(row.countable_text(&mut |_| async { None }).await.is_none());
    }

    #[tokio::test]
    async fn inline_word_count_requires_exact_admitted_bytes() {
        use ironrag_contracts::documents::{ReplacementIdentity, RevisionAdmissionIdentity};
        use sha2::{Digest, Sha256};

        let original = "A pair of\nwords";
        let checksum = format!("sha256:{}", hex::encode(Sha256::digest(original.as_bytes())));
        for (kind, format, text, expected) in [
            ("edit", "text_like", original, Some(original)),
            ("edit", "text_like", "A pair ofwords", None),
            ("edit", "text_like", "A pair of_words", None),
            ("edit", "pdf", "A pair ofwords", None),
            ("edit", "html_main_content", "A pair ofwords", None),
            ("web_page", "text_like", original, Some(original)),
            ("web_page", "text_like", "A pair ofwords", None),
            ("web_page", "record_jsonl", original, None),
        ] {
            let (name, mime, uri) = if kind == "web_page" {
                ("capture.bin", "application/octet-stream", Some("https://example.org/capture"))
            } else {
                ("note.txt", "text/plain", None)
            };
            let identity = RevisionAdmissionIdentity::Mutation {
                source_identity: uri.map(str::to_owned),
                materialization_token: None,
                visibility_intent_id: None,
                replacement: ReplacementIdentity {
                    checksum: checksum.clone(),
                    byte_size: original.len() as i64,
                    mime_type: mime.into(),
                    file_name: name.into(),
                    source_uri: uri.map(str::to_owned),
                    title: None,
                    language_code: None,
                    document_hint: None,
                },
            };
            let mut row = super::ExactWordRow {
                normalized_text: Some(text.into()),
                source_kind: Some(kind.into()),
                source_format: Some(format.into()),
                source_file_name: Some(name.into()),
                source_mime_type: Some(mime.into()),
                source_uri: uri.map(str::to_owned),
                source_byte_size: Some(original.len() as i64),
                source_checksum: Some(checksum.clone()),
                admission_identity: Some(serde_json::to_value(&identity).unwrap()),
                ..Default::default()
            };
            let result = row.countable_text(&mut |_| async { panic!("no inline blob") }).await;
            assert_eq!(result.as_deref(), expected);
        }
    }

    #[test]
    fn record_count_requires_matching_original_uri_even_when_one_side_is_null() {
        use ironrag_contracts::documents::{ReplacementIdentity, RevisionAdmissionIdentity};

        let checksum = format!("sha256:{}", "a".repeat(64));
        let uri = "upload://input.jsonl";
        for (admitted, stored, valid) in [
            (None, None, true),
            (Some(uri), Some(uri), true),
            (Some(uri), None, false),
            (None, Some(uri), false),
            (Some("derived-record-stream://source"), None, false),
        ] {
            let identity = RevisionAdmissionIdentity::Mutation {
                source_identity: None,
                materialization_token: None,
                visibility_intent_id: None,
                replacement: ReplacementIdentity {
                    checksum: checksum.clone(),
                    byte_size: 42,
                    mime_type: "application/x-ndjson".into(),
                    file_name: "input.jsonl".into(),
                    source_uri: admitted.map(str::to_owned),
                    title: None,
                    language_code: None,
                    document_hint: None,
                },
            };
            let row = super::ExactWordRow {
                source_kind: Some("upload".into()),
                source_file_name: Some("input.jsonl".into()),
                source_uri: stored.map(str::to_owned),
                source_checksum: Some(checksum.clone()),
                source_mime_type: Some("application/x-ndjson".into()),
                source_byte_size: Some(42),
                storage_key: Some("input.jsonl".into()),
                ..Default::default()
            };
            assert_eq!(row.matches_admission(&identity), valid);
        }
    }

    /// IRG-236: the one cost-dependence predicate both the list and the facet
    /// paths use must flag every read that genuinely consumes cost — a cost
    /// sort, a cost filter, a raw or Intl-normalized search (the search fields
    /// include the CTO cost expression) and the cost facet — while leaving a
    /// metadata read available.
    #[test]
    fn document_scope_reads_cost_covers_sort_filter_search_and_facet_column() {
        use super::{
            DocumentFacetColumn, DocumentListFilters, DocumentListSortColumn, FilterValues,
            document_scope_reads_cost,
        };
        let plain = DocumentListFilters::default();
        let cost_filtered = DocumentListFilters {
            cost: FilterValues {
                present: true,
                include_null: false,
                values: vec![rust_decimal::Decimal::new(5, 0)],
            },
            ..Default::default()
        };

        assert!(
            document_scope_reads_cost(Some(DocumentListSortColumn::Cost), None, None, &plain, None,),
            "a cost sort consumes cost"
        );
        assert!(
            document_scope_reads_cost(None, Some("acme"), None, &plain, None),
            "a raw text search matches the cost expression"
        );
        assert!(
            document_scope_reads_cost(None, None, Some("acme"), &plain, None),
            "a normalized-only search matches the cost expression"
        );
        assert!(
            document_scope_reads_cost(None, None, None, &cost_filtered, None),
            "a cost column filter consumes cost"
        );
        assert!(
            document_scope_reads_cost(None, None, None, &plain, Some(DocumentFacetColumn::Cost),),
            "the cost facet is cost-dependent even though it self-excludes its filter"
        );
        assert!(
            document_scope_reads_cost(
                None,
                Some("acme"),
                None,
                &plain,
                Some(DocumentFacetColumn::FileType),
            ),
            "a non-cost facet under a cost-matching search is cost-dependent"
        );
        assert!(
            !document_scope_reads_cost(
                Some(DocumentListSortColumn::CreatedAt),
                None,
                None,
                &plain,
                None,
            ),
            "a metadata list read is not cost-dependent"
        );
        assert!(
            !document_scope_reads_cost(
                None,
                None,
                None,
                &plain,
                Some(DocumentFacetColumn::FileType),
            ),
            "a non-cost facet without a cost predicate stays available"
        );
    }
}
