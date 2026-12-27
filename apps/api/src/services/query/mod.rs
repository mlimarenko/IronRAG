pub(crate) mod agent_loop;
pub(crate) mod assistant_grounding;
pub mod assistant_prompt;
pub mod compiler;
pub(crate) mod completion_policy;
pub(crate) mod effective_query;
pub mod error;
pub(crate) mod execution;
pub(crate) mod i18n;
pub(crate) mod latest_versions;
pub mod llm_context_debug;
pub(crate) mod planner;
pub(crate) mod provider_billing;
pub(crate) mod reference_selection;
pub(crate) mod result_cache;
pub mod search;
pub mod service;
pub(crate) mod support;
pub(crate) mod telemetry;
pub(crate) mod text_match;
pub(crate) mod turn_admission;
pub(crate) mod turn_spans;
pub(crate) mod vector_dimensions;

#[cfg(test)]
mod revision_hydration_tests;

/// A stale reader or lease holder must never delete its successor's value.
async fn redis_delete_if_unchanged(
    connection: &mut redis::aio::MultiplexedConnection,
    key: &str,
    expected: &[u8],
) -> redis::RedisResult<bool> {
    redis::cmd("EVAL")
        .arg(
            "if redis.call('GET', KEYS[1]) == ARGV[1] \
             then return redis.call('DEL', KEYS[1]) \
             else return 0 end",
        )
        .arg(1)
        .arg(key)
        .arg(expected)
        .query_async(connection)
        .await
}

pub(crate) async fn run_query_work_until_cancelled<F: std::future::Future>(
    cancellation: Option<&tokio_util::sync::CancellationToken>,
    work: F,
) -> Option<F::Output> {
    let Some(cancellation) = cancellation else {
        return Some(work.await);
    };
    tokio::select! {
        biased;
        () = cancellation.cancelled() => None,
        output = work => Some(output),
    }
}
