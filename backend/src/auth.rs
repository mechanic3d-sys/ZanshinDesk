use axum::extract::{Request, State};
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use axum::{Extension, Json};
use chrono::{Duration, Utc};
use uuid::Uuid;

use crate::db::{self, UserRow};
use crate::error::{ApiJson, AppError};
use crate::models::{
    to_millis, AuthResponse, GithubProfileDto, GoogleAuthRequest, IdentitiesResponse,
    LogoutRequest, RefreshRequest, UserDto,
};
use crate::oauth::OAuthProfile;
use crate::security::{decode_access_token, issue_access_token, random_token, sha256_hex};
use crate::validation::{normalize_email, validate_id_token, validate_refresh_token};
use crate::AppState;

#[derive(Debug, Clone)]
pub struct AuthUser {
    pub user_id: Uuid,
    pub family_id: Uuid,
    pub expires_at: chrono::DateTime<Utc>,
}

/// Purpose of an authentication flow. Public endpoints default to `Login`;
/// `Link` is only accepted together with an authenticated session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    Login,
    Link,
}

impl AuthMode {
    pub fn parse(raw: Option<&str>) -> Result<Self, AppError> {
        match raw.map(str::trim).unwrap_or("") {
            "" | "login" => Ok(Self::Login),
            "link" => Ok(Self::Link),
            _ => Err(AppError::bad_request(
                "invalid_auth_mode",
                "Параметр mode должен быть login или link.",
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Link => "link",
        }
    }
}

pub fn extract_bearer_token(headers: &HeaderMap) -> Result<&str, AppError> {
    let value = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| {
            AppError::unauthorized(
                "missing_authorization",
                "Требуется заголовок Authorization: Bearer <токен>.",
            )
        })?;
    let (scheme, token) = value.trim().split_once(' ').ok_or_else(|| {
        AppError::unauthorized(
            "invalid_authorization",
            "Некорректный заголовок Authorization.",
        )
    })?;
    if !scheme.eq_ignore_ascii_case("bearer") || token.trim().is_empty() {
        return Err(AppError::unauthorized(
            "invalid_authorization",
            "Некорректный заголовок Authorization.",
        ));
    }
    Ok(token.trim())
}

/// Verifies a bearer access token and checks that its session family is still
/// active in the database. Used by the middleware and by handlers that optionally
/// accept a session (OAuth linking, email linking).
pub async fn authenticate_required(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<AuthUser, AppError> {
    let token = extract_bearer_token(headers)?;
    let decoded = decode_access_token(&state.config.jwt_secret, token)?;

    let active = db::session_family_active(&state.pool, decoded.family_id, decoded.user_id).await?;
    if !active {
        return Err(AppError::unauthorized(
            "session_revoked",
            "Сессия завершена. Войдите снова.",
        ));
    }

    Ok(AuthUser {
        user_id: decoded.user_id,
        family_id: decoded.family_id,
        expires_at: decoded.expires_at,
    })
}

/// Returns `None` when no Authorization header is present. A present but invalid
/// header is still rejected, so a broken client cannot accidentally fall back to
/// an unauthenticated path.
pub async fn authenticate_optional(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<AuthUser>, AppError> {
    if headers.get(AUTHORIZATION).is_none() {
        return Ok(None);
    }
    authenticate_required(state, headers).await.map(Some)
}

/// Middleware for Android/user endpoints. The owner is always derived from the
/// signed access token plus an active server-side session family; client-supplied
/// account ids are never trusted.
pub async fn require_user(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let user = authenticate_required(&state, request.headers()).await?;
    request.extensions_mut().insert(user);
    Ok(next.run(request).await)
}

/// Single place that issues ZanshinDesk sessions. Google, Yandex, GitHub and
/// email OTP all end up here, so every provider shares the same access JWT and
/// rotating refresh-token family format introduced in 0.5.0.
pub async fn user_dto(
    state: &AppState,
    user: UserRow,
    family_id: Uuid,
) -> Result<UserDto, AppError> {
    let identities = db::list_identities(&state.pool, user.id).await?;
    let only_one = identities.len() == 1;
    let provider = match db::session_provider(&state.pool, family_id).await? {
        Some(provider) => Some(provider),
        // Pre-0.7.0 session: unambiguous only with a single sign-in method.
        None if only_one => identities.first().map(|identity| identity.provider.clone()),
        None => None,
    };
    let mut dto = UserDto::from(user);
    if provider.as_deref() == Some("github") {
        dto.github = identities
            .into_iter()
            .find(|identity| identity.provider == "github")
            .map(|identity| GithubProfileDto {
                login: identity.provider_login,
                name: identity.display_name,
                avatar_url: identity
                    .avatar_url
                    .or_else(|| dto.picture.clone().filter(|_| only_one)),
            });
    }
    dto.auth_provider = provider;
    Ok(dto)
}

pub async fn issue_session(
    state: &AppState,
    user: UserRow,
    provider: &str,
) -> Result<AuthResponse, AppError> {
    let now = Utc::now();
    let family_id = Uuid::new_v4();
    let refresh_token = random_token();
    let refresh_expires_at = now
        + Duration::from_std(state.config.refresh_token_ttl).map_err(|error| {
            AppError::Internal(anyhow::Error::new(error).context("invalid refresh token TTL"))
        })?;
    let access_expires_at = now
        + Duration::from_std(state.config.access_token_ttl).map_err(|error| {
            AppError::Internal(anyhow::Error::new(error).context("invalid access token TTL"))
        })?;

    db::create_refresh_token(
        &state.pool,
        Uuid::new_v4(),
        family_id,
        user.id,
        &sha256_hex(&refresh_token),
        refresh_expires_at,
    )
    .await?;
    db::set_session_provider(&state.pool, family_id, provider).await?;

    let access_token = issue_access_token(
        &state.config.jwt_secret,
        user.id,
        family_id,
        now,
        access_expires_at,
    )?;

    Ok(AuthResponse {
        access_token,
        access_expires_at: to_millis(access_expires_at),
        refresh_token,
        refresh_expires_at: to_millis(refresh_expires_at),
        user: user_dto(state, user, family_id).await?,
    })
}

pub async fn google_auth(
    State(state): State<AppState>,
    ApiJson(request): ApiJson<GoogleAuthRequest>,
) -> Result<Json<AuthResponse>, AppError> {
    validate_id_token(&request.id_token)?;

    // Signature, issuer, audience and expiry are verified before any identity
    // data is trusted. The client never supplies an accountId.
    let identity = state.verifier.verify(request.id_token.trim()).await?;
    if !identity.email_verified {
        return Err(AppError::unauthorized(
            "google_email_not_verified",
            "Google не подтвердил адрес электронной почты этого аккаунта.",
        ));
    }
    let email = normalize_email(&identity.email).ok_or_else(|| {
        AppError::unauthorized(
            "invalid_google_token",
            "Google не вернул корректный адрес электронной почты.",
        )
    })?;

    let profile = OAuthProfile {
        subject: identity.sub,
        email: Some(email),
        email_verified: true,
        name: identity.name,
        picture_url: identity.picture,
        login: None,
    };

    // 0.6.0: identities live in auth_identities. Existing 0.5.0 Google users
    // were migrated there, so they resolve to the same user_id and keep every
    // computer and refresh session.
    let user = db::login_or_register_oauth(&state.pool, "google", &profile).await?;
    tracing::info!(user_id = %user.id, "user signed in via Google");
    let response = issue_session(&state, user, "google").await?;
    Ok(Json(response))
}

pub async fn refresh_auth(
    State(state): State<AppState>,
    ApiJson(request): ApiJson<RefreshRequest>,
) -> Result<Json<AuthResponse>, AppError> {
    validate_refresh_token(&request.refresh_token)?;

    let now = Utc::now();
    let new_refresh_token = random_token();
    let new_token_id = Uuid::new_v4();
    let refresh_expires_at = now
        + Duration::from_std(state.config.refresh_token_ttl).map_err(|error| {
            AppError::Internal(anyhow::Error::new(error).context("invalid refresh token TTL"))
        })?;

    let outcome = db::rotate_refresh_token(
        &state.pool,
        &sha256_hex(request.refresh_token.trim()),
        new_token_id,
        &sha256_hex(&new_refresh_token),
        refresh_expires_at,
        now,
    )
    .await?;

    let (user_id, family_id) = match outcome {
        db::RotateOutcome::Rotated { user_id, family_id } => (user_id, family_id),
        db::RotateOutcome::Replayed => {
            tracing::warn!("refresh token reuse detected; session family revoked");
            return Err(AppError::unauthorized(
                "refresh_token_reused",
                "Сессия была отозвана из-за подозрительной активности. Войдите снова.",
            ));
        }
        db::RotateOutcome::Expired | db::RotateOutcome::Invalid => {
            return Err(AppError::unauthorized(
                "session_expired",
                "Сессия истекла. Войдите снова.",
            ));
        }
    };

    let Some(user) = db::get_user(&state.pool, user_id).await? else {
        return Err(AppError::unauthorized(
            "session_expired",
            "Аккаунт не найден. Войдите снова.",
        ));
    };

    let access_expires_at = now
        + Duration::from_std(state.config.access_token_ttl).map_err(|error| {
            AppError::Internal(anyhow::Error::new(error).context("invalid access token TTL"))
        })?;
    let access_token = issue_access_token(
        &state.config.jwt_secret,
        user.id,
        family_id,
        now,
        access_expires_at,
    )?;

    Ok(Json(AuthResponse {
        access_token,
        access_expires_at: to_millis(access_expires_at),
        refresh_token: new_refresh_token,
        refresh_expires_at: to_millis(refresh_expires_at),
        user: user_dto(&state, user, family_id).await?,
    }))
}

/// Revokes the whole session family. Accepts the refresh token itself as proof,
/// so logout works even when the short-lived access token has already expired.
pub async fn logout(
    State(state): State<AppState>,
    ApiJson(request): ApiJson<LogoutRequest>,
) -> Result<StatusCode, AppError> {
    validate_refresh_token(&request.refresh_token)?;
    db::revoke_family_by_refresh_hash(&state.pool, &sha256_hex(request.refresh_token.trim()))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn me(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
) -> Result<Json<UserDto>, AppError> {
    let row = db::get_user(&state.pool, user.user_id)
        .await?
        .ok_or_else(|| AppError::not_found("user_not_found", "Пользователь не найден."))?;
    Ok(Json(user_dto(&state, row, user.family_id).await?))
}

/// Shared helper for every endpoint that returns the caller's linked sign-in methods.
pub async fn load_identities(
    state: &AppState,
    user_id: Uuid,
) -> Result<IdentitiesResponse, AppError> {
    let rows = db::list_identities(&state.pool, user_id).await?;
    Ok(IdentitiesResponse::from_rows(rows))
}
