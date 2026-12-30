use chrono::{Duration as ChronoDuration, Utc};
use tokio::task::JoinHandle;

use crate::db;
use crate::AppState;

/// Periodically marks hosts offline when their last confirmed heartbeat is older
/// than `HOST_OFFLINE_AFTER_SECS`. This is the safety net for half-open TCP
/// connections where no FIN/close is ever observed by the WebSocket task.
pub fn spawn_host_sweeper(state: AppState) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(state.config.host_sweep_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Skip the immediate first tick so startup runs migrations first.
        ticker.tick().await;
        let mut shutdown = state.hub.subscribe_shutdown();

        let offline_after = ChronoDuration::from_std(state.config.host_offline_after)
            .unwrap_or_else(|_| ChronoDuration::seconds(45));

        loop {
            tokio::select! {
                _ = shutdown.recv() => break,
                _ = ticker.tick() => {
                    let cutoff = Utc::now() - offline_after;
                    match db::mark_stale_hosts_offline(&state.pool, cutoff).await {
                        Ok(owner_ids) => {
                            for owner_id in owner_ids {
                                tracing::info!(%owner_id, "host marked offline by stale-heartbeat sweeper");
                                state.hub.notify_owner(owner_id);
                            }
                        }
                        Err(error) => {
                            tracing::warn!(%error, "host stale-heartbeat sweep failed");
                        }
                    }
                }
            }
        }
    })
}
