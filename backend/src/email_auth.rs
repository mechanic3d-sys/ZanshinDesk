use std::time::Duration as StdDuration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{Duration, Utc};
use uuid::Uuid;

use crate::auth::{authenticate_required, issue_session, load_identities, AuthMode, AuthUser};
use crate::db::{self, EmailVerifyOutcome, LinkIdentityOutcome};
use crate::error::{ApiJson, AppError};
use crate::models::{
    to_millis, EmailRequest, EmailRequestResponse, EmailVerifyRequest, IdentitiesResponse,
};
use crate::security::{email_code_hash, generate_email_code, verify_email_code};
use crate::validation::{validate_email_address, validate_email_code};
use crate::AppState;

/// Per-email anti-abuse window for code requests (independent from per-IP limits).
const EMAIL_RATE_WINDOW: StdDuration = StdDuration::from_secs(900);

fn api_error(status: StatusCode, code: &'static str, message: impl Into<String>) -> AppError {
    AppError::Api {
        status,
        code,
        message: message.into(),
    }
}

fn internal(error: impl Into<anyhow::Error>) -> AppError {
    AppError::Internal(error.into().context("email auth"))
}

fn chrono_duration(value: StdDuration, what: &str) -> Result<Duration, AppError> {
    Duration::from_std(value)
        .map_err(|error| internal(anyhow::Error::new(error).context(what.to_string())))
}

async fn link_owner(
    state: &AppState,
    headers: &HeaderMap,
    mode: AuthMode,
) -> Result<Option<AuthUser>, AppError> {
    match mode {
        AuthMode::Login => Ok(None),
        AuthMode::Link => {
            let user = authenticate_required(state, headers).await?;
            Ok(Some(user))
        }
    }
}

/// Step 1 of email sign-in: validate the address, enforce cooldown and rate limits,
/// generate a random six-digit code, store only its keyed HMAC and send it via the
/// configured `EmailSender`. The code is never returned in the HTTP response.
pub async fn request_email_code(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<EmailRequest>,
) -> Result<Json<EmailRequestResponse>, AppError> {
    let email = validate_email_address(&request.email)?;
    let mode = AuthMode::parse(request.mode.as_deref())?;
    let link_user = link_owner(&state, &headers, mode).await?;
    let link_user_id = link_user.map(|user| user.user_id);

    if !state.email_sender.is_available() {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "email_delivery_unavailable",
            "Отправка писем не настроена на сервере. Вход по электронной почте временно недоступен.",
        ));
    }

    if let Some(user_id) = link_user_id {
        if db::user_has_provider(&state.pool, user_id, "email").await? {
            return Err(AppError::conflict(
                "email_already_linked",
                "Адрес электронной почты уже привязан к вашему аккаунту.",
            ));
        }
        if let Some(existing) = db::find_identity_by_subject(&state.pool, "email", &email).await? {
            if existing.user_id != user_id {
                return Err(AppError::conflict(
                    "email_belongs_to_other_account",
                    "Этот адрес электронной почты уже привязан к другому аккаунту ZanshinDesk. Автоматическое объединение аккаунтов по email не выполняется.",
                ));
            }
        }
    }

    // Resend cooldown per (email, purpose, owner) — checked before consuming quota
    // so a blocked resend does not lock the address out for longer.
    let now = Utc::now();
    let cooldown = state.config.email_code_cooldown;
    if !cooldown.is_zero() {
        if let Some(last) =
            db::latest_email_challenge_created_at(&state.pool, &email, mode.as_str(), link_user_id)
                .await?
        {
            let elapsed = now.signed_duration_since(last);
            let cooldown_chrono = chrono_duration(cooldown, "email cooldown")?;
            if elapsed < cooldown_chrono {
                let retry_after_secs = (cooldown_chrono - elapsed).num_seconds().max(1);
                return Err(api_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "email_code_cooldown",
                    format!(
                        "Код уже отправлен. Повторно запросить его можно через {retry_after_secs} с."
                    ),
                ));
            }
        }
    }

    // Per-email limit to stop mass sending to one mailbox even when the cooldown
    // is configured to zero (for example in local tests).
    let limiter_key = format!("email-request:{}", crate::security::sha256_hex(&email));
    if !state.rate_limiter.check(
        &limiter_key,
        state.config.email_codes_per_email,
        EMAIL_RATE_WINDOW,
    ) {
        tracing::warn!("per-email verification code rate limit reached");
        return Err(api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Слишком много кодов запрошено для этого адреса. Попробуйте позже.",
        ));
    }

    let code = generate_email_code();
    let code_hash = email_code_hash(
        &state.config.pairing_code_pepper,
        mode.as_str(),
        &email,
        &code,
    );
    let challenge_id = Uuid::new_v4();
    let ttl = state.config.email_code_ttl;
    let expires_at = now + chrono_duration(ttl, "email code TTL")?;

    db::create_email_challenge(
        &state.pool,
        challenge_id,
        &email,
        mode.as_str(),
        link_user_id,
        &code_hash,
        expires_at,
        state.config.email_code_max_attempts,
        now,
    )
    .await?;

    if let Err(error) = state
        .email_sender
        .send_code(&email, &code, ttl.as_secs())
        .await
    {
        // A code that was never delivered must not stay valid.
        let _ = db::expire_email_challenge(&state.pool, challenge_id, Utc::now()).await;
        return Err(error);
    }

    tracing::info!(
        purpose = mode.as_str(),
        link = link_user_id.is_some(),
        "email sign-in code issued"
    );

    Ok(Json(EmailRequestResponse {
        status: "sent",
        expires_at: to_millis(expires_at),
        resend_after_secs: cooldown.as_secs(),
    }))
}

/// Step 2 of email sign-in: verify the one-time code. Attempts are counted on the
/// server under a row lock; expired, reused and over-limit codes are rejected with
/// distinct error codes so the Android UI can react accordingly.
pub async fn verify_email_code_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<EmailVerifyRequest>,
) -> Result<Response, AppError> {
    let email = validate_email_address(&request.email)?;
    let code = validate_email_code(&request.code)?;
    let mode = AuthMode::parse(request.mode.as_deref())?;
    let link_user = link_owner(&state, &headers, mode).await?;
    let link_user_id = link_user.map(|user| user.user_id);

    let now = Utc::now();
    let pepper = state.config.pairing_code_pepper.clone();
    let email_for_check = email.clone();
    let code_for_check = code.clone();
    let purpose = mode.as_str();

    let outcome = db::consume_email_challenge(
        &state.pool,
        &email,
        purpose,
        link_user_id,
        now,
        move |expected_hash| {
            verify_email_code(
                &pepper,
                purpose,
                &email_for_check,
                &code_for_check,
                expected_hash,
            )
        },
    )
    .await?;

    match outcome {
        EmailVerifyOutcome::Verified => {}
        EmailVerifyOutcome::InvalidCode { attempts_remaining } => {
            return Err(AppError::bad_request(
                "invalid_email_code",
                format!("Неверный код из письма. Осталось попыток: {attempts_remaining}."),
            ));
        }
        EmailVerifyOutcome::Expired => {
            return Err(AppError::gone(
                "email_code_expired",
                "Срок действия кода истёк. Запросите новый код.",
            ));
        }
        EmailVerifyOutcome::Used => {
            return Err(AppError::gone(
                "email_code_used",
                "Этот код уже использован. Запросите новый код.",
            ));
        }
        EmailVerifyOutcome::TooManyAttempts => {
            return Err(api_error(
                StatusCode::TOO_MANY_REQUESTS,
                "email_attempt_limit_exceeded",
                "Превышено число попыток ввода кода. Запросите новый код.",
            ));
        }
        EmailVerifyOutcome::NotFound => {
            return Err(AppError::bad_request(
                "email_code_not_found",
                "Код не запрашивался или уже недействителен. Запросите новый код.",
            ));
        }
    }

    match mode {
        AuthMode::Login => {
            // Ownership of the mailbox is proven, so this e-mail becomes the
            // stable subject of the `email` identity. Accounts are never merged
            // by e-mail: an unknown address simply creates a new account.
            let user = db::login_or_register_email(&state.pool, &email).await?;
            let user_id = user.id;
            let response = issue_session(&state, user, "email").await?;
            tracing::info!(%user_id, "user signed in via email code");
            Ok(Json(response).into_response())
        }
        AuthMode::Link => {
            let user_id = link_user_id
                .ok_or_else(|| internal(anyhow::anyhow!("link verification without user id")))?;
            match db::link_identity(
                &state.pool,
                user_id,
                "email",
                &email,
                Some(&email),
                true,
                None,
                None,
                None,
            )
            .await?
            {
                LinkIdentityOutcome::Linked(_) | LinkIdentityOutcome::AlreadyLinked(_) => {
                    tracing::info!(%user_id, "email sign-in method linked");
                    let identities: IdentitiesResponse = load_identities(&state, user_id).await?;
                    Ok(Json(identities).into_response())
                }
                LinkIdentityOutcome::BelongsOtherAccount => Err(AppError::conflict(
                    "email_belongs_to_other_account",
                    "Этот адрес электронной почты уже привязан к другому аккаунту ZanshinDesk. Автоматическое объединение аккаунтов по email не выполняется.",
                )),
                LinkIdentityOutcome::ProviderAlreadyLinked => Err(AppError::conflict(
                    "email_already_linked",
                    "Адрес электронной почты уже привязан к вашему аккаунту.",
                )),
            }
        }
    }
}
