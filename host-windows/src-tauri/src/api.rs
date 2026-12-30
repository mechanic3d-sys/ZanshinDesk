//! Existing ZanshinDesk backend contract used by the Host.

use std::time::Duration;

use reqwest::{Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use url::Url;

/// Stored only in Windows Credential Manager. Deliberately not `Debug`.
#[derive(Clone, Serialize, Deserialize)]
pub struct Session {
    pub server: String,
    pub computer_name: String,
    pub host_token: String,
}

#[derive(Debug)]
pub enum ApiError {
    /// The host token is no longer valid (computer removed from the account).
    Revoked,
    Other(String),
}

impl ApiError {
    pub fn message(self) -> String {
        match self {
            Self::Revoked => "Компьютер отвязан от аккаунта.".to_string(),
            Self::Other(message) => message,
        }
    }
}

/// HTTPS is required; plain HTTP is accepted only for this computer (loopback).
pub fn parse_server(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw.trim()).map_err(|_| "Некорректный адрес сервера.".to_string())?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    let allowed = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    if !allowed || url.host_str().is_none() {
        return Err("Адрес сервера должен начинаться с https://".to_string());
    }
    if url.path() != "/" || url.query().is_some() || !url.username().is_empty() {
        return Err("Укажите только адрес сервера, без пути.".to_string());
    }
    Ok(url)
}

pub fn endpoint(server: &Url, path: &str) -> Url {
    let mut url = server.clone();
    url.set_path(path);
    url
}

pub fn ws_endpoint(server: &Url) -> String {
    let url = endpoint(server, "/api/v1/host/ws").to_string();
    match url.strip_prefix("https://") {
        Some(rest) => format!("wss://{rest}"),
        None => url.replacen("http://", "ws://", 1),
    }
}

pub fn http() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "Не удалось создать HTTP-клиент.".to_string())
}

async fn error_from(response: Response) -> ApiError {
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    let code = body.pointer("/error/code").and_then(Value::as_str);
    if status == StatusCode::UNAUTHORIZED && code == Some("invalid_host_token") {
        return ApiError::Revoked;
    }
    let message = body.pointer("/error/message").and_then(Value::as_str);
    ApiError::Other(match message {
        Some(message) => message.to_string(),
        None => format!("Сервер вернул ошибку {}.", status.as_u16()),
    })
}

fn unreachable_server(_: reqwest::Error) -> ApiError {
    ApiError::Other("Нет соединения с сервером.".to_string())
}

/// Redeems the one-time code from the Android app.
pub async fn register(
    server: &Url,
    code: &str,
    name: &str,
    hostname: &str,
) -> Result<Session, ApiError> {
    let response = http()
        .map_err(ApiError::Other)?
        .post(endpoint(server, "/api/v1/hosts/register"))
        .json(&json!({
            "pairingCode": code.trim(),
            "hostname": hostname,
            "platform": "windows",
            "name": name,
            "publicKey": null
        }))
        .send()
        .await
        .map_err(unreachable_server)?;
    if response.status() != StatusCode::CREATED {
        return Err(error_from(response).await);
    }
    let invalid = || ApiError::Other("Некорректный ответ сервера.".to_string());
    let body: Value = response.json().await.map_err(|_| invalid())?;
    Ok(Session {
        server: server.to_string(),
        computer_name: body["computer"]["name"]
            .as_str()
            .unwrap_or(name)
            .to_string(),
        host_token: body["hostToken"].as_str().ok_or_else(invalid)?.to_string(),
    })
}

async fn call(session: &Session, method: reqwest::Method, path: &str) -> Result<(), ApiError> {
    let server = parse_server(&session.server).map_err(ApiError::Other)?;
    let response = http()
        .map_err(ApiError::Other)?
        .request(method, endpoint(&server, path))
        .bearer_auth(&session.host_token)
        .send()
        .await
        .map_err(unreachable_server)?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(error_from(response).await)
    }
}

pub async fn check(session: &Session) -> Result<(), ApiError> {
    call(session, reqwest::Method::GET, "/api/v1/host/me").await
}

/// Removes this computer from the account. A revoked token means it is already gone.
pub async fn unlink(session: &Session) -> Result<(), ApiError> {
    match call(session, reqwest::Method::DELETE, "/api/v1/host/me").await {
        Err(ApiError::Revoked) => Ok(()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_must_be_https_or_loopback() {
        assert!(parse_server("https://desk.example.com").is_ok());
        assert!(parse_server("http://127.0.0.1:8080").is_ok());
        assert!(parse_server("http://desk.example.com").is_err());
        assert!(parse_server("https://desk.example.com/api").is_err());
        assert!(parse_server("file:///tmp").is_err());
    }

    #[test]
    fn websocket_url_follows_server_scheme() {
        let secure = parse_server("https://desk.example.com").unwrap();
        assert_eq!(
            ws_endpoint(&secure),
            "wss://desk.example.com/api/v1/host/ws"
        );
        let local = parse_server("http://localhost:8080").unwrap();
        assert_eq!(ws_endpoint(&local), "ws://localhost:8080/api/v1/host/ws");
    }
}
