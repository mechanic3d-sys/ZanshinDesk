//! Presence engine: pairing, secure session persistence, WebSocket heartbeat
//! and Online/Offline transitions.
//!
//! The account's device list is driven by the backend database, not by this
//! process. The engine therefore only does what a Host is allowed to do:
//! register with a one-time pairing code, keep one WebSocket alive with
//! periodic `{"type":"ping"}` heartbeats, reconnect with backoff, assert
//! Offline when the socket drops, call `/api/v1/host/disconnect` on shutdown,
//! and forget the local session when the backend rejects the host token (the
//! computer was unlinked from the account).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::client::{send_client_ping, ClientDevice, Computer, HostApi, WsConnectError};
use crate::error::HostError;
use crate::protocol::{
    default_hostname, is_valid_pairing_code, normalize_computer_name, normalize_pairing_code_input,
    normalize_server, parse_server_event, ping_interval_secs, runtime_server_url, server_origin,
    ServerEvent, PRODUCTION_SERVER_URL,
};
use crate::storage::{SessionStore, StoredHostSession};
use crate::stream::{self, StreamHandle, StreamStatus};

/// How often the Host re-reads `/api/v1/host/me` while the socket is live so
/// changes made from the Android app (device renamed, phone swapped after
/// re-pairing) appear in the Host UI without a restart.
const PRESENCE_REFRESH_INTERVAL: Duration = Duration::from_secs(20);
/// Upper bound for a background presence refresh so it never delays heartbeats
/// for long.
const PRESENCE_REFRESH_TIMEOUT: Duration = Duration::from_secs(5);

/// Refresh cadence; shortened under `cfg(test)` so integration-style engine
/// tests don't have to wait a full production interval.
fn presence_refresh_interval() -> Duration {
    if cfg!(test) {
        Duration::from_millis(300)
    } else {
        PRESENCE_REFRESH_INTERVAL
    }
}

/// State shown in the desktop UI. Serialized to JSON for the WebView.
///
/// `HostStatus` describes this Host's presence (Connecting / Online /
/// Reconnecting). The fields `computer_connected`, `last_connected_at`,
/// `client_device` and `client_last_active_at` mirror the backend's separate
/// client/presence record for this computer, so the UI can show the connected
/// Android device without mixing it into the presence state itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum HostStatus {
    Unpaired {
        #[serde(skip_serializing_if = "Option::is_none")]
        notice: Option<String>,
    },
    Pairing {
        server: String,
    },
    Connecting {
        computer_name: String,
        server: String,
        computer_connected: bool,
        last_connected_at: Option<i64>,
        client_device: Option<ClientDevice>,
        client_last_active_at: Option<i64>,
    },
    Online {
        computer_name: String,
        server: String,
        connected_since_ms: i64,
        heartbeat_interval_secs: u64,
        offline_after_secs: u64,
        computer_connected: bool,
        last_connected_at: Option<i64>,
        client_device: Option<ClientDevice>,
        client_last_active_at: Option<i64>,
    },
    Reconnecting {
        computer_name: String,
        server: String,
        attempt: u32,
        retry_in_secs: u64,
        message: String,
        computer_connected: bool,
        last_connected_at: Option<i64>,
        client_device: Option<ClientDevice>,
        client_last_active_at: Option<i64>,
    },
    /// The backend rejected the stored host token (computer deleted/unlinked
    /// from the account). The local session was removed; pair again with a new
    /// one-time code from the Android app.
    Unlinked {
        message: String,
    },
    StorageError {
        message: String,
    },
}

impl HostStatus {
    pub fn unpaired() -> Self {
        Self::Unpaired { notice: None }
    }
}

/// Client-device and connection facts about this computer as reported by the
/// backend (`/api/v1/host/me`). Kept separate from `HostStatus` so the UI can
/// distinguish "this Host is connected to the server" from "the account's
/// backend record says the computer is online and which phone is attached".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PresenceSnapshot {
    pub computer_connected: bool,
    pub last_connected_at: Option<i64>,
    pub client_device: Option<ClientDevice>,
    pub client_last_active_at: Option<i64>,
}

impl PresenceSnapshot {
    /// Snapshot from the backend `Computer` payload.
    pub fn from_computer(computer: &Computer) -> Self {
        Self {
            computer_connected: computer.is_online,
            last_connected_at: computer.last_connected_at,
            client_device: computer.client_device(),
            client_last_active_at: computer.client_last_active_at,
        }
    }

    /// Offline snapshot built from the locally cached session (used while the
    /// socket is not connected, for example right after a Host restart).
    pub fn from_session(session: &StoredHostSession) -> Self {
        Self {
            computer_connected: false,
            last_connected_at: None,
            client_device: session.client_device.clone(),
            client_last_active_at: None,
        }
    }
}

enum EngineCommand {
    Pair {
        code: String,
        name: String,
        reply: oneshot::Sender<Result<(), HostError>>,
    },
    Unpair {
        reply: oneshot::Sender<Result<(), HostError>>,
    },
    Shutdown {
        reply: Option<oneshot::Sender<()>>,
    },
}

/// Shared streaming state between the presence supervisor/session tasks and
/// the `HostEngine` handle. The stream manager runs only while a paired
/// session task is alive; `handle` holds its abort-on-drop guard.
#[derive(Clone)]
struct StreamShared {
    status_tx: watch::Sender<StreamStatus>,
    handle: Arc<Mutex<Option<StreamHandle>>>,
    paused: Arc<AtomicBool>,
}

impl StreamShared {
    fn stop(&self) {
        // Dropping the handle aborts the stream manager task, which in turn
        // stops the capture/encode thread.
        let _ = self.handle.lock().map(|mut slot| slot.take());
        self.status_tx.send_replace(StreamStatus::Idle);
    }
}

/// Stops the stream manager whenever the presence session task ends for any
/// reason (token rejected, unpair, shutdown or panic).
struct StreamGuard {
    stream: StreamShared,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        self.stream.stop();
    }
}

/// Cloneable handle used by the Tauri commands.
#[derive(Clone)]
pub struct HostEngine {
    status: watch::Receiver<HostStatus>,
    commands: mpsc::Sender<EngineCommand>,
    stream_status: watch::Receiver<StreamStatus>,
    stream: StreamShared,
}

impl HostEngine {
    /// Starts the supervisor task against the production backend. Must be
    /// called inside a Tokio runtime.
    pub fn spawn(store: Arc<dyn SessionStore>) -> Self {
        Self::spawn_with_server(store, runtime_server_url(PRODUCTION_SERVER_URL))
    }

    /// Starts the supervisor task with an explicit server origin. The Tauri
    /// shell passes the build-configured URL; tests pass their mock server.
    pub fn spawn_with_server(store: Arc<dyn SessionStore>, server: String) -> Self {
        let (status_tx, status_rx) = watch::channel(HostStatus::unpaired());
        let (stream_tx, stream_rx) = watch::channel(StreamStatus::Idle);
        let stream = StreamShared {
            status_tx: stream_tx,
            handle: Arc::new(Mutex::new(None)),
            paused: Arc::new(AtomicBool::new(false)),
        };
        let (command_tx, command_rx) = mpsc::channel(8);
        tokio::spawn(supervise(
            store,
            server,
            status_tx,
            command_rx,
            stream.clone(),
        ));
        Self {
            status: status_rx,
            commands: command_tx,
            stream_status: stream_rx,
            stream,
        }
    }

    pub fn status(&self) -> HostStatus {
        self.status.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<HostStatus> {
        self.status.clone()
    }

    /// Latest streaming state (signaling, encoder, connected viewer, stats).
    pub fn stream_status(&self) -> StreamStatus {
        self.stream_status.borrow().clone()
    }

    /// Subscribe to streaming state changes; used by the Tauri event pump.
    pub fn subscribe_stream(&self) -> watch::Receiver<StreamStatus> {
        self.stream_status.clone()
    }

    /// Pauses or resumes outgoing video without closing the viewer session.
    /// Remote input stays available while paused so the host can be unpaused
    /// from... the Host UI; the viewer simply sees a paused status.
    pub fn set_stream_paused(&self, paused: bool) {
        self.stream.paused.store(paused, Ordering::SeqCst);
        if let Ok(guard) = self.stream.handle.lock() {
            if let Some(handle) = guard.as_ref() {
                handle.set_paused(paused);
            }
        }
    }

    /// Pairs this computer with a one-time code from the Android app. The
    /// server origin comes only from the build configuration (never from the
    /// user or the UI).
    pub async fn pair(&self, code: String, name: String) -> Result<(), HostError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.commands
            .send(EngineCommand::Pair {
                code,
                name,
                reply: reply_tx,
            })
            .await
            .map_err(|_| HostError::Internal("engine_stopped".into()))?;
        reply_rx
            .await
            .map_err(|_| HostError::Internal("engine_stopped".into()))?
    }

    pub async fn unpair(&self) -> Result<(), HostError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.commands
            .send(EngineCommand::Unpair { reply: reply_tx })
            .await
            .map_err(|_| HostError::Internal("engine_stopped".into()))?;
        reply_rx
            .await
            .map_err(|_| HostError::Internal("engine_stopped".into()))?
    }

    /// Graceful application shutdown: marks the computer offline on the
    /// backend and stops the background task, keeping the saved session.
    pub async fn shutdown(&self) {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .commands
            .send(EngineCommand::Shutdown {
                reply: Some(reply_tx),
            })
            .await
            .is_err()
        {
            return;
        }
        let _ = tokio::time::timeout(Duration::from_secs(4), reply_rx).await;
    }
}

struct ActiveSession {
    generation: u64,
    session: StoredHostSession,
    handle: JoinHandle<()>,
}

/// Sends the generation number when the session task ends, including on panic.
struct SessionExitGuard {
    generation: u64,
    exit_tx: mpsc::UnboundedSender<u64>,
}

impl Drop for SessionExitGuard {
    fn drop(&mut self) {
        let _ = self.exit_tx.send(self.generation);
    }
}

fn spawn_session(
    generation: u64,
    session: StoredHostSession,
    store: Arc<dyn SessionStore>,
    status_tx: watch::Sender<HostStatus>,
    exit_tx: mpsc::UnboundedSender<u64>,
    stream: StreamShared,
) -> ActiveSession {
    let guard = SessionExitGuard {
        generation,
        exit_tx,
    };
    let task_session = session.clone();
    let handle = tokio::spawn(async move {
        let _guard = guard;
        run_session(task_session, store, status_tx, stream).await;
    });
    ActiveSession {
        generation,
        session,
        handle,
    }
}

async fn best_effort_disconnect(api: &HostApi, token: &str, wait: Duration) {
    let _ = tokio::time::timeout(wait, api.disconnect(token)).await;
}

async fn supervise(
    store: Arc<dyn SessionStore>,
    configured_server: String,
    status_tx: watch::Sender<HostStatus>,
    mut command_rx: mpsc::Receiver<EngineCommand>,
    stream: StreamShared,
) {
    let (exit_tx, mut exit_rx) = mpsc::unbounded_channel::<u64>();
    let mut generation: u64 = 0;
    let mut active: Option<ActiveSession> = None;

    match store.load() {
        Ok(Some(session)) => {
            generation += 1;
            active = Some(spawn_session(
                generation,
                session,
                store.clone(),
                status_tx.clone(),
                exit_tx.clone(),
                stream.clone(),
            ));
        }
        Ok(None) => {
            status_tx.send_replace(HostStatus::unpaired());
        }
        Err(error) => {
            status_tx.send_replace(HostStatus::StorageError {
                message: error.user_message_with_detail(),
            });
        }
    }

    loop {
        tokio::select! {
            command = command_rx.recv() => {
                let Some(command) = command else {
                    // All handles were dropped: leave presence cleanly.
                    if let Some(active) = active.take() {
                        active.handle.abort();
                        if let Ok(server) = normalize_server(&active.session.server) {
                            if let Ok(api) = HostApi::new(server) {
                                best_effort_disconnect(&api, &active.session.host_token, Duration::from_secs(2)).await;
                            }
                        }
                    }
                    break;
                };
                match command {
                    EngineCommand::Pair { code, name, reply } => {
                        if active.is_some() {
                            let error = HostError::invalid(
                                "already_paired",
                                "Компьютер уже привязан. Сначала отвяжите его в приложении.",
                            );
                            let _ = reply.send(Err(error));
                            continue;
                        }
                        match pair_and_store(&store, &status_tx, &configured_server, &code, &name).await {
                            Ok(session) => {
                                generation += 1;
                                active = Some(spawn_session(
                                    generation,
                                    session,
                                    store.clone(),
                                    status_tx.clone(),
                                    exit_tx.clone(),
                                    stream.clone(),
                                ));
                                let _ = reply.send(Ok(()));
                            }
                            Err(error) => {
                                status_tx.send_replace(HostStatus::Unpaired {
                                    notice: Some(error.user_message()),
                                });
                                let _ = reply.send(Err(error));
                            }
                        }
                    }
                    EngineCommand::Unpair { reply } => {
                        if let Some(active) = active.take() {
                            active.handle.abort();
                            if let Ok(server) = normalize_server(&active.session.server) {
                                if let Ok(api) = HostApi::new(server) {
                                    // Makes Offline immediate even if socket cleanup lags.
                                    best_effort_disconnect(&api, &active.session.host_token, Duration::from_secs(3)).await;
                                }
                            }
                        }
                        match store.clear() {
                            Ok(()) => {
                                status_tx.send_replace(HostStatus::unpaired());
                                let _ = reply.send(Ok(()));
                            }
                            Err(error) => {
                                status_tx.send_replace(HostStatus::StorageError {
                                    message: error.user_message_with_detail(),
                                });
                                let _ = reply.send(Err(error));
                            }
                        }
                    }
                    EngineCommand::Shutdown { reply } => {
                        if let Some(active) = active.take() {
                            active.handle.abort();
                            if let Ok(server) = normalize_server(&active.session.server) {
                                if let Ok(api) = HostApi::new(server) {
                                    best_effort_disconnect(&api, &active.session.host_token, Duration::from_secs(3)).await;
                                }
                            }
                        }
                        if let Some(reply) = reply {
                            let _ = reply.send(());
                        }
                        break;
                    }
                }
            }
            Some(ended) = exit_rx.recv() => {
                let is_current = active.as_ref().map(|active| active.generation) == Some(ended);
                if !is_current {
                    continue;
                }
                active = None;
                match store.load() {
                    Ok(None) => {
                        // The session task removed the rejected session itself.
                        if !matches!(status_tx.borrow().clone(), HostStatus::Unlinked { .. }) {
                            status_tx.send_replace(HostStatus::Unlinked {
                                message: UNLINKED_MESSAGE.to_string(),
                            });
                        }
                    }
                    Ok(Some(session)) => {
                        // Unexpected exit while the session is still stored.
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        if active.is_none() {
                            generation += 1;
                            active = Some(spawn_session(
                                generation,
                                session,
                                store.clone(),
                                status_tx.clone(),
                                exit_tx.clone(),
                                stream.clone(),
                            ));
                        }
                    }
                    Err(error) => {
                        status_tx.send_replace(HostStatus::StorageError {
                            message: error.user_message_with_detail(),
                        });
                    }
                }
            }
        }
    }
}

const UNLINKED_MESSAGE: &str =
    "Компьютер отвязан от аккаунта. Введите новый код привязки из приложения ZanshinDesk.";

async fn pair_and_store(
    store: &Arc<dyn SessionStore>,
    status_tx: &watch::Sender<HostStatus>,
    configured_server: &str,
    raw_code: &str,
    raw_name: &str,
) -> Result<StoredHostSession, HostError> {
    let server = normalize_server(configured_server)?;
    if !is_valid_pairing_code(raw_code) {
        return Err(HostError::invalid(
            "invalid_pairing_code",
            "Введите код из 8 символов, например K7M2-PQ9X.",
        ));
    }
    let code = normalize_pairing_code_input(raw_code);
    let hostname = default_hostname();
    let name = normalize_computer_name(raw_name, &hostname)?;
    let origin = server_origin(&server);
    status_tx.send_replace(HostStatus::Pairing {
        server: origin.clone(),
    });

    let api = HostApi::new(server)?;
    let registered = api.register(&code, &name, &hostname).await?;
    let registered_hostname = registered.computer.hostname.trim().to_string();
    let client_device = registered.computer.client_device();
    let session = StoredHostSession {
        server: origin,
        host_token: registered.host_token,
        computer_id: registered.computer.id,
        computer_name: registered.computer.name,
        hostname: if registered_hostname.is_empty() {
            hostname
        } else {
            registered_hostname
        },
        paired_at_ms: unix_ms(),
        client_device,
    };

    if let Err(error) = store.save(&session) {
        // The device was created on the server but cannot be remembered here.
        // Mark it offline so the account does not show a phantom Host.
        best_effort_disconnect(&api, &session.host_token, Duration::from_secs(3)).await;
        return Err(error);
    }
    Ok(session)
}

async fn run_session(
    mut session: StoredHostSession,
    store: Arc<dyn SessionStore>,
    status_tx: watch::Sender<HostStatus>,
    stream: StreamShared,
) {
    let Ok(server) = normalize_server(&session.server) else {
        let _ = store.clear();
        status_tx.send_replace(HostStatus::Unlinked {
            message: "Сохранённый адрес сервера повреждён. Привяжите компьютер заново.".to_string(),
        });
        return;
    };
    // The stream manager lives exactly as long as this presence session: it
    // keeps its own authenticated signaling socket and reconnects with
    // backoff, while the guard guarantees capture stops on unlink/unpair/exit.
    let _stream_guard = StreamGuard {
        stream: stream.clone(),
    };
    {
        let initial_paused = stream.paused.load(Ordering::SeqCst);
        let handle = stream::spawn_manager(
            server.clone(),
            session.host_token.clone(),
            stream.status_tx.clone(),
            stream.paused.clone(),
            initial_paused,
        );
        if let Ok(mut slot) = stream.handle.lock() {
            *slot = Some(handle);
        }
    }
    let Ok(api) = HostApi::new(server) else {
        status_tx.send_replace(HostStatus::StorageError {
            message: "Не удалось инициализировать сетевой клиент.".to_string(),
        });
        return;
    };
    // The cached device info from the saved session is shown while the Host
    // is offline and refreshed as soon as the backend answers `/host/me`.
    let mut presence = PresenceSnapshot::from_session(&session);

    let mut attempt: u32 = 0;
    let mut first = true;
    loop {
        if first {
            status_tx.send_replace(HostStatus::Connecting {
                computer_name: session.computer_name.clone(),
                server: session.server.clone(),
                computer_connected: presence.computer_connected,
                last_connected_at: presence.last_connected_at,
                client_device: presence.client_device.clone(),
                client_last_active_at: presence.client_last_active_at,
            });
            first = false;
        }

        match connect_and_serve(
            &api,
            &mut session,
            &mut presence,
            &store,
            &status_tx,
            &mut attempt,
        )
        .await
        {
            SessionEnd::TokenRejected => {
                unlink_locally(&store, &status_tx);
                return;
            }
            SessionEnd::Lost(message) => {
                // Guarantee the account list shows Offline right after a drop
                // (the socket close already triggers it server-side; the REST
                // call also wins races with a half-open connection). Never
                // panic or surface a network error here.
                let offline = tokio::time::timeout(
                    Duration::from_secs(3),
                    api.heartbeat(&session.host_token, false),
                )
                .await;
                if matches!(offline, Ok(Err(HostError::TokenRejected))) {
                    unlink_locally(&store, &status_tx);
                    return;
                }
                presence.computer_connected = false;

                attempt = attempt.saturating_add(1);
                let retry_secs = backoff_secs(attempt);
                status_tx.send_replace(HostStatus::Reconnecting {
                    computer_name: session.computer_name.clone(),
                    server: session.server.clone(),
                    attempt,
                    retry_in_secs: retry_secs,
                    message,
                    computer_connected: presence.computer_connected,
                    last_connected_at: presence.last_connected_at,
                    client_device: presence.client_device.clone(),
                    client_last_active_at: presence.client_last_active_at,
                });
                tokio::time::sleep(Duration::from_secs(retry_secs)).await;
            }
        }
    }
}

/// Stores `device` on the saved session when it differs from the cached value,
/// and updates `session` in memory so status changes carry the fresh device.
fn persist_device_if_changed(
    store: &Arc<dyn SessionStore>,
    session: &mut StoredHostSession,
    device: Option<ClientDevice>,
) {
    if session.client_device == device {
        return;
    }
    session.client_device = device;
    let _ = store.save(session);
}

fn unlink_locally(store: &Arc<dyn SessionStore>, status_tx: &watch::Sender<HostStatus>) {
    let _ = store.clear();
    status_tx.send_replace(HostStatus::Unlinked {
        message: UNLINKED_MESSAGE.to_string(),
    });
}

/// 1, 2, 4, 8, 15, 15, ... seconds, matching the diagnostic Host.
pub fn backoff_secs(attempt: u32) -> u64 {
    match attempt {
        0 | 1 => 1,
        2 => 2,
        3 => 4,
        4 => 8,
        _ => 15,
    }
}

enum SessionEnd {
    TokenRejected,
    Lost(String),
}

fn close_description(
    frame: Option<tokio_tungstenite::tungstenite::protocol::CloseFrame>,
) -> String {
    match frame {
        Some(frame) => {
            let code: u16 = frame.code.into();
            match code {
                1000 => "Соединение закрыто сервером.".to_string(),
                1001 => "Сервер перезапускается. Переподключаемся…".to_string(),
                other => format!("Соединение закрыто сервером (код {other})."),
            }
        }
        None => "Соединение закрыто сервером.".to_string(),
    }
}

fn friendly_socket_error(code: &str) -> String {
    match code {
        "ws_connect_timeout" => "Сервер не отвечает. Проверяем подключение…".to_string(),
        "upgrade_status_502" | "upgrade_status_503" | "upgrade_status_504" => {
            "Сервер временно недоступен. Переподключаемся…".to_string()
        }
        _ => "Не удалось установить соединение с сервером. Переподключаемся…".to_string(),
    }
}

/// Refreshes the presence snapshot from `GET /api/v1/host/me`. Returns the new
/// snapshot, or `TokenRejected` when the backend no longer knows this token.
async fn refresh_presence(
    api: &HostApi,
    session: &mut StoredHostSession,
    store: &Arc<dyn SessionStore>,
) -> Result<PresenceSnapshot, HostError> {
    let computer = api.me(&session.host_token).await?;
    let snapshot = PresenceSnapshot::from_computer(&computer);
    persist_device_if_changed(store, session, snapshot.client_device.clone());
    Ok(snapshot)
}

/// Applies a presence snapshot to the current status, keeping the Transport
/// state (`Connecting`/`Online`/`Reconnecting` and its protocol numbers) as-is.
fn apply_presence_status(status_tx: &watch::Sender<HostStatus>, snapshot: &PresenceSnapshot) {
    let mut current = status_tx.borrow().clone();
    let changed = match &mut current {
        HostStatus::Connecting {
            computer_connected,
            last_connected_at,
            client_device,
            client_last_active_at,
            ..
        }
        | HostStatus::Reconnecting {
            computer_connected,
            last_connected_at,
            client_device,
            client_last_active_at,
            ..
        }
        | HostStatus::Online {
            computer_connected,
            last_connected_at,
            client_device,
            client_last_active_at,
            ..
        } => {
            let changed = *computer_connected != snapshot.computer_connected
                || *last_connected_at != snapshot.last_connected_at
                || *client_device != snapshot.client_device
                || *client_last_active_at != snapshot.client_last_active_at;
            *computer_connected = snapshot.computer_connected;
            *last_connected_at = snapshot.last_connected_at;
            *client_device = snapshot.client_device.clone();
            *client_last_active_at = snapshot.client_last_active_at;
            changed
        }
        _ => false,
    };
    if changed {
        status_tx.send_replace(current);
    }
}

/// One live socket session. Keeps `session`/`presence` updated with what the
/// backend reports, reconnects on loss and returns `TokenRejected` when the
/// computer was removed from the account.
#[allow(clippy::too_many_arguments)]
async fn connect_and_serve(
    api: &HostApi,
    session: &mut StoredHostSession,
    presence: &mut PresenceSnapshot,
    store: &Arc<dyn SessionStore>,
    status_tx: &watch::Sender<HostStatus>,
    attempt: &mut u32,
) -> SessionEnd {
    let socket = match api.connect_socket(&session.host_token).await {
        Ok(socket) => socket,
        Err(WsConnectError::TokenRejected) => {
            // Confirm with the REST endpoint before forgetting the session;
            // some proxies answer 403 for blocked upgrades.
            return match api.me(&session.host_token).await {
                Err(HostError::TokenRejected) => SessionEnd::TokenRejected,
                Ok(computer) => {
                    let snapshot = PresenceSnapshot::from_computer(&computer);
                    persist_device_if_changed(store, session, snapshot.client_device.clone());
                    *presence = snapshot;
                    SessionEnd::Lost("Сервер отклонил подключение. Повторяем попытку…".to_string())
                }
                Err(_) => {
                    SessionEnd::Lost("Сервер отклонил подключение. Повторяем попытку…".to_string())
                }
            };
        }
        Err(WsConnectError::Network(code)) => {
            return SessionEnd::Lost(friendly_socket_error(&code))
        }
    };

    let (mut writer, mut reader) = socket.split();

    // The backend sends `connected` only after it has marked the computer
    // Online. Until then the UI stays in Connecting/Reconnecting.
    let first_frame = tokio::time::timeout(Duration::from_secs(15), reader.next()).await;
    let connected = match first_frame {
        Ok(Some(Ok(WsMessage::Text(text)))) => parse_server_event(&text.to_string()),
        Ok(Some(Ok(WsMessage::Close(frame)))) => return SessionEnd::Lost(close_description(frame)),
        Ok(Some(Ok(_))) => {
            return SessionEnd::Lost(
                "Сервер прислал неожиданный ответ при подключении.".to_string(),
            )
        }
        Ok(Some(Err(_))) | Ok(None) => {
            return SessionEnd::Lost(
                "Соединение с сервером прервалось при подключении.".to_string(),
            )
        }
        Err(_) => return SessionEnd::Lost("Сервер не подтвердил подключение вовремя.".to_string()),
    };

    let (heartbeat_interval_secs, offline_after_secs) = match connected {
        ServerEvent::Connected {
            heartbeat_interval_secs,
            offline_after_secs,
            ..
        } => (heartbeat_interval_secs.max(1), offline_after_secs.max(1)),
        _ => {
            return SessionEnd::Lost(
                "Сервер прислал неожиданный ответ при подключении.".to_string(),
            )
        }
    };

    *attempt = 0;

    // The socket is connected, but the UI waits for `/api/v1/host/me` so the
    // first Online status already carries the connected Android device info
    // (and, if the computer was re-paired while the Host was offline, the
    // saved server/hostname/session are refreshed before presence resumes).
    match refresh_presence(api, session, store).await {
        Ok(snapshot) => {
            *presence = snapshot;
        }
        Err(HostError::TokenRejected) => return SessionEnd::TokenRejected,
        Err(_) => {
            // Keep presence going on a transient `/host/me` failure; refresh
            // once the socket confirms Online instead.
        }
    }

    status_tx.send_replace(HostStatus::Online {
        computer_name: session.computer_name.clone(),
        server: session.server.clone(),
        connected_since_ms: unix_ms(),
        heartbeat_interval_secs,
        offline_after_secs,
        computer_connected: presence.computer_connected,
        last_connected_at: presence.last_connected_at,
        client_device: presence.client_device.clone(),
        client_last_active_at: presence.client_last_active_at,
    });

    let ping_period = Duration::from_secs(ping_interval_secs(heartbeat_interval_secs));
    let mut ticker = tokio::time::interval(ping_period);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ticker.tick().await; // consume the immediate first tick

    // Presence / device-info refresh cadence. The first tick is immediate so a
    // failed `/host/me` during connect is retried right away; subsequent ticks
    // are throttled to `PRESENCE_REFRESH_INTERVAL`.
    let mut refresh_ticker =
        tokio::time::interval_at(tokio::time::Instant::now(), presence_refresh_interval());
    refresh_ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

    let silence_limit = Duration::from_secs(
        offline_after_secs
            .max(heartbeat_interval_secs.saturating_mul(2))
            .max(10),
    );
    let mut last_activity = tokio::time::Instant::now();

    loop {
        let silence_deadline = last_activity + silence_limit;
        tokio::select! {
            _ = ticker.tick() => {
                if send_client_ping(&mut writer).await.is_err() {
                    return SessionEnd::Lost("Не удалось отправить сигнал активности серверу.".to_string());
                }
            }
            _ = refresh_ticker.tick() => {
                match tokio::time::timeout(PRESENCE_REFRESH_TIMEOUT, refresh_presence(api, session, store)).await {
                    Ok(Ok(snapshot)) => {
                        if snapshot != *presence {
                            *presence = snapshot;
                            apply_presence_status(status_tx, presence);
                        }
                    }
                    Ok(Err(HostError::TokenRejected)) => return SessionEnd::TokenRejected,
                    // Network hiccups are expected during a live session; the
                    // WebSocket remains the primary liveness channel.
                    Ok(Err(_)) | Err(_) => {}
                }
            }
            incoming = reader.next() => {
                last_activity = tokio::time::Instant::now();
                match incoming {
                    Some(Ok(WsMessage::Text(text))) => {
                        match parse_server_event(&text.to_string()) {
                            ServerEvent::Ping { .. } => {
                                // Server liveness probe: confirm immediately.
                                if writer
                                    .send(WsMessage::Text(crate::protocol::client_ping_message().into()))
                                    .await
                                    .is_err()
                                {
                                    return SessionEnd::Lost("Не удалось ответить на сигнал сервера.".to_string());
                                }
                            }
                            ServerEvent::Pong { .. }
                            | ServerEvent::Connected { .. }
                            | ServerEvent::Unknown(_) => {}
                            ServerEvent::Error { .. } => {
                                // Protocol-level error frames never contain tokens.
                            }
                        }
                    }
                    Some(Ok(WsMessage::Ping(payload))) => {
                        if writer.send(WsMessage::Pong(payload)).await.is_err() {
                            return SessionEnd::Lost("Соединение с сервером потеряно.".to_string());
                        }
                    }
                    Some(Ok(WsMessage::Pong(_))) => {}
                    Some(Ok(WsMessage::Close(frame))) => return SessionEnd::Lost(close_description(frame)),
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => {
                        return SessionEnd::Lost("Соединение с сервером потеряно.".to_string())
                    }
                }
            }
            _ = tokio::time::sleep_until(silence_deadline) => {
                return SessionEnd::Lost("Сервер перестал отвечать. Переподключаемся…".to_string());
            }
        }
    }
}

pub fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::MemorySessionStore;
    use axum::extract::ws::{Message as AxMessage, WebSocketUpgrade};
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::Mutex;
    use tokio::net::TcpListener;

    const TOKEN: &str = "host-secret-token";

    #[derive(Default)]
    struct MockState {
        token_valid: AtomicBool,
        close_first_socket: AtomicBool,
        ws_connections: AtomicU32,
        ws_pings_received: AtomicU32,
        disconnect_calls: AtomicU32,
        offline_heartbeats: AtomicU32,
        online_heartbeats: AtomicU32,
        register_requests: Mutex<Vec<Value>>,
        /// Safe Android device info returned by `register` and `/host/me`.
        device: Mutex<Option<ClientDevice>>,
        client_last_active_at: Mutex<Option<i64>>,
        me_calls: AtomicU32,
    }

    fn bearer(headers: &HeaderMap) -> Option<String> {
        headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    }

    fn computer_json(state: &MockState, online: bool) -> Value {
        let device = state.device.lock().unwrap().clone();
        let device = device.unwrap_or_default();
        let last_active = *state.client_last_active_at.lock().unwrap();
        json!({
            "id": "c1", "accountId": "a1", "name": "Домашний ПК",
            "hostname": "HOME-PC", "platform": "windows",
            "isOnline": online, "lastSeen": 1_700_000_000_000_i64,
            "lastConnectedAt": 1_700_000_000_000_i64, "createdAt": 1_700_000_000_000_i64,
            "clientDeviceName": device.name,
            "clientDeviceModel": device.model,
            "clientDevicePlatform": device.platform,
            "clientDeviceOsVersion": device.os_version,
            "clientLastActiveAt": last_active
        })
    }

    fn error(status: StatusCode, code: &str, message: &str) -> Response {
        (
            status,
            Json(json!({"error": {"code": code, "message": message}})),
        )
            .into_response()
    }

    async fn register(State(state): State<Arc<MockState>>, Json(body): Json<Value>) -> Response {
        state.register_requests.lock().unwrap().push(body.clone());
        if body["pairingCode"] == "K7M2-PQ9X" {
            (
                StatusCode::CREATED,
                Json(json!({
                    "computer": computer_json(&state, false),
                    "hostToken": TOKEN,
                    "hostId": "h1"
                })),
            )
                .into_response()
        } else {
            error(
                StatusCode::CONFLICT,
                "pairing_code_used",
                "Этот код привязки уже был использован. Создайте новый код в приложении.",
            )
        }
    }

    async fn me(State(state): State<Arc<MockState>>, headers: HeaderMap) -> Response {
        state.me_calls.fetch_add(1, Ordering::SeqCst);
        if bearer(&headers).as_deref() == Some(&format!("Bearer {TOKEN}"))
            && state.token_valid.load(Ordering::SeqCst)
        {
            (StatusCode::OK, Json(computer_json(&state, true))).into_response()
        } else {
            error(
                StatusCode::UNAUTHORIZED,
                "invalid_host_token",
                "Недействительный токен Host. Выполните привязку компьютера заново.",
            )
        }
    }

    async fn heartbeat(
        State(state): State<Arc<MockState>>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Response {
        if bearer(&headers).as_deref() != Some(&format!("Bearer {TOKEN}"))
            || !state.token_valid.load(Ordering::SeqCst)
        {
            return error(
                StatusCode::UNAUTHORIZED,
                "invalid_host_token",
                "Недействительный токен Host. Выполните привязку компьютера заново.",
            );
        }
        let online = body["online"].as_bool().unwrap_or(false);
        if online {
            state.online_heartbeats.fetch_add(1, Ordering::SeqCst);
        } else {
            state.offline_heartbeats.fetch_add(1, Ordering::SeqCst);
        }
        (
            StatusCode::OK,
            Json(json!({"computer": computer_json(&state, online)})),
        )
            .into_response()
    }

    async fn disconnect(State(state): State<Arc<MockState>>, headers: HeaderMap) -> Response {
        if bearer(&headers).as_deref() != Some(&format!("Bearer {TOKEN}")) {
            return error(
                StatusCode::UNAUTHORIZED,
                "invalid_host_token",
                "Недействительный токен Host. Выполните привязку компьютера заново.",
            );
        }
        state.disconnect_calls.fetch_add(1, Ordering::SeqCst);
        StatusCode::NO_CONTENT.into_response()
    }

    async fn ws(
        State(state): State<Arc<MockState>>,
        headers: HeaderMap,
        upgrade: WebSocketUpgrade,
    ) -> Response {
        if bearer(&headers).as_deref() != Some(&format!("Bearer {TOKEN}"))
            || !state.token_valid.load(Ordering::SeqCst)
        {
            return error(
                StatusCode::UNAUTHORIZED,
                "invalid_host_token",
                "Недействительный токен Host. Выполните привязку компьютера заново.",
            );
        }
        let state = state.clone();
        upgrade.on_upgrade(move |socket| async move {
            let index = state.ws_connections.fetch_add(1, Ordering::SeqCst) + 1;
            let (mut writer, mut reader) = socket.split();
            let _ = writer
                .send(AxMessage::Text(
                    r#"{"type":"connected","computerId":"c1","heartbeatIntervalSecs":1,"offlineAfterSecs":3}"#
                        .into(),
                ))
                .await;
            if state.close_first_socket.load(Ordering::SeqCst) && index == 1 {
                // Simulate a dropped connection right after acknowledgement.
                let _ = writer
                    .send(AxMessage::Close(Some(axum::extract::ws::CloseFrame {
                        code: 1011,
                        reason: "network_lost".into(),
                    })))
                    .await;
                return;
            }
            while let Some(Ok(message)) = reader.next().await {
                match message {
                    AxMessage::Text(text) => {
                        if text.contains("\"ping\"") {
                            if !state.token_valid.load(Ordering::SeqCst) {
                                // Mirrors hub.kick(): the server closes the
                                // socket after the computer was deleted/re-paired.
                                let _ = writer
                                    .send(AxMessage::Close(Some(axum::extract::ws::CloseFrame {
                                        code: 1000,
                                        reason: "disconnected".into(),
                                    })))
                                    .await;
                                break;
                            }
                            state.ws_pings_received.fetch_add(1, Ordering::SeqCst);
                            let _ = writer
                                .send(AxMessage::Text(r#"{"type":"pong","serverTime":1}"#.into()))
                                .await;
                        }
                    }
                    AxMessage::Close(_) => break,
                    _ => {}
                }
            }
        })
    }

    async fn spawn_mock(state: Arc<MockState>) -> String {
        let app = Router::new()
            .route("/api/v1/hosts/register", post(register))
            .route("/api/v1/host/me", get(me))
            .route("/api/v1/host/heartbeat", post(heartbeat))
            .route("/api/v1/host/disconnect", post(disconnect))
            .route("/api/v1/host/ws", get(ws))
            .with_state(state);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    fn fresh_state() -> Arc<MockState> {
        let state = Arc::new(MockState::default());
        state.token_valid.store(true, Ordering::SeqCst);
        state
    }

    fn sample_session(server: &str) -> StoredHostSession {
        StoredHostSession {
            server: server.to_string(),
            host_token: TOKEN.to_string(),
            computer_id: "c1".to_string(),
            computer_name: "Домашний ПК".to_string(),
            hostname: "HOME-PC".to_string(),
            paired_at_ms: 1_700_000_000_000,
            client_device: None,
        }
    }

    fn sample_device() -> ClientDevice {
        ClientDevice {
            name: Some("Vivo X300".into()),
            model: Some("vivo X300".into()),
            platform: Some("android".into()),
            os_version: Some("Android 16".into()),
        }
    }

    async fn wait_for<F>(receiver: &mut watch::Receiver<HostStatus>, predicate: F) -> HostStatus
    where
        F: Fn(&HostStatus) -> bool,
    {
        let result = tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                {
                    let current = receiver.borrow_and_update().clone();
                    if predicate(&current) {
                        return current;
                    }
                }
                if receiver.changed().await.is_err() {
                    panic!("engine status channel closed unexpectedly");
                }
            }
        })
        .await;
        match result {
            Ok(status) => status,
            Err(_) => panic!(
                "timed out waiting for status; last status = {:?}",
                receiver.borrow().clone()
            ),
        }
    }

    fn is_online(status: &HostStatus) -> bool {
        matches!(status, HostStatus::Online { .. })
    }

    #[test]
    fn backoff_matches_diagnostic_host_sequence() {
        let sequence: Vec<u64> = (0..=7).map(backoff_secs).collect();
        assert_eq!(sequence, vec![1, 1, 2, 4, 8, 15, 15, 15]);
    }

    #[test]
    fn status_json_is_camel_case_and_safe_to_emit() {
        let online = HostStatus::Online {
            computer_name: "Домашний ПК".into(),
            server: "https://api.example.com".into(),
            connected_since_ms: 42,
            heartbeat_interval_secs: 15,
            offline_after_secs: 45,
            computer_connected: true,
            last_connected_at: Some(1_700_000_000_000),
            client_device: Some(sample_device()),
            client_last_active_at: Some(1_700_000_005_000),
        };
        let json = serde_json::to_value(&online).unwrap();
        assert_eq!(json["state"], "online");
        assert_eq!(json["heartbeatIntervalSecs"], 15);
        assert_eq!(json["connectedSinceMs"], 42);
        assert_eq!(json["computerConnected"], true);
        assert_eq!(json["lastConnectedAt"], 1_700_000_000_000_i64);
        assert_eq!(json["clientDevice"]["name"], "Vivo X300");
        assert_eq!(json["clientDevice"]["model"], "vivo X300");
        assert_eq!(json["clientDevice"]["platform"], "android");
        assert_eq!(json["clientDevice"]["osVersion"], "Android 16");
        assert_eq!(json["clientLastActiveAt"], 1_700_000_005_000_i64);
        assert!(!json.to_string().contains("token"));

        let unpaired = serde_json::to_value(HostStatus::Unpaired { notice: None }).unwrap();
        assert_eq!(unpaired, json!({"state": "unpaired"}));
        let unlinked = serde_json::to_value(HostStatus::Unlinked {
            message: "x".into(),
        })
        .unwrap();
        assert_eq!(unlinked["state"], "unlinked");
    }

    #[test]
    fn presence_snapshot_distinguishes_host_and_client_state() {
        let computer = Computer {
            id: "c1".into(),
            name: "Домашний ПК".into(),
            hostname: "HOME-PC".into(),
            platform: "windows".into(),
            is_online: true,
            last_seen: Some(10),
            last_connected_at: Some(20),
            created_at: 1,
            client_device_name: Some("Vivo X300".into()),
            client_device_model: Some("vivo X300".into()),
            client_device_platform: Some("android".into()),
            client_device_os_version: Some("Android 16".into()),
            client_last_active_at: Some(30),
        };
        let snapshot = PresenceSnapshot::from_computer(&computer);
        assert!(snapshot.computer_connected);
        assert_eq!(snapshot.last_connected_at, Some(20));
        assert_eq!(snapshot.client_last_active_at, Some(30));
        assert_eq!(
            snapshot
                .client_device
                .as_ref()
                .and_then(ClientDevice::display_name),
            Some("Vivo X300")
        );

        // A 0.7.0 computer payload has no device info and stays snapshottable.
        let legacy = Computer {
            client_device_name: None,
            client_device_model: None,
            client_device_platform: None,
            client_device_os_version: None,
            client_last_active_at: None,
            is_online: false,
            ..computer
        };
        let snapshot = PresenceSnapshot::from_computer(&legacy);
        assert!(!snapshot.computer_connected);
        assert!(snapshot.client_device.is_none());

        // Offline snapshot from a cached session keeps the device for the UI.
        let mut session = sample_session("http://127.0.0.1:1");
        session.client_device = Some(sample_device());
        let offline = PresenceSnapshot::from_session(&session);
        assert!(!offline.computer_connected);
        assert_eq!(
            offline
                .client_device
                .as_ref()
                .and_then(ClientDevice::display_name),
            Some("Vivo X300")
        );
    }

    #[tokio::test]
    async fn pair_registers_stores_session_and_goes_online_with_heartbeat() {
        let state = fresh_state();
        *state.device.lock().unwrap() = Some(sample_device());
        *state.client_last_active_at.lock().unwrap() = Some(1_700_000_005_000);
        let server = spawn_mock(state.clone()).await;
        let store = Arc::new(MemorySessionStore::default());
        let engine = HostEngine::spawn_with_server(store.clone(), server.clone());
        let mut status = engine.subscribe();
        assert_eq!(engine.status(), HostStatus::unpaired());

        engine
            .pair("k7m2-pq9x".into(), "  Домашний ПК ".into())
            .await
            .unwrap();

        let online = wait_for(&mut status, is_online).await;
        match online {
            HostStatus::Online {
                computer_name,
                heartbeat_interval_secs,
                offline_after_secs,
                computer_connected,
                last_connected_at,
                client_device,
                client_last_active_at,
                ..
            } => {
                assert_eq!(computer_name, "Домашний ПК");
                assert_eq!(heartbeat_interval_secs, 1);
                assert_eq!(offline_after_secs, 3);
                // Presence came from /api/v1/host/me before Online was shown.
                assert!(computer_connected);
                assert_eq!(last_connected_at, Some(1_700_000_000_000));
                assert_eq!(client_device, Some(sample_device()));
                assert_eq!(client_last_active_at, Some(1_700_000_005_000));
            }
            other => panic!("unexpected status: {other:?}"),
        }

        let stored = store.load().unwrap().expect("session must be persisted");
        assert_eq!(stored.host_token, TOKEN);
        assert_eq!(stored.computer_id, "c1");
        assert_eq!(stored.computer_name, "Домашний ПК");
        assert_eq!(stored.hostname, "HOME-PC");
        assert_eq!(stored.server, server);
        assert!(stored.paired_at_ms > 0);
        // Device info from registration is cached in the saved session.
        assert_eq!(stored.client_device, Some(sample_device()));

        // Registration payload matches the backend contract and normalized code.
        let requests = state.register_requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["pairingCode"], "K7M2-PQ9X");
        assert_eq!(requests[0]["name"], "Домашний ПК");
        assert_eq!(requests[0]["platform"], std::env::consts::OS);
        assert!(requests[0]["publicKey"].is_null());

        // Heartbeat: client pings over the socket and the backend answers pong.
        tokio::time::timeout(Duration::from_secs(5), async {
            while state.ws_pings_received.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("client must send periodic pings");
        assert_eq!(state.ws_connections.load(Ordering::SeqCst), 1);
        assert!(state.me_calls.load(Ordering::SeqCst) >= 1);

        // Debug output / status JSON never contain the host token.
        assert!(!format!("{stored:?}").contains(TOKEN));
        assert!(!serde_json::to_string(&engine.status())
            .unwrap()
            .contains(TOKEN));

        engine.shutdown().await;
    }

    #[tokio::test]
    async fn pairing_rejects_bad_input_locally_and_reports_backend_errors() {
        let state = fresh_state();
        let server = spawn_mock(state.clone()).await;
        let store = Arc::new(MemorySessionStore::default());
        let engine = HostEngine::spawn_with_server(store.clone(), server.clone());
        let mut status = engine.subscribe();

        // Local validation: no network request is made for invalid input.
        let bad_code = engine
            .pair("I7M2-PQ9X".into(), "PC".into())
            .await
            .unwrap_err();
        assert_eq!(bad_code.code(), "invalid_pairing_code");
        assert!(state.register_requests.lock().unwrap().is_empty());

        let long_name = engine
            .pair("K7M2-PQ9X".into(), "x".repeat(101))
            .await
            .unwrap_err();
        assert_eq!(long_name.code(), "invalid_name");

        assert!(store.load().unwrap().is_none());
        let current = wait_for(&mut status, |s| matches!(s, HostStatus::Unpaired { .. })).await;
        match current {
            HostStatus::Unpaired { notice } => {
                assert_eq!(
                    notice.as_deref(),
                    Some("Название компьютера не должно превышать 100 символов.")
                );
            }
            other => panic!("unexpected: {other:?}"),
        }

        // Backend error (already used code) is shown verbatim and nothing is stored.
        let used = engine
            .pair("TAKEN-222".into(), "PC".into())
            .await
            .unwrap_err();
        assert_eq!(used.code(), "pairing_code_used");
        assert_eq!(
            used.user_message(),
            "Этот код привязки уже был использован. Создайте новый код в приложении."
        );
        assert!(store.load().unwrap().is_none());
        let current = wait_for(&mut status, |s| matches!(s, HostStatus::Unpaired { .. })).await;
        match current {
            HostStatus::Unpaired { notice } => {
                assert_eq!(
                    notice.as_deref(),
                    Some("Этот код привязки уже был использован. Создайте новый код в приложении.")
                );
            }
            other => panic!("unexpected: {other:?}"),
        }

        // A misconfigured server origin cannot be fixed in the UI and the
        // engine reports a clear error before touching the network.
        let bad_engine = HostEngine::spawn_with_server(store.clone(), "ftp://example.com".into());
        let mut bad_status = bad_engine.subscribe();
        let bad_server = bad_engine
            .pair("K7M2-PQ9X".into(), "PC".into())
            .await
            .unwrap_err();
        assert_eq!(bad_server.code(), "invalid_server");
        assert_eq!(
            bad_server.user_message(),
            "Адрес сервера должен начинаться с http:// или https://."
        );
        assert!(store.load().unwrap().is_none());
        let current = wait_for(&mut bad_status, |s| {
            matches!(s, HostStatus::Unpaired { .. })
        })
        .await;
        match current {
            HostStatus::Unpaired { notice } => {
                assert!(notice.is_some());
            }
            other => panic!("unexpected: {other:?}"),
        }
        // The bad server never produced a network request: the only registration
        // attempt is the earlier "used code" one against the mock.
        assert_eq!(state.register_requests.lock().unwrap().len(), 1);
        bad_engine.shutdown().await;
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn already_paired_engine_rejects_second_pair_without_network() {
        let state = fresh_state();
        let server = spawn_mock(state.clone()).await;
        let store = Arc::new(MemorySessionStore::new(Some(sample_session(&server))));
        let engine = HostEngine::spawn_with_server(store, server);
        let mut status = engine.subscribe();
        wait_for(&mut status, is_online).await;

        let error = engine
            .pair("K7M2-PQ9X".into(), "PC".into())
            .await
            .unwrap_err();
        assert_eq!(error.code(), "already_paired");
        assert!(state.register_requests.lock().unwrap().is_empty());
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn dropped_socket_marks_offline_reconnects_and_returns_online() {
        let state = fresh_state();
        state.close_first_socket.store(true, Ordering::SeqCst);
        let server = spawn_mock(state.clone()).await;
        let store = Arc::new(MemorySessionStore::new(Some(sample_session(&server))));
        let engine = HostEngine::spawn_with_server(store.clone(), server);
        let mut status = engine.subscribe();

        wait_for(&mut status, is_online).await;
        let reconnecting = wait_for(&mut status, |s| {
            matches!(s, HostStatus::Reconnecting { .. })
        })
        .await;
        match reconnecting {
            HostStatus::Reconnecting {
                computer_name,
                attempt,
                retry_in_secs,
                message,
                ..
            } => {
                assert_eq!(computer_name, "Домашний ПК");
                assert_eq!(attempt, 1);
                assert_eq!(retry_in_secs, 1);
                assert!(!message.is_empty());
            }
            other => panic!("unexpected: {other:?}"),
        }
        // The engine asserted Offline over REST after the socket dropped.
        assert_eq!(state.offline_heartbeats.load(Ordering::SeqCst), 1);

        // After the 1s backoff it reconnects and is Online again.
        wait_for(&mut status, is_online).await;
        assert_eq!(state.ws_connections.load(Ordering::SeqCst), 2);
        // Session is still stored (not unlinked).
        assert!(store.load().unwrap().is_some());

        engine.unpair().await.unwrap();
        assert!(store.load().unwrap().is_none());
        assert_eq!(state.disconnect_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn rejected_session_is_cleared_and_reported_as_unlinked() {
        let state = fresh_state();
        state.token_valid.store(false, Ordering::SeqCst);
        let server = spawn_mock(state.clone()).await;
        let store = Arc::new(MemorySessionStore::new(Some(sample_session(&server))));
        let engine = HostEngine::spawn_with_server(store.clone(), server);
        let mut status = engine.subscribe();

        let unlinked = wait_for(&mut status, |s| matches!(s, HostStatus::Unlinked { .. })).await;
        match unlinked {
            HostStatus::Unlinked { message } => {
                assert!(message.contains("отвязан"), "message was: {message}");
                assert!(!message.contains(TOKEN));
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert!(store.load().unwrap().is_none());

        // A deleted computer (401 on socket) must not stay stored.
        let rejected = state.ws_connections.load(Ordering::SeqCst);
        assert_eq!(rejected, 0);
    }

    #[tokio::test]
    async fn computer_deleted_while_online_unlinks_and_clears_store() {
        let state = fresh_state();
        let server = spawn_mock(state.clone()).await;
        let store = Arc::new(MemorySessionStore::new(Some(sample_session(&server))));
        let engine = HostEngine::spawn_with_server(store.clone(), server);
        let mut status = engine.subscribe();
        wait_for(&mut status, is_online).await;

        // Simulate the owner deleting the computer in Android: the token stops
        // being valid and the server kicks the live socket. On its next
        // heartbeat the engine is told the token is rejected and forgets it.
        state.token_valid.store(false, Ordering::SeqCst);

        let unlinked = wait_for(&mut status, |s| matches!(s, HostStatus::Unlinked { .. })).await;
        match unlinked {
            HostStatus::Unlinked { message } => {
                assert!(message.contains("отвязан"), "message was: {message}");
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert!(store.load().unwrap().is_none());
        assert_eq!(state.disconnect_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn unpair_disconnects_clears_session_and_returns_to_unpaired() {
        let state = fresh_state();
        let server = spawn_mock(state.clone()).await;
        let store = Arc::new(MemorySessionStore::new(Some(sample_session(&server))));
        let engine = HostEngine::spawn_with_server(store.clone(), server.clone());
        let mut status = engine.subscribe();
        wait_for(&mut status, is_online).await;

        engine.unpair().await.unwrap();
        assert!(store.load().unwrap().is_none());
        assert_eq!(state.disconnect_calls.load(Ordering::SeqCst), 1);
        let current = wait_for(&mut status, |s| {
            matches!(s, HostStatus::Unpaired { notice: None })
        })
        .await;
        assert_eq!(current, HostStatus::unpaired());

        // After unpairing, a new pairing works and stores a fresh session.
        engine.pair("K7M2-PQ9X".into(), "".into()).await.unwrap();
        wait_for(&mut status, is_online).await;
        assert!(store.load().unwrap().is_some());
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_disconnects_but_keeps_session_for_restart() {
        let state = fresh_state();
        let server = spawn_mock(state.clone()).await;
        let store = Arc::new(MemorySessionStore::new(Some(sample_session(&server))));
        let engine = HostEngine::spawn_with_server(store.clone(), server.clone());
        let mut status = engine.subscribe();
        wait_for(&mut status, is_online).await;

        engine.shutdown().await;

        assert_eq!(state.disconnect_calls.load(Ordering::SeqCst), 1);
        assert_eq!(store.load().unwrap(), Some(sample_session(&server)));

        // Restart (new engine over the same store) resumes Online without pairing.
        let restarted = HostEngine::spawn_with_server(store.clone(), server);
        let mut restarted_status = restarted.subscribe();
        wait_for(&mut restarted_status, is_online).await;
        assert_eq!(state.ws_connections.load(Ordering::SeqCst), 2);
        restarted.shutdown().await;
    }

    #[tokio::test]
    async fn unreachable_backend_keeps_session_and_retries_with_backoff() {
        // A fresh mock that rejects registration keeps status Unpaired; the
        // network-failure path for an existing session is covered by pointing
        // the session at a closed port: it must go Reconnecting and keep the
        // stored token (no data loss on temporary outages).
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_port = listener.local_addr().unwrap().port();
        drop(listener);
        let server = format!("http://127.0.0.1:{dead_port}");
        let store = Arc::new(MemorySessionStore::new(Some(sample_session(&server))));
        let engine = HostEngine::spawn_with_server(store.clone(), server);
        let mut status = engine.subscribe();

        let reconnecting = wait_for(&mut status, |s| {
            matches!(s, HostStatus::Reconnecting { attempt: 1, .. })
        })
        .await;
        match reconnecting {
            HostStatus::Reconnecting { retry_in_secs, .. } => assert_eq!(retry_in_secs, 1),
            other => panic!("unexpected: {other:?}"),
        }
        assert!(store.load().unwrap().is_some());
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn device_info_refreshes_after_reconnect_and_survives_host_restart() {
        let state = fresh_state();
        let server = spawn_mock(state.clone()).await;
        let store = Arc::new(MemorySessionStore::new(Some(sample_session(&server))));
        let engine = HostEngine::spawn_with_server(store.clone(), server.clone());
        let mut status = engine.subscribe();

        // The mock server reports the phone; the Online status carries it.
        *state.device.lock().unwrap() = Some(sample_device());
        *state.client_last_active_at.lock().unwrap() = Some(1_700_000_005_000);
        let online = wait_for(&mut status, is_online).await;
        match &online {
            HostStatus::Online {
                client_device,
                client_last_active_at,
                last_connected_at,
                ..
            } => {
                assert_eq!(client_device.as_ref(), Some(&sample_device()));
                assert_eq!(*client_last_active_at, Some(1_700_000_005_000));
                assert_eq!(*last_connected_at, Some(1_700_000_000_000));
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert_eq!(
            store.load().unwrap().unwrap().client_device,
            Some(sample_device())
        );

        // Restart: the cached device is visible immediately in Connecting (before
        // the backend answers) and then confirmed Online with the same data.
        engine.shutdown().await;
        let restarted = HostEngine::spawn_with_server(store.clone(), server);
        let mut restarted_status = restarted.subscribe();

        // While offline the Host shows the cached device and the Connecting
        // state (transport not yet confirmed, client record not online).
        let connecting = wait_for(&mut restarted_status, |s| {
            matches!(s, HostStatus::Connecting { .. })
        })
        .await;
        match connecting {
            HostStatus::Connecting {
                computer_connected,
                client_device,
                last_connected_at,
                ..
            } => {
                assert!(!computer_connected);
                assert!(last_connected_at.is_none());
                assert_eq!(client_device, Some(sample_device()));
            }
            other => panic!("unexpected: {other:?}"),
        }

        let online = wait_for(&mut restarted_status, is_online).await;
        match online {
            HostStatus::Online {
                computer_connected,
                client_device,
                ..
            } => {
                assert!(computer_connected);
                assert_eq!(client_device, Some(sample_device()));
            }
            other => panic!("unexpected: {other:?}"),
        }
        restarted.shutdown().await;
    }

    #[tokio::test]
    async fn re_pairing_from_android_updates_device_info_while_host_is_online() {
        let state = fresh_state();
        let server = spawn_mock(state.clone()).await;
        let store = Arc::new(MemorySessionStore::new(Some(sample_session(&server))));
        // Start with the legacy (0.7.0) device info the Android side sent at
        // pairing time; the first `/host/me` fetch picks it up even while the
        // Host is already online.
        let first_device = ClientDevice {
            name: Some("Vivo X300".into()),
            model: Some("vivo X300".into()),
            platform: Some("android".into()),
            os_version: Some("Android 16".into()),
        };
        *state.device.lock().unwrap() = Some(first_device.clone());
        *state.client_last_active_at.lock().unwrap() = Some(1_700_000_005_000);
        let engine = HostEngine::spawn_with_server(store.clone(), server);
        let mut status = engine.subscribe();

        let online = wait_for(&mut status, |s| match s {
            HostStatus::Online {
                client_device,
                computer_connected,
                last_connected_at,
                ..
            } => {
                *client_device == Some(first_device.clone())
                    && *computer_connected
                    && last_connected_at.is_some()
            }
            _ => false,
        })
        .await;
        match online {
            HostStatus::Online {
                client_device,
                client_last_active_at,
                ..
            } => {
                assert_eq!(client_device, Some(first_device.clone()));
                assert_eq!(client_last_active_at, Some(1_700_000_005_000));
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert_eq!(
            store.load().unwrap().unwrap().client_device,
            Some(first_device.clone())
        );

        // While the Host is already online, the Android app pairs again from a
        // different phone: `/host/me` now reports the new device and activity.
        let new_device = ClientDevice {
            name: Some("Pixel 9 Pro".into()),
            model: Some("Pixel 9 Pro".into()),
            platform: Some("android".into()),
            os_version: Some("Android 17".into()),
        };
        *state.device.lock().unwrap() = Some(new_device.clone());
        *state.client_last_active_at.lock().unwrap() = Some(1_700_000_099_000);

        let updated = wait_for(&mut status, |s| match s {
            HostStatus::Online {
                client_device,
                client_last_active_at,
                ..
            } => {
                client_device.as_ref() == Some(&new_device)
                    && *client_last_active_at == Some(1_700_000_099_000)
            }
            _ => false,
        })
        .await;
        match updated {
            HostStatus::Online {
                computer_connected,
                client_device,
                ..
            } => {
                assert!(computer_connected);
                assert_eq!(client_device, Some(new_device.clone()));
            }
            other => panic!("unexpected: {other:?}"),
        }
        // The updated device is persisted for the next Host restart.
        assert_eq!(
            store.load().unwrap().unwrap().client_device,
            Some(new_device)
        );
        engine.shutdown().await;
    }
}
