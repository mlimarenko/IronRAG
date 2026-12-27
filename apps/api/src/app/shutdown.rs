use std::sync::Arc;

use tokio::sync::{SetOnce, broadcast};

#[derive(Clone, Debug)]
pub struct ShutdownSignal {
    state: Arc<ShutdownState>,
}

#[derive(Debug)]
struct ShutdownState {
    triggered: SetOnce<()>,
    tx: broadcast::Sender<()>,
}

impl ShutdownSignal {
    #[must_use]
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(8);
        Self { state: Arc::new(ShutdownState { triggered: SetOnce::new(), tx }) }
    }

    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<()> {
        self.state.tx.subscribe()
    }

    pub async fn wait(&self) {
        self.state.triggered.wait().await;
    }

    #[must_use]
    pub fn trigger(&self) -> bool {
        if self.state.triggered.set(()).is_err() {
            return false;
        }
        let _ = self.state.tx.send(());
        true
    }

    #[must_use]
    pub fn is_triggered(&self) -> bool {
        self.state.triggered.initialized()
    }
}

impl Default for ShutdownSignal {
    fn default() -> Self {
        Self::new()
    }
}

pub async fn wait_for_termination_signal() -> &'static str {
    #[cfg(unix)]
    let mut terminate = {
        use tokio::signal::unix::{SignalKind, signal};

        let Ok(terminate) = signal(SignalKind::terminate()) else {
            let _ = tokio::signal::ctrl_c().await;
            return "SIGINT";
        };
        terminate
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => "SIGINT",
        #[cfg(unix)]
        _ = terminate.recv() => "SIGTERM",
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::{Duration, timeout};

    use super::ShutdownSignal;

    #[tokio::test]
    async fn shutdown_signal_notifies_waiters_and_subscribers_once() {
        let signal = ShutdownSignal::new();
        let waiter = signal.clone();
        let waiter_task = tokio::spawn(async move {
            waiter.wait().await;
        });
        let mut subscriber = signal.subscribe();

        assert!(signal.trigger());
        assert!(!signal.trigger());

        timeout(Duration::from_secs(1), waiter_task)
            .await
            .expect("waiter completed within timeout")
            .expect("waiter task completed without panic");
        timeout(Duration::from_secs(1), subscriber.recv())
            .await
            .expect("subscriber received shutdown broadcast")
            .expect("shutdown broadcast delivered");
        assert!(signal.is_triggered());
    }
}
