use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::Response;
use axum::{Extension, Json};
use chrono::Utc;
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::auth::extract_bearer_token;
use crate::db;
use crate::error::{ApiJson, AppError};
use crate::models::{
    to_millis, ComputerDto, HostHeartbeatRequest, HostHeartbeatResponse, HostRegisterRequest,
    HostRegisterResponse,
};
use crate::security::{pairing_code_hash, random_token, sha256_hex};
use crate::validation::validate_host_registration;
use crate::AppState;

#[derive(Debug, Clone)]
pub struct HostPrincipal {
    pub credential_id: Uuid,
    pub computer_id: Uuid,
    pub owner_id: Uuid,
}

/// Middleware for Windows Host endpoints. Host tokens are opaque random secrets;
/// only their SHA-256 hash is stored in the database.
pub async fn require_host(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let token = extract_bearer_token(request.headers())?;
    let credential = db::find_host_by_token_hash(&state.pool, &sha256_hex(token))
        .await?
        .ok_or_else(|| {
            AppError::unauthorized(
                "invalid_host_token",
                "Недействительный токен Host. Выполните привязку компьютера заново.",
            )
        })?;

    request.extensions_mut().insert(HostPrincipal {
        credential_id: credential.credential_id,
        computer_id: credential.computer_id,
        owner_id: credential.owner_id,
    });
    Ok(next.run(request).await)
}

pub async fn register_host(
    State(state): State<AppState>,
    ApiJson(request): ApiJson<HostRegisterRequest>,
) -> Result<(StatusCode, Json<HostRegisterResponse>), AppError> {
    let valid = validate_host_registration(request)?;
    let pairing_hash = pairing_code_hash(&state.config.pairing_code_pepper, &valid.pairing_code);

    let computer_id = Uuid::new_v4();
    let host_id = Uuid::new_v4();
    let host_token = random_token();
    let host_token_hash = sha256_hex(&host_token);

    let outcome = db::register_host_with_pairing_code(
        &state.pool,
        &pairing_hash,
        computer_id,
        host_id,
        &host_token_hash,
        &valid.name,
        &valid.hostname,
        &valid.platform,
        valid.public_key.as_deref(),
        state.config.max_devices_per_user,
    )
    .await?;

    match outcome {
        db::RegisterHostOutcome::Registered { computer, host_id } => {
            state.hub.notify_owner(computer.owner_id);
            tracing::info!(
                computer_id = %computer.id,
                owner_id = %computer.owner_id,
                "host registered via pairing code"
            );
            Ok((
                StatusCode::CREATED,
                Json(HostRegisterResponse {
                    computer: ComputerDto::from(computer),
                    host_token,
                    host_id,
                }),
            ))
        }
        db::RegisterHostOutcome::NotFound => Err(AppError::bad_request(
            "invalid_pairing_code",
            "Код привязки не найден. Проверьте код и попробуйте снова.",
        )),
        db::RegisterHostOutcome::Used => Err(AppError::conflict(
            "pairing_code_used",
            "Этот код привязки уже был использован. Создайте новый код в приложении.",
        )),
        db::RegisterHostOutcome::Expired => Err(AppError::gone(
            "pairing_code_expired",
            "Срок действия кода привязки истёк. Создайте новый код в приложении.",
        )),
        db::RegisterHostOutcome::DeviceLimit => Err(AppError::conflict(
            "device_limit_reached",
            "Достигнут лимит количества компьютеров в аккаунте.",
        )),
    }
}

pub async fn host_me(
    State(state): State<AppState>,
    Extension(host): Extension<HostPrincipal>,
) -> Result<Json<ComputerDto>, AppError> {
    let computer = db::get_computer(&state.pool, host.computer_id)
        .await?
        .ok_or_else(|| AppError::not_found("host_not_found", "Компьютер не найден."))?;
    Ok(Json(ComputerDto::from(computer)))
}

/// Lets a Host remove its own computer from the account. The computer and owner
/// ids come from the host token, never from the request.
pub async fn host_unlink(
    State(state): State<AppState>,
    Extension(host): Extension<HostPrincipal>,
) -> Result<StatusCode, AppError> {
    if let Some(owner_id) =
        db::delete_computer(&state.pool, host.owner_id, host.computer_id).await?
    {
        state.hub.kick(host.computer_id).await;
        state.stream_hub.kick_host(host.computer_id).await;
        state.hub.notify_owner(owner_id);
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn host_heartbeat(
    State(state): State<AppState>,
    Extension(host): Extension<HostPrincipal>,
    ApiJson(request): ApiJson<HostHeartbeatRequest>,
) -> Result<Json<HostHeartbeatResponse>, AppError> {
    let _ = db::touch_host_credential(&state.pool, host.credential_id).await;

    if !request.online {
        disconnect_host(&state, &host).await?;
        let computer = db::get_computer(&state.pool, host.computer_id)
            .await?
            .ok_or_else(|| AppError::not_found("host_not_found", "Компьютер не найден."))?;
        return Ok(Json(HostHeartbeatResponse {
            computer: ComputerDto::from(computer),
        }));
    }

    let outcome = db::host_heartbeat(&state.pool, host.computer_id, Utc::now())
        .await?
        .ok_or_else(|| AppError::not_found("host_not_found", "Компьютер не найден."))?;
    if outcome.became_online {
        state.hub.notify_owner(host.owner_id);
    }
    Ok(Json(HostHeartbeatResponse {
        computer: ComputerDto::from(outcome.computer),
    }))
}

/// Marks a host offline deterministically. If a WebSocket is live it is kicked
/// first; any in-flight heartbeat from that socket notices it is no longer the
/// current connection and rolls the database back to offline.
async fn disconnect_host(state: &AppState, host: &HostPrincipal) -> Result<(), AppError> {
    let had_socket = state.hub.kick(host.computer_id).await;
    state.stream_hub.kick_host(host.computer_id).await;
    if let Some(owner_id) = db::host_mark_offline(&state.pool, host.computer_id).await? {
        state.hub.notify_owner(owner_id);
    } else if had_socket {
        // The socket may have transitioned the row to online between lookup and kick.
        if let Some(owner_id) = db::host_mark_offline(&state.pool, host.computer_id).await? {
            state.hub.notify_owner(owner_id);
        }
    }
    Ok(())
}

pub async fn host_disconnect(
    State(state): State<AppState>,
    Extension(host): Extension<HostPrincipal>,
) -> Result<StatusCode, AppError> {
    disconnect_host(&state, &host).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn host_ws(
    State(state): State<AppState>,
    Extension(host): Extension<HostPrincipal>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |socket| handle_host_socket(state, host, socket))
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum HostIncoming {
    Ping,
}

async fn send_close(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })))
        .await;
}

/// Refreshes `last_seen_at` for a live Host socket. Returns `false` when the
/// computer no longer exists. If this connection was already kicked (for example
/// by a concurrent REST disconnect), the database row is put back offline so the
/// last write always wins for the disconnect path.
async fn confirm_host_alive(state: &AppState, host: &HostPrincipal, connection_id: Uuid) -> bool {
    match db::host_heartbeat(&state.pool, host.computer_id, Utc::now()).await {
        Ok(Some(outcome)) => {
            if !state.hub.is_current(host.computer_id, connection_id).await {
                if let Ok(Some(owner_id)) =
                    db::host_mark_offline(&state.pool, host.computer_id).await
                {
                    state.hub.notify_owner(owner_id);
                }
                return false;
            }
            if outcome.became_online {
                state.hub.notify_owner(host.owner_id);
            }
            true
        }
        Ok(None) => false,
        Err(error) => {
            tracing::warn!(%error, computer_id = %host.computer_id, "host heartbeat update failed");
            true
        }
    }
}

async fn handle_host_socket(state: AppState, host: HostPrincipal, mut socket: WebSocket) {
    let (kick_tx, mut kick_rx) = mpsc::channel::<()>(1);
    let connection_id = state.hub.register(host.computer_id, kick_tx).await;
    let _ = db::touch_host_credential(&state.pool, host.credential_id).await;

    // Online transition + last_connected_at happen before the Host receives its
    // "connected" acknowledgement.
    if !confirm_host_alive(&state, &host, connection_id).await {
        state.hub.disconnect(host.computer_id, connection_id).await;
        return;
    }

    let connected = json!({
        "type": "connected",
        "computerId": host.computer_id,
        "heartbeatIntervalSecs": state.config.host_heartbeat_interval.as_secs(),
        "offlineAfterSecs": state.config.host_offline_after.as_secs(),
    });
    if socket
        .send(Message::Text(connected.to_string().into()))
        .await
        .is_err()
    {
        cleanup_host_socket(&state, &host, connection_id).await;
        return;
    }

    let mut ticker = tokio::time::interval(state.config.host_heartbeat_interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first interval tick is immediate; skip it because connect already confirmed liveness.
    ticker.tick().await;
    let mut shutdown = state.hub.subscribe_shutdown();

    loop {
        tokio::select! {
            _ = kick_rx.recv() => {
                send_close(&mut socket, 1000, "disconnected").await;
                break;
            }
            _ = shutdown.recv() => {
                send_close(&mut socket, 1001, "server_shutdown").await;
                break;
            }
            _ = ticker.tick() => {
                let message = json!({
                    "type": "ping",
                    "serverTime": to_millis(Utc::now()),
                });
                if socket
                    .send(Message::Text(message.to_string().into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            incoming = socket.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str::<HostIncoming>(&text) {
                            Ok(HostIncoming::Ping) => {
                                if !confirm_host_alive(&state, &host, connection_id).await {
                                    break;
                                }
                                let pong = json!({
                                    "type": "pong",
                                    "serverTime": to_millis(Utc::now()),
                                });
                                if socket
                                    .send(Message::Text(pong.to_string().into()))
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Err(_) => {
                                let error = json!({
                                    "type": "error",
                                    "code": "invalid_message",
                                    "message": "Ожидается {\"type\":\"ping\"}",
                                });
                                let _ = socket
                                    .send(Message::Text(error.to_string().into()))
                                    .await;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                        if !confirm_host_alive(&state, &host, connection_id).await {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {
                        if !confirm_host_alive(&state, &host, connection_id).await {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }

    cleanup_host_socket(&state, &host, connection_id).await;
}

async fn cleanup_host_socket(state: &AppState, host: &HostPrincipal, connection_id: Uuid) {
    // Only the still-current connection may transition the computer offline.
    // A replaced connection or one kicked by REST disconnect returns false here.
    if state.hub.disconnect(host.computer_id, connection_id).await {
        match db::host_mark_offline(&state.pool, host.computer_id).await {
            Ok(Some(owner_id)) => state.hub.notify_owner(owner_id),
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, computer_id = %host.computer_id, "failed to mark host offline");
            }
        }
    }
}
