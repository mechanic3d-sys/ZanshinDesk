use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::{Extension, Json};
use chrono::{Duration as ChronoDuration, Utc};
use futures_util::StreamExt;
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use crate::auth::AuthUser;
use crate::db;
use crate::error::{ApiJson, AppError};
use crate::models::{
    to_millis, ComputerDto, CreatePairingCodeRequest, PairingCodeDto, ValidatePairingRequest,
    ValidatePairingResponse,
};
use crate::security::{
    format_pairing_code, generate_pairing_code, normalize_pairing_code, pairing_code_hash,
};
use crate::validation::validate_client_device;
use crate::AppState;

pub async fn list_computers(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
) -> Result<Json<Vec<ComputerDto>>, AppError> {
    let computers = db::list_computers(&state.pool, user.user_id).await?;
    Ok(Json(computers.into_iter().map(ComputerDto::from).collect()))
}

pub async fn delete_computer(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Path(raw_id): Path<String>,
) -> Result<StatusCode, AppError> {
    let computer_id = Uuid::parse_str(&raw_id)
        .map_err(|_| AppError::not_found("device_not_found", "Компьютер не найден."))?;

    // The owner id comes from the authenticated session, never from the request.
    let removed = db::delete_computer(&state.pool, user.user_id, computer_id).await?;
    match removed {
        Some(owner_id) => {
            // If a host socket is still connected, ask it to close; its cleanup
            // updates presence for the now-deleted computer (a no-op).
            state.hub.kick(computer_id).await;
            state.stream_hub.kick_host(computer_id).await;
            state.hub.notify_owner(owner_id);
            Ok(StatusCode::NO_CONTENT)
        }
        None => Err(AppError::not_found(
            "device_not_found",
            "Компьютер не найден или уже удалён.",
        )),
    }
}

/// Creates a one-time pairing code. The request body is optional so 0.7.0
/// clients (no body or `{}`) keep working; 0.7.1 Android clients add
/// `{"clientDevice":{...}}` with safe, user-facing device info. Unknown device
/// fields are ignored, while malformed JSON or invalid device values are
/// rejected with a stable error code.
pub async fn create_pairing_code(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    raw_body: Bytes,
) -> Result<(StatusCode, Json<PairingCodeDto>), AppError> {
    let request = if CreatePairingCodeRequest::is_absent(&raw_body) {
        CreatePairingCodeRequest::default()
    } else {
        serde_json::from_slice::<CreatePairingCodeRequest>(&raw_body).map_err(|_| {
            AppError::bad_request(
                "invalid_json",
                "Некорректный JSON или неверный формат полей запроса",
            )
        })?
    };
    let client_device = validate_client_device(request.client_device)?;

    let expires_at = Utc::now()
        + ChronoDuration::from_std(state.config.pairing_code_ttl).map_err(|error| {
            AppError::Internal(anyhow::Error::new(error).context("invalid pairing code TTL"))
        })?;

    for _ in 0..5 {
        let code = generate_pairing_code();
        let hash = pairing_code_hash(&state.config.pairing_code_pepper, &code);
        match db::create_pairing_code(
            &state.pool,
            user.user_id,
            Uuid::new_v4(),
            &hash,
            expires_at,
            client_device.as_ref(),
        )
        .await
        {
            Ok(()) => {
                // Ask the account's live Android sockets to refresh their device
                // list: the code is now waiting for a Host to redeem it.
                state.hub.notify_owner(user.user_id);
                return Ok((
                    StatusCode::CREATED,
                    Json(PairingCodeDto {
                        code: format_pairing_code(&code),
                        expires_at: to_millis(expires_at),
                    }),
                ));
            }
            Err(error)
                if error
                    .as_database_error()
                    .map(|db_error| db_error.is_unique_violation())
                    .unwrap_or(false) =>
            {
                tracing::warn!("pairing code hash collision, generating another code");
            }
            Err(error) => return Err(error.into()),
        }
    }

    Err(AppError::Internal(anyhow::anyhow!(
        "could not generate a unique pairing code after several attempts"
    )))
}

/// Lets a Host check a code before asking for hostname/name details. It never
/// reveals the account that owns the code.
pub async fn validate_pairing_code(
    State(state): State<AppState>,
    ApiJson(request): ApiJson<ValidatePairingRequest>,
) -> Result<Json<ValidatePairingResponse>, AppError> {
    let Some(normalized) = normalize_pairing_code(&request.code) else {
        return Ok(Json(ValidatePairingResponse {
            valid: false,
            expires_at: None,
        }));
    };
    let hash = pairing_code_hash(&state.config.pairing_code_pepper, &normalized);
    let row = db::find_pairing_code(&state.pool, &hash).await?;
    let now = Utc::now();
    let response = match row {
        Some(row) => ValidatePairingResponse {
            valid: row.used_at.is_none() && row.expires_at > now,
            expires_at: Some(to_millis(row.expires_at)),
        },
        None => ValidatePairingResponse {
            valid: false,
            expires_at: None,
        },
    };
    Ok(Json(response))
}

pub async fn devices_ws(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |socket| handle_devices_socket(state, user, socket))
}

async fn send_snapshot(
    state: &AppState,
    user_id: Uuid,
    socket: &mut WebSocket,
) -> Result<(), AppError> {
    let computers = db::list_computers(&state.pool, user_id).await?;
    let payload = serde_json::to_string(
        &computers
            .into_iter()
            .map(ComputerDto::from)
            .collect::<Vec<_>>(),
    )
    .map_err(|error| {
        AppError::Internal(anyhow::Error::new(error).context("serialize device snapshot"))
    })?;
    socket
        .send(Message::Text(payload.into()))
        .await
        .map_err(|error| {
            AppError::Internal(anyhow::Error::new(error).context("send device snapshot"))
        })?;
    Ok(())
}

async fn handle_devices_socket(state: AppState, user: AuthUser, mut socket: WebSocket) {
    let mut events = state.hub.subscribe_events();
    let mut shutdown = state.hub.subscribe_shutdown();
    let mut keepalive = tokio::time::interval(Duration::from_secs(25));
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    // Subscribe before the initial snapshot so no change can slip between them.
    if let Err(error) = send_snapshot(&state, user.user_id, &mut socket).await {
        tracing::warn!(%error, user_id = %user.user_id, "failed to send initial device snapshot");
        return;
    }

    let expiry_remaining = (user.expires_at - Utc::now())
        .to_std()
        .unwrap_or(Duration::ZERO);
    let expiry_sleep = tokio::time::sleep(expiry_remaining);
    tokio::pin!(expiry_sleep);

    loop {
        tokio::select! {
            _ = &mut expiry_sleep => {
                // The access token expired while the socket was open. The client
                // refreshes its session and reconnects.
                let _ = socket
                    .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                        code: 4001,
                        reason: "access_token_expired".into(),
                    })))
                    .await;
                break;
            }
            _ = shutdown.recv() => {
                let _ = socket
                    .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                        code: 1001,
                        reason: "server_shutdown".into(),
                    })))
                    .await;
                break;
            }
            _ = keepalive.tick() => {
                // Logout or refresh-token replay revokes the session family. Close
                // sockets that outlived the revocation instead of waiting for JWT expiry.
                match db::session_family_active(&state.pool, user.family_id, user.user_id).await {
                    Ok(true) => {}
                    Ok(false) => {
                        let _ = socket
                            .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                                code: 4001,
                                reason: "session_revoked".into(),
                            })))
                            .await;
                        break;
                    }
                    Err(error) => tracing::warn!(%error, "failed to check session activity"),
                }
                if socket.send(Message::Ping(Default::default())).await.is_err() {
                    break;
                }
            }
            event = events.recv() => {
                match event {
                    Ok(owner_id) if owner_id == user.user_id => {
                        match db::session_family_active(&state.pool, user.family_id, user.user_id).await {
                            Ok(true) => {}
                            Ok(false) => {
                                let _ = socket
                                    .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                                        code: 4001,
                                        reason: "session_revoked".into(),
                                    })))
                                    .await;
                                break;
                            }
                            Err(error) => tracing::warn!(%error, "failed to check session activity"),
                        }
                        if let Err(error) = send_snapshot(&state, user.user_id, &mut socket).await {
                            tracing::debug!(%error, "failed to push device snapshot");
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "device event subscriber lagged; resending snapshot");
                        if let Err(error) = send_snapshot(&state, user.user_id, &mut socket).await {
                            tracing::debug!(%error, "failed to push device snapshot after lag");
                            break;
                        }
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            incoming = socket.next() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }
}
