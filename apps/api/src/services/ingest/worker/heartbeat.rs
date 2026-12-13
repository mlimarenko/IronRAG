use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use uuid::Uuid;

use crate::infra::repositories::ingest_repository;

/// Name of the single OS thread that drives every attempt heartbeat observer.
const ATTEMPT_HEARTBEAT_EXECUTOR_THREAD: &str = "ironrag-heartbeat-executor";
/// Upper bound on executor startup. A helper thread that takes longer than this
/// is treated as unavailable so startup fails instead of leaving a process that
/// serves readiness but cannot heartbeat. The handshake stays cancellation-safe:
/// an initializer cancelled before committing drops the commit channel, which
/// ends the candidate executor thread.
const ATTEMPT_HEARTBEAT_EXECUTOR_START_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) struct AttemptHeartbeatGuard {
    stop: CancellationToken,
}

impl AttemptHeartbeatGuard {
    pub(super) const fn new(stop: CancellationToken) -> Self {
        Self { stop }
    }
}

impl Drop for AttemptHeartbeatGuard {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// The owned cancellation handles an attempt heartbeat observer needs to
/// observe and signal job cancellation, so the spawn signature carries one
/// value instead of five positional handles.
pub(super) struct AttemptHeartbeatSignal {
    /// Stops the observer as soon as the owning attempt releases its guard.
    pub(super) stop: CancellationToken,
    pub(super) cancellation_token: CancellationToken,
    pub(super) user_cancel_requested: Arc<AtomicBool>,
    pub(super) operator_pause_requested: Arc<AtomicBool>,
    pub(super) lease_lost_requested: Arc<AtomicBool>,
}

/// Process-scoped single-threaded Tokio runtime for attempt heartbeats.
///
/// Each observer used to own an OS thread with a scratch current-thread runtime,
/// which costs a thread per in-flight attempt and does not scale to hundreds of
/// queued attempts. One dedicated runtime keeps heartbeats isolated from the
/// main worker runtime — CPU-bound graph reconcile still cannot starve them —
/// while sharing a single bounded OS thread. The number of observer tasks is
/// bounded by the worker claim limit, which this module does not change.
struct AttemptHeartbeatExecutor {
    handle: tokio::runtime::Handle,
}

static ATTEMPT_HEARTBEAT_EXECUTOR: OnceCell<AttemptHeartbeatExecutor> = OnceCell::const_new();

/// Starts the process-wide attempt heartbeat executor if it is not running yet.
///
/// API and worker roles call this before serving readiness or claiming work.
/// Failures are returned and not cached, so a retry starts a fresh attempt
/// instead of inheriting a permanently unavailable executor.
pub(crate) async fn initialize_attempt_heartbeat_executor() -> anyhow::Result<()> {
    ensure_attempt_heartbeat_executor().await.map(|_| ())
}

async fn ensure_attempt_heartbeat_executor() -> anyhow::Result<&'static AttemptHeartbeatExecutor> {
    ATTEMPT_HEARTBEAT_EXECUTOR.get_or_try_init(start_attempt_heartbeat_executor).await
}

impl AttemptHeartbeatExecutor {
    fn spawn<F>(&self, future: F)
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        // Detached deliberately: an observer stops through its cancellation
        // token when the owning attempt drops the guard.
        let _observer = self.handle.spawn(future);
    }
}

async fn start_attempt_heartbeat_executor() -> anyhow::Result<AttemptHeartbeatExecutor> {
    let (handle_sender, handle_receiver) = tokio::sync::oneshot::channel();
    let (commit_sender, commit_receiver) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name(ATTEMPT_HEARTBEAT_EXECUTOR_THREAD.to_string())
        .spawn(move || drive_attempt_heartbeat_executor(handle_sender, commit_receiver))
        .map_err(|error| {
            anyhow::anyhow!("failed to spawn attempt heartbeat executor thread: {error}")
        })?;

    let handle = tokio::time::timeout(ATTEMPT_HEARTBEAT_EXECUTOR_START_TIMEOUT, handle_receiver)
        .await
        .map_err(|_| anyhow::anyhow!("attempt heartbeat executor start timed out"))?
        .map_err(|_| {
            anyhow::anyhow!("attempt heartbeat executor exited before reporting a handle")
        })?;

    // Commit the executor before returning it to the OnceCell. If this send
    // fails, the candidate thread is already gone and nothing is cached.
    commit_sender
        .send(())
        .map_err(|_| anyhow::anyhow!("attempt heartbeat executor exited before commit"))?;
    Ok(AttemptHeartbeatExecutor { handle })
}

/// Owns the heartbeat runtime on the dedicated OS thread.
///
/// The thread reports its handle, then waits for the initializer to commit it
/// into the process-wide cell. If the initializer is cancelled or times out
/// before that commit, the receiver closes and this thread exits with its
/// runtime, so a retry cannot leave a second executor running.
fn drive_attempt_heartbeat_executor(
    handle_sender: tokio::sync::oneshot::Sender<tokio::runtime::Handle>,
    commit_receiver: std::sync::mpsc::Receiver<()>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .thread_name(ATTEMPT_HEARTBEAT_EXECUTOR_THREAD)
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "attempt heartbeat executor failed to start runtime");
            return;
        }
    };
    if handle_sender.send(runtime.handle().clone()).is_err() {
        return;
    }
    if commit_receiver.recv().is_err() {
        return;
    }
    runtime.block_on(std::future::pending::<()>());
}

pub(super) async fn spawn_attempt_heartbeat_observer(
    heartbeat_pg: sqlx::PgPool,
    attempt_id: Uuid,
    job_id: Uuid,
    heartbeat_interval: Duration,
    signal: AttemptHeartbeatSignal,
) {
    let AttemptHeartbeatSignal {
        stop,
        cancellation_token,
        user_cancel_requested,
        operator_pause_requested,
        lease_lost_requested,
    } = signal;

    let executor = match ensure_attempt_heartbeat_executor().await {
        Ok(executor) => executor,
        Err(error) => {
            tracing::error!(
                ?error,
                %attempt_id,
                "attempt heartbeat executor unavailable; signalling lease loss"
            );
            lease_lost_requested.store(true, Ordering::Relaxed);
            cancellation_token.cancel();
            return;
        }
    };

    executor.spawn(async move {
        // Runs on the process-wide heartbeat executor outside the main worker
        // runtime, so CPU-heavy graph reconcile cannot starve heartbeats and
        // trigger a false stale-lease requeue.
        loop {
            tokio::select! {
                () = stop.cancelled() => {}
                () = tokio::time::sleep(heartbeat_interval) => {}
            }
            if stop.is_cancelled() {
                break;
            }

            match ingest_repository::touch_attempt_heartbeat_and_load_job_state(
                &heartbeat_pg,
                attempt_id,
                None,
            )
            .await
            {
                Ok(Some(queue_state)) if queue_state == "leased" => {}
                Ok(Some(queue_state)) if queue_state == "canceled" => {
                    info!(
                        %job_id,
                        %attempt_id,
                        "cancellation observed on heartbeat tick, signalling pipeline abort"
                    );
                    user_cancel_requested.store(true, Ordering::Relaxed);
                    cancellation_token.cancel();
                }
                Ok(Some(queue_state)) if queue_state == "paused" => {
                    info!(
                        %job_id,
                        %attempt_id,
                        "operator pause observed on heartbeat tick, signalling pipeline pause"
                    );
                    operator_pause_requested.store(true, Ordering::Relaxed);
                    cancellation_token.cancel();
                }
                Ok(Some(queue_state)) => {
                    lease_lost_requested.store(true, Ordering::Relaxed);
                    cancellation_token.cancel();
                    warn!(
                        %job_id,
                        %attempt_id,
                        queue_state = %queue_state,
                        "attempt heartbeat observed job lease moved away; cancelling stale worker pipeline"
                    );
                    break;
                }
                Ok(None) => {
                    lease_lost_requested.store(true, Ordering::Relaxed);
                    cancellation_token.cancel();
                    warn!(
                        %job_id,
                        %attempt_id,
                        "attempt heartbeat observed lost lease; cancelling stale worker pipeline"
                    );
                    break;
                }
                Err(error) => {
                    warn!(
                        ?error,
                        %attempt_id,
                        "failed to touch attempt heartbeat and poll queue state"
                    );
                }
            }
        }
    });
}

#[cfg(test)]
#[allow(clippy::expect_used, reason = "test assertions require descriptive failures")]
mod tests {
    use std::collections::{BTreeSet, HashSet};

    use super::*;

    #[tokio::test]
    async fn canonical_initialization_reuses_the_single_executor() {
        let first = ensure_attempt_heartbeat_executor().await.expect("first initialization");
        initialize_attempt_heartbeat_executor().await.expect("second initialization");
        let second = ensure_attempt_heartbeat_executor().await.expect("third initialization");
        assert!(
            std::ptr::eq(first, second),
            "repeated initialization must not start a second executor"
        );
    }

    #[tokio::test]
    async fn many_observer_tasks_share_the_single_bounded_executor_thread() {
        const OBSERVERS: usize = 64;
        let executor =
            ensure_attempt_heartbeat_executor().await.expect("shared heartbeat executor");
        let test_thread = std::thread::current().id();
        let (sender, mut receiver) = tokio::sync::mpsc::channel(OBSERVERS);

        for observer in 0..OBSERVERS {
            let sender = sender.clone();
            executor.spawn(async move {
                tokio::task::yield_now().await;
                let thread = std::thread::current().id();
                sender.send((observer, thread)).await.expect("record observer run");
            });
        }
        drop(sender);

        let mut observed = BTreeSet::new();
        let mut threads = HashSet::new();
        for _ in 0..OBSERVERS {
            let (observer, thread) = tokio::time::timeout(Duration::from_secs(10), receiver.recv())
                .await
                .expect("observer task must run on the shared executor")
                .expect("observer channel stays open until every task reports");
            observed.insert(observer);
            threads.insert(thread);
        }

        assert_eq!(observed.len(), OBSERVERS, "every observer task must run");
        assert_eq!(threads.len(), 1, "all observer tasks must share exactly one OS thread");
        let executor_thread = *threads.iter().next().expect("one executor thread");
        assert_ne!(
            executor_thread, test_thread,
            "the heartbeat executor must stay isolated from the caller runtime"
        );
    }

    #[tokio::test]
    async fn observer_tasks_stop_when_their_guards_drop() {
        const OBSERVERS: usize = 64;
        let heartbeat_pg = sqlx::PgPool::connect_lazy("postgres://127.0.0.1:1/unreachable")
            .expect("lazy heartbeat pool");
        let lease_lost_probe = Arc::new(AtomicBool::new(false));
        let mut guards = Vec::with_capacity(OBSERVERS);

        for _ in 0..OBSERVERS {
            let stop = CancellationToken::new();
            guards.push(AttemptHeartbeatGuard::new(stop.clone()));
            spawn_attempt_heartbeat_observer(
                heartbeat_pg.clone(),
                Uuid::now_v7(),
                Uuid::now_v7(),
                Duration::from_secs(3600),
                AttemptHeartbeatSignal {
                    stop,
                    cancellation_token: CancellationToken::new(),
                    user_cancel_requested: Arc::new(AtomicBool::new(false)),
                    operator_pause_requested: Arc::new(AtomicBool::new(false)),
                    lease_lost_requested: Arc::clone(&lease_lost_probe),
                },
            )
            .await;
        }

        assert_eq!(
            Arc::strong_count(&lease_lost_probe),
            OBSERVERS + 1,
            "every observer must be spawned on the shared executor"
        );

        drop(guards);

        tokio::time::timeout(Duration::from_secs(10), async {
            while Arc::strong_count(&lease_lost_probe) != 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("observer tasks must stop once their guards drop");
    }
}
