use std::{sync::LazyLock, time::Duration};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::app::state::{
    BulkIngestHardeningSettings, RetrievalIntelligenceSettings, SemanticRerankRuntimeSettings,
};

mod redis_cache;
#[cfg(test)]
mod tests;

pub(crate) use redis_cache::{
    QueryResultCacheFillGuard, QueryResultCacheWaiter, bounded_db_remaining_ttl_seconds,
    delete_cached_execution_id_if_matches, fill_lock_error_fails_open, put_cached_execution_id,
    subscribe_fill_notifications, try_acquire_fill_guard,
};

pub(crate) const QUERY_RESULT_CACHE_TTL_SECONDS: u64 = 300;
const QUERY_RESULT_CACHE_KEY_SCHEMA_VERSION: u8 = 3;
pub(crate) const QUERY_RESULT_CACHE_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const QUERY_RESULT_CACHE_WAIT_INTERVAL: Duration = Duration::from_millis(250);
pub(crate) const QUERY_RESULT_CACHE_NOTIFICATION_FALLBACK_INTERVAL: Duration =
    Duration::from_secs(2);
const QUERY_RESULT_CACHE_LOCK_TTL_SECONDS: u64 = 180;
const QUERY_RESULT_CACHE_LOCK_RENEW_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub(crate) struct QueryResultCacheKeyInput<'a> {
    pub(crate) workspace_id: Uuid,
    pub(crate) library_id: Uuid,
    pub(crate) source_truth_version: i64,
    pub(crate) library_answer_config_fingerprint: &'a str,
    pub(crate) readable_content_fingerprint: &'a str,
    pub(crate) graph_projection_version: i64,
    pub(crate) graph_topology_generation: i64,
    pub(crate) binding_fingerprint: &'a str,
    pub(crate) retrieval_policy_fingerprint: &'a str,
    pub(crate) answer_system_prompt: &'a str,
    pub(crate) answer_runtime_fingerprint: &'a str,
    pub(crate) mode_label: &'static str,
    pub(crate) top_k: usize,
    pub(crate) user_question: &'a str,
    pub(crate) effective_question: &'a str,
    pub(crate) answer_history_text: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
struct CachedQueryResult {
    source_execution_id: Uuid,
}

#[must_use]
pub(crate) fn cache_key(input: &QueryResultCacheKeyInput<'_>) -> String {
    let mut hasher = Sha256::new();
    update_str(
        &mut hasher,
        &format!("query-result-cache-key:v{QUERY_RESULT_CACHE_KEY_SCHEMA_VERSION}"),
    );
    update_uuid(&mut hasher, input.workspace_id);
    update_uuid(&mut hasher, input.library_id);
    update_i64(&mut hasher, input.source_truth_version);
    update_str(&mut hasher, input.library_answer_config_fingerprint);
    update_str(&mut hasher, input.readable_content_fingerprint);
    update_i64(&mut hasher, input.graph_projection_version);
    update_i64(&mut hasher, input.graph_topology_generation);
    update_str(&mut hasher, input.binding_fingerprint);
    update_str(&mut hasher, input.retrieval_policy_fingerprint);
    update_str(&mut hasher, input.answer_system_prompt);
    update_str(&mut hasher, input.answer_runtime_fingerprint);
    update_str(&mut hasher, input.mode_label);
    update_usize(&mut hasher, input.top_k);
    // Question bytes are deliberately exact and length-framed. Case and
    // whitespace can be semantically significant (identifiers, literals,
    // quoted source text), so normalization here can replay an answer for a
    // different request.
    update_str(&mut hasher, input.user_question);
    update_str(&mut hasher, input.effective_question);
    match input.answer_history_text {
        Some(history) => {
            hasher.update([1]);
            update_str(&mut hasher, history);
        }
        None => hasher.update([0]),
    }
    let hash = hex::encode(hasher.finalize());
    format!("query_result:v{QUERY_RESULT_CACHE_KEY_SCHEMA_VERSION}:{hash}")
}

pub(crate) fn answer_runtime_fingerprint() -> &'static str {
    static FINGERPRINT: LazyLock<String> = LazyLock::new(|| {
        let mut hasher = Sha256::new();
        update_str(&mut hasher, "cargo-package-version");
        update_str(&mut hasher, env!("CARGO_PKG_VERSION"));
        update_str(&mut hasher, "database-migrations");
        update_str(&mut hasher, env!("IRONRAG_MIGRATIONS_FINGERPRINT"));
        update_str(&mut hasher, "semantic-verification-protocol");
        update_str(&mut hasher, &ironrag_contracts::assistant::semantic_verification::SEMANTIC_VERIFICATION_PROTOCOL_VERSION.to_string());
        update_str(&mut hasher, "answer-sources");
        update_str(&mut hasher, env!("IRONRAG_ANSWER_SOURCES_FINGERPRINT"));
        hex::encode(hasher.finalize())
    });
    FINGERPRINT.as_str()
}

#[must_use]
pub(crate) fn semantic_rerank_runtime_fingerprint(
    settings: SemanticRerankRuntimeSettings,
) -> String {
    let settings = settings.bounded();
    format!(
        "semantic-rerank:v1:{}:{}:{}:{}:{}",
        settings.mode.as_str(),
        settings.timeout_ms,
        settings.candidate_limit,
        settings.candidate_text_chars,
        settings.total_text_chars,
    )
}

/// Fingerprint every runtime setting currently read by the response-producing
/// retrieval/rerank pipeline. Ingest/reconciliation settings intentionally do
/// not participate because they are already represented by the readable
/// content and graph generation fingerprints.
#[must_use]
pub(crate) fn retrieval_policy_fingerprint(
    settings: &RetrievalIntelligenceSettings,
    graph_policy: &BulkIngestHardeningSettings,
) -> String {
    format!(
        "retrieval-policy:v3:rerank={}:candidate-limit={}:balanced-context={}:graph-empty={}:graph-self-loops={}:graph-warning-backlog={}:{}",
        settings.rerank_enabled,
        settings.rerank_candidate_limit,
        settings.balanced_context_enabled,
        graph_policy.graph_filter_empty_relations,
        graph_policy.graph_filter_degenerate_self_loops,
        graph_policy.graph_convergence_warning_backlog_threshold,
        semantic_rerank_runtime_fingerprint(settings.semantic_rerank),
    )
}

fn update_uuid(hasher: &mut Sha256, value: Uuid) {
    hasher.update(value.as_bytes());
}

fn update_i64(hasher: &mut Sha256, value: i64) {
    hasher.update(value.to_le_bytes());
}

fn update_usize(hasher: &mut Sha256, value: usize) {
    hasher.update(value.to_le_bytes());
}

fn update_str(hasher: &mut Sha256, value: &str) {
    update_usize(hasher, value.len());
    hasher.update(value.as_bytes());
}
