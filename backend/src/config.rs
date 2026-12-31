use std::env;
use std::fmt;
use std::net::SocketAddr;
use std::str::FromStr;
use std::time::Duration;

use url::Url;

#[derive(Debug, Clone)]
pub struct Config {
    pub database_url: String,
    pub database_max_connections: u32,
    pub bind_addr: SocketAddr,
    pub jwt_secret: String,
    pub access_token_ttl: Duration,
    pub refresh_token_ttl: Duration,
    pub pairing_code_ttl: Duration,
    pub pairing_code_pepper: String,
    pub host_offline_after: Duration,
    pub host_sweep_interval: Duration,
    pub host_heartbeat_interval: Duration,
    /// Optional compatibility provider. Empty means Google sign-in is disabled.
    pub google_client_ids: Vec<String>,
    pub google_jwks_uri: String,
    pub max_devices_per_user: i64,
    pub rate_limit_enabled: bool,

    /// Optional Yandex ID OAuth 2.0 provider. `None` means it is not configured.
    pub yandex: Option<YandexConfig>,
    /// Optional GitHub OAuth provider. `None` means it is not configured.
    pub github: Option<GithubConfig>,
    /// Optional SMTP delivery. `None` means email sign-in honestly reports unavailability.
    pub smtp: Option<SmtpConfig>,

    /// Fixed deep link the backend redirects to after an OAuth callback. Only a
    /// one-time, short-lived ticket is put in this URL, never session tokens.
    pub auth_app_redirect_uri: String,
    pub oauth_flow_ttl: Duration,
    pub auth_exchange_ttl: Duration,
    pub email_code_ttl: Duration,
    pub email_code_cooldown: Duration,
    pub email_code_max_attempts: i64,
    pub email_codes_per_email: usize,

    /// ICE servers handed to both WebRTC peers through the signaling channel.
    /// Media never passes through the backend; only STUN/TURN coordinates do.
    pub stream: StreamConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamConfig {
    pub stun_urls: Vec<String>,
    pub turn_urls: Vec<String>,
    pub turn_username: Option<String>,
    pub turn_credential: Option<String>,
}

impl StreamConfig {
    /// JSON shape used in signaling messages (`session_created` / `viewer_joined`).
    pub fn ice_servers_json(&self) -> serde_json::Value {
        let mut servers = Vec::new();
        if !self.stun_urls.is_empty() {
            servers.push(serde_json::json!({ "urls": self.stun_urls }));
        }
        if !self.turn_urls.is_empty() {
            servers.push(serde_json::json!({
                "urls": self.turn_urls,
                "username": self.turn_username.clone().unwrap_or_default(),
                "credential": self.turn_credential.clone().unwrap_or_default(),
            }));
        }
        serde_json::Value::Array(servers)
    }
}

pub const DEFAULT_STUN_URLS: &str = "stun:stun.l.google.com:19302";

#[derive(Debug, Clone)]
pub struct OAuthClientConfig {
    pub client_id: String,
    pub client_secret: String,
    pub redirect_uri: String,
}

#[derive(Debug, Clone)]
pub struct YandexConfig {
    pub client: OAuthClientConfig,
    pub oauth_base_url: String,
    pub login_base_url: String,
}

#[derive(Debug, Clone)]
pub struct GithubConfig {
    pub client: OAuthClientConfig,
    pub oauth_base_url: String,
    pub api_base_url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmtpTlsMode {
    StartTls,
    Implicit,
    None,
}

#[derive(Debug, Clone)]
pub struct SmtpConfig {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub from: String,
    pub tls: SmtpTlsMode,
}

#[derive(Debug)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for ConfigError {}

pub const DEFAULT_GOOGLE_JWKS_URI: &str = "https://www.googleapis.com/oauth2/v3/certs";
pub const DEFAULT_YANDEX_OAUTH_BASE_URL: &str = "https://oauth.yandex.ru";
pub const DEFAULT_YANDEX_LOGIN_BASE_URL: &str = "https://login.yandex.ru";
pub const DEFAULT_GITHUB_OAUTH_BASE_URL: &str = "https://github.com";
pub const DEFAULT_GITHUB_API_BASE_URL: &str = "https://api.github.com";
pub const DEFAULT_AUTH_APP_REDIRECT_URI: &str = "zanshindesk://auth/callback";

const MIN_JWT_SECRET_BYTES: usize = 32;
const MIN_PEPPER_BYTES: usize = 16;

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| env::var(key).ok())
    }

    /// Reads configuration through an injectable lookup so it can be tested without
    /// mutating process-wide environment variables.
    pub fn from_lookup<F>(lookup: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let required = |key: &str| -> Result<String, ConfigError> {
            match lookup(key) {
                Some(value) if !value.trim().is_empty() => Ok(value.trim().to_string()),
                _ => Err(ConfigError(format!(
                    "Не задана обязательная переменная окружения {key}"
                ))),
            }
        };

        let optional = |key: &str, default: &str| -> String {
            lookup(key)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| default.to_string())
        };

        let database_url = required("DATABASE_URL")?;
        sqlx::postgres::PgConnectOptions::from_str(&database_url).map_err(|error| {
            ConfigError(format!(
                "DATABASE_URL имеет неверный формат (ожидается postgres://...): {error}"
            ))
        })?;

        let bind_addr_raw = optional("BIND_ADDR", "0.0.0.0:8080");
        let bind_addr = bind_addr_raw
            .parse::<SocketAddr>()
            .map_err(|error| ConfigError(format!("BIND_ADDR имеет неверный формат: {error}")))?;

        let jwt_secret = required("JWT_SECRET")?;
        if jwt_secret.len() < MIN_JWT_SECRET_BYTES {
            return Err(ConfigError(format!(
                "JWT_SECRET должен содержать не менее {MIN_JWT_SECRET_BYTES} байт"
            )));
        }

        let pairing_code_pepper = required("PAIRING_CODE_PEPPER")?;
        if pairing_code_pepper.len() < MIN_PEPPER_BYTES {
            return Err(ConfigError(format!(
                "PAIRING_CODE_PEPPER должен содержать не менее {MIN_PEPPER_BYTES} байт"
            )));
        }

        // Google is an optional compatibility provider since 0.6.0.
        let google_client_ids: Vec<String> = optional("GOOGLE_CLIENT_ID", "")
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
            .collect();

        let google_jwks_uri = optional("GOOGLE_JWKS_URI", DEFAULT_GOOGLE_JWKS_URI);
        validate_http_url("GOOGLE_JWKS_URI", &google_jwks_uri)?;

        let yandex = parse_yandex(&lookup)?;
        let github = parse_github(&lookup)?;
        let smtp = parse_smtp(&lookup)?;
        let stream = parse_stream(&lookup)?;

        let auth_app_redirect_uri =
            optional("AUTH_APP_REDIRECT_URI", DEFAULT_AUTH_APP_REDIRECT_URI);
        validate_redirect_uri("AUTH_APP_REDIRECT_URI", &auth_app_redirect_uri)?;
        if auth_app_redirect_uri.starts_with("http://")
            || auth_app_redirect_uri.starts_with("https://")
        {
            // Allowed for a future web client, but custom app schemes are the normal mode.
            tracing::debug!(
                "AUTH_APP_REDIRECT_URI uses http(s); redirect contains only a one-time ticket"
            );
        }

        let database_max_connections =
            parse_number(&lookup, "DATABASE_MAX_CONNECTIONS", 10, 1, 100)?;
        let access_token_ttl_secs =
            parse_seconds(&lookup, "ACCESS_TOKEN_TTL_SECS", 900, 60, 86_400)?;
        let refresh_token_ttl_secs = parse_seconds(
            &lookup,
            "REFRESH_TOKEN_TTL_SECS",
            2_592_000,
            3_600,
            31_536_000,
        )?;
        let pairing_code_ttl_secs =
            parse_seconds(&lookup, "PAIRING_CODE_TTL_SECS", 600, 60, 3_600)?;
        let host_offline_after_secs =
            parse_seconds(&lookup, "HOST_OFFLINE_AFTER_SECS", 45, 5, 3_600)?;
        let host_sweep_interval_secs =
            parse_seconds(&lookup, "HOST_SWEEP_INTERVAL_SECS", 10, 1, 3_600)?;
        let host_heartbeat_interval_secs =
            parse_seconds(&lookup, "HOST_HEARTBEAT_INTERVAL_SECS", 15, 1, 3_600)?;
        let max_devices_per_user = parse_number(&lookup, "MAX_DEVICES_PER_USER", 50, 1, 1_000)?;
        let rate_limit_enabled = parse_bool(&lookup, "RATE_LIMIT_ENABLED", true)?;

        let oauth_flow_ttl_secs = parse_seconds(&lookup, "OAUTH_FLOW_TTL_SECS", 600, 60, 3_600)?;
        let auth_exchange_ttl_secs =
            parse_seconds(&lookup, "AUTH_EXCHANGE_TTL_SECS", 120, 30, 900)?;
        let email_code_ttl_secs = parse_seconds(&lookup, "EMAIL_CODE_TTL_SECS", 600, 60, 3_600)?;
        let email_code_cooldown_secs =
            parse_number(&lookup, "EMAIL_CODE_COOLDOWN_SECS", 60, 0, 3_600)?;
        let email_code_max_attempts = parse_number(&lookup, "EMAIL_CODE_MAX_ATTEMPTS", 5, 1, 20)?;
        let email_codes_per_email =
            parse_number(&lookup, "EMAIL_CODES_PER_EMAIL", 5, 1, 100)? as usize;

        if host_sweep_interval_secs > host_offline_after_secs {
            return Err(ConfigError(
                "HOST_SWEEP_INTERVAL_SECS не должен превышать HOST_OFFLINE_AFTER_SECS".to_string(),
            ));
        }
        if host_heartbeat_interval_secs > host_offline_after_secs {
            return Err(ConfigError(
                "HOST_HEARTBEAT_INTERVAL_SECS не должен превышать HOST_OFFLINE_AFTER_SECS"
                    .to_string(),
            ));
        }

        Ok(Self {
            database_url,
            database_max_connections: database_max_connections as u32,
            bind_addr,
            jwt_secret,
            access_token_ttl: Duration::from_secs(access_token_ttl_secs),
            refresh_token_ttl: Duration::from_secs(refresh_token_ttl_secs),
            pairing_code_ttl: Duration::from_secs(pairing_code_ttl_secs),
            pairing_code_pepper,
            host_offline_after: Duration::from_secs(host_offline_after_secs),
            host_sweep_interval: Duration::from_secs(host_sweep_interval_secs),
            host_heartbeat_interval: Duration::from_secs(host_heartbeat_interval_secs),
            google_client_ids,
            google_jwks_uri,
            max_devices_per_user: max_devices_per_user as i64,
            rate_limit_enabled,
            yandex,
            github,
            smtp,
            auth_app_redirect_uri,
            oauth_flow_ttl: Duration::from_secs(oauth_flow_ttl_secs),
            auth_exchange_ttl: Duration::from_secs(auth_exchange_ttl_secs),
            email_code_ttl: Duration::from_secs(email_code_ttl_secs),
            email_code_cooldown: Duration::from_secs(email_code_cooldown_secs),
            email_code_max_attempts: email_code_max_attempts as i64,
            email_codes_per_email,
            stream,
        })
    }
}

fn parse_stream<F>(lookup: &F) -> Result<StreamConfig, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    let urls = |key: &str| -> Vec<String> {
        lookup(key)
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    };
    let non_empty = |key: &str| -> Option<String> {
        lookup(key)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };

    let stun_urls = if non_empty("STUN_URLS").is_some() {
        urls("STUN_URLS")
    } else {
        vec![DEFAULT_STUN_URLS.to_string()]
    };
    for url in &stun_urls {
        if !url.starts_with("stun:") && !url.starts_with("stuns:") {
            return Err(ConfigError(format!(
                "STUN_URLS: адрес «{url}» должен начинаться с stun: или stuns:"
            )));
        }
        if url.len() > 256 || url.chars().any(char::is_whitespace) {
            return Err(ConfigError(format!(
                "STUN_URLS: некорректный адрес «{url}»"
            )));
        }
    }

    let turn_urls = urls("TURN_URLS");
    for url in &turn_urls {
        if !url.starts_with("turn:") && !url.starts_with("turns:") {
            return Err(ConfigError(format!(
                "TURN_URLS: адрес «{url}» должен начинаться с turn: или turns:"
            )));
        }
        if url.len() > 256 || url.chars().any(char::is_whitespace) {
            return Err(ConfigError(format!(
                "TURN_URLS: некорректный адрес «{url}»"
            )));
        }
    }
    let turn_username = non_empty("TURN_USERNAME");
    let turn_credential = non_empty("TURN_CREDENTIAL");
    if turn_urls.is_empty() && (turn_username.is_some() || turn_credential.is_some()) {
        return Err(ConfigError(
            "TURN_USERNAME и TURN_CREDENTIAL заданы без TURN_URLS".to_string(),
        ));
    }
    if !turn_urls.is_empty() && (turn_username.is_none() || turn_credential.is_none()) {
        return Err(ConfigError(
            "Для TURN_URLS задайте также TURN_USERNAME и TURN_CREDENTIAL".to_string(),
        ));
    }
    if turn_username
        .as_ref()
        .is_some_and(|value| value.len() > 256)
        || turn_credential
            .as_ref()
            .is_some_and(|value| value.len() > 512)
    {
        return Err(ConfigError(
            "TURN_USERNAME или TURN_CREDENTIAL слишком длинные".to_string(),
        ));
    }

    Ok(StreamConfig {
        stun_urls,
        turn_urls,
        turn_username,
        turn_credential,
    })
}

fn parse_yandex<F>(lookup: &F) -> Result<Option<YandexConfig>, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    let Some(client) = parse_client_group(
        lookup,
        [
            "YANDEX_CLIENT_ID",
            "YANDEX_CLIENT_SECRET",
            "YANDEX_REDIRECT_URI",
        ],
        "Яндекс ID",
    )?
    else {
        return Ok(None);
    };
    let oauth_base_url = env_or(
        lookup,
        "YANDEX_OAUTH_BASE_URL",
        DEFAULT_YANDEX_OAUTH_BASE_URL,
    );
    let login_base_url = env_or(
        lookup,
        "YANDEX_LOGIN_BASE_URL",
        DEFAULT_YANDEX_LOGIN_BASE_URL,
    );
    validate_http_url("YANDEX_OAUTH_BASE_URL", &oauth_base_url)?;
    validate_http_url("YANDEX_LOGIN_BASE_URL", &login_base_url)?;
    validate_redirect_uri("YANDEX_REDIRECT_URI", &client.redirect_uri)?;
    Ok(Some(YandexConfig {
        client,
        oauth_base_url: oauth_base_url.trim_end_matches('/').to_string(),
        login_base_url: login_base_url.trim_end_matches('/').to_string(),
    }))
}

fn parse_github<F>(lookup: &F) -> Result<Option<GithubConfig>, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    let Some(client) = parse_client_group(
        lookup,
        [
            "GITHUB_CLIENT_ID",
            "GITHUB_CLIENT_SECRET",
            "GITHUB_REDIRECT_URI",
        ],
        "GitHub OAuth",
    )?
    else {
        return Ok(None);
    };
    let oauth_base_url = env_or(
        lookup,
        "GITHUB_OAUTH_BASE_URL",
        DEFAULT_GITHUB_OAUTH_BASE_URL,
    );
    let api_base_url = env_or(lookup, "GITHUB_API_BASE_URL", DEFAULT_GITHUB_API_BASE_URL);
    validate_http_url("GITHUB_OAUTH_BASE_URL", &oauth_base_url)?;
    validate_http_url("GITHUB_API_BASE_URL", &api_base_url)?;
    validate_redirect_uri("GITHUB_REDIRECT_URI", &client.redirect_uri)?;
    Ok(Some(GithubConfig {
        client,
        oauth_base_url: oauth_base_url.trim_end_matches('/').to_string(),
        api_base_url: api_base_url.trim_end_matches('/').to_string(),
    }))
}

fn parse_client_group<F>(
    lookup: &F,
    keys: [&str; 3],
    label: &str,
) -> Result<Option<OAuthClientConfig>, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    let values: Vec<Option<String>> = keys
        .iter()
        .map(|key| {
            lookup(key)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        })
        .collect();
    let present = values.iter().filter(|value| value.is_some()).count();
    if present == 0 {
        return Ok(None);
    }
    if present != keys.len() {
        return Err(ConfigError(format!(
            "Для входа через {label} задайте все переменные: {}",
            keys.join(", ")
        )));
    }
    Ok(Some(OAuthClientConfig {
        client_id: values[0].clone().unwrap_or_default(),
        client_secret: values[1].clone().unwrap_or_default(),
        redirect_uri: values[2].clone().unwrap_or_default(),
    }))
}

fn parse_smtp<F>(lookup: &F) -> Result<Option<SmtpConfig>, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    let non_empty = |key: &str| -> Option<String> {
        lookup(key)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let host = non_empty("SMTP_HOST");
    let from = non_empty("SMTP_FROM");
    let username = non_empty("SMTP_USERNAME");
    let password = non_empty("SMTP_PASSWORD");

    if host.is_none() && from.is_none() && username.is_none() && password.is_none() {
        return Ok(None);
    }
    let Some(host) = host else {
        return Err(ConfigError(
            "SMTP_HOST обязателен, если настроена отправка почты (SMTP_*)".to_string(),
        ));
    };
    let Some(from) = from else {
        return Err(ConfigError(
            "SMTP_FROM обязателен, если задан SMTP_HOST".to_string(),
        ));
    };
    if host.chars().any(char::is_whitespace) || host.len() > 253 {
        return Err(ConfigError("SMTP_HOST имеет неверный формат".to_string()));
    }
    if crate::email_sender::parse_mailbox(&from).is_none() {
        return Err(ConfigError(
            "SMTP_FROM должен быть корректным адресом почты: user@example.com или ZanshinDesk <no-reply@example.com>".to_string(),
        ));
    }

    if username.is_some() != password.is_some() {
        return Err(ConfigError(
            "SMTP_USERNAME и SMTP_PASSWORD должны быть заданы вместе".to_string(),
        ));
    }

    let port = parse_number(lookup, "SMTP_PORT", 587, 1, 65_535)? as u16;
    let tls_raw = env_or(lookup, "SMTP_TLS", "starttls").to_ascii_lowercase();
    let tls = match tls_raw.as_str() {
        "starttls" => SmtpTlsMode::StartTls,
        "implicit" | "tls" => SmtpTlsMode::Implicit,
        "none" => {
            let lower = host.to_ascii_lowercase();
            if !matches!(
                lower.as_str(),
                "localhost" | "127.0.0.1" | "::1" | "mailpit"
            ) {
                return Err(ConfigError(
                    "SMTP_TLS=none разрешён только для локального тестового сервера (localhost, 127.0.0.1, ::1 или mailpit). Для production используйте starttls или implicit."
                        .to_string(),
                ));
            }
            SmtpTlsMode::None
        }
        _ => return Err(ConfigError(
            "SMTP_TLS должен быть starttls, implicit или none (только для локального тестирования)"
                .to_string(),
        )),
    };

    Ok(Some(SmtpConfig {
        host,
        port,
        username,
        password,
        from,
        tls,
    }))
}

fn env_or<F>(lookup: &F, key: &str, default: &str) -> String
where
    F: Fn(&str) -> Option<String>,
{
    lookup(key)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn validate_http_url(name: &str, value: &str) -> Result<(), ConfigError> {
    let parsed = Url::parse(value)
        .map_err(|error| ConfigError(format!("{name} имеет неверный формат: {error}")))?;
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return Err(ConfigError(format!(
            "{name} должен использовать схему https (http допустим только для локальных тестов)"
        )));
    }
    Ok(())
}

fn validate_redirect_uri(name: &str, value: &str) -> Result<(), ConfigError> {
    let parsed = Url::parse(value)
        .map_err(|error| ConfigError(format!("{name} имеет неверный формат: {error}")))?;
    if parsed.scheme().is_empty() || parsed.scheme() == "javascript" || parsed.scheme() == "data" {
        return Err(ConfigError(format!("{name} имеет недопустимую схему")));
    }
    Ok(())
}

fn parse_number<F>(
    lookup: &F,
    key: &str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    let Some(raw) = lookup(key).filter(|value| !value.trim().is_empty()) else {
        return Ok(default);
    };
    let value = raw
        .trim()
        .parse::<u64>()
        .map_err(|error| ConfigError(format!("{key} должно быть целым числом: {error}")))?;
    if !(min..=max).contains(&value) {
        return Err(ConfigError(format!(
            "{key} должно находиться в диапазоне {min}..={max}"
        )));
    }
    Ok(value)
}

fn parse_seconds<F>(
    lookup: &F,
    key: &str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    parse_number(lookup, key, default, min, max)
}

fn parse_bool<F>(lookup: &F, key: &str, default: bool) -> Result<bool, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    let Some(raw) = lookup(key).filter(|value| !value.trim().is_empty()) else {
        return Ok(default);
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(ConfigError(format!(
            "{key} должно быть true/false (или 1/0)"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn base_env() -> HashMap<String, String> {
        HashMap::from([
            (
                "DATABASE_URL".to_string(),
                "postgres://zanshin:password@localhost:5432/zanshin".to_string(),
            ),
            (
                "JWT_SECRET".to_string(),
                "a-very-long-test-jwt-secret-that-is-over-32-bytes".to_string(),
            ),
            (
                "PAIRING_CODE_PEPPER".to_string(),
                "a-long-test-pepper-value".to_string(),
            ),
        ])
    }

    fn valid_env() -> HashMap<String, String> {
        let mut env = base_env();
        env.insert(
            "GOOGLE_CLIENT_ID".to_string(),
            "123.apps.googleusercontent.com".to_string(),
        );
        env
    }

    #[test]
    fn loads_valid_defaults() {
        let env = valid_env();
        let config = Config::from_lookup(|key| env.get(key).cloned()).unwrap();
        assert_eq!(config.bind_addr.port(), 8080);
        assert_eq!(config.access_token_ttl, Duration::from_secs(900));
        assert_eq!(config.host_offline_after, Duration::from_secs(45));
        assert_eq!(config.google_jwks_uri, DEFAULT_GOOGLE_JWKS_URI);
        assert!(config.rate_limit_enabled);
        assert_eq!(config.auth_app_redirect_uri, DEFAULT_AUTH_APP_REDIRECT_URI);
        assert!(config.yandex.is_none());
        assert!(config.github.is_none());
        assert!(config.smtp.is_none());
        assert_eq!(config.stream.stun_urls, vec![DEFAULT_STUN_URLS.to_string()]);
        assert!(config.stream.turn_urls.is_empty());
        assert_eq!(
            config.stream.ice_servers_json(),
            serde_json::json!([{ "urls": ["stun:stun.l.google.com:19302"] }])
        );
    }

    #[test]
    fn stream_ice_servers_are_configurable_and_turn_requires_credentials() {
        let mut env = valid_env();
        env.insert(
            "STUN_URLS".into(),
            "stun:stun.example.test:3478, stun:stun2.example.test".into(),
        );
        env.insert(
            "TURN_URLS".into(),
            "turn:turn.example.test:3478?transport=udp".into(),
        );
        let error = Config::from_lookup(|key| env.get(key).cloned()).unwrap_err();
        assert!(error.to_string().contains("TURN_USERNAME"));
        env.insert("TURN_USERNAME".into(), "alice".into());
        let error = Config::from_lookup(|key| env.get(key).cloned()).unwrap_err();
        assert!(error.to_string().contains("TURN_CREDENTIAL"));
        env.insert("TURN_CREDENTIAL".into(), "secret".into());
        let config = Config::from_lookup(|key| env.get(key).cloned()).unwrap();
        assert_eq!(config.stream.stun_urls.len(), 2);
        let ice = config.stream.ice_servers_json();
        assert_eq!(ice[0]["urls"][0], "stun:stun.example.test:3478");
        assert_eq!(
            ice[1]["urls"][0],
            "turn:turn.example.test:3478?transport=udp"
        );
        assert_eq!(ice[1]["username"], "alice");
        assert_eq!(ice[1]["credential"], "secret");

        let mut bad = base_env();
        bad.insert("STUN_URLS".into(), "https://not-stun.example.test".into());
        assert!(Config::from_lookup(|key| bad.get(key).cloned()).is_err());
        bad.insert("STUN_URLS".into(), "stun:ok.example.test".into());
        bad.insert("TURN_USERNAME".into(), "orphan".into());
        assert!(Config::from_lookup(|key| bad.get(key).cloned()).is_err());
    }

    #[test]
    fn google_and_other_providers_are_optional() {
        let env = base_env();
        let config = Config::from_lookup(|key| env.get(key).cloned()).unwrap();
        assert!(config.google_client_ids.is_empty());
        assert!(config.yandex.is_none());
        assert!(config.github.is_none());
        assert!(config.smtp.is_none());
    }

    #[test]
    fn rejects_short_secrets() {
        let mut env = valid_env();
        env.insert("JWT_SECRET".to_string(), "short".to_string());
        let error = Config::from_lookup(|key| env.get(key).cloned()).unwrap_err();
        assert!(error.to_string().contains("JWT_SECRET"));
    }

    #[test]
    fn rejects_missing_required_variables() {
        let mut env = valid_env();
        env.remove("JWT_SECRET");
        let error = Config::from_lookup(|key| env.get(key).cloned()).unwrap_err();
        assert!(error.to_string().contains("JWT_SECRET"));
    }

    #[test]
    fn supports_multiple_google_audiences() {
        let mut env = valid_env();
        env.insert(
            "GOOGLE_CLIENT_ID".to_string(),
            "web-client.apps.googleusercontent.com, android-client.apps.googleusercontent.com"
                .to_string(),
        );
        let config = Config::from_lookup(|key| env.get(key).cloned()).unwrap();
        assert_eq!(config.google_client_ids.len(), 2);
    }

    #[test]
    fn parses_all_three_new_providers() {
        let mut env = valid_env();
        env.insert("YANDEX_CLIENT_ID".into(), "yandex-id".into());
        env.insert("YANDEX_CLIENT_SECRET".into(), "yandex-secret".into());
        env.insert(
            "YANDEX_REDIRECT_URI".into(),
            "https://api.example.test/api/v1/auth/yandex/callback".into(),
        );
        env.insert("GITHUB_CLIENT_ID".into(), "github-id".into());
        env.insert("GITHUB_CLIENT_SECRET".into(), "github-secret".into());
        env.insert(
            "GITHUB_REDIRECT_URI".into(),
            "https://api.example.test/api/v1/auth/github/callback".into(),
        );
        env.insert("SMTP_HOST".into(), "smtp.example.test".into());
        env.insert("SMTP_PORT".into(), "587".into());
        env.insert("SMTP_USERNAME".into(), "mailer".into());
        env.insert("SMTP_PASSWORD".into(), "smtp-secret".into());
        env.insert(
            "SMTP_FROM".into(),
            "ZanshinDesk <no-reply@example.test>".into(),
        );

        let config = Config::from_lookup(|key| env.get(key).cloned()).unwrap();
        let yandex = config.yandex.expect("yandex configured");
        assert_eq!(yandex.client.client_secret, "yandex-secret");
        let github = config.github.expect("github configured");
        assert_eq!(
            github.client.redirect_uri,
            "https://api.example.test/api/v1/auth/github/callback"
        );
        let smtp = config.smtp.expect("smtp configured");
        assert_eq!(smtp.port, 587);
        assert_eq!(smtp.tls, SmtpTlsMode::StartTls);
    }

    #[test]
    fn partial_oauth_settings_are_rejected() {
        let mut env = valid_env();
        env.insert("YANDEX_CLIENT_ID".into(), "yandex-id".into());
        let error = Config::from_lookup(|key| env.get(key).cloned()).unwrap_err();
        assert!(error.to_string().contains("YANDEX_CLIENT_SECRET"));

        let mut env = base_env();
        env.insert("GITHUB_CLIENT_ID".into(), "github-id".into());
        env.insert("GITHUB_CLIENT_SECRET".into(), "github-secret".into());
        let error = Config::from_lookup(|key| env.get(key).cloned()).unwrap_err();
        assert!(error.to_string().contains("GITHUB_REDIRECT_URI"));
    }

    #[test]
    fn smtp_requires_host_from_and_safe_tls() {
        let mut env = base_env();
        env.insert("SMTP_HOST".into(), "smtp.example.test".into());
        let error = Config::from_lookup(|key| env.get(key).cloned()).unwrap_err();
        assert!(error.to_string().contains("SMTP_FROM"));

        let mut env = base_env();
        env.insert("SMTP_HOST".into(), "smtp.example.test".into());
        env.insert("SMTP_FROM".into(), "no-reply@example.test".into());
        env.insert("SMTP_TLS".into(), "none".into());
        let error = Config::from_lookup(|key| env.get(key).cloned()).unwrap_err();
        assert!(error.to_string().contains("SMTP_TLS=none"));

        let mut env = base_env();
        env.insert("SMTP_HOST".into(), "127.0.0.1".into());
        env.insert("SMTP_PORT".into(), "1025".into());
        env.insert("SMTP_FROM".into(), "no-reply@example.test".into());
        env.insert("SMTP_TLS".into(), "none".into());
        let config = Config::from_lookup(|key| env.get(key).cloned()).unwrap();
        let smtp = config.smtp.unwrap();
        assert_eq!(smtp.tls, SmtpTlsMode::None);
        assert_eq!(smtp.port, 1025);
    }
}
