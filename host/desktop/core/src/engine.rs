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

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::client::{send_client_ping, HostApi, WsConnectError};
use crate::error::HostError;
use crate::protocol::{
    default_hostname, is_valid_pairing_code, normalize_computer_name, normalize_pairing_code_input,
    normalize_server, parse_server_event, ping_interval_secs, server_origin, ServerEvent,
};
use crate::storage::{SessionStore, StoredHostSession};

/// State shown in the desktop UI. Serialized to JSON for the WebView.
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
    },
    Online {
        computer_name: String,
        server: String,
        connected_since_ms: i64,
        heartbeat_interval_secs: u64,
        offline_after_secs: u64,
    },
    Reconnecting {
        computer_name: String,
        server: String,
        attempt: u32,
        retry_in_secs: u64,
        message: String,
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

enum EngineCommand {
    Pair {
        server: String,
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

/// Cloneable handle used by the Tauri commands.
#[derive(Clone)]
pub struct HostEngine {
    status: watch::Receiver<HostStatus>,
    commands: mpsc::Sender<EngineCommand>,
}

impl HostEngine {
    /// Starts the supervisor task. Must be called inside a Tokio runtime.
    pub fn spawn(store: Arc<dyn SessionStore>) -> Self {
        let (status_tx, status_rx) = watch::channel(HostStatus::unpaired());
        let (command_tx, command_rx) = mpsc::channel(8);
        tokio::spawn(supervise(store, status_tx, command_rx));
        Self {
            status: status_rx,
            commands: command_tx,
        }
    }

    pub fn status(&self) -> HostStatus {
        self.status.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<HostStatus> {
        self.status.clone()
    }

    pub async fn pair(&self, server: String, code: String, name: String) -> Result<(), HostError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.commands
            .send(EngineCommand::Pair {
                server,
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
) -> ActiveSession {
    let guard = SessionExitGuard {
        generation,
        exit_tx,
    };
    let task_session = session.clone();
    let handle = tokio::spawn(async move {
        let _guard = guard;
        run_session(task_session, store, status_tx).await;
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
    status_tx: watch::Sender<HostStatus>,
    mut command_rx: mpsc::Receiver<EngineCommand>,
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
                    EngineCommand::Pair { server, code, name, reply } => {
                        if active.is_some() {
                            let error = HostError::invalid(
                                "already_paired",
                                "Компьютер уже привязан. Сначала отвяжите его в приложении.",
                            );
                            let _ = reply.send(Err(error));
                            continue;
                        }
                        match pair_and_store(&store, &status_tx, &server, &code, &name).await {
                            Ok(session) => {
                                generation += 1;
                                active = Some(spawn_session(
                                    generation,
                                    session,
                                    store.clone(),
                                    status_tx.clone(),
                                    exit_tx.clone(),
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
    raw_server: &str,
    raw_code: &str,
    raw_name: &str,
) -> Result<StoredHostSession, HostError> {
    let server = normalize_server(raw_server)?;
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
    let session = StoredHostSession {
        server: origin,
        host_token: registered.host_token,
        computer_id: registered.computer.id,
        computer_name: registered.computer.name,
        hostname: if registered.computer.hostname.trim().is_empty() {
            hostname
        } else {
            registered.computer.hostname
        },
        paired_at_ms: unix_ms(),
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
    session: StoredHostSession,
    store: Arc<dyn SessionStore>,
    status_tx: watch::Sender<HostStatus>,
) {
    let Ok(server) = normalize_server(&session.server) else {
        let _ = store.clear();
        status_tx.send_replace(HostStatus::Unlinked {
            message: "Сохранённый адрес сервера повреждён. Привяжите компьютер заново.".to_string(),
        });
        return;
    };
    let Ok(api) = HostApi::new(server) else {
        status_tx.send_replace(HostStatus::StorageError {
            message: "Не удалось инициализировать сетевой клиент.".to_string(),
        });
        return;
    };

    let mut attempt: u32 = 0;
    let mut first = true;
    loop {
        if first {
            status_tx.send_replace(HostStatus::Connecting {
                computer_name: session.computer_name.clone(),
                server: session.server.clone(),
            });
            first = false;
        }

        match connect_and_serve(&api, &session, &status_tx, &mut attempt).await {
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

                attempt = attempt.saturating_add(1);
                let retry_secs = backoff_secs(attempt);
                status_tx.send_replace(HostStatus::Reconnecting {
                    computer_name: session.computer_name.clone(),
                    server: session.server.clone(),
                    attempt,
                    retry_in_secs: retry_secs,
                    message,
                });
                tokio::time::sleep(Duration::from_secs(retry_secs)).await;
            }
        }
    }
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

async fn connect_and_serve(
    api: &HostApi,
    session: &StoredHostSession,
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
                _ => {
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
    status_tx.send_replace(HostStatus::Online {
        computer_name: session.computer_name.clone(),
        server: session.server.clone(),
        connected_since_ms: unix_ms(),
        heartbeat_interval_secs,
        offline_after_secs,
    });

    let ping_period = Duration::from_secs(ping_interval_secs(heartbeat_interval_secs));
    let mut ticker = tokio::time::interval(ping_period);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ticker.tick().await; // consume the immediate first tick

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
    }

    fn bearer(headers: &HeaderMap) -> Option<String> {
        headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    }

    fn computer_json(online: bool) -> Value {
        json!({
            "id": "c1", "accountId": "a1", "name": "Домашний ПК",
            "hostname": "HOME-PC", "platform": "windows",
            "isOnline": online, "lastSeen": 1_700_000_000_000_i64,
            "lastConnectedAt": 1_700_000_000_000_i64, "createdAt": 1_700_000_000_000_i64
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
                    "computer": computer_json(false),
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
        if bearer(&headers).as_deref() == Some(&format!("Bearer {TOKEN}"))
            && state.token_valid.load(Ordering::SeqCst)
        {
            (StatusCode::OK, Json(computer_json(true))).into_response()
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
            Json(json!({"computer": computer_json(online)})),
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
        };
        let json = serde_json::to_value(&online).unwrap();
        assert_eq!(json["state"], "online");
        assert_eq!(json["heartbeatIntervalSecs"], 15);
        assert_eq!(json["connectedSinceMs"], 42);
        assert!(!json.to_string().contains("token"));

        let unpaired = serde_json::to_value(HostStatus::Unpaired { notice: None }).unwrap();
        assert_eq!(unpaired, json!({"state": "unpaired"}));
        let unlinked = serde_json::to_value(HostStatus::Unlinked {
            message: "x".into(),
        })
        .unwrap();
        assert_eq!(unlinked["state"], "unlinked");
    }

    #[tokio::test]
    async fn pair_registers_stores_session_and_goes_online_with_heartbeat() {
        let state = fresh_state();
        let server = spawn_mock(state.clone()).await;
        let store = Arc::new(MemorySessionStore::default());
        let engine = HostEngine::spawn(store.clone());
        let mut status = engine.subscribe();
        assert_eq!(engine.status(), HostStatus::unpaired());

        engine
            .pair(server.clone(), "k7m2-pq9x".into(), "  Домашний ПК ".into())
            .await
            .unwrap();

        let online = wait_for(&mut status, is_online).await;
        match online {
            HostStatus::Online {
                computer_name,
                heartbeat_interval_secs,
                offline_after_secs,
                ..
            } => {
                assert_eq!(computer_name, "Домашний ПК");
                assert_eq!(heartbeat_interval_secs, 1);
                assert_eq!(offline_after_secs, 3);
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
        let engine = HostEngine::spawn(store.clone());
        let mut status = engine.subscribe();

        // Local validation: no network request is made for invalid input.
        let bad_code = engine
            .pair(server.clone(), "I7M2-PQ9X".into(), "PC".into())
            .await
            .unwrap_err();
        assert_eq!(bad_code.code(), "invalid_pairing_code");
        assert!(state.register_requests.lock().unwrap().is_empty());

        let bad_server = engine
            .pair("ftp://example.com".into(), "K7M2-PQ9X".into(), "PC".into())
            .await
            .unwrap_err();
        assert_eq!(bad_server.code(), "invalid_server");

        let long_name = engine
            .pair(server.clone(), "K7M2-PQ9X".into(), "x".repeat(101))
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
        assert_eq!(state.register_requests.lock().unwrap().len(), 0);
        let used = engine
            .pair(server.clone(), "TAKEN-222".into(), "PC".into())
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
    }

    #[tokio::test]
    async fn already_paired_engine_rejects_second_pair_without_network() {
        let state = fresh_state();
        let server = spawn_mock(state.clone()).await;
        let store = Arc::new(MemorySessionStore::new(Some(sample_session(&server))));
        let engine = HostEngine::spawn(store);
        let mut status = engine.subscribe();
        wait_for(&mut status, is_online).await;

        let error = engine
            .pair(server, "K7M2-PQ9X".into(), "PC".into())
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
        let engine = HostEngine::spawn(store.clone());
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
        let engine = HostEngine::spawn(store.clone());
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
        let engine = HostEngine::spawn(store.clone());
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
        let engine = HostEngine::spawn(store.clone());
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
        engine
            .pair(server, "K7M2-PQ9X".into(), "".into())
            .await
            .unwrap();
        wait_for(&mut status, is_online).await;
        assert!(store.load().unwrap().is_some());
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_disconnects_but_keeps_session_for_restart() {
        let state = fresh_state();
        let server = spawn_mock(state.clone()).await;
        let store = Arc::new(MemorySessionStore::new(Some(sample_session(&server))));
        let engine = HostEngine::spawn(store.clone());
        let mut status = engine.subscribe();
        wait_for(&mut status, is_online).await;

        engine.shutdown().await;

        assert_eq!(state.disconnect_calls.load(Ordering::SeqCst), 1);
        assert_eq!(store.load().unwrap(), Some(sample_session(&server)));

        // Restart (new engine over the same store) resumes Online without pairing.
        let restarted = HostEngine::spawn(store.clone());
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
        let engine = HostEngine::spawn(store.clone());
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
}
