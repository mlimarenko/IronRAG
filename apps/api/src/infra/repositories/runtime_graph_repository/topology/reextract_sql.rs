/// Durable marker used to distinguish automatically admitted repair jobs from
/// explicit operator recovery while retaining the ordinary ingest-job schema.
///
/// Public so the integration suite plants terminal jobs at the same priority
/// the production path counts instead of duplicating the literal.
pub const AUTOMATIC_GRAPH_REEXTRACT_PRIORITY: i32 = 250;
/// Operator-triggered version recovery keeps the established maintenance
/// priority, but it shares the canonical terminal-failure ceiling and cooldown
/// below with automatic projection repair: an explicit request must not be able
/// to re-admit the same exact revision/extractor tuple forever.
///
/// Public for the same reason as [`AUTOMATIC_GRAPH_REEXTRACT_PRIORITY`].
pub const EXPLICIT_GRAPH_REEXTRACT_PRIORITY: i32 = 200;
/// A terminal ingest job has already consumed the ordinary per-job attempt
/// budget. Both repair paths may create only this many such jobs for one exact
/// document/revision/extractor tuple before the tuple is treated as dead-letter.
pub(super) const AUTOMATIC_GRAPH_REEXTRACT_TERMINAL_JOB_LIMIT: i64 = 3;
/// Cooldown between terminal repair jobs. Per-attempt retries already use
/// their own bounded exponential backoff inside a job.
pub(super) const AUTOMATIC_GRAPH_REEXTRACT_TERMINAL_BACKOFF_SECONDS: i64 = 3_600;

const READY_DOCUMENTS_CTE: &str = "with ready_documents as materialized (
         select current_revision.workspace_id,
                current_revision.document_id,
                current_revision.revision_id as active_revision_id
         from content_current_revision current_revision
         join content_document_head h
           on h.document_id = current_revision.document_id
          and h.active_revision_id = current_revision.revision_id
          and h.readable_revision_id = h.active_revision_id
         join catalog_library library
           on library.id = current_revision.library_id
          and library.lifecycle_state = 'active'::catalog_library_lifecycle_state
         where current_revision.library_id = $1
     )";

const ACTIVE_REVISION_PUBLICATION_EXISTS_SQL: &str = "exists (
                    select 1
                    from runtime_graph_node node
                    join runtime_graph_evidence evidence
                      on evidence.library_id = node.library_id
                     and evidence.target_kind = 'node'
                     and evidence.target_id = node.id
                     and evidence.document_id = ready.document_id
                     and evidence.revision_id = ready.active_revision_id
                    where node.library_id = $1
                      and node.document_id = ready.document_id
                      and node.node_type = 'document'
                      and node.projection_version = coalesce(
                          (
                              select snapshot.projection_version
                              from runtime_graph_snapshot snapshot
                              where snapshot.library_id = $1
                          ),
                          1
                      )
                )";

const LATEST_CURRENT_COMPLETION_LATERAL_SQL: &str = "left join lateral (
         select attempt.id as attempt_id,
                event.recorded_at,
                event.details_json -> 'graphContributionCount'
                    as graph_contribution_count_json,
                event.details_json ->> 'graphContributionCount'
                    as graph_contribution_count_text,
                event.details_json ->> 'extractionContractVersion'
                    as extraction_contract_version_text
         from ingest_job job
         join ingest_attempt attempt
           on attempt.job_id = job.id
          and attempt.attempt_state = 'succeeded'::ingest_attempt_state
         join ingest_stage_event event
           on event.attempt_id = attempt.id
          and event.stage_name = 'extract_graph'
          and event.stage_state = 'completed'::ingest_stage_state
          and event.details_json ->> 'extractionVersion' = $2
         where job.workspace_id = ready.workspace_id
           and job.library_id = $1
           and job.knowledge_document_id = ready.document_id
           and job.knowledge_revision_id = ready.active_revision_id
           and job.queue_state = 'completed'::ingest_queue_state
         order by job.completed_at desc nulls last,
                  job.id desc,
                  attempt.attempt_number desc,
                  event.ordinal desc,
                  event.recorded_at desc,
                  event.id desc
         limit 1
     ) latest_current_completion on true";

const CURRENT_COMPLETION_VALIDITY_LATERAL_PREFIX: &str = "cross join lateral (
         select case
             when jsonb_typeof(latest_current_completion.graph_contribution_count_json) = 'number'
              and latest_current_completion.graph_contribution_count_text ~ '^(0|[1-9][0-9]*)$'
             then latest_current_completion.graph_contribution_count_text::numeric <= ";

const CURRENT_COMPLETION_VALIDITY_LATERAL_SUFFIX: &str = "::numeric
             else false
         end as is_valid
     ) completion_validity
     cross join lateral (
         select case when completion_validity.is_valid
                     then latest_current_completion.attempt_id end as attempt_id,
                case when completion_validity.is_valid
                     then latest_current_completion.recorded_at end as completed_at,
                case when completion_validity.is_valid
                     then latest_current_completion.graph_contribution_count_text end
                     as graph_contribution_count_text,
                case when completion_validity.is_valid
                     then latest_current_completion.extraction_contract_version_text end
                     as extraction_contract_version_text
     ) completion";

const LATEST_EXACT_GRAPH_STAGE_LATERAL_SQL: &str = "left join lateral (
         select event.stage_state
         from ingest_job job
         join ingest_attempt attempt on attempt.job_id = job.id
         join ingest_stage_event event
           on event.attempt_id = attempt.id
          and event.stage_name = 'extract_graph'
         where job.workspace_id = ready.workspace_id
           and job.library_id = $1
           and job.knowledge_document_id = ready.document_id
           and job.knowledge_revision_id = ready.active_revision_id
         order by coalesce(job.completed_at, attempt.finished_at, event.recorded_at) desc,
                  job.id desc,
                  attempt.attempt_number desc,
                  event.ordinal desc,
                  event.recorded_at desc,
                  event.id desc
         limit 1
     ) latest_stage on true";

const AUTOMATIC_GRAPH_REPAIR_HISTORY_LATERAL_SQL: &str = "left join lateral (
         select count(classified.job_id) filter (
                    where classified.is_automatic_failure
                )::bigint as terminal_failure_count,
                max(classified.completed_at) filter (
                    where classified.is_automatic_failure
                ) as last_terminal_failure_completed_at,
                coalesce(bool_or(classified.is_canceled), false) as has_canceled_job
         from (
             select job.id as job_id,
                    job.completed_at,
                    job.queue_state = 'canceled'::ingest_queue_state as is_canceled,
                    job.queue_state = 'failed'::ingest_queue_state
                      and job.priority = $5
                      and (
                          job.dedupe_key = concat(
                              'graph_reextract:', $2, ':', ready.active_revision_id::text
                          )
                          or starts_with(
                              job.dedupe_key,
                              concat(
                                  'graph_reextract:', $2, ':',
                                  ready.active_revision_id::text, ':terminal:'
                              )
                          )
                      ) as is_automatic_failure
             from ingest_job job
             where job.workspace_id = ready.workspace_id
               and job.library_id = $1
               and job.knowledge_document_id = ready.document_id
               and job.knowledge_revision_id = ready.active_revision_id
               and job.job_kind = 'graph_refresh'::ingest_job_kind
               and job.queue_state in (
                   'failed'::ingest_queue_state,
                   'canceled'::ingest_queue_state
               )
               and job.completed_at is not null
         ) classified
     ) automatic_history on true";

const LAST_GRAPH_ATTEMPT_LATERAL_SQL: &str = "left join lateral (
         select job.queue_rank as attempted_queue_rank,
                job.id as attempted_job_id
         from ingest_job job
         where job.workspace_id = ready.workspace_id
           and job.library_id = $1
           and job.knowledge_document_id = ready.document_id
           and job.knowledge_revision_id = ready.active_revision_id
           and job.job_kind = 'graph_refresh'::ingest_job_kind
           and job.queue_state in (
               'completed'::ingest_queue_state,
               'failed'::ingest_queue_state,
               'canceled'::ingest_queue_state
           )
         order by job.queue_rank desc,
                  job.id desc
         limit 1
     ) attempt on true";

const GRAPH_REEXTRACT_PROJECTION_REPAIR_PREDICATE: &str = "
       not automatic_history.has_canceled_job
       and automatic_history.terminal_failure_count < $6
       and (
           automatic_history.last_terminal_failure_completed_at is null
           or automatic_history.last_terminal_failure_completed_at
                <= clock_timestamp() - make_interval(secs => $7::double precision)
       )
       and (
           completion.completed_at is null
           or completion.graph_contribution_count_text::numeric > 0
       )
       and (
           completion.graph_contribution_count_text::numeric > 0
           or exists (
               select 1 from runtime_graph_extraction current_history
                where current_history.library_id = $1
                  and current_history.document_id = ready.document_id
                  and current_history.extraction_version = $2
                  and current_history.raw_output_json #>> '{lifecycle,revision_id}'
                      = ready.active_revision_id::text
           )
           or coalesce(
               latest_stage.stage_state in (
                   'started'::ingest_stage_state,
                   'failed'::ingest_stage_state
               ),
               false
           )
       )";

/// Explicit operator version recovery admits a document when its latest
/// current-version completion was produced under a different extraction
/// contract (`$8`) than the running code — including the pre-contract rows that
/// carry no `extractionContractVersion` at all — or when it has a positive
/// contribution that the active projection never published. A completion under
/// the current contract, including a valid zero-contribution one, stays
/// terminal. Only this boundary crosses a contract gap; automatic projection
/// repair keeps its conservative current-completion view.
const GRAPH_REEXTRACT_VERSION_RECOVERY_PREDICATE: &str = "
       (
           completion.extraction_contract_version_text is distinct from $8
           or (
               completion.graph_contribution_count_text::numeric > 0
               and not ACTIVE_REVISION_PUBLICATION_EXISTS
           )
       )
       and automatic_history.terminal_failure_count < $6
       and (
           automatic_history.last_terminal_failure_completed_at is null
           or automatic_history.last_terminal_failure_completed_at
                <= clock_timestamp() - make_interval(secs => $7::double precision)
       )";

const GRAPH_REEXTRACT_CANDIDATES_QUERY_SUFFIX: &str = "
       and (
           $3
           or exists (
               select 1 from runtime_graph_extraction historical
                where historical.library_id = $1
                  and historical.document_id = ready.document_id
           )
       )
       and not exists (
            select 1 from ingest_job j
             where j.knowledge_document_id = ready.document_id
               and j.knowledge_revision_id = ready.active_revision_id
               and j.queue_state in ('queued', 'leased', 'paused')
       )
     order by attempt.attempted_queue_rank asc nulls first,
              attempt.attempted_job_id asc nulls first,
              ready.document_id
     limit $4";

const GRAPH_REEXTRACT_PROGRESS_QUERY_TAIL: &str = ", document_progress as (
         select ready.document_id, ready.active_revision_id,
                exists (
                    select 1 from runtime_graph_extraction historical
                     where historical.document_id = ready.document_id
                ) as has_extraction_history,
                completion.completed_at is not null as has_current_extraction
         from ready_documents ready
         LATEST_CURRENT_COMPLETION_LATERAL
         CURRENT_COMPLETION_VALIDITY_LATERAL
     )
     select count(*)::bigint as ready_document_count,
            count(*) filter (where has_extraction_history)::bigint
                as known_eligible_document_count,
            count(*) filter (where has_current_extraction)::bigint
                as current_extraction_document_count,
            count(*) filter (where not has_current_extraction)::bigint
                as missing_current_extraction_document_count,
            count(*) filter (
                where has_extraction_history and not has_current_extraction
            )::bigint as outdated_or_incomplete_document_count,
            count(*) filter (where not has_extraction_history)::bigint
                as never_extracted_document_count,
            (
                select count(*)::bigint
                from ingest_job job
                join ready_documents ready
                  on ready.document_id = job.knowledge_document_id
                 and ready.active_revision_id = job.knowledge_revision_id
                where job.job_kind = 'graph_refresh'::ingest_job_kind
                  and job.queue_state = 'queued'::ingest_queue_state
            ) as queued_job_count,
            (
                select count(*)::bigint
                from ingest_job job
                join ready_documents ready
                  on ready.document_id = job.knowledge_document_id
                 and ready.active_revision_id = job.knowledge_revision_id
                where job.job_kind = 'graph_refresh'::ingest_job_kind
                  and job.queue_state = 'leased'::ingest_queue_state
            ) as leased_job_count,
            (
                select count(*)::bigint
                from ingest_job job
                join ready_documents ready
                  on ready.document_id = job.knowledge_document_id
                 and ready.active_revision_id = job.knowledge_revision_id
                where job.job_kind = 'graph_refresh'::ingest_job_kind
                  and job.queue_state = 'paused'::ingest_queue_state
            ) as paused_job_count
     from document_progress";

const GRAPH_REBUILD_DOCUMENT_COMPLETIONS_QUERY_TAIL: &str = "
     select ready.workspace_id,
            ready.document_id,
            ready.active_revision_id as revision_id,
            completion.attempt_id as activated_by_attempt_id,
            completion.graph_contribution_count_text
     from ready_documents ready
     LATEST_CURRENT_COMPLETION_LATERAL
     CURRENT_COMPLETION_VALIDITY_LATERAL
     order by ready.document_id";

fn current_completion_validity_lateral_sql() -> String {
    [
        CURRENT_COMPLETION_VALIDITY_LATERAL_PREFIX,
        &usize::MAX.to_string(),
        CURRENT_COMPLETION_VALIDITY_LATERAL_SUFFIX,
    ]
    .concat()
}

pub(super) fn graph_reextract_candidates_query(
    selection_mode: GraphReextractSelectionMode,
) -> String {
    let validity_lateral = current_completion_validity_lateral_sql();
    let (source_cte, source_table, stage_lateral, predicate) = match selection_mode {
        GraphReextractSelectionMode::ProjectionRepair => (
            format!(
                ", unpublished_ready as (
         select ready.workspace_id, ready.document_id, ready.active_revision_id
         from ready_documents ready
         where not {ACTIVE_REVISION_PUBLICATION_EXISTS_SQL}
     )"
            ),
            "unpublished_ready",
            format!("\n     {LATEST_EXACT_GRAPH_STAGE_LATERAL_SQL}"),
            GRAPH_REEXTRACT_PROJECTION_REPAIR_PREDICATE.to_owned(),
        ),
        GraphReextractSelectionMode::VersionRecovery { .. } => (
            String::new(),
            "ready_documents",
            String::new(),
            GRAPH_REEXTRACT_VERSION_RECOVERY_PREDICATE.replace(
                "ACTIVE_REVISION_PUBLICATION_EXISTS",
                ACTIVE_REVISION_PUBLICATION_EXISTS_SQL,
            ),
        ),
    };
    format!(
        "{READY_DOCUMENTS_CTE}{source_cte}
     select ready.workspace_id, ready.document_id, ready.active_revision_id
     from {source_table} ready
     {LATEST_CURRENT_COMPLETION_LATERAL_SQL}
     {validity_lateral}{stage_lateral}
     {AUTOMATIC_GRAPH_REPAIR_HISTORY_LATERAL_SQL}
     {LAST_GRAPH_ATTEMPT_LATERAL_SQL}
     where {predicate}{GRAPH_REEXTRACT_CANDIDATES_QUERY_SUFFIX}"
    )
}

pub(super) fn graph_reextract_progress_query() -> String {
    let validity_lateral = current_completion_validity_lateral_sql();
    let tail = GRAPH_REEXTRACT_PROGRESS_QUERY_TAIL
        .replace("LATEST_CURRENT_COMPLETION_LATERAL", LATEST_CURRENT_COMPLETION_LATERAL_SQL)
        .replace("CURRENT_COMPLETION_VALIDITY_LATERAL", &validity_lateral);
    format!("{READY_DOCUMENTS_CTE}{tail}")
}

pub(super) fn graph_rebuild_document_completions_query() -> String {
    let validity_lateral = current_completion_validity_lateral_sql();
    let tail = GRAPH_REBUILD_DOCUMENT_COMPLETIONS_QUERY_TAIL
        .replace("LATEST_CURRENT_COMPLETION_LATERAL", LATEST_CURRENT_COMPLETION_LATERAL_SQL)
        .replace("CURRENT_COMPLETION_VALIDITY_LATERAL", &validity_lateral);
    format!("{READY_DOCUMENTS_CTE}{tail}")
}

/// Selects which recovery boundary a graph re-extract query is allowed to
/// cross.
///
/// Automatic projection repair is conservative: the active projection must
/// lack exact-revision publication evidence for its document node, and a
/// missing/malformed current completion needs current-version/current-revision
/// extraction or exact-head interruption evidence.
/// Explicit version recovery may also replace a missing or malformed
/// current-version completion behind an existing node and crosses an
/// extraction-contract gap (a completion stamped by another contract, or by
/// none); the operator controls whether documents with no extraction history
/// are included.
///
/// Both boundaries observe the same canonical durable terminal-failure ceiling
/// and cooldown for their own repair priority, so neither can re-admit a
/// dead-lettered document/revision/extractor tuple without bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphReextractSelectionMode {
    ProjectionRepair,
    VersionRecovery { include_never_extracted: bool },
}

impl GraphReextractSelectionMode {
    pub(super) const fn include_never_extracted(self) -> bool {
        match self {
            Self::ProjectionRepair => true,
            Self::VersionRecovery { include_never_extracted } => include_never_extracted,
        }
    }
}

#[cfg(test)]
#[path = "reextract_sql_tests.rs"]
mod tests;
