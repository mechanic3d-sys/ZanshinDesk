//! Wire protocol helpers shared with the backend and with the Android client.
//! Only the existing backend endpoints are used:
//! `/api/v1/hosts/register`, `/api/v1/host/me`, `/api/v1/host/disconnect`,
//! `/api/v1/host/ws` (WebSocket heartbeat) and `/api/v1/host/heartbeat` is not
//! required because the socket carries liveness.

use serde_json::{json, Value};
use url::Url;

use crate::error::HostError;

/// Same unambiguous alphabet the backend uses for one-time pairing codes.
pub const PAIRING_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
pub const PAIRING_CODE_LEN: usize = 8;

const MAX_SERVER_URL_LEN: usize = 512;

/// Validates and normalizes the backend origin (`http://`/`https://`, no path,
/// query or fragment). Returns the origin with a trailing slash (url crate
/// convention); use string helpers or `api_url` to build endpoints.
pub fn normalize_server(raw: &str) -> Result<Url, HostError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(HostError::invalid(
            "invalid_server",
            "Укажите адрес сервера ZanshinDesk, например https://api.example.com.",
        ));
    }
    if trimmed.len() > MAX_SERVER_URL_LEN {
        return Err(HostError::invalid(
            "invalid_server",
            "Адрес сервера слишком длинный.",
        ));
    }
    let mut url = Url::parse(trimmed).map_err(|_| {
        HostError::invalid(
            "invalid_server",
            "Некорректный адрес сервера. Он должен начинаться с http:// или https://.",
        )
    })?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(HostError::invalid(
            "invalid_server",
            "Адрес сервера должен начинаться с http:// или https://.",
        ));
    }
    if url.host_str().is_none() {
        return Err(HostError::invalid(
            "invalid_server",
            "В адресе сервера не указан хост.",
        ));
    }
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err(HostError::invalid(
            "invalid_server",
            "Укажите только адрес сервера без пути, например https://api.example.com.",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(HostError::invalid(
            "invalid_server",
            "Адрес сервера не должен содержать логин или пароль.",
        ));
    }
    url.set_path("");
    Ok(url)
}

/// Canonical origin string without a trailing slash (for storage and display).
pub fn server_origin(server: &Url) -> String {
    server.as_str().trim_end_matches('/').to_string()
}

pub fn api_url(server: &Url, path: &str) -> Result<Url, HostError> {
    let mut url = server.clone();
    url.set_path(path);
    Ok(url)
}

/// WebSocket endpoint derived from the HTTP origin: https -> wss, http -> ws.
pub fn ws_url(server: &Url) -> Result<Url, HostError> {
    let mut url = server.clone();
    let scheme = match server.scheme() {
        "https" => "wss",
        _ => "ws",
    };
    url.set_scheme(scheme).map_err(|_| {
        HostError::invalid("invalid_server", "Не удалось построить WebSocket-адрес.")
    })?;
    url.set_path("/api/v1/host/ws");
    Ok(url)
}

/// Formats user input as `ABCD-EFGH`: strips separators, uppercases ASCII and
/// inserts a dash after the fourth character. Invalid characters are removed so
/// the backend still performs the authoritative validation.
pub fn normalize_pairing_code_input(raw: &str) -> String {
    let normalized: String = raw
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_uppercase())
        .take(PAIRING_CODE_LEN)
        .collect();
    if normalized.len() > 4 {
        format!("{}-{}", &normalized[..4], &normalized[4..])
    } else {
        normalized
    }
}

/// True when the code consists of exactly 8 characters from the backend's
/// pairing alphabet. Accepts input with or without the dash and spaces.
pub fn is_valid_pairing_code(raw: &str) -> bool {
    let compact: Vec<u8> = raw
        .bytes()
        .filter(|byte| *byte != b'-' && !byte.is_ascii_whitespace())
        .map(|byte| byte.to_ascii_uppercase())
        .collect();
    compact.len() == PAIRING_CODE_LEN && compact.iter().all(|byte| PAIRING_ALPHABET.contains(byte))
}

/// Request body for the existing `POST /api/v1/hosts/register` endpoint.
pub fn register_body(pairing_code: &str, name: &str, hostname: &str) -> Value {
    json!({
        "pairingCode": pairing_code,
        "hostname": hostname,
        "platform": std::env::consts::OS,
        "name": name,
        "publicKey": null
    })
}

/// The Host sends this JSON text frame to refresh liveness. The backend answers
/// with `{"type":"pong",...}` and bumps `last_seen_at`.
pub fn client_ping_message() -> String {
    json!({ "type": "ping" }).to_string()
}

/// Client ping period: twice per server heartbeat interval, at least one second,
/// matching the verified diagnostic client.
pub fn ping_interval_secs(heartbeat_interval_secs: u64) -> u64 {
    (heartbeat_interval_secs / 2).max(1)
}

/// Parsed server -> host WebSocket frames (see backend `hosts.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEvent {
    Connected {
        computer_id: Option<String>,
        heartbeat_interval_secs: u64,
        offline_after_secs: u64,
    },
    Ping {
        server_time: Option<i64>,
    },
    Pong {
        server_time: Option<i64>,
    },
    Error {
        code: Option<String>,
        message: Option<String>,
    },
    Unknown(String),
}

pub fn parse_server_event(text: &str) -> ServerEvent {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return ServerEvent::Unknown(text.chars().take(120).collect());
    };
    match value.get("type").and_then(Value::as_str) {
        Some("connected") => ServerEvent::Connected {
            computer_id: value
                .get("computerId")
                .and_then(Value::as_str)
                .map(str::to_string),
            heartbeat_interval_secs: value
                .get("heartbeatIntervalSecs")
                .and_then(Value::as_u64)
                .unwrap_or(15),
            offline_after_secs: value
                .get("offlineAfterSecs")
                .and_then(Value::as_u64)
                .unwrap_or(45),
        },
        Some("ping") => ServerEvent::Ping {
            server_time: value.get("serverTime").and_then(Value::as_i64),
        },
        Some("pong") => ServerEvent::Pong {
            server_time: value.get("serverTime").and_then(Value::as_i64),
        },
        Some("error") => ServerEvent::Error {
            code: value
                .get("code")
                .and_then(Value::as_str)
                .map(str::to_string),
            message: value
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string),
        },
        Some(other) => ServerEvent::Unknown(other.to_string()),
        None => ServerEvent::Unknown(text.chars().take(120).collect()),
    }
}

/// Best-effort hostname of this computer, sanitized to the characters accepted
/// by the backend (`A-Za-z0-9-._`).
pub fn default_hostname() -> String {
    let raw = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    let sanitized: String = raw
        .trim()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '.' | '_') {
                ch
            } else {
                '-'
            }
        })
        .take(63)
        .collect();
    if sanitized.is_empty() || sanitized.chars().all(|ch| ch == '-') {
        "Windows-PC".to_string()
    } else {
        sanitized
    }
}

/// Validates the computer display name locally before calling the backend.
pub fn normalize_computer_name(raw: &str, hostname: &str) -> Result<String, HostError> {
    let trimmed = raw.trim();
    let name = if trimmed.is_empty() {
        hostname
    } else {
        trimmed
    };
    if name.chars().count() > 100 {
        return Err(HostError::invalid(
            "invalid_name",
            "Название компьютера не должно превышать 100 символов.",
        ));
    }
    if name.chars().any(char::is_control) {
        return Err(HostError::invalid(
            "invalid_name",
            "Название компьютера содержит недопустимые символы.",
        ));
    }
    Ok(name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_server_origin_and_builds_urls() {
        let server = normalize_server("  https://api.example.com/  ").unwrap();
        assert_eq!(server_origin(&server), "https://api.example.com");
        assert_eq!(
            api_url(&server, "/api/v1/hosts/register").unwrap().as_str(),
            "https://api.example.com/api/v1/hosts/register"
        );
        assert_eq!(
            ws_url(&server).unwrap().as_str(),
            "wss://api.example.com/api/v1/host/ws"
        );

        let local = normalize_server("http://127.0.0.1:8080").unwrap();
        assert_eq!(
            ws_url(&local).unwrap().as_str(),
            "ws://127.0.0.1:8080/api/v1/host/ws"
        );
    }

    #[test]
    fn rejects_non_origin_or_non_http_servers() {
        for bad in [
            "",
            "   ",
            "api.example.com",
            "ftp://api.example.com",
            "ws://api.example.com",
            "https://api.example.com/path",
            "https://api.example.com/?x=1",
            "https://api.example.com/#frag",
            "https://user:pass@api.example.com",
            "javascript:alert(1)",
        ] {
            assert!(
                normalize_server(bad).is_err(),
                "should reject server {bad:?}"
            );
        }
    }

    #[test]
    fn formats_pairing_code_input_like_android() {
        assert_eq!(normalize_pairing_code_input("k7m2pq9x"), "K7M2-PQ9X");
        assert_eq!(normalize_pairing_code_input(" k7m2-pq9x "), "K7M2-PQ9X");
        assert_eq!(normalize_pairing_code_input("K7M2"), "K7M2");
        assert_eq!(normalize_pairing_code_input("K7M2-PQ9X-EXTRA"), "K7M2-PQ9X");
        assert_eq!(normalize_pairing_code_input("k7m2!pq9x"), "K7M2-PQ9X");
    }

    #[test]
    fn validates_pairing_code_alphabet() {
        assert!(is_valid_pairing_code("K7M2-PQ9X"));
        assert!(is_valid_pairing_code("k7m2pq9x"));
        assert!(!is_valid_pairing_code("K7M2-PQ9"));
        assert!(!is_valid_pairing_code("K7M2-PQ9XX"));
        // I, O, 0 and 1 are not in the backend alphabet.
        assert!(!is_valid_pairing_code("I7M2-PQ9X"));
        assert!(!is_valid_pairing_code("O7M2-PQ9X"));
        assert!(!is_valid_pairing_code("07M2-PQ9X"));
        assert!(!is_valid_pairing_code("17M2-PQ9X"));
    }

    #[test]
    fn register_body_matches_backend_contract() {
        let body = register_body("K7M2-PQ9X", "Домашний ПК", "HOME-PC");
        assert_eq!(body["pairingCode"], "K7M2-PQ9X");
        assert_eq!(body["hostname"], "HOME-PC");
        assert_eq!(body["platform"], std::env::consts::OS);
        assert_eq!(body["name"], "Домашний ПК");
        assert!(body["publicKey"].is_null());
    }

    #[test]
    fn parses_server_events_from_backend_contract() {
        assert_eq!(
            parse_server_event(
                r#"{"type":"connected","computerId":"c1","heartbeatIntervalSecs":15,"offlineAfterSecs":45}"#
            ),
            ServerEvent::Connected {
                computer_id: Some("c1".into()),
                heartbeat_interval_secs: 15,
                offline_after_secs: 45
            }
        );
        assert_eq!(
            parse_server_event(r#"{"type":"ping","serverTime":123}"#),
            ServerEvent::Ping {
                server_time: Some(123)
            }
        );
        assert_eq!(
            parse_server_event(r#"{"type":"pong","serverTime":124}"#),
            ServerEvent::Pong {
                server_time: Some(124)
            }
        );
        assert_eq!(
            parse_server_event(r#"{"type":"error","code":"invalid_message","message":"bad"}"#),
            ServerEvent::Error {
                code: Some("invalid_message".into()),
                message: Some("bad".into())
            }
        );
        assert!(matches!(
            parse_server_event(r#"{"type":"something_else"}"#),
            ServerEvent::Unknown(_)
        ));
        assert!(matches!(
            parse_server_event("not json"),
            ServerEvent::Unknown(_)
        ));
    }

    #[test]
    fn heartbeat_interval_is_twice_per_server_interval() {
        assert_eq!(ping_interval_secs(15), 7);
        assert_eq!(ping_interval_secs(10), 5);
        assert_eq!(ping_interval_secs(4), 2);
        assert_eq!(ping_interval_secs(2), 1);
        assert_eq!(ping_interval_secs(0), 1);
        assert_eq!(client_ping_message(), r#"{"type":"ping"}"#);
    }

    #[test]
    fn computer_name_defaults_to_hostname_and_validates_length() {
        assert_eq!(
            normalize_computer_name("  Домашний ПК ", "HOME-PC").unwrap(),
            "Домашний ПК"
        );
        assert_eq!(
            normalize_computer_name("   ", "HOME-PC").unwrap(),
            "HOME-PC"
        );
        assert!(normalize_computer_name(&"x".repeat(101), "HOME-PC").is_err());
        assert!(normalize_computer_name("PC\u{0000}", "HOME-PC").is_err());
    }
}
