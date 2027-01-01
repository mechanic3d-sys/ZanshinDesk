//! HTTP and WebSocket client for the existing Host endpoints of the backend.
//!
//! Endpoints used (the same ones the diagnostic `zanshin-test-host` exercises):
//! - `POST /api/v1/hosts/register` (pairing code, no auth)
//! - `GET  /api/v1/host/me` (host token)
//! - `POST /api/v1/host/heartbeat` (host token, REST presence)
//! - `POST /api/v1/host/disconnect` (host token, mark offline)
//! - `GET  /api/v1/host/ws` (WebSocket, host token; primary presence channel)

use std::time::Duration;

use futures_util::SinkExt;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{client_async, MaybeTlsStream, WebSocketStream};
use url::Url;

use crate::error::HostError;
use crate::protocol::{api_url, client_ping_message, register_body, ws_stream_url, ws_url};

pub const USER_AGENT: &str = concat!("ZanshinDesk-Host/", env!("CARGO_PKG_VERSION"));
const MAX_ERROR_BODY: usize = 8 * 1024;

/// Safe, user-facing description of the Android device that paired this
/// computer. Mirrors the backend `ComputerDto.clientDevice*` fields (0.7.1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientDevice {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub os_version: Option<String>,
}

impl ClientDevice {
    /// Display name: device name, then model, then `None` when nothing is known.
    pub fn display_name(&self) -> Option<&str> {
        self.name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| {
                self.model
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
            })
    }

    pub fn model_label(&self) -> Option<&str> {
        self.model
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }

    /// Human-readable platform label (`android` -> `Android`).
    pub fn platform_label(&self) -> Option<String> {
        let raw = self
            .platform
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())?;
        let lower = raw.to_ascii_lowercase();
        Some(match lower.as_str() {
            "android" => "Android".to_string(),
            "ios" => "iOS".to_string(),
            "windows" => "Windows".to_string(),
            _ => raw.to_string(),
        })
    }

    pub fn is_empty(&self) -> bool {
        self.display_name().is_none()
            && self.os_version.is_none()
            && self.platform_label().is_none()
    }
}

/// Subset of the backend `ComputerDto` the Host needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Computer {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub is_online: bool,
    #[serde(default)]
    pub last_seen: Option<i64>,
    #[serde(default)]
    pub last_connected_at: Option<i64>,
    #[serde(default)]
    pub created_at: i64,
    /// Android device that issued the pairing code for this computer (0.7.1).
    #[serde(default)]
    pub client_device_name: Option<String>,
    #[serde(default)]
    pub client_device_model: Option<String>,
    #[serde(default)]
    pub client_device_platform: Option<String>,
    #[serde(default)]
    pub client_device_os_version: Option<String>,
    /// Last time the Android app issued a pairing code or re-paired (0.7.1).
    #[serde(default)]
    pub client_last_active_at: Option<i64>,
}

impl Computer {
    /// Builds the device description only when at least one safe field is
    /// present. Old (0.7.0) responses without these fields yield `None`.
    pub fn client_device(&self) -> Option<ClientDevice> {
        let device = ClientDevice {
            name: self.client_device_name.clone(),
            model: self.client_device_model.clone(),
            platform: self.client_device_platform.clone(),
            os_version: self.client_device_os_version.clone(),
        };
        if device.is_empty() {
            None
        } else {
            Some(device)
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterResponse {
    pub computer: Computer,
    pub host_token: String,
    #[serde(default)]
    pub host_id: String,
}

#[derive(Debug, Deserialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

#[derive(Debug, Deserialize)]
struct ErrorBody {
    code: String,
    message: String,
}

/// Result of a failed WebSocket upgrade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsConnectError {
    /// The backend answered the upgrade with 401/403/404.
    TokenRejected,
    /// Anything else: DNS, TLS, timeout, proxy, non-101 answer.
    Network(String),
}

pub type HostSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Clone)]
pub struct HostApi {
    http: Client,
    dial: crate::dial::Dialer,
    server: Url,
}

impl HostApi {
    pub fn new(server: Url) -> Result<Self, HostError> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(15))
            .user_agent(USER_AGENT)
            .build()
            .map_err(|_| HostError::network("http_client_init"))?;
        Ok(Self {
            http,
            server,
            dial: Default::default(),
        })
    }

    pub fn server(&self) -> &Url {
        &self.server
    }

    async fn read_error(response: reqwest::Response) -> (u16, Option<ErrorBody>) {
        let status = response.status().as_u16();
        let raw = response.text().await.unwrap_or_default();
        let body = if raw.len() <= MAX_ERROR_BODY {
            serde_json::from_str::<ErrorEnvelope>(&raw)
                .ok()
                .map(|envelope| envelope.error)
        } else {
            None
        };
        (status, body)
    }

    // Keep reqwest's request builder and response decoders. HTTP/1 is sent
    // exactly once on the same socket that completed the winning handshake.
    async fn send(&self, builder: reqwest::RequestBuilder) -> Result<reqwest::Response, HostError> {
        use bytes::Bytes;
        use http_body_util::{BodyExt, Full, Limited};
        use hyper_util::rt::TokioIo;

        let request = builder.build().map_err(|_| HostError::network("request"))?;
        let url = request.url();
        let host = &url[url::Position::BeforeHost..url::Position::AfterPort];
        let path = &url[url::Position::BeforePath..url::Position::AfterQuery];
        let bytes = match request.body() {
            None => Bytes::new(),
            Some(b) => {
                Bytes::copy_from_slice(b.as_bytes().ok_or_else(|| HostError::network("body"))?)
            }
        };
        let mut outgoing = hyper::Request::builder()
            .method(request.method().clone())
            .uri(path)
            .header("Host", host)
            .header("User-Agent", USER_AGENT)
            .header("Connection", "close")
            .body(Full::new(bytes))
            .map_err(|_| HostError::network("request"))?;
        outgoing.headers_mut().extend(request.headers().clone());
        tokio::time::timeout(Duration::from_secs(15), async {
            let stream = self
                .dial
                .open(url)
                .await
                .map_err(|_| HostError::network("dns_tcp_tls"))?;
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake(TokioIo::new(stream))
                    .await
                    .map_err(|_| HostError::network("http"))?;
            let transfer = async {
                let response = sender
                    .send_request(outgoing)
                    .await
                    .map_err(|_| HostError::network("request"))?;
                let (parts, body) = response.into_parts();
                let data = Limited::new(body, 2 * 1024 * 1024)
                    .collect()
                    .await
                    .map_err(|_| HostError::network("response"))?
                    .to_bytes();
                Ok(reqwest::Response::from(hyper::Response::from_parts(
                    parts,
                    reqwest::Body::from(data),
                )))
            };
            tokio::pin!(transfer);
            tokio::select! {
                result = &mut transfer => result,
                _ = connection => transfer.await,
            }
        })
        .await
        .map_err(|_| HostError::network("timeout"))?
    }

    /// Redeems a one-time pairing code and registers this computer.
    pub async fn register(
        &self,
        pairing_code: &str,
        name: &str,
        hostname: &str,
    ) -> Result<RegisterResponse, HostError> {
        let url = api_url(&self.server, "/api/v1/hosts/register")?;
        let response = self
            .send(
                self.http
                    .post(url)
                    .json(&register_body(pairing_code, name, hostname)),
            )
            .await?;

        if response.status() != StatusCode::CREATED {
            let (status, body) = Self::read_error(response).await;
            return Err(match body {
                Some(body) => HostError::Api {
                    status,
                    code: body.code,
                    message: body.message,
                },
                None => HostError::Api {
                    status,
                    code: format!("http_{status}"),
                    message: "Сервер ZanshinDesk не смог выполнить привязку. Попробуйте ещё раз."
                        .to_string(),
                },
            });
        }

        let parsed: RegisterResponse = response.json().await.map_err(|_| HostError::Api {
            status: 201,
            code: "invalid_response".to_string(),
            message: "Сервер вернул некорректный ответ при привязке.".to_string(),
        })?;
        if parsed.host_token.trim().is_empty() || parsed.computer.id.trim().is_empty() {
            return Err(HostError::Api {
                status: 201,
                code: "invalid_response".to_string(),
                message: "Сервер вернул неполный ответ при привязке.".to_string(),
            });
        }
        Ok(parsed)
    }

    /// Maps a non-success response on a host-token endpoint.
    fn host_error(status: u16, body: Option<ErrorBody>) -> HostError {
        let code = body
            .as_ref()
            .map(|body| body.code.clone())
            .unwrap_or_else(|| format!("http_{status}"));
        let rejected =
            matches!(status, 401 | 403) || code == "invalid_host_token" || code == "host_not_found";
        if rejected {
            return HostError::TokenRejected;
        }
        let message = body.map(|body| body.message).unwrap_or_else(|| {
            "Сервер ZanshinDesk временно недоступен. Попробуйте ещё раз.".to_string()
        });
        HostError::Api {
            status,
            code,
            message,
        }
    }

    async fn get_host(&self, path: &str, token: &str) -> Result<reqwest::Response, HostError> {
        let url = api_url(&self.server, path)?;
        self.send(self.http.get(url).bearer_auth(token)).await
    }

    async fn post_host(
        &self,
        path: &str,
        token: &str,
        body: Option<serde_json::Value>,
    ) -> Result<reqwest::Response, HostError> {
        let url = api_url(&self.server, path)?;
        let mut request = self.http.post(url).bearer_auth(token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        self.send(request).await
    }

    /// Returns the computer registered for this host token.
    pub async fn me(&self, token: &str) -> Result<Computer, HostError> {
        let response = self.get_host("/api/v1/host/me", token).await?;
        if !response.status().is_success() {
            let (status, body) = Self::read_error(response).await;
            return Err(Self::host_error(status, body));
        }
        response
            .json::<Computer>()
            .await
            .map_err(|_| HostError::Api {
                status: 200,
                code: "invalid_response".to_string(),
                message: "Сервер вернул некорректные данные компьютера.".to_string(),
            })
    }

    /// REST presence call (`POST /api/v1/host/heartbeat`). The live WebSocket
    /// carries the periodic heartbeat; this is used to assert Offline when the
    /// socket drops so the account list never shows a stale Online state.
    pub async fn heartbeat(&self, token: &str, online: bool) -> Result<Computer, HostError> {
        let response = self
            .post_host(
                "/api/v1/host/heartbeat",
                token,
                Some(json!({ "online": online })),
            )
            .await?;
        if !response.status().is_success() {
            let (status, body) = Self::read_error(response).await;
            return Err(Self::host_error(status, body));
        }
        #[derive(Deserialize)]
        struct Envelope {
            computer: Computer,
        }
        let envelope: Envelope = response.json().await.map_err(|_| HostError::Api {
            status: 200,
            code: "invalid_response".to_string(),
            message: "Сервер вернул некорректные данные компьютера.".to_string(),
        })?;
        Ok(envelope.computer)
    }

    /// Marks the computer offline (`POST /api/v1/host/disconnect`).
    pub async fn disconnect(&self, token: &str) -> Result<(), HostError> {
        let response = self
            .post_host("/api/v1/host/disconnect", token, None)
            .await?;
        if !response.status().is_success() {
            let (status, body) = Self::read_error(response).await;
            return Err(Self::host_error(status, body));
        }
        Ok(())
    }

    /// Opens the authenticated presence WebSocket (`GET /api/v1/host/ws`).
    pub async fn connect_socket(&self, token: &str) -> Result<HostSocket, WsConnectError> {
        self.connect_socket_at(ws_url(&self.server), token).await
    }

    /// Opens the authenticated streaming signaling socket
    /// (`GET /api/v1/host/stream/ws`). Uses the same host token as presence.
    pub async fn connect_stream_socket(&self, token: &str) -> Result<HostSocket, WsConnectError> {
        self.connect_socket_at(ws_stream_url(&self.server), token)
            .await
    }

    async fn connect_socket_at(
        &self,
        url: Result<Url, HostError>,
        token: &str,
    ) -> Result<HostSocket, WsConnectError> {
        let url = url.map_err(|_| WsConnectError::Network("bad_url".into()))?;
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|_| WsConnectError::Network("bad_request".into()))?;
        let authorization = format!("Bearer {token}");
        let value = authorization
            .parse()
            .map_err(|_| WsConnectError::TokenRejected)?;
        request.headers_mut().insert("Authorization", value);
        request
            .headers_mut()
            .insert("User-Agent", USER_AGENT.parse().expect("static user agent"));

        match tokio::time::timeout(Duration::from_secs(15), async {
            let stream = self.dial.open(&url).await?;
            client_async(request, stream).await
        })
        .await
        {
            Ok(Ok((socket, response))) => {
                if response.status() == StatusCode::SWITCHING_PROTOCOLS {
                    Ok(socket)
                } else if matches!(response.status().as_u16(), 401 | 403 | 404) {
                    Err(WsConnectError::TokenRejected)
                } else {
                    Err(WsConnectError::Network(format!(
                        "upgrade_status_{}",
                        response.status().as_u16()
                    )))
                }
            }
            Ok(Err(tokio_tungstenite::tungstenite::Error::Http(response))) => {
                let status = response.status().as_u16();
                if matches!(status, 401 | 403 | 404) {
                    Err(WsConnectError::TokenRejected)
                } else {
                    Err(WsConnectError::Network(format!("upgrade_status_{status}")))
                }
            }
            Ok(Err(_)) => Err(WsConnectError::Network("ws_connect_failed".into())),
            Err(_) => Err(WsConnectError::Network("ws_connect_timeout".into())),
        }
    }
}

/// Splits a connected Host socket into sink/stream halves. Kept as a small
/// helper so the engine can be written against trait-like halves in tests.
pub async fn send_client_ping<S>(sink: &mut S) -> Result<(), HostError>
where
    S: futures_util::Sink<WsMessage> + Unpin,
    S::Error: std::fmt::Display,
{
    sink.send(WsMessage::Text(client_ping_message().into()))
        .await
        .map_err(|_| HostError::network("ws_send_failed"))
}

/// Convenience for tests and callers that already own a socket.
pub async fn close_socket(socket: &mut HostSocket) {
    let _ = socket.close(None).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::normalize_server;
    use axum::extract::ws::{Message as AxMessage, WebSocketUpgrade};
    use axum::extract::State;
    use axum::http::HeaderMap;
    use axum::response::IntoResponse;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use futures_util::StreamExt;
    use std::sync::Arc;
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;

    #[derive(Clone, Default)]
    struct MockState {
        seen_auth: Arc<Mutex<Vec<Option<String>>>>,
        heartbeat_bodies: Arc<Mutex<Vec<serde_json::Value>>>,
        disconnect_calls: Arc<Mutex<u32>>,
    }

    fn bearer(headers: &HeaderMap) -> Option<String> {
        headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    }

    async fn mock_register(Json(body): Json<serde_json::Value>) -> impl IntoResponse {
        if body["pairingCode"] == "K7M2-PQ9X" {
            (
                StatusCode::CREATED,
                Json(json!({
                    "computer": {
                        "id": "c1", "accountId": "a1", "name": "Домашний ПК",
                        "hostname": "HOME-PC", "platform": "windows",
                        "isOnline": false, "lastSeen": null,
                        "lastConnectedAt": null, "createdAt": 1700000000000_i64
                    },
                    "hostToken": "host-secret-token",
                    "hostId": "h1"
                })),
            )
                .into_response()
        } else if body["pairingCode"] == "USED-CODE" {
            (
                StatusCode::CONFLICT,
                Json(json!({"error":{"code":"pairing_code_used","message":"Этот код привязки уже был использован. Создайте новый код в приложении."}})),
            )
                .into_response()
        } else {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":{"code":"invalid_pairing_code","message":"Код привязки не найден. Проверьте код и попробуйте снова."}})),
            )
                .into_response()
        }
    }

    async fn mock_me(State(state): State<MockState>, headers: HeaderMap) -> impl IntoResponse {
        let auth = bearer(&headers);
        state.seen_auth.lock().await.push(auth.clone());
        if auth.as_deref() == Some("Bearer host-secret-token") {
            (
                StatusCode::OK,
                Json(json!({
                    "id": "c1", "accountId": "a1", "name": "Домашний ПК",
                    "hostname": "HOME-PC", "platform": "windows",
                    "isOnline": true, "lastSeen": 1700000000000_i64,
                    "lastConnectedAt": 1700000000000_i64, "createdAt": 1700000000000_i64
                })),
            )
                .into_response()
        } else {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error":{"code":"invalid_host_token","message":"Недействительный токен Host. Выполните привязку компьютера заново."}})),
            )
                .into_response()
        }
    }

    async fn mock_heartbeat(
        State(state): State<MockState>,
        headers: HeaderMap,
        Json(body): Json<serde_json::Value>,
    ) -> impl IntoResponse {
        let auth = bearer(&headers);
        state.seen_auth.lock().await.push(auth.clone());
        state.heartbeat_bodies.lock().await.push(body.clone());
        if auth.as_deref() != Some("Bearer host-secret-token") {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error":{"code":"invalid_host_token","message":"Недействительный токен Host."}})),
            )
                .into_response();
        }
        let online = body["online"].as_bool().unwrap_or(false);
        (
            StatusCode::OK,
            Json(json!({
                "computer": {
                    "id": "c1", "accountId": "a1", "name": "Домашний ПК",
                    "hostname": "HOME-PC", "platform": "windows",
                    "isOnline": online, "lastSeen": 1700000000000_i64,
                    "lastConnectedAt": 1700000000000_i64, "createdAt": 1700000000000_i64
                }
            })),
        )
            .into_response()
    }

    async fn mock_disconnect(
        State(state): State<MockState>,
        headers: HeaderMap,
    ) -> impl IntoResponse {
        let auth = bearer(&headers);
        state.seen_auth.lock().await.push(auth.clone());
        if auth.as_deref() != Some("Bearer host-secret-token") {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error":{"code":"invalid_host_token","message":"Недействительный токен Host."}})),
            )
                .into_response();
        }
        *state.disconnect_calls.lock().await += 1;
        StatusCode::NO_CONTENT.into_response()
    }

    async fn mock_ws(
        State(state): State<MockState>,
        headers: HeaderMap,
        upgrade: WebSocketUpgrade,
    ) -> impl IntoResponse {
        let auth = bearer(&headers);
        state.seen_auth.lock().await.push(auth.clone());
        if auth.as_deref() != Some("Bearer host-secret-token") {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error":{"code":"invalid_host_token","message":"Недействительный токен Host."}})),
            )
                .into_response();
        }
        upgrade.on_upgrade(|mut socket| async move {
            let _ = socket
                .send(AxMessage::Text(
                    r#"{"type":"connected","computerId":"c1","heartbeatIntervalSecs":15,"offlineAfterSecs":45}"#
                        .into(),
                ))
                .await;
            while let Some(Ok(message)) = socket.recv().await {
                if let AxMessage::Text(text) = message {
                    if text.contains("ping") {
                        let _ = socket
                            .send(AxMessage::Text(r#"{"type":"pong","serverTime":1}"#.into()))
                            .await;
                    }
                }
            }
        })
    }

    async fn spawn_mock() -> (Url, MockState) {
        let state = MockState::default();
        let app = Router::new()
            .route("/api/v1/hosts/register", post(mock_register))
            .route("/api/v1/host/me", get(mock_me))
            .route("/api/v1/host/heartbeat", post(mock_heartbeat))
            .route("/api/v1/host/disconnect", post(mock_disconnect))
            .route("/api/v1/host/ws", get(mock_ws))
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (normalize_server(&format!("http://{addr}")).unwrap(), state)
    }

    #[tokio::test]
    async fn register_maps_success_and_backend_errors() {
        let (server, _state) = spawn_mock().await;
        let api = HostApi::new(server).unwrap();

        let registered = api
            .register("K7M2-PQ9X", "Домашний ПК", "HOME-PC")
            .await
            .unwrap();
        assert_eq!(registered.host_token, "host-secret-token");
        assert_eq!(registered.computer.id, "c1");
        assert_eq!(registered.computer.name, "Домашний ПК");
        assert!(!registered.computer.is_online);

        let used = api.register("USED-CODE", "PC", "PC").await.unwrap_err();
        assert_eq!(used.code(), "pairing_code_used");
        assert_eq!(
            used.user_message(),
            "Этот код привязки уже был использован. Создайте новый код в приложении."
        );

        let missing = api.register("NOPE", "PC", "PC").await.unwrap_err();
        assert_eq!(missing.code(), "invalid_pairing_code");

        // Network failure to a closed port is a network error, never a panic.
        let unused_port = {
            let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
            probe.local_addr().unwrap().port()
        };
        let dead =
            HostApi::new(normalize_server(&format!("http://127.0.0.1:{unused_port}")).unwrap())
                .unwrap();
        let failed = dead.register("K7M2-PQ9X", "PC", "PC").await.unwrap_err();
        assert_eq!(failed.code(), "network_error");
    }

    #[tokio::test]
    async fn me_heartbeat_disconnect_use_bearer_and_map_token_rejection() {
        let (server, state) = spawn_mock().await;
        let api = HostApi::new(server).unwrap();

        let computer = api.me("host-secret-token").await.unwrap();
        assert_eq!(computer.name, "Домашний ПК");
        assert!(computer.is_online);

        let offline = api.heartbeat("host-secret-token", false).await.unwrap();
        assert!(!offline.is_online);
        let online = api.heartbeat("host-secret-token", true).await.unwrap();
        assert!(online.is_online);
        let bodies = state.heartbeat_bodies.lock().await.clone();
        assert_eq!(bodies[0], json!({"online": false}));
        assert_eq!(bodies[1], json!({"online": true}));

        api.disconnect("host-secret-token").await.unwrap();
        assert_eq!(*state.disconnect_calls.lock().await, 1);
        assert!(state
            .seen_auth
            .lock()
            .await
            .iter()
            .all(|auth| auth.as_deref() == Some("Bearer host-secret-token")));

        assert_eq!(api.me("wrong").await.unwrap_err(), HostError::TokenRejected);
        assert_eq!(
            api.heartbeat("wrong", true).await.unwrap_err(),
            HostError::TokenRejected
        );
        assert_eq!(
            api.disconnect("wrong").await.unwrap_err(),
            HostError::TokenRejected
        );
    }

    #[tokio::test]
    async fn websocket_reconnects_after_close() {
        let (server, _state) = spawn_mock().await;
        let api = HostApi::new(server).unwrap();
        for _ in 0..2 {
            let mut socket = api.connect_socket("host-secret-token").await.unwrap();
            assert!(socket
                .next()
                .await
                .unwrap()
                .unwrap()
                .to_string()
                .contains("connected"));
            close_socket(&mut socket).await;
        }
    }

    #[tokio::test]
    async fn websocket_connects_with_bearer_and_rejects_bad_token() {
        let (server, state) = spawn_mock().await;
        let api = HostApi::new(server).unwrap();

        assert_eq!(
            api.connect_socket("wrong").await.err(),
            Some(WsConnectError::TokenRejected)
        );

        let mut socket = api.connect_socket("host-secret-token").await.unwrap();
        let first = socket.next().await.unwrap().unwrap();
        let text = match first {
            WsMessage::Text(text) => text.to_string(),
            other => panic!("unexpected frame: {other:?}"),
        };
        assert!(text.contains("\"type\":\"connected\""));
        assert!(text.contains("\"heartbeatIntervalSecs\":15"));

        send_client_ping(&mut socket).await.unwrap();
        let pong = socket.next().await.unwrap().unwrap();
        assert!(pong.to_string().contains("\"pong\""));
        close_socket(&mut socket).await;
        assert_eq!(
            state
                .seen_auth
                .lock()
                .await
                .last()
                .cloned()
                .flatten()
                .as_deref(),
            Some("Bearer host-secret-token")
        );
    }

    #[tokio::test]
    async fn missing_host_route_404_is_mapped_to_token_rejected_when_code_says_so() {
        // Host endpoints map `host_not_found` (404) to TokenRejected.
        let state = MockState::default();
        let app = Router::new()
            .route(
                "/api/v1/host/me",
                get(|| async {
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({"error":{"code":"host_not_found","message":"Компьютер не найден."}})),
                    )
                }),
            )
            .with_state(state);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let api = HostApi::new(normalize_server(&format!("http://{addr}")).unwrap()).unwrap();
        assert_eq!(api.me("any").await.unwrap_err(), HostError::TokenRejected);
    }

    #[tokio::test]
    async fn unexpected_status_keeps_backend_error_message() {
        let app = Router::new().route(
            "/api/v1/host/me",
            get(|| async {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"error":{"code":"service_unavailable","message":"Сервис временно недоступен."}})),
                )
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let api = HostApi::new(normalize_server(&format!("http://{addr}")).unwrap()).unwrap();
        let error = api.me("token").await.unwrap_err();
        assert_eq!(error.code(), "service_unavailable");
        assert_eq!(error.user_message(), "Сервис временно недоступен.");
        assert_ne!(error, HostError::TokenRejected);
    }

    #[test]
    fn computer_parses_client_device_fields_and_old_responses_stay_valid() {
        let modern: Computer = serde_json::from_value(json!({
            "id": "c1", "accountId": "a1", "name": "Домашний ПК",
            "hostname": "HOME-PC", "platform": "windows",
            "isOnline": true, "lastSeen": 1700000000000_i64,
            "lastConnectedAt": 1700000000000_i64, "createdAt": 1700000000000_i64,
            "clientDeviceName": "Vivo X300",
            "clientDeviceModel": "vivo X300",
            "clientDevicePlatform": "android",
            "clientDeviceOsVersion": "Android 16",
            "clientLastActiveAt": 1700000005000_i64
        }))
        .unwrap();
        let device = modern.client_device().expect("device must be present");
        assert_eq!(device.display_name(), Some("Vivo X300"));
        assert_eq!(device.model_label(), Some("vivo X300"));
        assert_eq!(device.platform_label().as_deref(), Some("Android"));
        assert_eq!(device.os_version.as_deref(), Some("Android 16"));
        assert_eq!(modern.client_last_active_at, Some(1_700_000_005_000));
        assert!(!device.is_empty());

        // 0.7.0 backend responses (no device fields) decode and yield None.
        let legacy: Computer = serde_json::from_value(json!({
            "id": "c1", "accountId": "a1", "name": "Домашний ПК",
            "hostname": "HOME-PC", "platform": "windows",
            "isOnline": false, "lastSeen": null,
            "lastConnectedAt": null, "createdAt": 1700000000000_i64
        }))
        .unwrap();
        assert!(legacy.client_device().is_none());
        assert!(legacy.client_last_active_at.is_none());

        // Model-only responses still display something useful.
        let model_only = ClientDevice {
            name: Some("  ".into()),
            model: Some("Pixel 9".into()),
            platform: Some("android".into()),
            os_version: None,
        };
        assert_eq!(model_only.display_name(), Some("Pixel 9"));
        assert_eq!(model_only.platform_label().as_deref(), Some("Android"));
        assert!(!model_only.is_empty());
        assert!(ClientDevice::default().is_empty());
    }
}
