//! 0.6.0 multi-provider authentication tests.
//!
//! Yandex ID and GitHub are exercised through *real* HTTP protocol mocks: the
//! backend's production `YandexOAuthProvider` / `GithubOAuthProvider` make actual
//! HTTP calls to local mock servers that implement the provider endpoints
//! (`/authorize` parameters, `/token`, `/info`, `/user`, `/user/emails`) and
//! validate PKCE verifiers, client secrets, states and access tokens. No real
//! Yandex/GitHub accounts or credentials are required.
//!
//! Email OTP is exercised through an injected `EmailSender` that captures the
//! code instead of sending it, plus the real PostgreSQL schema.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::{Form, State as AxState};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use reqwest::redirect::Policy;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tokio::task::JoinHandle;
use url::Url;

use zanshin_backend::config::{Config, GithubConfig, OAuthClientConfig, YandexConfig};
use zanshin_backend::db;
use zanshin_backend::email_sender::EmailSender;
use zanshin_backend::error::AppError;
use zanshin_backend::google::{GoogleIdentity, GoogleTokenVerifier};
use zanshin_backend::maintenance::spawn_host_sweeper;
use zanshin_backend::{build_router, AppState};

const YANDEX_REDIRECT: &str = "http://127.0.0.1:18080/api/v1/auth/yandex/callback";
const GITHUB_REDIRECT: &str = "http://127.0.0.1:18080/api/v1/auth/github/callback";
const APP_REDIRECT: &str = "zanshindesk://auth/callback";
const CLIENT_NONCE: &str = "test-client-nonce-0123456789abcdef";

// ---------------------------------------------------------------------------
// Test doubles
// ---------------------------------------------------------------------------

struct FakeGoogleVerifier;

#[async_trait]
impl GoogleTokenVerifier for FakeGoogleVerifier {
    async fn verify(&self, id_token: &str) -> Result<GoogleIdentity, AppError> {
        let (sub, email, name) = match id_token {
            "alice-google-token" => ("google-sub-alice", "alice@example.com", "Alice"),
            "bob-google-token" => ("google-sub-bob", "bob@example.com", "Bob"),
            "legacy-google-token" => ("legacy-google-sub", "legacy@example.test", "Legacy"),
            _ => {
                return Err(AppError::unauthorized(
                    "invalid_google_token",
                    "Не удалось проверить Google ID Token.",
                ))
            }
        };
        Ok(GoogleIdentity {
            sub: sub.to_string(),
            email: email.to_string(),
            email_verified: true,
            name: Some(name.to_string()),
            picture: None,
        })
    }
}

#[derive(Debug, Clone)]
struct SentCode {
    to: String,
    code: String,
}

struct CapturingEmailSender {
    sent: Mutex<Vec<SentCode>>,
    available: bool,
    fail: bool,
}

impl CapturingEmailSender {
    fn new(available: bool) -> Self {
        Self {
            sent: Mutex::new(Vec::new()),
            available,
            fail: false,
        }
    }

    fn failing() -> Self {
        Self {
            sent: Mutex::new(Vec::new()),
            available: true,
            fail: true,
        }
    }

    fn last_code_for(&self, to: &str) -> String {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|entry| entry.to == to)
            .map(|entry| entry.code.clone())
            .expect("no code was captured for this address")
    }

    fn count_for(&self, to: &str) -> usize {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|entry| entry.to == to)
            .count()
    }
}

#[async_trait]
impl EmailSender for CapturingEmailSender {
    fn is_available(&self) -> bool {
        self.available
    }

    async fn send_code(&self, to: &str, code: &str, _ttl_secs: u64) -> Result<(), AppError> {
        if self.fail {
            return Err(AppError::Api {
                status: StatusCode::BAD_GATEWAY,
                code: "email_delivery_failed",
                message: "Не удалось отправить письмо с кодом. Попробуйте ещё раз позже."
                    .to_string(),
            });
        }
        self.sent.lock().unwrap().push(SentCode {
            to: to.to_string(),
            code: code.to_string(),
        });
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Local mock Yandex ID OAuth server
// ---------------------------------------------------------------------------

#[derive(Default)]
struct YandexMockState {
    expected_challenge: Mutex<Option<String>>,
}

fn pkce_s256(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

async fn yandex_mock_token(
    AxState(mock): AxState<Arc<YandexMockState>>,
    Form(form): Form<HashMap<String, String>>,
) -> (StatusCode, Json<Value>) {
    let code = form.get("code").map(String::as_str).unwrap_or_default();
    let verifier = form
        .get("code_verifier")
        .map(String::as_str)
        .unwrap_or_default();
    let challenge_ok = mock
        .expected_challenge
        .lock()
        .unwrap()
        .as_deref()
        .map(|expected| pkce_s256(verifier) == expected)
        .unwrap_or(false);
    let client_ok = form.get("client_id").map(String::as_str) == Some("yandex-client-id")
        && form.get("client_secret").map(String::as_str) == Some("yandex-client-secret")
        && form.get("redirect_uri").map(String::as_str) == Some(YANDEX_REDIRECT)
        && form.get("grant_type").map(String::as_str) == Some("authorization_code");
    if client_ok && challenge_ok && verifier.len() >= 43 && code == "yandex-good-code" {
        (
            StatusCode::OK,
            Json(json!({
                "access_token": "yandex-access-alice",
                "token_type": "bearer",
                "expires_in": 3600
            })),
        )
    } else {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "invalid_grant",
                "error_description": "authorization code or PKCE verifier rejected"
            })),
        )
    }
}

async fn yandex_mock_info(headers: HeaderMap) -> (StatusCode, Json<Value>) {
    let auth = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if auth == "OAuth yandex-access-alice" {
        (
            StatusCode::OK,
            Json(json!({
                "id": 1234567890u64,
                "login": "alice-ya",
                "display_name": "Алиса",
                "default_email": "Alice@Yandex.test",
                "emails": ["second@yandex.test"],
                "default_avatar_id": "avatar-1",
                "is_avatar_empty": false
            })),
        )
    } else {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid_token" })),
        )
    }
}

// ---------------------------------------------------------------------------
// Local mock GitHub OAuth server
// ---------------------------------------------------------------------------

#[derive(Default)]
struct GithubMockState {
    expected_challenge: Mutex<Option<String>>,
}

async fn github_mock_access_token(
    AxState(mock): AxState<Arc<GithubMockState>>,
    Form(form): Form<HashMap<String, String>>,
) -> (StatusCode, Json<Value>) {
    let code = form.get("code").map(String::as_str).unwrap_or_default();
    let verifier = form
        .get("code_verifier")
        .map(String::as_str)
        .unwrap_or_default();
    let challenge_ok = mock
        .expected_challenge
        .lock()
        .unwrap()
        .as_deref()
        .map(|expected| pkce_s256(verifier) == expected)
        .unwrap_or(false);
    let client_ok = form.get("client_id").map(String::as_str) == Some("github-client-id")
        && form.get("client_secret").map(String::as_str) == Some("github-client-secret")
        && form.get("redirect_uri").map(String::as_str) == Some(GITHUB_REDIRECT);
    if !client_ok || !challenge_ok || verifier.len() < 43 {
        return (
            StatusCode::OK,
            Json(json!({ "error": "bad_verification_code" })),
        );
    }
    let token = match code {
        "github-good-code" => Some("gho_alice"),
        "github-noverify-code" => Some("gho_bob"),
        "github-token-rejected" => Some("gho_rejected"),
        _ => None,
    };
    match token {
        Some(token) => (
            StatusCode::OK,
            Json(json!({
                "access_token": token,
                "token_type": "bearer",
                "scope": "read:user,user:email"
            })),
        ),
        None => (
            StatusCode::OK,
            Json(json!({ "error": "bad_verification_code" })),
        ),
    }
}

async fn github_mock_user(headers: HeaderMap) -> (StatusCode, Json<Value>) {
    let auth = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    match auth {
        "Bearer gho_alice" => (
            StatusCode::OK,
            Json(json!({
                "id": 987654321u64,
                "login": "alice-gh",
                "name": "Alice GH",
                "email": null,
                "avatar_url": "https://avatars.githubusercontent.com/u/987654321"
            })),
        ),
        "Bearer gho_bob" => (
            StatusCode::OK,
            Json(json!({
                "id": 555u64,
                "login": "bob-gh",
                "name": null,
                "email": null,
                "avatar_url": null
            })),
        ),
        _ => (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        ),
    }
}

async fn github_mock_emails(headers: HeaderMap) -> (StatusCode, Json<Value>) {
    let auth = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    match auth {
        "Bearer gho_alice" => (
            StatusCode::OK,
            Json(json!([
                { "email": "unverified@github.test", "primary": true, "verified": false },
                { "email": "Alice@GitHub.test", "primary": false, "verified": true }
            ])),
        ),
        "Bearer gho_bob" => (
            StatusCode::OK,
            Json(json!([
                { "email": "bob@github.test", "primary": true, "verified": false }
            ])),
        ),
        _ => (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "message": "Bad credentials" })),
        ),
    }
}

struct MockServer {
    base_url: String,
    task: JoinHandle<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn spawn_mock(router: Router) -> MockServer {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    MockServer {
        base_url: format!("http://{addr}"),
        task,
    }
}

async fn start_yandex_mock() -> (MockServer, Arc<YandexMockState>) {
    let mock = Arc::new(YandexMockState::default());
    let router = Router::new()
        .route("/token", post(yandex_mock_token))
        .route("/info", get(yandex_mock_info))
        .with_state(mock.clone());
    (spawn_mock(router).await, mock)
}

async fn start_github_mock() -> (MockServer, Arc<GithubMockState>) {
    let mock = Arc::new(GithubMockState::default());
    let router = Router::new()
        .route("/login/oauth/access_token", post(github_mock_access_token))
        .route("/user", get(github_mock_user))
        .route("/user/emails", get(github_mock_emails))
        .with_state(mock.clone());
    (spawn_mock(router).await, mock)
}

// ---------------------------------------------------------------------------
// Test application harness
// ---------------------------------------------------------------------------

fn test_config(yandex_base: &str, github_base: &str) -> Config {
    Config {
        database_url: String::new(),
        database_max_connections: 5,
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        jwt_secret: "integration-test-jwt-secret-0123456789abcdef".to_string(),
        access_token_ttl: Duration::from_secs(900),
        refresh_token_ttl: Duration::from_secs(86_400),
        pairing_code_ttl: Duration::from_secs(600),
        pairing_code_pepper: "integration-test-pepper-0123456789".to_string(),
        host_offline_after: Duration::from_secs(30),
        host_sweep_interval: Duration::from_secs(10),
        host_heartbeat_interval: Duration::from_secs(15),
        google_client_ids: vec!["test-client-id.apps.googleusercontent.com".to_string()],
        google_jwks_uri: "https://www.googleapis.com/oauth2/v3/certs".to_string(),
        max_devices_per_user: 10,
        rate_limit_enabled: false,
        yandex: Some(YandexConfig {
            client: OAuthClientConfig {
                client_id: "yandex-client-id".to_string(),
                client_secret: "yandex-client-secret".to_string(),
                redirect_uri: YANDEX_REDIRECT.to_string(),
            },
            oauth_base_url: yandex_base.to_string(),
            login_base_url: yandex_base.to_string(),
        }),
        github: Some(GithubConfig {
            client: OAuthClientConfig {
                client_id: "github-client-id".to_string(),
                client_secret: "github-client-secret".to_string(),
                redirect_uri: GITHUB_REDIRECT.to_string(),
            },
            oauth_base_url: github_base.to_string(),
            api_base_url: github_base.to_string(),
        }),
        smtp: None,
        auth_app_redirect_uri: APP_REDIRECT.to_string(),
        oauth_flow_ttl: Duration::from_secs(600),
        auth_exchange_ttl: Duration::from_secs(120),
        email_code_ttl: Duration::from_secs(600),
        email_code_cooldown: Duration::from_secs(60),
        email_code_max_attempts: 5,
        email_codes_per_email: 20,
    }
}

struct TestApp {
    addr: SocketAddr,
    http: reqwest::Client,
    sweeper: JoinHandle<()>,
    sender: Arc<CapturingEmailSender>,
}

impl Drop for TestApp {
    fn drop(&mut self) {
        self.sweeper.abort();
    }
}

impl TestApp {
    async fn start(pool: PgPool, config: Config) -> Self {
        Self::start_with_sender(pool, config, Arc::new(CapturingEmailSender::new(true))).await
    }

    async fn start_with_sender(
        pool: PgPool,
        config: Config,
        sender: Arc<CapturingEmailSender>,
    ) -> Self {
        let state = AppState::new(pool, config, Arc::new(FakeGoogleVerifier))
            .with_email_sender(sender.clone());
        let sweeper = spawn_host_sweeper(state.clone());
        let app = build_router(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(Policy::none())
            .build()
            .unwrap();
        Self {
            addr,
            http,
            sweeper,
            sender,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    async fn post(&self, path: &str, token: Option<&str>, body: Value) -> (StatusCode, Value) {
        let mut request = self.http.post(self.url(path)).json(&body);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        (status, parse_body(&text))
    }

    async fn get(&self, path: &str, token: Option<&str>) -> (StatusCode, Value) {
        let mut request = self.http.get(self.url(path));
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        (status, parse_body(&text))
    }

    async fn callback(
        &self,
        provider: &str,
        code: Option<&str>,
        state: Option<&str>,
    ) -> (StatusCode, Option<String>, Value) {
        let mut pairs: Vec<String> = Vec::new();
        if let Some(code) = code {
            pairs.push(format!("code={code}"));
        }
        if let Some(state) = state {
            pairs.push(format!("state={state}"));
        }
        let url = self.url(&format!(
            "/api/v1/auth/{provider}/callback?{}",
            pairs.join("&")
        ));
        let response = self.http.get(url).send().await.unwrap();
        let status = response.status();
        let location = response
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let text = response.text().await.unwrap();
        (status, location, parse_body(&text))
    }

    async fn oauth_start(
        &self,
        provider: &str,
        token: Option<&str>,
        mode: Option<&str>,
        nonce: &str,
    ) -> (StatusCode, Value) {
        let mut body = json!({ "clientNonce": nonce });
        if let Some(mode) = mode {
            body["mode"] = json!(mode);
        }
        self.post(&format!("/api/v1/auth/{provider}/start"), token, body)
            .await
    }

    async fn exchange(&self, ticket: &str, nonce: Option<&str>) -> (StatusCode, Value) {
        let body = match nonce {
            Some(nonce) => json!({ "ticket": ticket, "clientNonce": nonce }),
            None => json!({ "ticket": ticket }),
        };
        self.post("/api/v1/auth/oauth/exchange", None, body).await
    }

    async fn link_exchange(
        &self,
        token: &str,
        ticket: &str,
        nonce: Option<&str>,
    ) -> (StatusCode, Value) {
        let body = match nonce {
            Some(nonce) => json!({ "ticket": ticket, "clientNonce": nonce }),
            None => json!({ "ticket": ticket }),
        };
        self.post("/api/v1/auth/link/oauth/exchange", Some(token), body)
            .await
    }

    async fn identities(&self, token: &str) -> Vec<Value> {
        let (status, body) = self.get("/api/v1/auth/identities", Some(token)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["identities"].as_array().cloned().unwrap_or_default()
    }

    async fn unlink(&self, token: &str, provider: &str, confirm: bool) -> (StatusCode, Value) {
        self.post(
            &format!("/api/v1/auth/identities/{provider}/unlink"),
            Some(token),
            json!({ "confirm": confirm }),
        )
        .await
    }

    /// Complete a Yandex login (start -> callback -> ticket exchange).
    async fn yandex_login(&self, yandex_mock: &YandexMockState, nonce: &str) -> Value {
        let (status, start) = self.oauth_start("yandex", None, None, nonce).await;
        assert_eq!(status, StatusCode::OK, "yandex start failed: {start}");
        let (_, params) = parse_authorization_url(&start);
        *yandex_mock.expected_challenge.lock().unwrap() = Some(params["code_challenge"].clone());
        let (status, location, body) = self
            .callback("yandex", Some("yandex-good-code"), Some(&params["state"]))
            .await;
        assert_eq!(
            status,
            StatusCode::SEE_OTHER,
            "yandex callback failed: {body}"
        );
        let (ticket, mode) = ticket_from_location(location.as_deref().unwrap());
        assert_eq!(mode, "login");
        let (status, auth) = self.exchange(&ticket, Some(nonce)).await;
        assert_eq!(status, StatusCode::OK, "yandex exchange failed: {auth}");
        auth
    }

    /// Complete a GitHub login (start -> callback -> ticket exchange).
    async fn github_login(&self, github_mock: &GithubMockState, code: &str) -> Value {
        let (status, start) = self.oauth_start("github", None, None, CLIENT_NONCE).await;
        assert_eq!(status, StatusCode::OK, "github start failed: {start}");
        let (_, params) = parse_authorization_url(&start);
        *github_mock.expected_challenge.lock().unwrap() = Some(params["code_challenge"].clone());
        let (status, location, body) = self
            .callback("github", Some(code), Some(&params["state"]))
            .await;
        assert_eq!(
            status,
            StatusCode::SEE_OTHER,
            "github callback failed: {body}"
        );
        let (ticket, mode) = ticket_from_location(location.as_deref().unwrap());
        assert_eq!(mode, "login");
        let (status, auth) = self.exchange(&ticket, Some(CLIENT_NONCE)).await;
        assert_eq!(status, StatusCode::OK, "github exchange failed: {auth}");
        auth
    }

    /// Start an OAuth link flow for an authenticated user and return the ticket.
    async fn oauth_link_ticket(
        &self,
        provider: &str,
        token: &str,
        code: &str,
        mock: &Mutex<Option<String>>,
        nonce: &str,
    ) -> (StatusCode, Value) {
        let (status, start) = self
            .oauth_start(provider, Some(token), Some("link"), nonce)
            .await;
        if status != StatusCode::OK {
            return (status, start);
        }
        let (_, params) = parse_authorization_url(&start);
        *mock.lock().unwrap() = Some(params["code_challenge"].clone());
        let (cb_status, location, body) = self
            .callback(provider, Some(code), Some(&params["state"]))
            .await;
        assert_eq!(
            cb_status,
            StatusCode::SEE_OTHER,
            "link callback failed: {body}"
        );
        let (ticket, mode) = ticket_from_location(location.as_deref().unwrap());
        assert_eq!(mode, "link");
        (StatusCode::OK, json!({ "ticket": ticket }))
    }

    async fn email_login(&self, email: &str) -> Value {
        let (status, body) = self
            .post(
                "/api/v1/auth/email/request",
                None,
                json!({ "email": email }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "email request failed: {body}");
        let code = self.sender.last_code_for(&email.to_ascii_lowercase());
        let (status, auth) = self
            .post(
                "/api/v1/auth/email/verify",
                None,
                json!({ "email": email, "code": code }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "email verify failed: {auth}");
        auth
    }
}

fn parse_body(text: &str) -> Value {
    if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(text).unwrap_or(Value::String(text.to_string()))
    }
}

fn query_map(url: &Url) -> HashMap<String, String> {
    url.query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect()
}

fn parse_authorization_url(start: &Value) -> (Url, HashMap<String, String>) {
    let raw = start["authorizationUrl"]
        .as_str()
        .expect("authorizationUrl missing");
    let url = Url::parse(raw).expect("authorizationUrl is not a URL");
    let params = query_map(&url);
    (url, params)
}

fn ticket_from_location(location: &str) -> (String, String) {
    let url = Url::parse(location).expect("redirect Location is not a URL");
    assert_eq!(url.scheme(), "zanshindesk");
    assert_eq!(url.host_str(), Some("auth"));
    assert_eq!(url.path(), "/callback");
    let params = query_map(&url);
    let ticket = params
        .get("ticket")
        .cloned()
        .expect("ticket missing in redirect");
    let mode = params.get("mode").cloned().unwrap_or_default();
    assert!(
        ticket.len() >= 32 && !ticket.contains('.'),
        "ticket must be an opaque random token"
    );
    assert!(!params.contains_key("access_token"));
    assert!(!params.contains_key("refresh_token"));
    (ticket, mode)
}

// ---------------------------------------------------------------------------
// 1-2. Yandex ID login, PKCE, state, code exchange, expiry, replay
// ---------------------------------------------------------------------------

#[sqlx::test]
async fn yandex_oauth_login_pkce_state_replay_and_repeat_login(pool: PgPool) {
    let (yandex, yandex_mock) = start_yandex_mock().await;
    let (github, _github_mock) = start_github_mock().await;
    let app = TestApp::start(
        pool.clone(),
        test_config(&yandex.base_url, &github.base_url),
    )
    .await;

    // Start returns only the provider authorization URL, never tokens.
    let (status, start) = app.oauth_start("yandex", None, None, CLIENT_NONCE).await;
    assert_eq!(status, StatusCode::OK, "{start}");
    assert!(start["expiresAt"].as_i64().unwrap() > chrono::Utc::now().timestamp_millis());
    let (auth_url, params) = parse_authorization_url(&start);
    assert_eq!(auth_url.path(), "/authorize");
    assert_eq!(
        params.get("response_type").map(String::as_str),
        Some("code")
    );
    assert_eq!(
        params.get("client_id").map(String::as_str),
        Some("yandex-client-id")
    );
    assert_eq!(
        params.get("redirect_uri").map(String::as_str),
        Some(YANDEX_REDIRECT)
    );
    assert_eq!(
        params.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert!(params
        .get("code_challenge")
        .map(|v| v.len() >= 43)
        .unwrap_or(false));
    let state = params["state"].clone();
    assert!(state.len() >= 32);
    assert!(!start.to_string().contains("yandex-client-secret"));
    *yandex_mock.expected_challenge.lock().unwrap() = Some(params["code_challenge"].clone());

    // A wrong state is rejected and does not consume the legitimate flow.
    let (status, _, body) = app
        .callback("yandex", Some("yandex-good-code"), Some("forged-state"))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_oauth_state");

    // The state is bound to Yandex: using it on GitHub's callback fails too.
    let (status, _, body) = app
        .callback("github", Some("github-good-code"), Some(&state))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_oauth_state");

    // The flow was not consumed by failed attempts; a bad authorization code now
    // reaches the provider, is rejected there and returns 502 (no account created).
    let (status, _, body) = app.callback("yandex", Some("bad-code"), Some(&state)).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["error"]["code"], "oauth_exchange_failed");
    assert_eq!(db::debug_count_rows(&pool, "users").await.unwrap(), 0);

    // Replaying the consumed state (even with a good code) is rejected.
    let (status, _, body) = app
        .callback("yandex", Some("yandex-good-code"), Some(&state))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_oauth_state");

    // Expired state is rejected.
    let (status, expired_start) = app.oauth_start("yandex", None, None, CLIENT_NONCE).await;
    assert_eq!(status, StatusCode::OK, "{expired_start}");
    let (_, expired_params) = parse_authorization_url(&expired_start);
    sqlx::query("UPDATE auth_oauth_flows SET expires_at = now() - interval '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    let (status, _, body) = app
        .callback(
            "yandex",
            Some("yandex-good-code"),
            Some(&expired_params["state"]),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_oauth_state");
    sqlx::query("DELETE FROM auth_oauth_flows")
        .execute(&pool)
        .await
        .unwrap();

    // Successful login.
    let (status, start) = app.oauth_start("yandex", None, None, CLIENT_NONCE).await;
    assert_eq!(status, StatusCode::OK, "{start}");
    let (_, params) = parse_authorization_url(&start);
    *yandex_mock.expected_challenge.lock().unwrap() = Some(params["code_challenge"].clone());
    let (status, location, body) = app
        .callback("yandex", Some("yandex-good-code"), Some(&params["state"]))
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    let location = location.expect("redirect Location missing");
    let (ticket, mode) = ticket_from_location(&location);
    assert_eq!(mode, "login");

    // The ticket is bound to the client nonce that started the flow.
    let (status, body) = app.exchange(&ticket, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_exchange_ticket");
    let (status, body) = app
        .exchange(&ticket, Some("wrong-client-nonce-0123456789"))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_exchange_ticket");

    // Correct nonce succeeds once.
    let (status, auth) = app.exchange(&ticket, Some(CLIENT_NONCE)).await;
    assert_eq!(status, StatusCode::OK, "{auth}");
    assert_eq!(auth["user"]["email"], "alice@yandex.test");
    assert_eq!(auth["user"]["name"], "Алиса");
    assert_eq!(
        auth["user"]["picture"],
        "https://avatars.yandex.net/get-yapic/avatar-1/islands-200"
    );
    // 0.7.0: the session names the provider that actually authenticated it.
    // Yandex has no GitHub login, so the client must not show a GitHub badge.
    assert_eq!(auth["user"]["authProvider"], "yandex");
    assert!(auth["user"]["githubUsername"].is_null());
    assert!(auth["accessToken"].as_str().unwrap().split('.').count() == 3);
    assert!(auth["refreshToken"].as_str().unwrap().len() >= 32);
    let user_id = auth["user"]["id"].as_str().unwrap().to_string();
    let access = auth["accessToken"].as_str().unwrap().to_string();
    let (status, me) = app.get("/api/v1/auth/me", Some(&access)).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["authProvider"], "yandex");
    assert_eq!(me["picture"], auth["user"]["picture"]);
    assert!(me["githubUsername"].is_null());

    // Ticket cannot be replayed.
    let (status, body) = app.exchange(&ticket, Some(CLIENT_NONCE)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_exchange_ticket");

    // Identity was created with the stable Yandex ID, lowercase email, verified.
    let identities = app.identities(&access).await;
    assert_eq!(identities.len(), 1);
    assert_eq!(identities[0]["provider"], "yandex");
    assert_eq!(identities[0]["email"], "alice@yandex.test");
    assert_eq!(identities[0]["emailVerified"], true);
    let stored_subject: String = sqlx::query_scalar(
        "SELECT provider_subject FROM auth_identities WHERE provider = 'yandex'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored_subject, "1234567890");

    // Repeat login resolves to the same account and does not duplicate the identity.
    let second = app.yandex_login(&yandex_mock, CLIENT_NONCE).await;
    assert_eq!(second["user"]["id"], user_id);
    assert_eq!(db::debug_count_rows(&pool, "users").await.unwrap(), 1);
    assert_eq!(
        db::debug_count_rows(&pool, "auth_identities")
            .await
            .unwrap(),
        1
    );

    // Expired exchange ticket is rejected.
    let (status, start) = app.oauth_start("yandex", None, None, CLIENT_NONCE).await;
    assert_eq!(status, StatusCode::OK, "{start}");
    let (_, params) = parse_authorization_url(&start);
    *yandex_mock.expected_challenge.lock().unwrap() = Some(params["code_challenge"].clone());
    let (_, location, _) = app
        .callback("yandex", Some("yandex-good-code"), Some(&params["state"]))
        .await;
    let (ticket, _) = ticket_from_location(location.as_deref().unwrap());
    sqlx::query(
        "UPDATE auth_oauth_flows SET exchange_ticket_expires_at = now() - interval '1 second' \
         WHERE ticket_consumed_at IS NULL",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (status, body) = app.exchange(&ticket, Some(CLIENT_NONCE)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_exchange_ticket");

    // User-cancelled authorization (provider error) returns a safe error redirect.
    let (status, start) = app.oauth_start("yandex", None, None, CLIENT_NONCE).await;
    assert_eq!(status, StatusCode::OK, "{start}");
    let (_, params) = parse_authorization_url(&start);
    let (status, location, _) = app.callback("yandex", None, Some(&params["state"])).await;
    // Missing code without provider error is a bad request.
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let _ = location;

    let (status, start) = app.oauth_start("yandex", None, None, CLIENT_NONCE).await;
    assert_eq!(status, StatusCode::OK, "{start}");
    let (_, params) = parse_authorization_url(&start);
    let url = app.url(&format!(
        "/api/v1/auth/yandex/callback?error=access_denied&state={}",
        params["state"]
    ));
    let response = app.http.get(url).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = response
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(location.starts_with(APP_REDIRECT));
    assert!(location.contains("error=access_denied"));
    assert!(location.contains("mode=login"));
    assert!(!location.contains("access_token"));
}

// ---------------------------------------------------------------------------
// 3. GitHub login: verified email endpoint, stable numeric ID, bad token
// ---------------------------------------------------------------------------

#[sqlx::test]
async fn github_oauth_login_verified_email_stable_id_and_bad_tokens(pool: PgPool) {
    let (yandex, _yandex_mock) = start_yandex_mock().await;
    let (github, github_mock) = start_github_mock().await;
    let app = TestApp::start(
        pool.clone(),
        test_config(&yandex.base_url, &github.base_url),
    )
    .await;

    // Authorization URL uses the official authorize endpoint and proper scopes.
    let (status, start) = app.oauth_start("github", None, None, CLIENT_NONCE).await;
    assert_eq!(status, StatusCode::OK, "{start}");
    let (auth_url, params) = parse_authorization_url(&start);
    assert_eq!(auth_url.path(), "/login/oauth/authorize");
    assert_eq!(
        params.get("client_id").map(String::as_str),
        Some("github-client-id")
    );
    assert_eq!(
        params.get("redirect_uri").map(String::as_str),
        Some(GITHUB_REDIRECT)
    );
    let scope = params.get("scope").cloned().unwrap_or_default();
    assert!(scope.contains("read:user") && scope.contains("user:email"));
    assert_eq!(
        params.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert!(params.contains_key("state") && params.contains_key("code_challenge"));
    assert!(!start.to_string().contains("github-client-secret"));

    // Bad authorization code -> provider error -> 502, no account created.
    *github_mock.expected_challenge.lock().unwrap() = Some(params["code_challenge"].clone());
    let (status, _, body) = app
        .callback("github", Some("bad-code"), Some(&params["state"]))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["error"]["code"], "oauth_exchange_failed");
    assert_eq!(db::debug_count_rows(&pool, "users").await.unwrap(), 0);

    // Token issued but rejected by GitHub `/user` ("bad GitHub token") -> 502.
    let (status, start) = app.oauth_start("github", None, None, CLIENT_NONCE).await;
    assert_eq!(status, StatusCode::OK, "{start}");
    let (_, params) = parse_authorization_url(&start);
    *github_mock.expected_challenge.lock().unwrap() = Some(params["code_challenge"].clone());
    let (status, _, body) = app
        .callback(
            "github",
            Some("github-token-rejected"),
            Some(&params["state"]),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["error"]["code"], "oauth_exchange_failed");

    // Successful GitHub login.
    let auth = app.github_login(&github_mock, "github-good-code").await;
    assert_eq!(auth["user"]["email"], "alice@github.test");
    assert_eq!(auth["user"]["name"], "Alice GH");
    assert_eq!(
        auth["user"]["picture"],
        "https://avatars.githubusercontent.com/u/987654321"
    );
    // 0.7.0: GitHub login and session provider are exposed for the Android profile.
    assert_eq!(auth["user"]["githubUsername"], "alice-gh");
    assert_eq!(auth["user"]["authProvider"], "github");
    let access = auth["accessToken"].as_str().unwrap().to_string();
    let user_id = auth["user"]["id"].as_str().unwrap().to_string();
    let (status, me) = app.get("/api/v1/auth/me", Some(&access)).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["githubUsername"], "alice-gh");
    assert_eq!(me["authProvider"], "github");
    assert_eq!(
        me["picture"],
        "https://avatars.githubusercontent.com/u/987654321"
    );
    let stored_login: Option<String> =
        sqlx::query_scalar("SELECT github_login FROM users WHERE id::text = $1")
            .bind(&user_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored_login.as_deref(), Some("alice-gh"));

    // Only the verified email is used; the stable numeric GitHub ID is the subject.
    let identities = app.identities(&access).await;
    assert_eq!(identities.len(), 1);
    assert_eq!(identities[0]["provider"], "github");
    assert_eq!(identities[0]["email"], "alice@github.test");
    assert_eq!(identities[0]["emailVerified"], true);
    let stored_subject: String = sqlx::query_scalar(
        "SELECT provider_subject FROM auth_identities WHERE provider = 'github'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored_subject, "987654321");

    // Repeat login keeps the same account.
    let again = app.github_login(&github_mock, "github-good-code").await;
    assert_eq!(again["user"]["id"], user_id);
    assert_eq!(db::debug_count_rows(&pool, "users").await.unwrap(), 1);

    // GitHub account without any verified email still logs in by numeric ID; no
    // fake email is invented and the identity is marked unverified.
    let bob = app.github_login(&github_mock, "github-noverify-code").await;
    assert_ne!(bob["user"]["id"], user_id);
    assert_eq!(bob["user"]["email"], "");
    assert_eq!(bob["user"]["name"], "bob-gh");
    assert_eq!(bob["user"]["githubUsername"], "bob-gh");
    assert_eq!(bob["user"]["authProvider"], "github");
    let bob_access = bob["accessToken"].as_str().unwrap().to_string();
    let bob_identities = app.identities(&bob_access).await;
    assert_eq!(bob_identities.len(), 1);
    assert_eq!(bob_identities[0]["provider"], "github");
    assert!(bob_identities[0]["email"].is_null());
    assert_eq!(bob_identities[0]["emailVerified"], false);
    let bob_subject: String = sqlx::query_scalar(
        "SELECT provider_subject FROM auth_identities WHERE provider_email IS NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(bob_subject, "555");
    assert_eq!(db::debug_count_rows(&pool, "users").await.unwrap(), 2);

    // Two different GitHub users with no email remain two separate accounts.
    assert_eq!(
        db::debug_count_rows(&pool, "auth_identities")
            .await
            .unwrap(),
        2
    );
}

// ---------------------------------------------------------------------------
// 4. Email OTP: request, cooldown, wrong code, success, replay, resend
// ---------------------------------------------------------------------------

#[sqlx::test]
async fn email_otp_login_request_verify_wrong_code_replay_and_resend(pool: PgPool) {
    let (yandex, _) = start_yandex_mock().await;
    let (github, _) = start_github_mock().await;
    let app = TestApp::start(
        pool.clone(),
        test_config(&yandex.base_url, &github.base_url),
    )
    .await;

    let email = "new.user@example.test";
    let (status, body) = app
        .post(
            "/api/v1/auth/email/request",
            None,
            json!({ "email": "  New.User@Example.Test " }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "sent");
    assert_eq!(body["resendAfterSecs"], 60);
    assert!(body["expiresAt"].as_i64().unwrap() > chrono::Utc::now().timestamp_millis());

    // Exactly one code was "sent" to the normalized address; it never appears in
    // the HTTP response and only a keyed HMAC is stored.
    let code = app.sender.last_code_for(email);
    assert_eq!(code.len(), 6);
    assert!(code.bytes().all(|byte| byte.is_ascii_digit()));
    assert_eq!(app.sender.count_for(email), 1);
    assert!(!body.to_string().contains(&code));
    let stored_hash: String =
        sqlx::query_scalar("SELECT code_hash FROM email_auth_challenges WHERE email = $1")
            .bind(email)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored_hash.len(), 64);
    assert_ne!(stored_hash, code);
    assert!(!stored_hash.contains(&code));

    // Immediate resend is blocked by the cooldown.
    let (status, body) = app
        .post(
            "/api/v1/auth/email/request",
            None,
            json!({ "email": email }),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["error"]["code"], "email_code_cooldown");

    // A wrong code is rejected and the server counts attempts.
    let wrong = if code == "000000" { "000001" } else { "000000" };
    let (status, body) = app
        .post(
            "/api/v1/auth/email/verify",
            None,
            json!({ "email": email, "code": wrong }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_email_code");
    assert!(body["error"]["message"].as_str().unwrap().contains("4"));
    let attempts: i32 =
        sqlx::query_scalar("SELECT attempts FROM email_auth_challenges WHERE email = $1")
            .bind(email)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(attempts, 1);

    // The correct code creates the account and issues the standard session.
    let (status, auth) = app
        .post(
            "/api/v1/auth/email/verify",
            None,
            json!({ "email": email, "code": code }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{auth}");
    assert_eq!(auth["user"]["email"], email);
    assert_eq!(auth["user"]["name"], "new.user");
    let user_id = auth["user"]["id"].as_str().unwrap().to_string();
    let access = auth["accessToken"].as_str().unwrap().to_string();
    let identities = app.identities(&access).await;
    assert_eq!(identities.len(), 1);
    assert_eq!(identities[0]["provider"], "email");
    assert_eq!(identities[0]["email"], email);
    assert_eq!(identities[0]["emailVerified"], true);
    assert_eq!(db::debug_count_rows(&pool, "users").await.unwrap(), 1);

    // Replay of the same code is rejected.
    let (status, body) = app
        .post(
            "/api/v1/auth/email/verify",
            None,
            json!({ "email": email, "code": code }),
        )
        .await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["error"]["code"], "email_code_used");

    // Resend after cooldown: age the challenge, request a new code. The previous
    // code becomes unusable because a new challenge supersedes it.
    sqlx::query(
        "UPDATE email_auth_challenges SET created_at = created_at - interval '2 minutes' \
         WHERE email = $1",
    )
    .bind(email)
    .execute(&pool)
    .await
    .unwrap();
    let (status, body) = app
        .post(
            "/api/v1/auth/email/request",
            None,
            json!({ "email": email }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let second_code = app.sender.last_code_for(email);
    let superseded = if second_code == code {
        wrong.to_string()
    } else {
        code.clone()
    };
    if superseded != second_code {
        let (status, body) = app
            .post(
                "/api/v1/auth/email/verify",
                None,
                json!({ "email": email, "code": superseded }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "invalid_email_code");
    }
    let (status, auth2) = app
        .post(
            "/api/v1/auth/email/verify",
            None,
            json!({ "email": email, "code": second_code }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{auth2}");
    assert_eq!(auth2["user"]["id"], user_id);
    assert_eq!(db::debug_count_rows(&pool, "users").await.unwrap(), 1);
    assert_eq!(
        db::debug_count_rows(&pool, "auth_identities")
            .await
            .unwrap(),
        1
    );
}

#[sqlx::test]
async fn email_otp_reports_unavailable_without_fake_delivery(pool: PgPool) {
    let (yandex, _) = start_yandex_mock().await;
    let (github, _) = start_github_mock().await;
    let sender = Arc::new(CapturingEmailSender::new(false));
    let app = TestApp::start_with_sender(
        pool.clone(),
        test_config(&yandex.base_url, &github.base_url),
        sender,
    )
    .await;

    let (status, providers) = app.get("/api/v1/auth/providers", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(providers["yandex"], true);
    assert_eq!(providers["github"], true);
    assert_eq!(providers["email"], false);
    assert_eq!(providers["google"], true);

    let (status, body) = app
        .post(
            "/api/v1/auth/email/request",
            None,
            json!({ "email": "someone@example.test" }),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["code"], "email_delivery_unavailable");
    assert_eq!(
        db::debug_count_rows(&pool, "email_auth_challenges")
            .await
            .unwrap(),
        0
    );

    // Unconfigured providers honestly report 503 and never fake success.
    let no_providers = Config {
        yandex: None,
        github: None,
        google_client_ids: Vec::new(),
        ..test_config(&yandex.base_url, &github.base_url)
    };
    let empty_app = TestApp::start_with_sender(
        pool,
        no_providers,
        Arc::new(CapturingEmailSender::new(false)),
    )
    .await;
    let (status, body) = empty_app
        .oauth_start("yandex", None, None, CLIENT_NONCE)
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["code"], "oauth_not_configured");
    let (status, body) = empty_app
        .oauth_start("github", None, None, CLIENT_NONCE)
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["code"], "oauth_not_configured");
    let (_, providers) = empty_app.get("/api/v1/auth/providers", None).await;
    assert_eq!(
        providers,
        json!({"yandex": false, "github": false, "email": false, "google": false})
    );
}

#[sqlx::test]
async fn email_otp_delivery_failure_invalidates_code_and_allows_retry(pool: PgPool) {
    let (yandex, _) = start_yandex_mock().await;
    let (github, _) = start_github_mock().await;
    let sender = Arc::new(CapturingEmailSender::failing());
    let app = TestApp::start_with_sender(
        pool.clone(),
        test_config(&yandex.base_url, &github.base_url),
        sender,
    )
    .await;

    let email = "failure@example.test";
    let (status, body) = app
        .post(
            "/api/v1/auth/email/request",
            None,
            json!({ "email": email }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["error"]["code"], "email_delivery_failed");
    // The undelivered challenge was expired, and no code was exposed in the error.
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM email_auth_challenges WHERE email = $1 AND expires_at > now()",
    )
    .bind(email)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(active, 0);
    assert!(!body.to_string().contains("email_delivery_failed:"));
}

// ---------------------------------------------------------------------------
// 5. Email OTP: expiry, attempt limit, per-email and per-IP rate limiting
// ---------------------------------------------------------------------------

#[sqlx::test]
async fn email_otp_expiry_attempt_limit_and_per_email_rate_limit(pool: PgPool) {
    let (yandex, _) = start_yandex_mock().await;
    let (github, _) = start_github_mock().await;
    let mut config = test_config(&yandex.base_url, &github.base_url);
    config.email_code_cooldown = Duration::from_secs(0);
    config.email_code_max_attempts = 3;
    config.email_codes_per_email = 2;
    let app = TestApp::start(pool.clone(), config).await;

    let email = "limits@example.test";
    let (status, body) = app
        .post(
            "/api/v1/auth/email/request",
            None,
            json!({ "email": email }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first_code = app.sender.last_code_for(email);

    // Expired code is rejected even when the digits are correct.
    sqlx::query(
        "UPDATE email_auth_challenges SET expires_at = now() - interval '1 second' \
         WHERE email = $1 AND consumed_at IS NULL",
    )
    .bind(email)
    .execute(&pool)
    .await
    .unwrap();
    let (status, body) = app
        .post(
            "/api/v1/auth/email/verify",
            None,
            json!({ "email": email, "code": first_code }),
        )
        .await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["error"]["code"], "email_code_expired");

    // Second request is allowed (cooldown is zero in this test).
    let (status, body) = app
        .post(
            "/api/v1/auth/email/request",
            None,
            json!({ "email": email }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let code = app.sender.last_code_for(email);
    let wrong = if code == "111111" { "222222" } else { "111111" };

    // Three wrong guesses: 400, 400, then the attempt limit is hit (429).
    let (status, body) = app
        .post(
            "/api/v1/auth/email/verify",
            None,
            json!({ "email": email, "code": wrong }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"]["message"].as_str().unwrap().contains("2"));
    let (status, body) = app
        .post(
            "/api/v1/auth/email/verify",
            None,
            json!({ "email": email, "code": wrong }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"]["message"].as_str().unwrap().contains("1"));
    let (status, body) = app
        .post(
            "/api/v1/auth/email/verify",
            None,
            json!({ "email": email, "code": wrong }),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["error"]["code"], "email_attempt_limit_exceeded");

    // Even the correct code is locked out after the attempt limit is reached.
    let (status, body) = app
        .post(
            "/api/v1/auth/email/verify",
            None,
            json!({ "email": email, "code": code }),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["error"]["code"], "email_attempt_limit_exceeded");

    // Third request for the same address exceeds email_codes_per_email=2.
    let (status, body) = app
        .post(
            "/api/v1/auth/email/request",
            None,
            json!({ "email": email }),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["error"]["code"], "rate_limited");
    assert_eq!(app.sender.count_for(email), 2);

    // A different address has its own quota.
    let other = "other@example.test";
    let (status, body) = app
        .post(
            "/api/v1/auth/email/request",
            None,
            json!({ "email": other }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(app.sender.count_for(other), 1);

    // Unknown e-mail/code pair (never requested) is rejected cleanly.
    let (status, body) = app
        .post(
            "/api/v1/auth/email/verify",
            None,
            json!({ "email": "never.requested@example.test", "code": "123456" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "email_code_not_found");

    // Malformed inputs are validation errors with the standard envelope.
    let (status, body) = app
        .post(
            "/api/v1/auth/email/request",
            None,
            json!({ "email": "not-an-email" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_email");
    let (status, body) = app
        .post(
            "/api/v1/auth/email/verify",
            None,
            json!({ "email": other, "code": "12ab" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_email_code");
}

#[sqlx::test]
async fn email_request_is_rate_limited_per_ip(pool: PgPool) {
    let (yandex, _) = start_yandex_mock().await;
    let (github, _) = start_github_mock().await;
    let mut config = test_config(&yandex.base_url, &github.base_url);
    config.rate_limit_enabled = true;
    config.email_code_cooldown = Duration::from_secs(0);
    config.email_codes_per_email = 100;
    let app = TestApp::start(pool, config).await;

    // Middleware allows 10 requests per minute per IP for /auth/email/request.
    for index in 0..10 {
        let (status, body) = app
            .post(
                "/api/v1/auth/email/request",
                None,
                json!({ "email": format!("user{index}@example.test") }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "request {index}: {body}");
    }
    let (status, body) = app
        .post(
            "/api/v1/auth/email/request",
            None,
            json!({ "email": "user-over-limit@example.test" }),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["error"]["code"], "rate_limited");
    assert_eq!(app.sender.count_for("user-over-limit@example.test"), 0);
}

// ---------------------------------------------------------------------------
// 6. Linking additional methods, refusal of unsafe merges, unlink rules
// ---------------------------------------------------------------------------

#[sqlx::test]
async fn linking_methods_unlink_rules_and_refusal_of_email_based_auto_merge(pool: PgPool) {
    let (yandex, yandex_mock) = start_yandex_mock().await;
    let (github, github_mock) = start_github_mock().await;
    let mut config = test_config(&yandex.base_url, &github.base_url);
    config.email_code_cooldown = Duration::from_secs(0);
    let app = TestApp::start(pool.clone(), config).await;

    // User A signs in with Yandex.
    let alice = app.yandex_login(&yandex_mock, CLIENT_NONCE).await;
    let alice_id = alice["user"]["id"].as_str().unwrap().to_string();
    let alice_access = alice["accessToken"].as_str().unwrap().to_string();

    // Alice registers a computer that must survive every linking/unlinking step.
    let (status, pairing) = app
        .post("/api/v1/pairing-codes", Some(&alice_access), json!({}))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{pairing}");
    let (status, registered) = app
        .post(
            "/api/v1/hosts/register",
            None,
            json!({
                "pairingCode": pairing["code"],
                "hostname": "alice-pc",
                "platform": "windows",
                "name": "Alice PC"
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{registered}");
    let pc_id = registered["computer"]["id"].as_str().unwrap().to_string();

    // User B signs in with email "alice@yandex.test" — the SAME email as Alice's
    // Yandex identity. No automatic merge happens; B is a separate account.
    let bob = app.email_login("alice@yandex.test").await;
    let bob_id = bob["user"]["id"].as_str().unwrap().to_string();
    let bob_access = bob["accessToken"].as_str().unwrap().to_string();
    assert_ne!(alice_id, bob_id);
    assert_eq!(db::debug_count_rows(&pool, "users").await.unwrap(), 2);
    assert_eq!(app.identities(&bob_access).await.len(), 1);
    let (_, bob_pcs) = app.get("/api/v1/computers", Some(&bob_access)).await;
    assert_eq!(bob_pcs, json!([]));
    let (_, alice_pcs) = app.get("/api/v1/computers", Some(&alice_access)).await;
    assert_eq!(alice_pcs.as_array().unwrap().len(), 1);
    assert_eq!(alice_pcs[0]["id"], pc_id);

    // Link mode without a session is rejected.
    let (status, body) = app
        .oauth_start("github", None, Some("link"), CLIENT_NONCE)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "authentication_required");
    let (status, body) = app
        .post(
            "/api/v1/auth/email/request",
            None,
            json!({ "email": "x@example.test", "mode": "link" }),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");

    // Alice links GitHub: the link flow returns a ticket valid only for the
    // authenticated owner and only in link mode.
    let (status, ticket_body) = app
        .oauth_link_ticket(
            "github",
            &alice_access,
            "github-good-code",
            &github_mock.expected_challenge,
            CLIENT_NONCE,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ticket_body}");
    let github_ticket = ticket_body["ticket"].as_str().unwrap().to_string();

    // A link ticket cannot be used to log in, even before it is redeemed.
    let (status, body) = app.exchange(&github_ticket, Some(CLIENT_NONCE)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_exchange_ticket");

    // Another user cannot redeem Alice's link ticket.
    let (status, body) = app
        .link_exchange(&bob_access, &github_ticket, Some(CLIENT_NONCE))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_exchange_ticket");

    // Wrong nonce is rejected and does not consume the ticket.
    let (status, body) = app
        .link_exchange(
            &alice_access,
            &github_ticket,
            Some("not-the-right-nonce-123456"),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Alice redeems the ticket with her session and the right nonce.
    let (status, body) = app
        .link_exchange(&alice_access, &github_ticket, Some(CLIENT_NONCE))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let providers: Vec<&str> = body["identities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["provider"].as_str().unwrap())
        .collect();
    assert!(providers.contains(&"yandex") && providers.contains(&"github"));
    assert_eq!(providers.len(), 2);

    // Ticket is single-use.
    let (status, body) = app
        .link_exchange(&alice_access, &github_ticket, Some(CLIENT_NONCE))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Starting a second GitHub link for Alice is rejected immediately.
    let (status, body) = app
        .oauth_start("github", Some(&alice_access), Some("link"), CLIENT_NONCE)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "provider_already_linked");

    // Bob (email account) tries to link the same GitHub identity -> refused.
    // Accounts are never merged; the identity stays with Alice.
    let (status, ticket_body) = app
        .oauth_link_ticket(
            "github",
            &bob_access,
            "github-good-code",
            &github_mock.expected_challenge,
            "bob-client-nonce-0123456789abcdef",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ticket_body}");
    let bob_ticket = ticket_body["ticket"].as_str().unwrap().to_string();
    let (status, body) = app.link_exchange(&bob_access, &bob_ticket, None).await;
    // Bob's flow used the nonce, so missing nonce is rejected first.
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = app
        .link_exchange(
            &bob_access,
            &bob_ticket,
            Some("bob-client-nonce-0123456789abcdef"),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "identity_belongs_to_other_account");
    assert_eq!(app.identities(&bob_access).await.len(), 1);
    assert_eq!(db::debug_count_rows(&pool, "users").await.unwrap(), 2);

    // Bob tries to link Alice's Yandex identity -> refused as well.
    let (status, ticket_body) = app
        .oauth_link_ticket(
            "yandex",
            &bob_access,
            "yandex-good-code",
            &yandex_mock.expected_challenge,
            "bob-client-nonce-0123456789abcdef",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ticket_body}");
    let bob_yandex_ticket = ticket_body["ticket"].as_str().unwrap().to_string();
    let (status, body) = app
        .link_exchange(
            &bob_access,
            &bob_yandex_ticket,
            Some("bob-client-nonce-0123456789abcdef"),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "identity_belongs_to_other_account");

    // Bob's email address is already linked to Bob: Alice cannot take it over.
    let (status, body) = app
        .post(
            "/api/v1/auth/email/request",
            Some(&alice_access),
            json!({ "email": "alice@yandex.test", "mode": "link" }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "email_belongs_to_other_account");

    // Alice links an email address via OTP (proof of mailbox ownership).
    let new_email = "alice.mail@example.test";
    let (status, body) = app
        .post(
            "/api/v1/auth/email/request",
            Some(&alice_access),
            json!({ "email": new_email, "mode": "link" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let link_code = app.sender.last_code_for(new_email);
    // A login-mode verification of the same address has a separate challenge and
    // cannot be used to link (and vice versa).
    let (status, body) = app
        .post(
            "/api/v1/auth/email/verify",
            Some(&alice_access),
            json!({ "email": new_email, "code": link_code, "mode": "link" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let alice_providers: Vec<&str> = body["identities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["provider"].as_str().unwrap())
        .collect();
    assert_eq!(alice_providers.len(), 3);
    assert!(alice_providers.contains(&"email"));

    // Linking a second email is refused: one email identity per account.
    let (status, body) = app
        .post(
            "/api/v1/auth/email/request",
            Some(&alice_access),
            json!({ "email": "second.mail@example.test", "mode": "link" }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "email_already_linked");

    // Unlink requires explicit confirmation.
    let (status, body) = app.unlink(&alice_access, "email", false).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "confirmation_required");
    let (status, body) = app
        .post(
            "/api/v1/auth/identities/email/unlink",
            Some(&alice_access),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Unknown provider / not linked provider.
    let (status, body) = app.unlink(&alice_access, "telegram", true).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "identity_not_found");

    // Alice can unlink Yandex (two other methods remain), and her devices remain.
    let (status, body) = app.unlink(&alice_access, "yandex", true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let remaining: Vec<&str> = body["identities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["provider"].as_str().unwrap())
        .collect();
    assert_eq!(remaining.len(), 2);
    assert!(!remaining.contains(&"yandex"));
    let (_, alice_pcs) = app.get("/api/v1/computers", Some(&alice_access)).await;
    assert_eq!(alice_pcs.as_array().unwrap().len(), 1);
    assert_eq!(alice_pcs[0]["id"], pc_id);

    // Unlinking Google when it is not linked returns 404.
    let (status, body) = app.unlink(&alice_access, "google", true).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // Alice can unlink email, leaving GitHub as the only method.
    let (status, body) = app.unlink(&alice_access, "email", true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["identities"].as_array().unwrap().len(), 1);
    assert_eq!(body["identities"][0]["provider"], "github");

    // Removing the last available login method is forbidden.
    let (status, body) = app.unlink(&alice_access, "github", true).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "last_login_method");
    assert_eq!(app.identities(&alice_access).await.len(), 1);

    // Bob also cannot remove his only method (email).
    let (status, body) = app.unlink(&bob_access, "email", true).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "last_login_method");

    // Alice can still log in via GitHub and see the same account and computer.
    let alice_again = app.github_login(&github_mock, "github-good-code").await;
    assert_eq!(alice_again["user"]["id"], alice_id);
    let alice_again_access = alice_again["accessToken"].as_str().unwrap().to_string();
    let (_, alice_pcs) = app
        .get("/api/v1/computers", Some(&alice_again_access))
        .await;
    assert_eq!(alice_pcs.as_array().unwrap().len(), 1);
    assert_eq!(alice_pcs[0]["id"], pc_id);

    // The unlinked Yandex identity is now free: signing in with Yandex creates a
    // brand-new account instead of silently reattaching to Alice's account.
    let yandex_only = app.yandex_login(&yandex_mock, CLIENT_NONCE).await;
    assert_ne!(yandex_only["user"]["id"], alice_id);
    assert_ne!(yandex_only["user"]["id"], bob_id);
    assert_eq!(db::debug_count_rows(&pool, "users").await.unwrap(), 3);
}

// ---------------------------------------------------------------------------
// 7. Refresh rotation, replay detection and logout across providers
// ---------------------------------------------------------------------------

#[sqlx::test]
async fn refresh_rotation_and_logout_work_after_logins_via_different_providers(pool: PgPool) {
    let (yandex, yandex_mock) = start_yandex_mock().await;
    let (github, github_mock) = start_github_mock().await;
    let mut config = test_config(&yandex.base_url, &github.base_url);
    config.email_code_cooldown = Duration::from_secs(0);
    let app = TestApp::start(pool.clone(), config).await;

    // One account, three linked methods, and a separate session family per login.
    let via_yandex = app.yandex_login(&yandex_mock, CLIENT_NONCE).await;
    let user_id = via_yandex["user"]["id"].as_str().unwrap().to_string();
    let access_yandex = via_yandex["accessToken"].as_str().unwrap().to_string();

    // Link GitHub and email so the same account can sign in three ways.
    let (_, ticket_body) = app
        .oauth_link_ticket(
            "github",
            &access_yandex,
            "github-good-code",
            &github_mock.expected_challenge,
            CLIENT_NONCE,
        )
        .await;
    let (status, body) = app
        .link_exchange(
            &access_yandex,
            ticket_body["ticket"].as_str().unwrap(),
            Some(CLIENT_NONCE),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Linking GitHub fills the public GitHub handle and avatar on the account,
    // but the current session was authenticated by Yandex and keeps reporting
    // authProvider = "yandex" (the Android badge shows only for GitHub sessions).
    let (status, me_linked) = app.get("/api/v1/auth/me", Some(&access_yandex)).await;
    assert_eq!(status, StatusCode::OK, "{me_linked}");
    assert_eq!(me_linked["githubUsername"], "alice-gh");
    assert_eq!(me_linked["authProvider"], "yandex");
    // Linking keeps the avatar already on the account; logging in via GitHub
    // below refreshes it to the GitHub avatar URL.
    assert_eq!(
        me_linked["picture"],
        "https://avatars.yandex.net/get-yapic/avatar-1/islands-200"
    );
    let (status, body) = app
        .post(
            "/api/v1/auth/email/request",
            Some(&access_yandex),
            json!({ "email": "alice@yandex.test", "mode": "link" }),
        )
        .await;
    // alice@yandex.test belongs to a separate email-mode account only if it was
    // created earlier; in this isolated test it is not linked anywhere yet.
    assert_eq!(status, StatusCode::OK, "{body}");
    let link_code = app.sender.last_code_for("alice@yandex.test");
    let (status, body) = app
        .post(
            "/api/v1/auth/email/verify",
            Some(&access_yandex),
            json!({ "email": "alice@yandex.test", "code": link_code, "mode": "link" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["identities"].as_array().unwrap().len(), 3);

    let via_github = app.github_login(&github_mock, "github-good-code").await;
    let via_email = app.email_login("alice@yandex.test").await;
    assert_eq!(via_github["user"]["id"], user_id);
    assert_eq!(via_email["user"]["id"], user_id);
    assert_eq!(db::debug_count_rows(&pool, "users").await.unwrap(), 1);
    // A GitHub login refreshes the stored profile with the real GitHub avatar.
    assert_eq!(
        via_github["user"]["picture"],
        "https://avatars.githubusercontent.com/u/987654321"
    );
    // Each session family remembers its own authentication provider even though
    // all three belong to one account and share the linked GitHub profile.
    assert_eq!(via_yandex["user"]["authProvider"], "yandex");
    assert_eq!(via_github["user"]["authProvider"], "github");
    assert_eq!(via_email["user"]["authProvider"], "email");
    // `via_github` and `via_email` were issued after GitHub was linked.
    for session in [&via_github, &via_email] {
        assert_eq!(session["user"]["githubUsername"], "alice-gh");
    }

    // Refresh rotation for the Yandex family.
    let r_yandex = via_yandex["refreshToken"].as_str().unwrap().to_string();
    let (status, rotated) = app
        .post(
            "/api/v1/auth/refresh",
            None,
            json!({ "refreshToken": r_yandex }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{rotated}");
    assert_eq!(rotated["user"]["id"], user_id);
    assert_eq!(rotated["user"]["authProvider"], "yandex");
    assert_eq!(rotated["user"]["githubUsername"], "alice-gh");
    let r_yandex_new = rotated["refreshToken"].as_str().unwrap().to_string();
    let a_yandex_new = rotated["accessToken"].as_str().unwrap().to_string();
    assert_ne!(r_yandex, r_yandex_new);

    // Replaying the rotated token revokes only that family; other providers'
    // sessions for the same account keep working.
    let (status, replay) = app
        .post(
            "/api/v1/auth/refresh",
            None,
            json!({ "refreshToken": r_yandex }),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{replay}");
    assert_eq!(replay["error"]["code"], "refresh_token_reused");
    let (status, revoked) = app.get("/api/v1/auth/me", Some(&a_yandex_new)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{revoked}");
    assert_eq!(revoked["error"]["code"], "session_revoked");
    let (status, _) = app
        .post(
            "/api/v1/auth/refresh",
            None,
            json!({ "refreshToken": r_yandex_new }),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let a_github = via_github["accessToken"].as_str().unwrap().to_string();
    let (status, me_github) = app.get("/api/v1/auth/me", Some(&a_github)).await;
    assert_eq!(status, StatusCode::OK, "{me_github}");
    assert_eq!(me_github["authProvider"], "github");
    assert_eq!(me_github["githubUsername"], "alice-gh");
    let (status, me_email) = app
        .get(
            "/api/v1/auth/me",
            Some(via_email["accessToken"].as_str().unwrap()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{me_email}");
    assert_eq!(me_email["authProvider"], "email");
    assert_eq!(me_email["githubUsername"], "alice-gh");

    // GitHub family rotates normally.
    let r_github = via_github["refreshToken"].as_str().unwrap().to_string();
    let (status, rotated_github) = app
        .post(
            "/api/v1/auth/refresh",
            None,
            json!({ "refreshToken": r_github }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{rotated_github}");
    assert_ne!(rotated_github["refreshToken"].as_str().unwrap(), r_github);
    assert_eq!(rotated_github["user"]["authProvider"], "github");
    assert_eq!(rotated_github["user"]["githubUsername"], "alice-gh");
    let a_github_new = rotated_github["accessToken"].as_str().unwrap().to_string();

    // Logout via email session revokes only the email family.
    let a_email = via_email["accessToken"].as_str().unwrap().to_string();
    let r_email = via_email["refreshToken"].as_str().unwrap().to_string();
    let (status, _) = app
        .post(
            "/api/v1/auth/logout",
            None,
            json!({ "refreshToken": r_email }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = app.get("/api/v1/auth/me", Some(&a_email)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "session_revoked");
    let (status, _) = app
        .post(
            "/api/v1/auth/refresh",
            None,
            json!({ "refreshToken": r_email }),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        app.get("/api/v1/auth/identities", Some(&a_github_new))
            .await
            .0,
        StatusCode::OK
    );

    // Logout via GitHub family leaves nothing usable from that family.
    let r_github_new = rotated_github["refreshToken"].as_str().unwrap().to_string();
    let (status, _) = app
        .post(
            "/api/v1/auth/logout",
            None,
            json!({ "refreshToken": r_github_new }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        app.get("/api/v1/auth/me", Some(&a_github_new)).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.get("/api/v1/auth/me", Some(&a_github)).await.0,
        StatusCode::UNAUTHORIZED
    );
    // Unlinking methods later does not delete the account or its devices.
    assert_eq!(db::debug_count_rows(&pool, "users").await.unwrap(), 1);
}

// ---------------------------------------------------------------------------
// 8. Google remains an optional provider and shares the unified account model
// ---------------------------------------------------------------------------

#[sqlx::test]
async fn google_login_still_works_and_uses_the_same_account_model(pool: PgPool) {
    let (yandex, yandex_mock) = start_yandex_mock().await;
    let (github, _github_mock) = start_github_mock().await;
    let app = TestApp::start(
        pool.clone(),
        test_config(&yandex.base_url, &github.base_url),
    )
    .await;

    let (status, first) = app
        .post(
            "/api/v1/auth/google",
            None,
            json!({ "idToken": "alice-google-token" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let access = first["accessToken"].as_str().unwrap().to_string();
    let identities = app.identities(&access).await;
    assert_eq!(identities.len(), 1);
    assert_eq!(identities[0]["provider"], "google");
    assert_eq!(identities[0]["email"], "alice@example.com");

    // Repeat Google login reuses the same account.
    let (_, second) = app
        .post(
            "/api/v1/auth/google",
            None,
            json!({ "idToken": "alice-google-token" }),
        )
        .await;
    assert_eq!(second["user"]["id"], first["user"]["id"]);
    assert_eq!(db::debug_count_rows(&pool, "users").await.unwrap(), 1);

    // Yandex login whose email equals the Google account's email creates a
    // separate account (no automatic email merge) and leaves Google untouched.
    let yandex_auth = app.yandex_login(&yandex_mock, CLIENT_NONCE).await;
    assert_ne!(yandex_auth["user"]["id"], first["user"]["id"]);
    assert_eq!(db::debug_count_rows(&pool, "users").await.unwrap(), 2);

    // Google user can link Yandex explicitly with proof of ownership (OAuth).
    let yandex_access = yandex_auth["accessToken"].as_str().unwrap().to_string();
    let google_id = first["user"]["id"].as_str().unwrap().to_string();
    let (_, ticket_body) = app
        .oauth_link_ticket(
            "yandex",
            &access,
            "yandex-good-code",
            &yandex_mock.expected_challenge,
            CLIENT_NONCE,
        )
        .await;
    // The Yandex identity already belongs to the other account, so linking is
    // refused: a second Yandex identity cannot be added to another account.
    let (status, body) = app
        .link_exchange(
            &access,
            ticket_body["ticket"].as_str().unwrap(),
            Some(CLIENT_NONCE),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "identity_belongs_to_other_account");

    // Google identity can be unlinked only when another method exists.
    let (status, body) = app.unlink(&access, "google", true).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "last_login_method");

    // The other account still owns its Yandex identity.
    let (_, me_yandex) = app.get("/api/v1/auth/me", Some(&yandex_access)).await;
    assert_eq!(me_yandex["id"], yandex_auth["user"]["id"]);
    assert_ne!(me_yandex["id"], google_id);
    assert_eq!(
        db::debug_count_rows(&pool, "auth_identities")
            .await
            .unwrap(),
        2
    );
}

// ---------------------------------------------------------------------------
// 9. Rate limiting for OAuth / exchange endpoints (IP bucket)
// ---------------------------------------------------------------------------

#[sqlx::test]
async fn oauth_start_is_rate_limited_per_ip(pool: PgPool) {
    let (yandex, _) = start_yandex_mock().await;
    let (github, _) = start_github_mock().await;
    let mut config = test_config(&yandex.base_url, &github.base_url);
    config.rate_limit_enabled = true;
    let app = TestApp::start(pool, config).await;

    // 60 OAuth starts per minute per IP (shared bucket for configure/start/callback).
    for index in 0..60 {
        let (status, body) = app
            .oauth_start(
                "yandex",
                None,
                None,
                &format!("nonce-{index:04}-0123456789abcdef"),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "start {index}: {body}");
    }
    let (status, body) = app.oauth_start("yandex", None, None, CLIENT_NONCE).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["error"]["code"], "rate_limited");
}

// ---------------------------------------------------------------------------
// 10. Migration from a real 0.5.0 schema with existing Google users/devices
// ---------------------------------------------------------------------------

#[tokio::test]
async fn migration_060_preserves_legacy_google_users_devices_and_sessions() {
    use sqlx::postgres::PgPoolOptions;
    use uuid::Uuid;

    let base_url = std::env::var("DATABASE_URL")
        .expect("DATABASE_URL must be set for PostgreSQL integration tests");
    let admin = PgPoolOptions::new()
        .max_connections(2)
        .connect(&base_url)
        .await
        .expect("connect to admin database");
    let db_name = format!("zanshin_mig_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE \"{db_name}\""))
        .execute(&admin)
        .await
        .unwrap();

    let mut url = Url::parse(&base_url).unwrap();
    url.set_path(&format!("/{db_name}"));
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(url.as_str())
        .await
        .unwrap();

    // 1) Apply only the 0.5.0 migration, exactly as an existing deployment has it.
    sqlx::raw_sql(include_str!("../migrations/20261229000001_init.sql"))
        .execute(&pool)
        .await
        .unwrap();

    // 2) Insert representative 0.5.0 data: a Google user, a computer, its host
    // credential, a pairing code and an active refresh session.
    let user_id = Uuid::new_v4();
    let computer_id = Uuid::new_v4();
    let host_credential_id = Uuid::new_v4();
    let pairing_id = Uuid::new_v4();
    let refresh_id = Uuid::new_v4();
    let family_id = Uuid::new_v4();
    let legacy_refresh_plaintext = "legacy-refresh-token-0123456789abcdef";
    let refresh_hash = zanshin_backend::security::sha256_hex(legacy_refresh_plaintext);
    let pairing_hash = zanshin_backend::security::pairing_code_hash(
        "integration-test-pepper-0123456789",
        "ABCDEFGH",
    );

    sqlx::query(
        "INSERT INTO users (id, google_sub, email, name, picture_url) \
         VALUES ($1, 'legacy-google-sub', 'legacy@example.test', 'Legacy User', NULL)",
    )
    .bind(user_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO computers (id, owner_id, name, hostname, platform, is_online) \
         VALUES ($1, $2, 'Legacy PC', 'legacy-pc', 'windows', FALSE)",
    )
    .bind(computer_id)
    .bind(user_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO host_credentials (id, computer_id, token_hash) VALUES ($1, $2, $3)")
        .bind(host_credential_id)
        .bind(computer_id)
        .bind(zanshin_backend::security::sha256_hex("legacy-host-token"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO pairing_codes (id, user_id, code_hash, expires_at) \
         VALUES ($1, $2, $3, now() + interval '10 minutes')",
    )
    .bind(pairing_id)
    .bind(user_id)
    .bind(&pairing_hash)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO refresh_tokens (id, family_id, user_id, token_hash, expires_at) \
         VALUES ($1, $2, $3, $4, now() + interval '20 days')",
    )
    .bind(refresh_id)
    .bind(family_id)
    .bind(user_id)
    .bind(&refresh_hash)
    .execute(&pool)
    .await
    .unwrap();

    // 3) Apply the 0.6.0 and 0.7.0 migrations, exactly as `sqlx::migrate!` does
    // on startup, one after another on the existing database.
    sqlx::raw_sql(include_str!(
        "../migrations/20261230000001_multi_provider_auth.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/20261231000001_github_profile.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();

    // 4) Legacy rows are untouched and Google identity was backfilled.
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM users")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    let identity_user: Uuid = sqlx::query_scalar(
        "SELECT user_id FROM auth_identities WHERE provider = 'google' AND provider_subject = 'legacy-google-sub'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(identity_user, user_id);
    let (provider_email, email_verified): (Option<String>, bool) = sqlx::query_as(
        "SELECT provider_email, email_verified FROM auth_identities WHERE user_id = $1",
    )
    .bind(user_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(provider_email.as_deref(), Some("legacy@example.test"));
    assert!(email_verified);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM computers WHERE owner_id = $1")
            .bind(user_id)
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM host_credentials")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pairing_codes")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM refresh_tokens")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    // Non-Google accounts can now exist without a Google subject.
    let other_id = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, google_sub, email, name) VALUES ($1, NULL, '', 'NoMail')")
        .bind(other_id)
        .execute(&pool)
        .await
        .unwrap();
    // Second NULL google_sub also works because NULLs are distinct in UNIQUE.
    let third_id = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, google_sub, email, name) VALUES ($1, NULL, '', 'NoMail2')")
        .bind(third_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM users WHERE id IN ($1, $2)")
        .bind(other_id)
        .bind(third_id)
        .execute(&pool)
        .await
        .unwrap();

    // 5) Existing refresh session keeps working through the 0.6.0 API and the
    // Google account keeps its devices. A fresh 0.6.0 login via Google resolves
    // to the same migrated user instead of creating a duplicate.
    let (yandex, _) = start_yandex_mock().await;
    let (github, _) = start_github_mock().await;
    let app = TestApp::start(
        pool.clone(),
        test_config(&yandex.base_url, &github.base_url),
    )
    .await;

    let (status, refreshed) = app
        .post(
            "/api/v1/auth/refresh",
            None,
            json!({ "refreshToken": legacy_refresh_plaintext }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{refreshed}");
    assert_eq!(refreshed["user"]["id"], user_id.to_string());
    // 0.7.0: a legacy session has no stored provider and falls back to the
    // account's first linked identity (Google), so the client still shows the
    // right badge/auth source and no GitHub handle.
    assert_eq!(refreshed["user"]["authProvider"], "google");
    assert!(refreshed["user"]["githubUsername"].is_null());
    let new_refresh = refreshed["refreshToken"].as_str().unwrap();
    assert_ne!(new_refresh, legacy_refresh_plaintext);
    let access = refreshed["accessToken"].as_str().unwrap().to_string();
    // The rotated token now stores the resolved provider, so later refreshes
    // and `/auth/me` keep reporting Google even if more identities are linked.
    let stored_provider: Option<String> =
        sqlx::query_scalar("SELECT auth_provider FROM refresh_tokens WHERE token_hash = $1")
            .bind(zanshin_backend::security::sha256_hex(new_refresh))
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored_provider.as_deref(), Some("google"));
    let (status, me) = app.get("/api/v1/auth/me", Some(&access)).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["authProvider"], "google");

    let (status, computers) = app.get("/api/v1/computers", Some(&access)).await;
    assert_eq!(status, StatusCode::OK, "{computers}");
    let list = computers.as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["id"], computer_id.to_string());
    assert_eq!(list[0]["name"], "Legacy PC");

    let identities = app.identities(&access).await;
    assert_eq!(identities.len(), 1);
    assert_eq!(identities[0]["provider"], "google");

    // Legacy host credential still authenticates the migrated computer.
    let response = app
        .http
        .get(app.url("/api/v1/host/me"))
        .bearer_auth("legacy-host-token")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    // Fresh 0.6.0 Google login resolves to the migrated user (no duplicate).
    let (status, google_auth) = app
        .post(
            "/api/v1/auth/google",
            None,
            json!({ "idToken": "legacy-google-token" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{google_auth}");
    assert_eq!(google_auth["user"]["id"], user_id.to_string());
    assert_eq!(google_auth["user"]["authProvider"], "google");
    assert!(google_auth["user"]["githubUsername"].is_null());
    assert_eq!(db::debug_count_rows(&pool, "users").await.unwrap(), 1);
    assert_eq!(
        db::debug_count_rows(&pool, "auth_identities")
            .await
            .unwrap(),
        1
    );

    // Cleanup the temporary database.
    pool.close().await;
    sqlx::query(&format!("DROP DATABASE \"{db_name}\" WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}
