//! WebRTC signaling relay for remote desktop streaming.
//!
//! The backend only relays small SDP/ICE/control JSON messages between an
//! authenticated Android viewer and the Host that owns the computer. Video and
//! audio never pass through the backend: they flow over the encrypted WebRTC
//! peer-to-peer (or TURN-relayed) transport negotiated with this signaling.
//!
//! Two dedicated WebSockets are used so the existing presence/device sockets
//! (`/api/v1/host/ws`, `/api/v1/devices/ws`) keep their original contract:
//! - `GET /api/v1/host/stream/ws` (host token)
//! - `GET /api/v1/computers/{id}/stream/ws` (user access token, owner only)
//!
//! Rooms are keyed by computer id and allow one viewer at a time. When the host
//! disconnects, is unlinked or its socket is replaced, the viewer is kicked so
//! no stale session survives.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::Response;
use axum::{Extension, Json};
use chrono::Utc;
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::sync::{mpsc, RwLock};
use uuid::Uuid;

use crate::auth::AuthUser;
use crate::db;
use crate::error::AppError;
use crate::hosts::HostPrincipal;
use crate::AppState;

const MAX_SIGNAL_BYTES: usize = 64 * 1024;
const VIEWER_ALLOWED_TYPES: [&str; 2] = ["offer", "ice"];
const HOST_ALLOWED_TYPES: [&str; 4] = ["answer", "ice", "stream_state", "error"];

struct HostSocket {
    connection_id: Uuid,
    tx: mpsc::UnboundedSender<String>,
    kick: mpsc::Sender<()>,
}

struct ViewerSocket {
    session_id: Uuid,
    tx: mpsc::UnboundedSender<String>,
    kick: mpsc::Sender<String>,
}

#[derive(Default)]
struct Room {
    host: Option<HostSocket>,
    viewer: Option<ViewerSocket>,
}

/// Result of trying to attach a viewer to a computer's stream room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerRegistration {
    Accepted(Uuid),
    HostOffline,
    Busy,
}

/// In-process registry of signaling rooms. Media never enters this registry.
#[derive(Clone, Default)]
pub struct StreamHub {
    rooms: Arc<RwLock<HashMap<Uuid, Room>>>,
}

fn error_frame(code: &str, message: &str) -> String {
    json!({ "type": "error", "code": code, "message": message }).to_string()
}

fn rejection_message(code: &str) -> &'static str {
    match code {
        "payload_too_large" => "Сигнальное сообщение слишком большое.",
        "session_mismatch" | "session_not_found" => "Сессия трансляции больше не активна.",
        "host_unavailable" => "Компьютер не в сети или не готов к трансляции.",
        "unsupported_message" => "Неподдерживаемый тип сигнального сообщения.",
        _ => "Некорректное сигнальное сообщение.",
    }
}

impl StreamHub {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the Host signaling socket for a computer. Any previous Host
    /// socket and viewer session for that computer are terminated.
    pub async fn register_host(
        &self,
        computer_id: Uuid,
        tx: mpsc::UnboundedSender<String>,
        kick: mpsc::Sender<()>,
    ) -> Uuid {
        let connection_id = Uuid::new_v4();
        let mut rooms = self.rooms.write().await;
        let room = rooms.entry(computer_id).or_default();
        if let Some(old_host) = room.host.take() {
            let _ = old_host.kick.try_send(());
        }
        if let Some(old_viewer) = room.viewer.take() {
            let _ = old_viewer.kick.try_send("host_reconnected".to_string());
        }
        room.host = Some(HostSocket {
            connection_id,
            tx,
            kick,
        });
        connection_id
    }

    /// Removes the Host socket only when it is still the current one.
    pub async fn unregister_host(&self, computer_id: Uuid, connection_id: Uuid) {
        let mut rooms = self.rooms.write().await;
        let mut remove_room = false;
        if let Some(room) = rooms.get_mut(&computer_id) {
            if room
                .host
                .as_ref()
                .map(|host| host.connection_id == connection_id)
                .unwrap_or(false)
            {
                room.host = None;
                if let Some(viewer) = room.viewer.take() {
                    let _ = viewer.kick.try_send("host_disconnected".to_string());
                }
            }
            remove_room = room.host.is_none() && room.viewer.is_none();
        }
        if remove_room {
            rooms.remove(&computer_id);
        }
    }

    /// Registers a viewer and immediately notifies both peers. Returns the new
    /// session id on success.
    pub async fn register_viewer(
        &self,
        computer_id: Uuid,
        tx: mpsc::UnboundedSender<String>,
        kick: mpsc::Sender<String>,
        ice_servers: &Value,
    ) -> ViewerRegistration {
        let mut rooms = self.rooms.write().await;
        let Some(room) = rooms.get_mut(&computer_id) else {
            return ViewerRegistration::HostOffline;
        };
        let Some(host_tx) = room.host.as_ref().map(|host| host.tx.clone()) else {
            return ViewerRegistration::HostOffline;
        };
        if room.viewer.is_some() {
            return ViewerRegistration::Busy;
        }
        let session_id = Uuid::new_v4();
        let created = json!({
            "type": "session_created",
            "sessionId": session_id,
            "iceServers": ice_servers,
        });
        let joined = json!({
            "type": "viewer_joined",
            "sessionId": session_id,
            "iceServers": ice_servers,
        });
        if host_tx.send(joined.to_string()).is_err() {
            // The host task is gone; its cleanup removes the room entry.
            return ViewerRegistration::HostOffline;
        }
        if tx.send(created.to_string()).is_err() {
            // Viewer closed before registration finished; tell host to clean up.
            let _ = host_tx.send(
                json!({
                    "type": "peer_left",
                    "sessionId": session_id,
                    "reason": "viewer_left",
                })
                .to_string(),
            );
            return ViewerRegistration::HostOffline;
        }
        room.viewer = Some(ViewerSocket {
            session_id,
            tx,
            kick,
        });
        ViewerRegistration::Accepted(session_id)
    }

    /// Removes a viewer and tells the Host to tear down its peer connection.
    pub async fn unregister_viewer(&self, computer_id: Uuid, session_id: Uuid) {
        let notify = {
            let mut rooms = self.rooms.write().await;
            let mut notify = None;
            let mut remove_room = false;
            if let Some(room) = rooms.get_mut(&computer_id) {
                if room
                    .viewer
                    .as_ref()
                    .map(|viewer| viewer.session_id == session_id)
                    .unwrap_or(false)
                {
                    room.viewer = None;
                    if let Some(host) = room.host.as_ref() {
                        notify = Some(host.tx.clone());
                    }
                }
                remove_room = room.host.is_none() && room.viewer.is_none();
            }
            if remove_room {
                rooms.remove(&computer_id);
            }
            notify
        };
        if let Some(host_tx) = notify {
            let _ = host_tx.send(
                json!({
                    "type": "peer_left",
                    "sessionId": session_id,
                    "reason": "viewer_left",
                })
                .to_string(),
            );
        }
    }

    /// Forcibly ends the Host stream socket and any attached viewer session.
    /// Used when the computer is deleted/unlinked or the Host goes offline.
    pub async fn kick_host(&self, computer_id: Uuid) -> bool {
        let mut rooms = self.rooms.write().await;
        let Some(room) = rooms.get_mut(&computer_id) else {
            return false;
        };
        let mut kicked = false;
        if let Some(host) = room.host.take() {
            let _ = host.kick.try_send(());
            kicked = true;
        }
        if let Some(viewer) = room.viewer.take() {
            let _ = viewer.kick.try_send("host_disconnected".to_string());
            kicked = true;
        }
        if room.host.is_none() && room.viewer.is_none() {
            rooms.remove(&computer_id);
        }
        kicked
    }

    /// Relays an Android signaling message (offer / ICE) to the Host.
    pub async fn forward_viewer(
        &self,
        computer_id: Uuid,
        session_id: Uuid,
        text: &str,
    ) -> Result<(), &'static str> {
        if text.len() > MAX_SIGNAL_BYTES {
            return Err("payload_too_large");
        }
        let value: Value = serde_json::from_str(text).map_err(|_| "invalid_message")?;
        let Some(kind) = value.get("type").and_then(Value::as_str) else {
            return Err("invalid_message");
        };
        if !VIEWER_ALLOWED_TYPES.contains(&kind) {
            return Err("unsupported_message");
        }
        let rooms = self.rooms.read().await;
        let Some(room) = rooms.get(&computer_id) else {
            return Err("host_unavailable");
        };
        let Some(viewer) = room.viewer.as_ref() else {
            return Err("session_not_found");
        };
        if viewer.session_id != session_id {
            return Err("session_mismatch");
        }
        let Some(host) = room.host.as_ref() else {
            return Err("host_unavailable");
        };
        let wrapper = json!({
            "type": "signal",
            "sessionId": session_id,
            "payload": value,
        });
        host.tx
            .send(wrapper.to_string())
            .map_err(|_| "host_unavailable")
    }

    /// Relays a Host message (answer / ICE / stream_state / error) to the viewer
    /// of the matching session.
    pub async fn forward_host(
        &self,
        computer_id: Uuid,
        connection_id: Uuid,
        text: &str,
    ) -> Result<(), &'static str> {
        if text.len() > MAX_SIGNAL_BYTES {
            return Err("payload_too_large");
        }
        let value: Value = serde_json::from_str(text).map_err(|_| "invalid_message")?;
        let session_id = value
            .get("sessionId")
            .and_then(Value::as_str)
            .and_then(|raw| Uuid::parse_str(raw).ok())
            .ok_or("invalid_message")?;
        let payload = value.get("payload").ok_or("invalid_message")?;
        let kind = payload
            .get("type")
            .and_then(Value::as_str)
            .ok_or("invalid_message")?;
        if !HOST_ALLOWED_TYPES.contains(&kind) {
            return Err("unsupported_message");
        }
        let rooms = self.rooms.read().await;
        let Some(room) = rooms.get(&computer_id) else {
            return Err("session_not_found");
        };
        let host_matches = room
            .host
            .as_ref()
            .map(|host| host.connection_id == connection_id)
            .unwrap_or(false);
        if !host_matches {
            return Err("session_mismatch");
        }
        let Some(viewer) = room.viewer.as_ref() else {
            return Err("session_not_found");
        };
        if viewer.session_id != session_id {
            return Err("session_mismatch");
        }
        viewer
            .tx
            .send(payload.to_string())
            .map_err(|_| "session_not_found")
    }

    #[cfg(test)]
    pub async fn has_host(&self, computer_id: Uuid) -> bool {
        self.rooms
            .read()
            .await
            .get(&computer_id)
            .and_then(|room| room.host.as_ref())
            .is_some()
    }
}

pub async fn host_stream_ws(
    State(state): State<AppState>,
    Extension(host): Extension<HostPrincipal>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |socket| handle_host_stream(state, host, socket))
}

/// Authenticated viewer signaling. The computer must belong to the access token
/// owner; other owners get the same 404 as a missing computer.
pub async fn computer_stream_ws(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Path(raw_id): Path<String>,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    let computer_id = Uuid::parse_str(&raw_id)
        .map_err(|_| AppError::not_found("device_not_found", "Компьютер не найден."))?;
    let computer = db::get_computer(&state.pool, computer_id)
        .await?
        .ok_or_else(|| AppError::not_found("device_not_found", "Компьютер не найден."))?;
    if computer.owner_id != user.user_id {
        return Err(AppError::not_found(
            "device_not_found",
            "Компьютер не найден или уже удалён.",
        ));
    }
    Ok(ws.on_upgrade(move |socket| handle_viewer_stream(state, user, computer_id, socket)))
}

async fn send_close(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })))
        .await;
}

async fn reject_viewer(
    socket: &mut WebSocket,
    code: &str,
    message: &str,
    close_code: u16,
    close_reason: &'static str,
) {
    let _ = socket
        .send(Message::Text(error_frame(code, message).into()))
        .await;
    send_close(socket, close_code, close_reason).await;
}

async fn handle_host_stream(state: AppState, host: HostPrincipal, mut socket: WebSocket) {
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let (kick_tx, mut kick_rx) = mpsc::channel::<()>(1);
    let connection_id = state
        .stream_hub
        .register_host(host.computer_id, out_tx.clone(), kick_tx)
        .await;

    let ready = json!({
        "type": "ready",
        "computerId": host.computer_id,
        "iceServers": state.config.stream.ice_servers_json(),
    });
    let _ = out_tx.send(ready.to_string());

    let mut shutdown = state.hub.subscribe_shutdown();
    loop {
        tokio::select! {
            Some(message) = out_rx.recv() => {
                if socket.send(Message::Text(message.into())).await.is_err() {
                    break;
                }
            }
            _ = kick_rx.recv() => {
                send_close(&mut socket, 1000, "disconnected").await;
                break;
            }
            _ = shutdown.recv() => {
                send_close(&mut socket, 1001, "server_shutdown").await;
                break;
            }
            incoming = socket.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        if let Err(code) = state
                            .stream_hub
                            .forward_host(host.computer_id, connection_id, &text)
                            .await
                        {
                            let _ = out_tx.send(error_frame(code, rejection_message(code)));
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }

    state
        .stream_hub
        .unregister_host(host.computer_id, connection_id)
        .await;
}

async fn handle_viewer_stream(
    state: AppState,
    user: AuthUser,
    computer_id: Uuid,
    mut socket: WebSocket,
) {
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let (kick_tx, mut kick_rx) = mpsc::channel::<String>(1);
    let ice_servers = state.config.stream.ice_servers_json();
    let session_id = match state
        .stream_hub
        .register_viewer(computer_id, out_tx.clone(), kick_tx, &ice_servers)
        .await
    {
        ViewerRegistration::Accepted(session_id) => session_id,
        ViewerRegistration::HostOffline => {
            reject_viewer(
                &mut socket,
                "host_offline",
                "Компьютер не в сети или не готов к трансляции экрана.",
                4004,
                "host_offline",
            )
            .await;
            return;
        }
        ViewerRegistration::Busy => {
            reject_viewer(
                &mut socket,
                "busy",
                "К этому компьютеру уже подключён другой клиент.",
                4009,
                "busy",
            )
            .await;
            return;
        }
    };

    let expiry_remaining = (user.expires_at - Utc::now())
        .to_std()
        .unwrap_or(Duration::ZERO);
    let expiry_sleep = tokio::time::sleep(expiry_remaining);
    tokio::pin!(expiry_sleep);
    let mut shutdown = state.hub.subscribe_shutdown();

    loop {
        tokio::select! {
            Some(message) = out_rx.recv() => {
                if socket.send(Message::Text(message.into())).await.is_err() {
                    break;
                }
            }
            reason = kick_rx.recv() => {
                let reason = reason.unwrap_or_else(|| "host_disconnected".to_string());
                let _ = socket
                    .send(Message::Text(
                        json!({ "type": "peer_left", "reason": reason }).to_string().into(),
                    ))
                    .await;
                send_close(&mut socket, 4002, "session_ended").await;
                break;
            }
            _ = shutdown.recv() => {
                send_close(&mut socket, 1001, "server_shutdown").await;
                break;
            }
            _ = &mut expiry_sleep => {
                send_close(&mut socket, 4001, "access_token_expired").await;
                break;
            }
            incoming = socket.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        if let Err(code) = state
                            .stream_hub
                            .forward_viewer(computer_id, session_id, &text)
                            .await
                        {
                            let _ = out_tx.send(error_frame(code, rejection_message(code)));
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }

    state
        .stream_hub
        .unregister_viewer(computer_id, session_id)
        .await;
}

/// Exposes the configured ICE servers as JSON for diagnostics and tests;
/// signaling itself is WebSocket-only.
pub fn ice_servers_json(config: &crate::config::StreamConfig) -> Json<Value> {
    Json(config.ice_servers_json())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel_pair<T>() -> (mpsc::UnboundedSender<T>, mpsc::UnboundedReceiver<T>) {
        mpsc::unbounded_channel()
    }

    #[tokio::test]
    async fn hub_relays_signals_only_between_current_host_and_viewer() {
        let hub = StreamHub::new();
        let computer = Uuid::new_v4();
        let ice = json!([{ "urls": ["stun:stun.example.test:3478"] }]);

        // No host yet -> offline.
        let (viewer_tx, _viewer_rx) = channel_pair();
        let (viewer_kick, _viewer_kick_rx) = mpsc::channel(1);
        assert_eq!(
            hub.register_viewer(computer, viewer_tx, viewer_kick, &ice)
                .await,
            ViewerRegistration::HostOffline
        );

        let (host_tx, mut host_rx) = channel_pair();
        let (host_kick, _host_kick_rx) = mpsc::channel(1);
        let host_conn = hub.register_host(computer, host_tx, host_kick).await;
        assert!(hub.has_host(computer).await);

        let (viewer_tx, mut viewer_rx2) = channel_pair();
        let (viewer_kick, mut viewer_kick_rx) = mpsc::channel(1);
        let session = match hub
            .register_viewer(computer, viewer_tx, viewer_kick, &ice)
            .await
        {
            ViewerRegistration::Accepted(id) => id,
            other => panic!("unexpected registration: {other:?}"),
        };
        let created: Value = serde_json::from_str(&viewer_rx2.recv().await.unwrap()).unwrap();
        assert_eq!(created["type"], "session_created");
        assert_eq!(created["sessionId"], session.to_string());
        assert_eq!(
            created["iceServers"][0]["urls"][0],
            "stun:stun.example.test:3478"
        );
        let joined: Value = serde_json::from_str(&host_rx.recv().await.unwrap()).unwrap();
        assert_eq!(joined["type"], "viewer_joined");
        assert_eq!(joined["sessionId"], session.to_string());

        // Second viewer is rejected as busy while the first is active.
        let (other_tx, _other_rx) = channel_pair();
        let (other_kick, _other_kick_rx) = mpsc::channel(1);
        assert_eq!(
            hub.register_viewer(computer, other_tx, other_kick, &ice)
                .await,
            ViewerRegistration::Busy
        );

        // Viewer -> Host offer is wrapped in a signal envelope.
        hub.forward_viewer(
            computer,
            session,
            &json!({"type": "offer", "sdp": "v=0"}).to_string(),
        )
        .await
        .unwrap();
        let wrapped: Value = serde_json::from_str(&host_rx.recv().await.unwrap()).unwrap();
        assert_eq!(wrapped["type"], "signal");
        assert_eq!(wrapped["sessionId"], session.to_string());
        assert_eq!(wrapped["payload"]["type"], "offer");
        assert_eq!(wrapped["payload"]["sdp"], "v=0");

        // Host -> Viewer answer is relayed unwrapped.
        hub.forward_host(
            computer,
            host_conn,
            &json!({
                "type": "signal",
                "sessionId": session,
                "payload": {"type": "answer", "sdp": "v=0 answer"}
            })
            .to_string(),
        )
        .await
        .unwrap();
        let answer: Value = serde_json::from_str(&viewer_rx2.recv().await.unwrap()).unwrap();
        assert_eq!(answer["type"], "answer");
        assert_eq!(answer["sdp"], "v=0 answer");

        // Wrong session / disallowed payloads are rejected.
        assert_eq!(
            hub.forward_viewer(computer, Uuid::new_v4(), r#"{"type":"offer"}"#)
                .await,
            Err("session_mismatch")
        );
        assert_eq!(
            hub.forward_viewer(computer, session, r#"{"type":"bye"}"#)
                .await,
            Err("unsupported_message")
        );
        assert_eq!(
            hub.forward_viewer(computer, session, &"x".repeat(MAX_SIGNAL_BYTES + 1))
                .await,
            Err("payload_too_large")
        );
        assert_eq!(
            hub.forward_host(
                computer,
                Uuid::new_v4(),
                &json!({"sessionId": session, "payload": {"type": "answer"}}).to_string()
            )
            .await,
            Err("session_mismatch")
        );
        assert_eq!(
            hub.forward_host(
                computer,
                host_conn,
                &json!({"sessionId": session, "payload": {"type": "offer"}}).to_string()
            )
            .await,
            Err("unsupported_message")
        );

        // Viewer leaving notifies the Host but keeps the room ready.
        hub.unregister_viewer(computer, session).await;
        let left: Value = serde_json::from_str(&host_rx.recv().await.unwrap()).unwrap();
        assert_eq!(left["type"], "peer_left");
        assert_eq!(left["reason"], "viewer_left");
        assert!(hub.has_host(computer).await);

        // Host leaving kicks the viewer session.
        let (viewer_tx, _viewer_rx) = channel_pair();
        let (viewer_kick, mut viewer_kick_rx) = mpsc::channel(1);
        let second = hub
            .register_viewer(computer, viewer_tx, viewer_kick, &ice)
            .await;
        assert!(matches!(second, ViewerRegistration::Accepted(_)));
        let _ = host_rx.recv().await;
        hub.unregister_host(computer, host_conn).await;
        assert_eq!(
            viewer_kick_rx.recv().await.as_deref(),
            Some("host_disconnected")
        );
        assert!(!hub.has_host(computer).await);
    }

    #[tokio::test]
    async fn kick_host_terminates_socket_and_viewer() {
        let hub = StreamHub::new();
        let computer = Uuid::new_v4();
        let ice = json!([]);
        let (host_tx, _host_rx) = channel_pair();
        let (host_kick, mut host_kick_rx) = mpsc::channel(1);
        hub.register_host(computer, host_tx, host_kick).await;
        let (viewer_tx, _viewer_rx) = channel_pair();
        let (viewer_kick, mut viewer_kick_rx) = mpsc::channel(1);
        let _ = hub
            .register_viewer(computer, viewer_tx, viewer_kick, &ice)
            .await;
        assert!(hub.kick_host(computer).await);
        assert_eq!(host_kick_rx.recv().await, Some(()));
        assert_eq!(
            viewer_kick_rx.recv().await.as_deref(),
            Some("host_disconnected")
        );
        assert!(!hub.kick_host(computer).await);
    }
}
