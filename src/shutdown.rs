use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tracing::{info, warn};

pub async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let mut sigterm =
            signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!("received SIGINT");
            }
            _ = sigterm.recv() => {
                info!("received SIGTERM");
            }
        }
    }

    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install CTRL+C handler");
        info!("received shutdown signal");
    }
}

pub async fn drain_in_flight(in_flight: Arc<AtomicUsize>, timeout: Duration) -> bool {
    let mut elapsed = Duration::from_secs(0);
    let poll_interval = Duration::from_millis(100);

    while elapsed < timeout {
        let active = in_flight.load(Ordering::SeqCst);
        if active == 0 {
            info!("all in-flight requests drained");
            return true;
        }

        info!(
            in_flight_requests = active,
            "waiting for in-flight requests to drain"
        );
        tokio::time::sleep(poll_interval).await;
        elapsed += poll_interval;
    }

    let remaining = in_flight.load(Ordering::SeqCst);
    warn!(
        in_flight_requests = remaining,
        timeout_secs = timeout.as_secs(),
        "shutdown timeout reached before all requests drained"
    );

    remaining == 0
}
