use std::collections::HashMap;

use tokio::sync::{broadcast, mpsc, RwLock};
use uuid::Uuid;

struct HostConnection {
    connection_id: Uuid,
    /// Dropping this sender tells the WebSocket task to close and run cleanup.
    kick: mpsc::Sender<()>,
}

/// In-process registry of live Host WebSocket connections plus broadcast channels
/// for device-list invalidations and graceful shutdown.
///
/// The database remains the source of truth for Online/Offline; this registry is
/// only used to make sure a replaced connection cannot mark the newer connection
/// offline when it exits.
pub struct HostHub {
    connections: RwLock<HashMap<Uuid, HostConnection>>,
    events: broadcast::Sender<Uuid>,
    shutdown: broadcast::Sender<()>,
}

impl Default for HostHub {
    fn default() -> Self {
        Self::new()
    }
}

impl HostHub {
    pub fn new() -> Self {
        let (events, _) = broadcast::channel(256);
        let (shutdown, _) = broadcast::channel(16);
        Self {
            connections: RwLock::new(HashMap::new()),
            events,
            shutdown,
        }
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<Uuid> {
        self.events.subscribe()
    }

    pub fn subscribe_shutdown(&self) -> broadcast::Receiver<()> {
        self.shutdown.subscribe()
    }

    /// Tells every connected Android device WebSocket to reload its own device list.
    pub fn notify_owner(&self, owner_id: Uuid) {
        // There may be no listeners; that is not an error.
        let _ = self.events.send(owner_id);
    }

    pub async fn register(&self, computer_id: Uuid, kick: mpsc::Sender<()>) -> Uuid {
        let connection_id = Uuid::new_v4();
        let mut connections = self.connections.write().await;
        connections.insert(
            computer_id,
            HostConnection {
                connection_id,
                kick,
            },
        );
        connection_id
    }

    /// Removes the connection only if it is still the active one for this computer.
    pub async fn disconnect(&self, computer_id: Uuid, connection_id: Uuid) -> bool {
        let mut connections = self.connections.write().await;
        let is_current = connections
            .get(&computer_id)
            .map(|connection| connection.connection_id == connection_id)
            .unwrap_or(false);
        if is_current {
            connections.remove(&computer_id);
        }
        is_current
    }

    /// Force-closes the active Host socket (used by `/host/disconnect` and device
    /// deletion). The entry is removed first, so the WebSocket cleanup will not
    /// touch Online/Offline; the caller becomes responsible for the offline update.
    pub async fn kick(&self, computer_id: Uuid) -> bool {
        match self.connections.write().await.remove(&computer_id) {
            Some(connection) => {
                let _ = connection.kick.try_send(());
                true
            }
            None => false,
        }
    }

    pub async fn is_current(&self, computer_id: Uuid, connection_id: Uuid) -> bool {
        self.connections
            .read()
            .await
            .get(&computer_id)
            .map(|connection| connection.connection_id == connection_id)
            .unwrap_or(false)
    }

    /// Sends a close request to every Host socket without removing entries, so
    /// each WebSocket task runs its normal offline cleanup during shutdown.
    pub async fn shutdown_all(&self) {
        let connections = self.connections.read().await;
        for connection in connections.values() {
            let _ = connection.kick.try_send(());
        }
    }
}
