use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Extension, Json};
use chrono::{Duration, Utc};
use serde::Deserialize;
use url::Url;
use uuid::Uuid;

use crate::auth::{authenticate_optional, issue_session, load_identities, AuthMode, AuthUser};
use crate::config::DEFAULT_AUTH_APP_REDIRECT_URI;
use crate::db;
use crate::error::{ApiJson, AppError};
use crate::models::{
    to_millis, AuthResponse, IdentitiesResponse, OAuthExchangeRequest, OAuthStartRequest,
    OAuthStartResponse, ProviderStatusResponse, UnlinkIdentityRequest,
};
use crate::oauth::OAuthProvider;
use crate::security::{pkce_s256_challenge, random_token, sha256_hex};
use crate::validation::validate_exchange_ticket;
use crate::AppState;

const SUPPORTED_PROVIDERS: [&str; 4] = ["google", "yandex", "github", "email"];
const CLIENT_NONCE_MIN_LEN: usize = 16;
const CLIENT_NONCE_MAX_LEN: usize = 128;

pub fn oauth_not_configured(provider: &str) -> AppError {
    let label = match provider {
        "yandex" => "Яндекс ID",
        "github" => "GitHub",
        other => other,
    };
    AppError::Api {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: "oauth_not_configured",
        message: format!(
            "Вход через {label} не настроен на сервере. Администратор должен указать параметры OAuth в окружении."
        ),
    }
}

fn invalid_ticket() -> AppError {
    AppError::bad_request(
        "invalid_exchange_ticket",
        "Одноразовый билет входа недействителен, просрочен или уже использован. Начните вход заново.",
    )
}

fn internal(error: impl Into<anyhow::Error>) -> AppError {
    AppError::Internal(error.into().context("auth flow"))
}

fn duration_from_std(value: std::time::Duration, what: &str) -> Result<Duration, AppError> {
    Duration::from_std(value)
        .map_err(|error| internal(anyhow::Error::new(error).context(what.to_string())))
}

fn normalize_client_nonce(raw: Option<&str>) -> Result<Option<&str>, AppError> {
    let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if value.len() < CLIENT_NONCE_MIN_LEN
        || value.len() > CLIENT_NONCE_MAX_LEN
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(AppError::bad_request(
            "invalid_client_nonce",
            "Параметр clientNonce должен состоять из 16–128 латинских букв, цифр, '-', '_' или '.'.",
        ));
    }
    Ok(Some(value))
}

fn nonce_hash_for_exchange(raw: Option<&str>) -> Result<Option<String>, AppError> {
    Ok(normalize_client_nonce(raw)?.map(sha256_hex))
}

fn app_redirect(base: &str, extra: &[(&str, &str)]) -> Result<Response, AppError> {
    let mut url = Url::parse(base)
        .map_err(|error| internal(anyhow::Error::new(error).context("invalid app redirect URI")))?;
    {
        let mut pairs = url.query_pairs_mut();
        for (key, value) in extra {
            pairs.append_pair(key, value);
        }
    }
    Ok(Redirect::to(url.as_str()).into_response())
}

// ---------------------------------------------------------------------------
// Start: create server-side state + PKCE, return provider authorization URL
// ---------------------------------------------------------------------------

async fn start_oauth_flow(
    state: &AppState,
    headers: &HeaderMap,
    oauth: &dyn OAuthProvider,
    request: OAuthStartRequest,
) -> Result<Json<OAuthStartResponse>, AppError> {
    let provider = oauth.provider_name();
    if !oauth.is_configured() {
        return Err(oauth_not_configured(provider));
    }
    let mode = AuthMode::parse(request.mode.as_deref())?;
    let client_nonce = normalize_client_nonce(request.client_nonce.as_deref())?;

    let link_user_id = match mode {
        AuthMode::Login => None,
        AuthMode::Link => {
            let user = authenticate_optional(state, headers)
                .await?
                .ok_or_else(|| {
                    AppError::unauthorized(
                        "authentication_required",
                        "Чтобы привязать способ входа, сначала войдите в аккаунт.",
                    )
                })?;
            if db::user_has_provider(&state.pool, user.user_id, provider).await? {
                return Err(AppError::conflict(
                    "provider_already_linked",
                    "Этот способ входа уже привязан к вашему аккаунту.",
                ));
            }
            Some(user.user_id)
        }
    };

    let redirect_uri = oauth.redirect_uri()?;
    let state_token = random_token();
    let code_verifier = random_token();
    let code_challenge = pkce_s256_challenge(&code_verifier);
    let authorization_url = oauth.authorize_url(&redirect_uri, &state_token, &code_challenge)?;

    let now = Utc::now();
    let expires_at = now + duration_from_std(state.config.oauth_flow_ttl, "oauth flow TTL")?;
    let nonce_hash = client_nonce.map(sha256_hex);

    db::create_oauth_flow(
        &state.pool,
        Uuid::new_v4(),
        provider,
        mode.as_str(),
        &sha256_hex(&state_token),
        &code_verifier,
        &redirect_uri,
        nonce_hash.as_deref(),
        link_user_id,
        expires_at,
    )
    .await?;

    tracing::info!(
        provider,
        mode = mode.as_str(),
        "OAuth authorization flow started"
    );

    Ok(Json(OAuthStartResponse {
        authorization_url,
        expires_at: to_millis(expires_at),
    }))
}

pub async fn yandex_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<OAuthStartRequest>,
) -> Result<Json<OAuthStartResponse>, AppError> {
    start_oauth_flow(&state, &headers, &state.yandex_oauth, request).await
}

pub async fn github_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<OAuthStartRequest>,
) -> Result<Json<OAuthStartResponse>, AppError> {
    start_oauth_flow(&state, &headers, &state.github_oauth, request).await
}

// ---------------------------------------------------------------------------
// Callback: verify state, exchange code server-side, redirect with one-time ticket
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct OAuthCallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
}

async fn handle_oauth_callback(
    state: &AppState,
    oauth: &dyn OAuthProvider,
    params: OAuthCallbackQuery,
) -> Result<Response, AppError> {
    let provider = oauth.provider_name();
    let state_token = params
        .state
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AppError::bad_request(
                "invalid_oauth_state",
                "Не удалось проверить состояние входа (state). Начните вход заново.",
            )
        })?;

    // Atomic single-use consumption: unknown, expired, replayed or wrong-provider
    // state values never proceed. This is the CSRF / replay barrier.
    let flow = db::consume_oauth_flow(&state.pool, provider, &sha256_hex(state_token), Utc::now())
        .await?
        .ok_or_else(|| {
            AppError::bad_request(
                "invalid_oauth_state",
                "Сессия входа истекла или уже использована. Начните вход заново.",
            )
        })?;

    // The user cancelled or the provider refused. Only a safe error code is passed
    // back to the app; provider-supplied text is never reflected.
    if let Some(error) = params.error.as_deref() {
        tracing::info!(
            provider,
            mode = %flow.mode,
            provider_error = %sanitize_provider_error(error),
            "OAuth provider returned an authorization error"
        );
        return app_redirect(
            &state.config.auth_app_redirect_uri,
            &[("error", "access_denied"), ("mode", &flow.mode)],
        );
    }

    let code = params
        .code
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AppError::bad_request(
                "missing_oauth_code",
                "Сервис авторизации не вернул код подтверждения. Начните вход заново.",
            )
        })?;

    // Server-side code exchange + profile fetch. Nothing from the client besides
    // the authorization code is trusted.
    let profile = oauth
        .exchange_code(code, &flow.redirect_uri, &flow.code_verifier)
        .await?;

    let ticket = random_token();
    let ticket_hash = sha256_hex(&ticket);
    let ticket_expires_at =
        Utc::now() + duration_from_std(state.config.auth_exchange_ttl, "auth exchange TTL")?;

    match flow.mode.as_str() {
        "login" => {
            if flow.link_user_id.is_some() {
                return Err(internal(anyhow::anyhow!(
                    "login flow unexpectedly carries link_user_id"
                )));
            }
            let user = db::complete_oauth_login(
                &state.pool,
                flow.id,
                provider,
                &profile,
                &ticket_hash,
                ticket_expires_at,
            )
            .await?;
            tracing::info!(
                provider,
                user_id = %user.id,
                "OAuth login completed; one-time exchange ticket issued"
            );
        }
        "link" => {
            let Some(link_user_id) = flow.link_user_id else {
                return Err(internal(anyhow::anyhow!(
                    "link flow is missing link_user_id"
                )));
            };
            db::complete_oauth_link_flow(
                &state.pool,
                flow.id,
                provider,
                &profile,
                &ticket_hash,
                ticket_expires_at,
            )
            .await?;
            tracing::info!(
                provider,
                user_id = %link_user_id,
                "OAuth link completed; waiting for authenticated app to redeem ticket"
            );
        }
        other => {
            return Err(internal(anyhow::anyhow!(
                "unknown oauth flow mode: {other}"
            )));
        }
    }

    app_redirect(
        &state.config.auth_app_redirect_uri,
        &[("ticket", &ticket), ("mode", &flow.mode)],
    )
}

fn sanitize_provider_error(raw: &str) -> String {
    raw.chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
        .take(64)
        .collect()
}

pub async fn yandex_callback(
    State(state): State<AppState>,
    Query(params): Query<OAuthCallbackQuery>,
) -> Result<Response, AppError> {
    handle_oauth_callback(&state, &state.yandex_oauth, params).await
}

pub async fn github_callback(
    State(state): State<AppState>,
    Query(params): Query<OAuthCallbackQuery>,
) -> Result<Response, AppError> {
    handle_oauth_callback(&state, &state.github_oauth, params).await
}

// ---------------------------------------------------------------------------
// Ticket exchange (login) and authenticated ticket exchange (link)
// ---------------------------------------------------------------------------

pub async fn exchange_oauth_login(
    State(state): State<AppState>,
    ApiJson(request): ApiJson<OAuthExchangeRequest>,
) -> Result<Json<AuthResponse>, AppError> {
    validate_exchange_ticket(&request.ticket)?;
    let nonce_hash = nonce_hash_for_exchange(request.client_nonce.as_deref())?;
    let ticket_hash = sha256_hex(request.ticket.trim());

    let Some(ticket) =
        db::consume_login_ticket(&state.pool, &ticket_hash, nonce_hash.as_deref(), Utc::now())
            .await?
    else {
        return Err(invalid_ticket());
    };

    let user = db::get_user(&state.pool, ticket.user_id)
        .await?
        .ok_or_else(|| {
            AppError::unauthorized("session_expired", "Аккаунт не найден. Войдите снова.")
        })?;
    let response = issue_session(&state, user, &ticket.provider).await?;
    tracing::info!(
        user_id = %ticket.user_id,
        provider = %ticket.provider,
        "user signed in via OAuth exchange ticket"
    );
    Ok(Json(response))
}

pub async fn exchange_oauth_link(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    ApiJson(request): ApiJson<OAuthExchangeRequest>,
) -> Result<Json<IdentitiesResponse>, AppError> {
    validate_exchange_ticket(&request.ticket)?;
    let nonce_hash = nonce_hash_for_exchange(request.client_nonce.as_deref())?;
    let ticket_hash = sha256_hex(request.ticket.trim());

    match db::complete_link_ticket(
        &state.pool,
        user.user_id,
        &ticket_hash,
        nonce_hash.as_deref(),
        Utc::now(),
    )
    .await?
    {
        db::LinkTicketOutcome::Linked(_) | db::LinkTicketOutcome::AlreadyLinked(_) => {
            tracing::info!(user_id = %user.user_id, "additional OAuth sign-in method linked");
            Ok(Json(load_identities(&state, user.user_id).await?))
        }
        db::LinkTicketOutcome::BelongsOtherAccount => Err(AppError::conflict(
            "identity_belongs_to_other_account",
            "Этот способ входа уже привязан к другому аккаунту ZanshinDesk. Автоматическое объединение аккаунтов по email не выполняется.",
        )),
        db::LinkTicketOutcome::ProviderAlreadyLinked => Err(AppError::conflict(
            "provider_already_linked",
            "Этот способ входа уже привязан к вашему аккаунту.",
        )),
        db::LinkTicketOutcome::InvalidTicket => Err(invalid_ticket()),
    }
}

// ---------------------------------------------------------------------------
// Linked methods management + provider availability
// ---------------------------------------------------------------------------

pub async fn list_identities(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
) -> Result<Json<IdentitiesResponse>, AppError> {
    Ok(Json(load_identities(&state, user.user_id).await?))
}

pub async fn unlink_identity(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Path(provider): Path<String>,
    ApiJson(request): ApiJson<UnlinkIdentityRequest>,
) -> Result<Json<IdentitiesResponse>, AppError> {
    let provider = provider.trim().to_ascii_lowercase();
    if !SUPPORTED_PROVIDERS.contains(&provider.as_str()) {
        return Err(AppError::not_found(
            "identity_not_found",
            "Способ входа не найден.",
        ));
    }
    if !request.confirm {
        return Err(AppError::bad_request(
            "confirmation_required",
            "Подтвердите отвязку способа входа (confirm: true).",
        ));
    }

    match db::delete_identity(&state.pool, user.user_id, &provider).await? {
        db::DeleteIdentityOutcome::Deleted {
            provider: deleted, ..
        } => {
            tracing::info!(user_id = %user.user_id, provider = %deleted, "sign-in method unlinked");
            Ok(Json(load_identities(&state, user.user_id).await?))
        }
        db::DeleteIdentityOutcome::NotFound => Err(AppError::not_found(
            "identity_not_found",
            "Этот способ входа не привязан к аккаунту.",
        )),
        db::DeleteIdentityOutcome::LastMethod => Err(AppError::conflict(
            "last_login_method",
            "Нельзя отвязать последний способ входа: иначе вы не сможете войти в аккаунт.",
        )),
    }
}

pub async fn provider_status(State(state): State<AppState>) -> Json<ProviderStatusResponse> {
    Json(ProviderStatusResponse {
        yandex: state.yandex_oauth.is_configured(),
        github: state.github_oauth.is_configured(),
        email: state.email_sender.is_available(),
        google: !state.config.google_client_ids.is_empty(),
    })
}

/// Exposed for tests and documentation: the default app redirect used when no
/// `AUTH_APP_REDIRECT_URI` override is configured.
pub const DEFAULT_APP_REDIRECT: &str = DEFAULT_AUTH_APP_REDIRECT_URI;
