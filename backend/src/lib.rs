pub mod auth;
pub mod config;
pub mod db;
pub mod devices;
pub mod email_auth;
pub mod email_sender;
pub mod error;
pub mod google;
pub mod hosts;
pub mod hub;
pub mod maintenance;
pub mod models;
pub mod oauth;
pub mod oauth_routes;
pub mod rate_limit;
pub mod security;
pub mod streaming;
pub mod validation;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::json;
use sqlx::PgPool;
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::trace::TraceLayer;

use crate::config::Config;
use crate::email_sender::{EmailSender, SmtpEmailSender, UnavailableEmailSender};
use crate::error::AppError;
use crate::google::GoogleTokenVerifier;
use crate::hub::HostHub;
use crate::oauth::{GithubOAuthProvider, YandexOAuthProvider};
use crate::rate_limit::RateLimiter;
use crate::streaming::StreamHub;

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub config: Arc<Config>,
    pub verifier: Arc<dyn GoogleTokenVerifier>,
    pub hub: Arc<HostHub>,
    pub stream_hub: StreamHub,
    pub rate_limiter: Arc<RateLimiter>,
    pub yandex_oauth: YandexOAuthProvider,
    pub github_oauth: GithubOAuthProvider,
    pub email_sender: Arc<dyn EmailSender>,
}

impl AppState {
    pub fn new(pool: PgPool, config: Config, verifier: Arc<dyn GoogleTokenVerifier>) -> Self {
        let yandex_oauth = YandexOAuthProvider::new(config.yandex.clone());
        let github_oauth = GithubOAuthProvider::new(config.github.clone());
        let email_sender: Arc<dyn EmailSender> = match &config.smtp {
            Some(smtp) => match SmtpEmailSender::new(smtp) {
                Ok(sender) => Arc::new(sender),
                Err(error) => {
                    tracing::error!(
                        %error,
                        "SMTP sender initialization failed; email sign-in stays unavailable"
                    );
                    Arc::new(UnavailableEmailSender)
                }
            },
            None => Arc::new(UnavailableEmailSender),
        };
        Self {
            pool,
            config: Arc::new(config),
            verifier,
            hub: Arc::new(HostHub::new()),
            stream_hub: StreamHub::new(),
            rate_limiter: Arc::new(RateLimiter::new()),
            yandex_oauth,
            github_oauth,
            email_sender,
        }
    }

    /// Replaces the email delivery backend. Integration tests use this to inject a
    /// capturing sender instead of talking to a real SMTP server.
    pub fn with_email_sender(mut self, sender: Arc<dyn EmailSender>) -> Self {
        self.email_sender = sender;
        self
    }
}

pub fn build_router(state: AppState) -> Router {
    let user_routes = Router::new()
        .route("/api/v1/auth/me", get(auth::me))
        .route(
            "/api/v1/auth/identities",
            get(oauth_routes::list_identities),
        )
        .route(
            "/api/v1/auth/identities/{provider}/unlink",
            post(oauth_routes::unlink_identity),
        )
        .route(
            "/api/v1/auth/link/oauth/exchange",
            post(oauth_routes::exchange_oauth_link),
        )
        .route("/api/v1/computers", get(devices::list_computers))
        .route("/api/v1/computers/{id}", delete(devices::delete_computer))
        .route("/api/v1/pairing-codes", post(devices::create_pairing_code))
        .route("/api/v1/devices/ws", get(devices::devices_ws))
        .route(
            "/api/v1/computers/{id}/stream/ws",
            get(streaming::computer_stream_ws),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_user,
        ));

    let host_routes = Router::new()
        .route(
            "/api/v1/host/me",
            get(hosts::host_me).delete(hosts::host_unlink),
        )
        .route("/api/v1/host/heartbeat", post(hosts::host_heartbeat))
        .route("/api/v1/host/disconnect", post(hosts::host_disconnect))
        .route("/api/v1/host/ws", get(hosts::host_ws))
        .route("/api/v1/host/stream/ws", get(streaming::host_stream_ws))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            hosts::require_host,
        ));

    Router::new()
        .route("/healthz", get(healthz))
        .route("/api/v1/auth/google", post(auth::google_auth))
        .route("/api/v1/auth/refresh", post(auth::refresh_auth))
        .route("/api/v1/auth/logout", post(auth::logout))
        .route("/api/v1/auth/providers", get(oauth_routes::provider_status))
        .route(
            "/api/v1/auth/oauth/exchange",
            post(oauth_routes::exchange_oauth_login),
        )
        .route(
            "/api/v1/auth/yandex/start",
            post(oauth_routes::yandex_start),
        )
        .route(
            "/api/v1/auth/yandex/callback",
            get(oauth_routes::yandex_callback),
        )
        .route(
            "/api/v1/auth/github/start",
            post(oauth_routes::github_start),
        )
        .route(
            "/api/v1/auth/github/callback",
            get(oauth_routes::github_callback),
        )
        .route(
            "/api/v1/auth/email/request",
            post(email_auth::request_email_code),
        )
        .route(
            "/api/v1/auth/email/verify",
            post(email_auth::verify_email_code_handler),
        )
        .route(
            "/api/v1/pairing-codes/validate",
            post(devices::validate_pairing_code),
        )
        .route("/api/v1/hosts/register", post(hosts::register_host))
        .merge(user_routes)
        .merge(host_routes)
        .with_state(state.clone())
        .layer(axum::extract::DefaultBodyLimit::max(32 * 1024))
        .layer(middleware::from_fn_with_state(state, rate_limit_middleware))
        .layer(TraceLayer::new_for_http())
        .layer(PropagateRequestIdLayer::x_request_id())
        .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
}

async fn healthz(State(state): State<AppState>) -> Response {
    match sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&state.pool)
        .await
    {
        Ok(_) => (
            StatusCode::OK,
            Json(json!({ "status": "ok", "database": "ok" })),
        )
            .into_response(),
        Err(error) => {
            tracing::error!(%error, "health check failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "status": "degraded", "database": "unavailable" })),
            )
                .into_response()
        }
    }
}

fn rate_limit_class(path: &str) -> (&'static str, usize, Duration) {
    match path {
        "/api/v1/auth/google" | "/api/v1/auth/refresh" => ("auth", 60, Duration::from_secs(60)),
        "/api/v1/auth/email/request" => ("email-request", 10, Duration::from_secs(60)),
        "/api/v1/auth/email/verify" => ("email-verify", 30, Duration::from_secs(60)),
        "/api/v1/hosts/register" | "/api/v1/pairing-codes/validate" => {
            ("pairing-redeem", 20, Duration::from_secs(600))
        }
        "/api/v1/pairing-codes" => ("pairing-create", 30, Duration::from_secs(3600)),
        "/api/v1/auth/yandex/start"
        | "/api/v1/auth/yandex/callback"
        | "/api/v1/auth/github/start"
        | "/api/v1/auth/github/callback" => ("oauth", 60, Duration::from_secs(60)),
        "/api/v1/auth/oauth/exchange"
        | "/api/v1/auth/link/oauth/exchange"
        | "/api/v1/auth/identities" => ("auth-exchange", 60, Duration::from_secs(60)),
        other if other.starts_with("/api/v1/auth/identities/") && other.ends_with("/unlink") => {
            ("auth-exchange", 60, Duration::from_secs(60))
        }
        _ => ("api", 600, Duration::from_secs(60)),
    }
}

/// Sliding-window rate limiting by route class and direct peer IP. Health checks
/// are never limited. Unauthenticated auth and pairing endpoints have the strictest
/// limits to slow down brute force, OTP flooding and code guessing.
async fn rate_limit_middleware(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    if !state.config.rate_limit_enabled {
        return Ok(next.run(request).await);
    }

    let path = request.uri().path();
    if path == "/healthz" {
        return Ok(next.run(request).await);
    }

    let (bucket, limit, window) = rate_limit_class(path);

    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let key = format!("{bucket}:{peer}");

    if !state.rate_limiter.check(&key, limit, window) {
        tracing::warn!(bucket, peer = %peer, "request rate limited");
        return Err(AppError::too_many_requests(
            "Слишком много запросов. Подождите немного и попробуйте снова.",
        ));
    }

    Ok(next.run(request).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limit_classes_are_distinct_for_auth_routes() {
        let (bucket, limit, _) = rate_limit_class("/api/v1/auth/email/request");
        assert_eq!(bucket, "email-request");
        assert_eq!(limit, 10);
        let (bucket, limit, _) = rate_limit_class("/api/v1/auth/yandex/start");
        assert_eq!(bucket, "oauth");
        assert_eq!(limit, 60);
        let (bucket, _, _) = rate_limit_class("/api/v1/auth/github/callback");
        assert_eq!(bucket, "oauth");
        let (bucket, _, _) = rate_limit_class("/api/v1/auth/email/verify");
        assert_eq!(bucket, "email-verify");
    }
}
