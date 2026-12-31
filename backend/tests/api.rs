use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use sqlx::PgPool;
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use zanshin_backend::config::Config;
use zanshin_backend::db;
use zanshin_backend::error::AppError;
use zanshin_backend::google::{GoogleIdentity, GoogleTokenVerifier};
use zanshin_backend::maintenance::spawn_host_sweeper;
use zanshin_backend::security::{normalize_pairing_code, pairing_code_hash};
use zanshin_backend::{build_router, AppState};

type ClientWs = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Test double for Google's token endpoint verification. It only recognises two
/// fixed test tokens; real signature/issuer/audience/expiry checks are covered by
/// tests/google_verifier.rs against a real RS256 verifier and a local JWKS server.
struct FakeGoogleVerifier;

#[async_trait]
impl GoogleTokenVerifier for FakeGoogleVerifier {
    async fn verify(&self, id_token: &str) -> Result<GoogleIdentity, AppError> {
        let (sub, email, name) = match id_token {
            "alice-google-token" => ("google-sub-alice", "alice@example.com", "Alice"),
            "bob-google-token" => ("google-sub-bob", "bob@example.com", "Bob"),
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

fn test_config() -> Config {
    Config {
        database_url: String::new(),
        database_max_connections: 5,
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        jwt_secret: "integration-test-jwt-secret-0123456789abcdef".to_string(),
        access_token_ttl: Duration::from_secs(900),
        refresh_token_ttl: Duration::from_secs(86_400),
        pairing_code_ttl: Duration::from_secs(600),
        pairing_code_pepper: "integration-test-pepper-0123456789".to_string(),
        host_offline_after: Duration::from_secs(5),
        host_sweep_interval: Duration::from_secs(1),
        host_heartbeat_interval: Duration::from_secs(1),
        google_client_ids: vec!["test-client-id.apps.googleusercontent.com".to_string()],
        google_jwks_uri: "https://www.googleapis.com/oauth2/v3/certs".to_string(),
        max_devices_per_user: 10,
        rate_limit_enabled: false,
        yandex: None,
        github: None,
        smtp: None,
        auth_app_redirect_uri: "zanshindesk://auth/callback".to_string(),
        oauth_flow_ttl: Duration::from_secs(600),
        auth_exchange_ttl: Duration::from_secs(120),
        email_code_ttl: Duration::from_secs(600),
        email_code_cooldown: Duration::from_secs(60),
        email_code_max_attempts: 5,
        email_codes_per_email: 20,
        stream: zanshin_backend::config::StreamConfig {
            stun_urls: vec!["stun:stun.test:3478".to_string()],
            turn_urls: Vec::new(),
            turn_username: None,
            turn_credential: None,
        },
    }
}

struct TestApp {
    addr: SocketAddr,
    http: Client,
    state: AppState,
    sweeper: JoinHandle<()>,
}

impl Drop for TestApp {
    fn drop(&mut self) {
        self.sweeper.abort();
    }
}

impl TestApp {
    async fn start(pool: PgPool, config: Config) -> Self {
        let state = AppState::new(pool, config, Arc::new(FakeGoogleVerifier));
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
        let http = Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        Self {
            addr,
            http,
            state,
            sweeper,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    fn ws_url(&self, path: &str) -> String {
        format!("ws://{}{}", self.addr, path)
    }

    async fn post(&self, path: &str, token: Option<&str>, body: Value) -> (StatusCode, Value) {
        let mut request = self.http.post(self.url(path)).json(&body);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        let value = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        };
        (status, value)
    }

    async fn get(&self, path: &str, token: &str) -> (StatusCode, Value) {
        let response = self
            .http
            .get(self.url(path))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        let value = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        };
        (status, value)
    }

    async fn delete(&self, path: &str, token: &str) -> (StatusCode, Value) {
        let response = self
            .http
            .delete(self.url(path))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        let value = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        };
        (status, value)
    }

    async fn login(&self, id_token: &str) -> Value {
        let (status, body) = self
            .post("/api/v1/auth/google", None, json!({ "idToken": id_token }))
            .await;
        assert_eq!(status, StatusCode::OK, "login failed: {body}");
        body
    }

    async fn create_pairing_code(&self, access_token: &str) -> Value {
        let (status, body) = self
            .post("/api/v1/pairing-codes", Some(access_token), json!({}))
            .await;
        assert_eq!(status, StatusCode::CREATED, "create code failed: {body}");
        body
    }

    async fn create_pairing_code_with_device(
        &self,
        access_token: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        self.post("/api/v1/pairing-codes", Some(access_token), body)
            .await
    }

    async fn register_host(&self, pairing_code: &str, hostname: &str) -> (StatusCode, Value) {
        self.post(
            "/api/v1/hosts/register",
            None,
            json!({
                "pairingCode": pairing_code,
                "hostname": hostname,
                "platform": "windows",
                "name": hostname,
                "publicKey": "test-public-key-placeholder-0123456789"
            }),
        )
        .await
    }
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

async fn connect_ws(url: &str, token: &str) -> ClientWs {
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("Authorization", bearer(token).parse().unwrap());
    let (ws, response) = connect_async(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    ws
}

async fn next_ws_json(ws: &mut ClientWs) -> Value {
    loop {
        let message = timeout(Duration::from_secs(4), ws.next())
            .await
            .expect("timed out waiting for WebSocket message")
            .expect("WebSocket stream ended")
            .expect("WebSocket error");
        match message {
            WsMessage::Text(text) => return serde_json::from_str(&text).unwrap(),
            WsMessage::Ping(_) | WsMessage::Pong(_) => continue,
            WsMessage::Close(frame) => panic!("unexpected WebSocket close: {frame:?}"),
            _ => continue,
        }
    }
}

async fn next_devices(ws: &mut ClientWs) -> Vec<Value> {
    loop {
        let value = next_ws_json(ws).await;
        if let Ok(list) = serde_json::from_value::<Vec<Value>>(value) {
            return list;
        }
    }
}

async fn wait_for_devices<F>(ws: &mut ClientWs, predicate: F) -> Vec<Value>
where
    F: Fn(&[Value]) -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for matching devices update"
        );
        let list = timeout(remaining, next_devices(ws))
            .await
            .expect("timed out waiting for devices update");
        if predicate(&list) {
            return list;
        }
    }
}

#[sqlx::test]
async fn auth_rotates_refresh_tokens_detects_replay_and_revokes_on_logout(pool: PgPool) {
    let app = TestApp::start(pool.clone(), test_config()).await;

    // Google identity is upserted by verified `sub`: signing in twice keeps one user.
    let first = app.login("alice-google-token").await;
    let second = app.login("alice-google-token").await;
    assert_eq!(first["user"]["id"], second["user"]["id"]);
    assert_eq!(first["user"]["email"], "alice@example.com");
    assert!(first.get("accessToken").is_some());
    assert!(first.get("refreshToken").is_some());
    assert_eq!(db::debug_count_rows(&pool, "users").await.unwrap(), 1);

    // A client-supplied accountId in the body is ignored; auth comes from Google token.
    let (spoof_status, spoof) = app
        .post(
            "/api/v1/auth/google",
            None,
            json!({ "idToken": "alice-google-token", "accountId": "00000000-0000-0000-0000-000000000000" }),
        )
        .await;
    assert_eq!(spoof_status, StatusCode::OK);
    assert_eq!(spoof["user"]["id"], first["user"]["id"]);

    let old_access = first["accessToken"].as_str().unwrap();
    let old_refresh = first["refreshToken"].as_str().unwrap();
    let (status, refreshed) = app
        .post(
            "/api/v1/auth/refresh",
            None,
            json!({ "refreshToken": old_refresh }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{refreshed}");
    let new_access = refreshed["accessToken"].as_str().unwrap();
    let new_refresh = refreshed["refreshToken"].as_str().unwrap();
    assert_ne!(old_refresh, new_refresh);

    // Reusing a rotated refresh token revokes the whole family.
    let (status, replay) = app
        .post(
            "/api/v1/auth/refresh",
            None,
            json!({ "refreshToken": old_refresh }),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(replay["error"]["code"], "refresh_token_reused");

    let (status, revoked) = app.get("/api/v1/computers", new_access).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(revoked["error"]["code"], "session_revoked");
    let (status, _) = app
        .post(
            "/api/v1/auth/refresh",
            None,
            json!({ "refreshToken": new_refresh }),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Logout also revokes access immediately, not only when the JWT expires.
    let bob = app.login("bob-google-token").await;
    let bob_access = bob["accessToken"].as_str().unwrap();
    let bob_refresh = bob["refreshToken"].as_str().unwrap();
    assert_eq!(
        app.get("/api/v1/auth/me", bob_access).await.0,
        StatusCode::OK
    );
    let (status, _) = app
        .post(
            "/api/v1/auth/logout",
            None,
            json!({ "refreshToken": bob_refresh }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        app.get("/api/v1/auth/me", bob_access).await.0,
        StatusCode::UNAUTHORIZED
    );

    // Missing or invalid bearer tokens never reach protected handlers.
    let response = app
        .http
        .get(app.url("/api/v1/computers"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let (status, _) = app.get("/api/v1/computers", "not-a-jwt").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Keep old_access referenced to document that refresh rotation does not invalidate
    // an unexpired family access token; logout/replay is what revokes the family.
    let _ = old_access;
}

#[sqlx::test]
async fn users_only_see_and_delete_their_own_computers(pool: PgPool) {
    let app = TestApp::start(pool, test_config()).await;

    let alice = app.login("alice-google-token").await;
    let bob = app.login("bob-google-token").await;
    let alice_access = alice["accessToken"].as_str().unwrap();
    let bob_access = bob["accessToken"].as_str().unwrap();
    let alice_id = alice["user"]["id"].as_str().unwrap();

    // Alice registers her PC.
    let code = app.create_pairing_code(alice_access).await;
    let (status, registered) = app
        .register_host(code["code"].as_str().unwrap(), "alice-home-pc")
        .await;
    assert_eq!(status, StatusCode::CREATED, "{registered}");
    let pc_id = registered["computer"]["id"].as_str().unwrap().to_string();
    assert_eq!(registered["computer"]["accountId"], alice_id);
    assert_eq!(registered["computer"]["isOnline"], false);
    assert!(registered["hostToken"].as_str().unwrap().len() >= 32);

    // Alice sees her computer with the exact shared API model.
    let (status, alice_list) = app.get("/api/v1/computers", alice_access).await;
    assert_eq!(status, StatusCode::OK);
    let alice_list = alice_list.as_array().unwrap();
    assert_eq!(alice_list.len(), 1);
    assert_eq!(alice_list[0]["id"], pc_id);
    assert_eq!(alice_list[0]["name"], "alice-home-pc");
    assert_eq!(alice_list[0]["platform"], "windows");
    assert!(alice_list[0]["createdAt"].as_i64().unwrap() > 0);
    assert!(alice_list[0]["lastConnectedAt"].is_null());

    // Bob cannot see Alice's computer or reach it by trying an accountId filter.
    let (status, bob_list) = app.get("/api/v1/computers", bob_access).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bob_list, json!([]));
    let (status, spoofed) = app
        .get(
            &format!("/api/v1/computers?accountId={alice_id}"),
            bob_access,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(spoofed, json!([]));

    // Bob cannot delete Alice's computer, including by guessing its UUID.
    let (status, body) = app
        .delete(&format!("/api/v1/computers/{pc_id}"), bob_access)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "device_not_found");
    let (_, still_there) = app.get("/api/v1/computers", alice_access).await;
    assert_eq!(still_there.as_array().unwrap().len(), 1);

    // Bob's own device is visible only to Bob.
    let bob_code = app.create_pairing_code(bob_access).await;
    let (status, bob_registered) = app
        .register_host(bob_code["code"].as_str().unwrap(), "bob-laptop")
        .await;
    assert_eq!(status, StatusCode::CREATED, "{bob_registered}");
    let bob_pc_id = bob_registered["computer"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let bob_host_token = bob_registered["hostToken"].as_str().unwrap().to_string();

    let (_, alice_list) = app.get("/api/v1/computers", alice_access).await;
    assert_eq!(alice_list.as_array().unwrap().len(), 1);
    assert_eq!(alice_list[0]["id"], pc_id);

    let (_, bob_list) = app.get("/api/v1/computers", bob_access).await;
    let bob_list = bob_list.as_array().unwrap();
    assert_eq!(bob_list.len(), 1);
    assert_eq!(bob_list[0]["id"], bob_pc_id);

    // The owner can delete their own device; its host credential dies with it.
    let (status, _) = app
        .delete(&format!("/api/v1/computers/{bob_pc_id}"), bob_access)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, bob_list) = app.get("/api/v1/computers", bob_access).await;
    assert_eq!(bob_list, json!([]));
    let response = app
        .http
        .get(app.url("/api/v1/host/me"))
        .bearer_auth(&bob_host_token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // Alice's device is untouched by Bob's deletion.
    let (_, alice_list) = app.get("/api/v1/computers", alice_access).await;
    assert_eq!(alice_list.as_array().unwrap().len(), 1);
}

#[sqlx::test]
async fn pairing_codes_are_single_use_expire_and_are_replaced(pool: PgPool) {
    let app = TestApp::start(pool.clone(), test_config()).await;
    let alice = app.login("alice-google-token").await;
    let access = alice["accessToken"].as_str().unwrap();

    // First code: validate, redeem, then reject reuse.
    let code = app.create_pairing_code(access).await;
    let formatted = code["code"].as_str().unwrap().to_string();
    assert!(code["expiresAt"].as_i64().unwrap() > chrono::Utc::now().timestamp_millis());
    let (_, validation) = app
        .post(
            "/api/v1/pairing-codes/validate",
            None,
            json!({ "code": formatted.to_lowercase() }),
        )
        .await;
    assert_eq!(validation["valid"], true);

    let (status, registered) = app.register_host(&formatted, "first-pc").await;
    assert_eq!(status, StatusCode::CREATED, "{registered}");

    let (_, validation) = app
        .post(
            "/api/v1/pairing-codes/validate",
            None,
            json!({ "code": formatted }),
        )
        .await;
    assert_eq!(validation["valid"], false);

    let (status, reused) = app.register_host(&formatted, "second-pc").await;
    assert_eq!(status, StatusCode::CONFLICT, "{reused}");
    assert_eq!(reused["error"]["code"], "pairing_code_used");

    // New code invalidates the previous unused one (only one active code per user).
    let older = app.create_pairing_code(access).await;
    let newer = app.create_pairing_code(access).await;
    let (_, validation) = app
        .post(
            "/api/v1/pairing-codes/validate",
            None,
            json!({ "code": older["code"].as_str().unwrap() }),
        )
        .await;
    assert_eq!(validation["valid"], false);
    let (_, validation) = app
        .post(
            "/api/v1/pairing-codes/validate",
            None,
            json!({ "code": newer["code"].as_str().unwrap() }),
        )
        .await;
    assert_eq!(validation["valid"], true);

    // Force the newer code to be expired in the database and verify both endpoints.
    let normalized = normalize_pairing_code(newer["code"].as_str().unwrap()).unwrap();
    let hash = pairing_code_hash(&app.state.config.pairing_code_pepper, &normalized);
    sqlx::query(
        "UPDATE pairing_codes SET expires_at = now() - interval '1 second' WHERE code_hash = $1",
    )
    .bind(&hash)
    .execute(&pool)
    .await
    .unwrap();

    let (_, validation) = app
        .post(
            "/api/v1/pairing-codes/validate",
            None,
            json!({ "code": newer["code"].as_str().unwrap() }),
        )
        .await;
    assert_eq!(validation["valid"], false);
    let (status, expired) = app
        .register_host(newer["code"].as_str().unwrap(), "late-pc")
        .await;
    assert_eq!(status, StatusCode::GONE, "{expired}");
    assert_eq!(expired["error"]["code"], "pairing_code_expired");

    // Plaintext codes must never be stored in the database.
    let stored_hashes: Vec<String> = sqlx::query_scalar("SELECT code_hash FROM pairing_codes")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(stored_hashes.iter().all(|stored| stored.len() == 64));
    assert!(!stored_hashes.iter().any(|stored| stored == &normalized));

    // Malformed codes are rejected as validation errors, not database errors.
    let (status, bad) = app.register_host("NOT-A-CODE", "bad-pc").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    assert_eq!(bad["error"]["code"], "invalid_pairing_code");
    let (_, unknown) = app
        .post(
            "/api/v1/pairing-codes/validate",
            None,
            json!({ "code": "ZZZZ-ZZZZ" }),
        )
        .await;
    assert_eq!(unknown["valid"], false);
}

#[sqlx::test]
async fn host_can_unlink_itself_and_its_token_stops_working(pool: PgPool) {
    let app = TestApp::start(pool, test_config()).await;
    let alice = app.login("alice-google-token").await;
    let access = alice["accessToken"].as_str().unwrap();
    let code = app.create_pairing_code(access).await;
    let (status, host) = app
        .register_host(code["code"].as_str().unwrap(), "desk")
        .await;
    assert_eq!(status, StatusCode::CREATED, "{host}");
    let host_token = host["hostToken"].as_str().unwrap();

    let (status, _) = app.delete("/api/v1/host/me", host_token).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, list) = app.get("/api/v1/computers", access).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list, json!([]));
    let (status, body) = app.get("/api/v1/host/me", host_token).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "invalid_host_token");
}

fn device<'a>(list: &'a [Value], id: &str) -> &'a Value {
    list.iter()
        .find(|pc| pc["id"] == id)
        .expect("device missing from list")
}

#[sqlx::test]
async fn host_ws_presence_online_offline_disconnect_and_reconnect(pool: PgPool) {
    let app = TestApp::start(pool, test_config()).await;
    let alice = app.login("alice-google-token").await;
    let access = alice["accessToken"].as_str().unwrap().to_string();

    let code = app.create_pairing_code(&access).await;
    let (_, registered) = app
        .register_host(code["code"].as_str().unwrap(), "presence-pc")
        .await;
    let pc_id = registered["computer"]["id"].as_str().unwrap().to_string();
    let host_token = registered["hostToken"].as_str().unwrap().to_string();

    // Android observes its own list over WebSocket.
    let mut android_ws = connect_ws(&app.ws_url("/api/v1/devices/ws"), &access).await;
    let initial = next_devices(&mut android_ws).await;
    assert_eq!(device(&initial, &pc_id)["isOnline"], false);

    // Host connects -> Online transition is pushed to Android.
    let mut host_ws = connect_ws(&app.ws_url("/api/v1/host/ws"), &host_token).await;
    let connected = next_ws_json(&mut host_ws).await;
    assert_eq!(connected["type"], "connected");
    assert_eq!(connected["computerId"], pc_id);

    let online = wait_for_devices(&mut android_ws, |list| {
        device(list, &pc_id)["isOnline"] == true
    })
    .await;
    let pc = device(&online, &pc_id);
    assert!(pc["lastSeen"].as_i64().is_some());
    let first_connected_at = pc["lastConnectedAt"].as_i64().unwrap();
    assert!(first_connected_at > 0);

    // Application-level ping/pong refreshes liveness.
    tokio::time::sleep(Duration::from_millis(20)).await;
    host_ws
        .send(WsMessage::Text(json!({ "type": "ping" }).to_string()))
        .await
        .unwrap();
    let pong = next_ws_json(&mut host_ws).await;
    assert_eq!(pong["type"], "pong");
    tokio::time::sleep(Duration::from_millis(20)).await;
    let (_, me) = app.get_host("/api/v1/host/me", &host_token).await;
    assert_eq!(me["isOnline"], true);
    assert!(me["lastSeen"].as_i64().unwrap() >= pc["lastSeen"].as_i64().unwrap());

    // Abrupt TCP drop (no close frame, no /host/disconnect) is detected.
    drop(host_ws);
    let offline = wait_for_devices(&mut android_ws, |list| {
        device(list, &pc_id)["isOnline"] == false
    })
    .await;
    assert!(device(&offline, &pc_id)["lastConnectedAt"]
        .as_i64()
        .is_some());

    // Reconnecting the Host marks it Online again and records the new connection time.
    let mut host_ws = connect_ws(&app.ws_url("/api/v1/host/ws"), &host_token).await;
    assert_eq!(next_ws_json(&mut host_ws).await["type"], "connected");
    let online_again = wait_for_devices(&mut android_ws, |list| {
        device(list, &pc_id)["isOnline"] == true
    })
    .await;
    let last_connected_at = device(&online_again, &pc_id)["lastConnectedAt"]
        .as_i64()
        .unwrap();
    assert!(last_connected_at >= first_connected_at);

    // Periodic server ping asks the Host to prove it is still alive.
    let server_ping = next_ws_json(&mut host_ws).await;
    assert_eq!(server_ping["type"], "ping");
    host_ws
        .send(WsMessage::Text(json!({ "type": "ping" }).to_string()))
        .await
        .unwrap();
    // Drain until pong because a server ping may already be queued.
    let mut saw_pong = false;
    for _ in 0..4 {
        let message = next_ws_json(&mut host_ws).await;
        if message["type"] == "pong" {
            saw_pong = true;
            break;
        }
    }
    assert!(saw_pong, "host did not receive pong");

    // Explicit graceful disconnect via REST closes the socket and pushes Offline.
    let response = app
        .http
        .post(app.url("/api/v1/host/disconnect"))
        .bearer_auth(&host_token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let offline = wait_for_devices(&mut android_ws, |list| {
        device(list, &pc_id)["isOnline"] == false
    })
    .await;
    assert!(device(&offline, &pc_id)["lastSeen"].as_i64().is_some());
    let (_, me) = app.get_host("/api/v1/host/me", &host_token).await;
    assert_eq!(me["isOnline"], false);
    // The kicked host socket is closed by the server.
    let closed = timeout(Duration::from_secs(3), async {
        loop {
            match host_ws.next().await {
                Some(Ok(WsMessage::Close(_))) | None => break,
                Some(Err(_)) => break,
                _ => continue,
            }
        }
    })
    .await;
    assert!(
        closed.is_ok(),
        "host socket was not closed after /host/disconnect"
    );

    // REST heartbeat is an alternative for minimal hosts and updates status too.
    let (status, heartbeat) = app
        .post("/api/v1/host/heartbeat", Some(&host_token), json!({}))
        .await;
    assert_eq!(status, StatusCode::OK, "{heartbeat}");
    assert_eq!(heartbeat["computer"]["isOnline"], true);
    let _ = wait_for_devices(&mut android_ws, |list| {
        device(list, &pc_id)["isOnline"] == true
    })
    .await;

    let (status, stopped) = app
        .post(
            "/api/v1/host/heartbeat",
            Some(&host_token),
            json!({ "online": false }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    assert_eq!(stopped["computer"]["isOnline"], false);
    let _ = wait_for_devices(&mut android_ws, |list| {
        device(list, &pc_id)["isOnline"] == false
    })
    .await;
}

#[sqlx::test]
async fn stale_host_sweeper_detects_lost_heartbeats_without_tcp_close(pool: PgPool) {
    let mut config = test_config();
    config.host_offline_after = Duration::from_millis(300);
    config.host_sweep_interval = Duration::from_millis(50);
    config.host_heartbeat_interval = Duration::from_millis(50);
    let app = TestApp::start(pool, config).await;

    let alice = app.login("alice-google-token").await;
    let access = alice["accessToken"].as_str().unwrap().to_string();
    let code = app.create_pairing_code(&access).await;
    let (_, registered) = app
        .register_host(code["code"].as_str().unwrap(), "stale-pc")
        .await;
    let pc_id = registered["computer"]["id"].as_str().unwrap().to_string();
    let host_token = registered["hostToken"].as_str().unwrap().to_string();

    let mut android_ws = connect_ws(&app.ws_url("/api/v1/devices/ws"), &access).await;
    let _ = next_devices(&mut android_ws).await;

    // The TCP connection stays open but the host sends nothing (half-open link).
    let mut host_ws = connect_ws(&app.ws_url("/api/v1/host/ws"), &host_token).await;
    assert_eq!(next_ws_json(&mut host_ws).await["type"], "connected");
    let _ = wait_for_devices(&mut android_ws, |list| {
        device(list, &pc_id)["isOnline"] == true
    })
    .await;

    let offline = wait_for_devices(&mut android_ws, |list| {
        device(list, &pc_id)["isOnline"] == false
    })
    .await;
    assert!(device(&offline, &pc_id)["lastSeen"].as_i64().is_some());

    // Sending a heartbeat over the same still-open socket restores Online.
    host_ws
        .send(WsMessage::Text(json!({ "type": "ping" }).to_string()))
        .await
        .unwrap();
    let _ = wait_for_devices(&mut android_ws, |list| {
        device(list, &pc_id)["isOnline"] == true
    })
    .await;
}

#[sqlx::test]
async fn pairing_code_guessing_is_rate_limited(pool: PgPool) {
    let mut config = test_config();
    config.rate_limit_enabled = true;
    let app = TestApp::start(pool, config).await;

    // 20 attempts per 10 minutes are allowed for /pairing-codes/validate.
    for attempt in 0..20 {
        let (status, _) = app
            .post(
                "/api/v1/pairing-codes/validate",
                None,
                json!({ "code": format!("ABCD-EFG{attempt}") }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "attempt {attempt}");
    }
    let (status, body) = app
        .post(
            "/api/v1/pairing-codes/validate",
            None,
            json!({ "code": "ZZZZ-ZZZZ" }),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["error"]["code"], "rate_limited");
}

trait HostGet {
    async fn get_host(&self, path: &str, host_token: &str) -> (StatusCode, Value);
}

impl HostGet for TestApp {
    async fn get_host(&self, path: &str, host_token: &str) -> (StatusCode, Value) {
        let response = self
            .http
            .get(self.url(path))
            .bearer_auth(host_token)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let value: Value = response.json().await.unwrap_or(Value::Null);
        (status, value)
    }
}

#[sqlx::test]
async fn pairing_code_stores_and_exposes_safe_client_device_info(pool: PgPool) {
    let app = TestApp::start(pool, test_config()).await;
    let alice = app.login("alice-google-token").await;
    let access = alice["accessToken"].as_str().unwrap();

    // 0.7.1 Android client sends safe device info with the pairing code.
    let (status, code) = app
        .create_pairing_code_with_device(
            access,
            json!({
                "clientDevice": {
                    "name": "Vivo X300",
                    "model": "vivo X300",
                    "platform": "Android",
                    "osVersion": "Android 16",
                    // Unknown fields must be ignored and never persisted.
                    "ip": "203.0.113.7",
                    "serial": "SN-SECRET-123",
                    "manufacturer": "vivo"
                }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{code}");
    let pairing_code = code["code"].as_str().unwrap();
    // The code response itself only contains the code and expiry, no device echo.
    assert!(code.get("clientDevice").is_none());

    let (status, host) = app.register_host(pairing_code, "desk-1").await;
    assert_eq!(status, StatusCode::CREATED, "{host}");
    let host_token = host["hostToken"].as_str().unwrap().to_string();
    let computer_id = host["computer"]["id"].as_str().unwrap().to_string();

    // The registering Host receives its computer info without any tokens beyond
    // the one-time hostToken issued to it, and never any refresh/access tokens.
    assert_eq!(host["computer"]["clientDeviceName"], "Vivo X300");
    assert_eq!(host["computer"]["clientDeviceModel"], "vivo X300");
    // Platform token is lowercased by validation.
    assert_eq!(host["computer"]["clientDevicePlatform"], "android");
    assert_eq!(host["computer"]["clientDeviceOsVersion"], "Android 16");
    assert!(host["computer"]["clientLastActiveAt"].as_i64().is_some());
    assert!(host.get("accessToken").is_none());
    assert!(host.get("refreshToken").is_none());
    assert!(host["computer"].get("hostToken").is_none());
    assert!(host["computer"].get("ip").is_none());
    assert!(host["computer"].get("serial").is_none());
    assert!(host["computer"].get("manufacturer").is_none());

    // The account's Android device list shows the same computer with device info.
    let (status, list) = app.get("/api/v1/computers", access).await;
    assert_eq!(status, StatusCode::OK);
    let listed = &list.as_array().unwrap()[0];
    assert_eq!(listed["id"], computer_id.as_str());
    assert_eq!(listed["clientDeviceName"], "Vivo X300");
    assert_eq!(listed["clientDevicePlatform"], "android");
    assert!(listed.get("refreshToken").is_none());
    assert!(listed.get("accessToken").is_none());
    assert!(listed.get("hostToken").is_none());

    // `/api/v1/host/me` returns only the Host's own computer and stays in sync.
    let (status, me) = app.get_host("/api/v1/host/me", &host_token).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["id"], computer_id.as_str());
    assert_eq!(me["clientDeviceName"], "Vivo X300");
    assert_eq!(me["clientDevicePlatform"], "android");

    // Another account's pairing request and computer list never see Alice's data.
    let bob = app.login("bob-google-token").await;
    let bob_access = bob["accessToken"].as_str().unwrap();
    let (_, bob_list) = app.get("/api/v1/computers", bob_access).await;
    assert_eq!(bob_list, json!([]));

    // Stored row contains only the four allow-listed fields; unknown keys and
    // token-like strings were never written.
    let row: (Option<String>, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT client_device_name, client_device_model, client_device_platform, client_device_os_version
         FROM computers WHERE id = $1",
    )
    .bind(uuid::Uuid::parse_str(&computer_id).unwrap())
    .fetch_one(&app.state.pool)
    .await
    .unwrap();
    assert_eq!(row.0.as_deref(), Some("Vivo X300"));
    assert_eq!(row.1.as_deref(), Some("vivo X300"));
    assert_eq!(row.2.as_deref(), Some("android"));
    assert_eq!(row.3.as_deref(), Some("Android 16"));
}

#[sqlx::test]
async fn pairing_code_device_info_is_optional_and_validated(pool: PgPool) {
    let app = TestApp::start(pool, test_config()).await;
    let alice = app.login("alice-google-token").await;
    let access = alice["accessToken"].as_str().unwrap();

    // 0.7.0 compatibility: `{}` keeps working and leaves device info empty.
    let code = app.create_pairing_code(access).await;
    let (status, host) = app
        .register_host(code["code"].as_str().unwrap(), "old-host")
        .await;
    assert_eq!(status, StatusCode::CREATED, "{host}");
    assert!(host["computer"]["clientDeviceName"].is_null());
    assert!(host["computer"]["clientDevicePlatform"].is_null());
    // A legacy 0.7.0 pairing records when the computer was paired, even without
    // device fields; only the device name/model/platform/osVersion stay NULL.
    assert!(host["computer"]["clientLastActiveAt"].as_i64().is_some());

    // Empty `clientDevice` object is treated as absent.
    let (status, code) = app
        .create_pairing_code_with_device(access, json!({ "clientDevice": {} }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{code}");
    let (status, host) = app
        .register_host(code["code"].as_str().unwrap(), "old-host-2")
        .await;
    assert_eq!(status, StatusCode::CREATED, "{host}");
    assert!(host["computer"]["clientDeviceName"].is_null());

    // Invalid device values are rejected with a stable error code.
    let (status, body) = app
        .create_pairing_code_with_device(access, json!({ "clientDevice": { "name": "bad\nname" } }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_client_device");

    let (status, body) = app
        .create_pairing_code_with_device(
            access,
            json!({ "clientDevice": { "platform": "android; DROP TABLE computers" } }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_client_device");

    // Too long fields are rejected.
    let (status, body) = app
        .create_pairing_code_with_device(
            access,
            json!({ "clientDevice": { "model": "x".repeat(81) } }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_client_device");

    // Malformed JSON is rejected, not silently ignored.
    let response = app
        .http
        .post(app.url("/api/v1/pairing-codes"))
        .bearer_auth(access)
        .header("content-type", "application/json")
        .body("{not json")
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_json");

    // ...and no pairing code rows were created for the rejected requests.
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM pairing_codes")
        .fetch_one(&app.state.pool)
        .await
        .unwrap();
    assert_eq!(count, 2);
}

#[sqlx::test]
async fn re_pairing_refreshes_device_info_and_activity_time(pool: PgPool) {
    let app = TestApp::start(pool, test_config()).await;
    let alice = app.login("alice-google-token").await;
    let access = alice["accessToken"].as_str().unwrap();

    let (_, first) = app
        .create_pairing_code_with_device(
            access,
            json!({ "clientDevice": {
                "name": "Vivo X300",
                "model": "vivo X300",
                "platform": "android",
                "osVersion": "Android 16"
            } }),
        )
        .await;
    let (status, host) = app
        .register_host(first["code"].as_str().unwrap(), "desk-1")
        .await;
    assert_eq!(status, StatusCode::CREATED, "{host}");
    let host_token = host["hostToken"].as_str().unwrap().to_string();
    let computer_id = host["computer"]["id"].as_str().unwrap().to_string();
    let first_active = host["computer"]["clientLastActiveAt"].as_i64().unwrap();

    // Force the timestamp into the past so the refresh is observable.
    sqlx::query(
        "UPDATE computers SET client_last_active_at = now() - interval '1 hour' WHERE id = $1",
    )
    .bind(uuid::Uuid::parse_str(&computer_id).unwrap())
    .execute(&app.state.pool)
    .await
    .unwrap();

    // Re-pairing from an updated Android client refreshes the device name/model
    // and the last-activity timestamp for the account's computers.
    let (status, second) = app
        .create_pairing_code_with_device(
            access,
            json!({ "clientDevice": {
                "name": "Vivo X300 Pro",
                "model": "vivo X300 Pro",
                "platform": "android",
                "osVersion": "Android 17"
            } }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{second}");

    let (status, me) = app.get_host("/api/v1/host/me", &host_token).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["clientDeviceName"], "Vivo X300 Pro");
    assert_eq!(me["clientDeviceModel"], "vivo X300 Pro");
    assert_eq!(me["clientDeviceOsVersion"], "Android 17");
    let refreshed_active = me["clientLastActiveAt"].as_i64().unwrap();
    assert!(
        refreshed_active >= first_active,
        "activity timestamp should not go backwards"
    );
    let now_ms = chrono::Utc::now().timestamp_millis();
    assert!(
        (now_ms - refreshed_active).abs() < 60_000,
        "activity timestamp should be refreshed to ~now"
    );

    // Re-pairing a second computer with the same code body works and keeps the
    // first computer's fields until it is refreshed by the next code.
    let (status, host_two) = app
        .register_host(second["code"].as_str().unwrap(), "desk-2")
        .await;
    assert_eq!(status, StatusCode::CREATED, "{host_two}");
    assert_eq!(host_two["computer"]["clientDeviceName"], "Vivo X300 Pro");
    assert_eq!(host_two["computer"]["clientDeviceOsVersion"], "Android 17");
    assert!(host_two["computer"]["clientLastActiveAt"]
        .as_i64()
        .is_some());

    // A pairing code created without device info still bumps activity time but
    // does not erase previously captured device fields.
    let (status, legacy) = app.create_pairing_code_with_device(access, json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{legacy}");
    let (status, me) = app.get_host("/api/v1/host/me", &host_token).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["clientDeviceName"], "Vivo X300 Pro");
    assert_eq!(me["clientDeviceOsVersion"], "Android 17");
}
