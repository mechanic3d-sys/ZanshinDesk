use std::time::{Duration, Instant};

use async_trait::async_trait;
use jsonwebtoken::errors::ErrorKind;
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use tokio::sync::RwLock;

use crate::error::AppError;

const GOOGLE_ISSUERS: [&str; 2] = ["accounts.google.com", "https://accounts.google.com"];
const DEFAULT_CACHE_SECONDS: u64 = 3_600;
const MIN_CACHE_SECONDS: u64 = 60;
const MAX_CACHE_SECONDS: u64 = 86_400;

#[derive(Debug, Clone)]
pub struct GoogleIdentity {
    pub sub: String,
    pub email: String,
    pub email_verified: bool,
    pub name: Option<String>,
    pub picture: Option<String>,
}

#[async_trait]
pub trait GoogleTokenVerifier: Send + Sync {
    async fn verify(&self, id_token: &str) -> Result<GoogleIdentity, AppError>;
}

#[derive(Debug, Clone, Deserialize)]
struct Jwk {
    kid: Option<String>,
    kty: String,
    #[serde(default)]
    alg: Option<String>,
    #[serde(default, rename = "use")]
    key_use: Option<String>,
    n: Option<String>,
    e: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

#[derive(Debug, Default)]
struct JwksCache {
    keys: Vec<Jwk>,
    expires_at: Option<Instant>,
}

pub struct GoogleJwksVerifier {
    http: reqwest::Client,
    jwks_uri: String,
    client_ids: Vec<String>,
    leeway_secs: u64,
    cache: RwLock<JwksCache>,
}

impl GoogleJwksVerifier {
    pub fn new(
        jwks_uri: impl Into<String>,
        client_ids: Vec<String>,
        leeway_secs: u64,
    ) -> Result<Self, AppError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .connect_timeout(Duration::from_secs(5))
            .user_agent("ZanshinDesk-Backend/0.7.0")
            .build()
            .map_err(|error| {
                AppError::Internal(anyhow::Error::new(error).context("build HTTP client for JWKS"))
            })?;
        Ok(Self {
            http,
            jwks_uri: jwks_uri.into(),
            client_ids,
            leeway_secs,
            cache: RwLock::new(JwksCache::default()),
        })
    }

    async fn refresh_keys(&self, force: bool) -> Result<Vec<Jwk>, AppError> {
        let mut cache = self.cache.write().await;
        let fresh = cache
            .expires_at
            .map(|expires_at| Instant::now() < expires_at)
            .unwrap_or(false);
        if !force && fresh && !cache.keys.is_empty() {
            return Ok(cache.keys.clone());
        }

        let response = match self.http.get(&self.jwks_uri).send().await {
            Ok(response) => response,
            Err(error) => {
                if !force && !cache.keys.is_empty() {
                    tracing::warn!(%error, "Google JWKS refresh failed; using cached keys");
                    return Ok(cache.keys.clone());
                }
                tracing::error!(%error, "failed to fetch Google JWKS");
                return Err(AppError::Api {
                    status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    code: "google_keys_unavailable",
                    message:
                        "Не удалось проверить Google ID Token: сервис ключей Google недоступен."
                            .to_string(),
                });
            }
        };

        if !response.status().is_success() {
            tracing::error!(status = %response.status(), "Google JWKS endpoint returned an error");
            return Err(AppError::Api {
                status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
                code: "google_keys_unavailable",
                message: "Не удалось проверить Google ID Token: сервис ключей Google недоступен."
                    .to_string(),
            });
        }

        let max_age = response
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_max_age)
            .unwrap_or(DEFAULT_CACHE_SECONDS)
            .clamp(MIN_CACHE_SECONDS, MAX_CACHE_SECONDS);

        let jwks = response.json::<Jwks>().await.map_err(|error| {
            tracing::error!(%error, "invalid Google JWKS payload");
            AppError::Api {
                status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
                code: "google_keys_unavailable",
                message: "Не удалось проверить Google ID Token: сервис ключей Google вернул некорректный ответ."
                    .to_string(),
            }
        })?;

        if jwks.keys.is_empty() {
            return Err(AppError::Api {
                status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
                code: "google_keys_unavailable",
                message: "Сервис ключей Google вернул пустой список ключей.".to_string(),
            });
        }

        cache.keys = jwks.keys;
        cache.expires_at = Some(Instant::now() + Duration::from_secs(max_age));
        Ok(cache.keys.clone())
    }

    async fn signing_key(&self, kid: &str) -> Result<Jwk, AppError> {
        {
            let cache = self.cache.read().await;
            let fresh = cache
                .expires_at
                .map(|expires_at| Instant::now() < expires_at)
                .unwrap_or(false);
            if fresh {
                if let Some(key) = find_key(&cache.keys, kid) {
                    return Ok(key);
                }
            }
        }

        // Refresh once (or use the cache if still fresh), then retry once with a
        // forced fetch in case Google rotated keys since the last download.
        let keys = self.refresh_keys(false).await?;
        if let Some(key) = find_key(&keys, kid) {
            return Ok(key);
        }
        let keys = self.refresh_keys(true).await?;
        find_key(&keys, kid).ok_or_else(|| {
            AppError::unauthorized(
                "invalid_google_token",
                "Не удалось подтвердить подпись Google ID Token.",
            )
        })
    }
}

fn find_key(keys: &[Jwk], kid: &str) -> Option<Jwk> {
    keys.iter()
        .find(|key| {
            key.kid.as_deref() == Some(kid)
                && key.kty == "RSA"
                && key.key_use.as_deref().map(|u| u == "sig").unwrap_or(true)
                && key.alg.as_deref().map(|a| a == "RS256").unwrap_or(true)
                && key.n.is_some()
                && key.e.is_some()
        })
        .cloned()
}

fn parse_max_age(header: &str) -> Option<u64> {
    header.split(',').find_map(|part| {
        let part = part.trim();
        let (name, value) = part.split_once('=')?;
        if name.trim().eq_ignore_ascii_case("max-age") {
            value.trim().trim_matches('"').parse::<u64>().ok()
        } else {
            None
        }
    })
}

#[derive(Debug, Deserialize)]
struct GoogleClaims {
    sub: Option<String>,
    email: Option<String>,
    #[serde(default, deserialize_with = "deserialize_bool_or_string")]
    email_verified: Option<bool>,
    name: Option<String>,
    picture: Option<String>,
}

fn deserialize_bool_or_string<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::Bool(flag)) => Some(flag),
        Some(serde_json::Value::String(text)) => match text.as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    })
}

#[async_trait]
impl GoogleTokenVerifier for GoogleJwksVerifier {
    async fn verify(&self, id_token: &str) -> Result<GoogleIdentity, AppError> {
        if id_token.is_empty() || id_token.len() > 16_384 {
            return Err(AppError::unauthorized(
                "invalid_google_token",
                "Некорректный Google ID Token.",
            ));
        }

        let header = decode_header(id_token).map_err(|_| {
            AppError::unauthorized("invalid_google_token", "Некорректный Google ID Token.")
        })?;
        if header.alg != Algorithm::RS256 {
            return Err(AppError::unauthorized(
                "invalid_google_token",
                "Google ID Token должен быть подписан алгоритмом RS256.",
            ));
        }
        let kid = header.kid.ok_or_else(|| {
            AppError::unauthorized("invalid_google_token", "В Google ID Token отсутствует kid.")
        })?;
        let key = self.signing_key(&kid).await?;

        let decoding_key = DecodingKey::from_rsa_components(
            key.n.as_deref().unwrap_or_default(),
            key.e.as_deref().unwrap_or_default(),
        )
        .map_err(|error| {
            tracing::error!(%error, "invalid RSA components in Google JWKS");
            AppError::Api {
                status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
                code: "google_keys_unavailable",
                message: "Не удалось проверить Google ID Token: некорректный ключ Google."
                    .to_string(),
            }
        })?;

        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&GOOGLE_ISSUERS);
        validation.set_audience(&self.client_ids);
        validation.leeway = self.leeway_secs;
        validation.validate_exp = true;

        let token_data =
            decode::<GoogleClaims>(id_token, &decoding_key, &validation).map_err(|error| {
                tracing::warn!(reason = ?error.kind(), "Google ID Token rejected");
                match error.kind() {
                    ErrorKind::ExpiredSignature => AppError::unauthorized(
                        "google_token_expired",
                        "Срок действия Google ID Token истёк. Попробуйте войти ещё раз.",
                    ),
                    _ => AppError::unauthorized(
                        "invalid_google_token",
                        "Не удалось проверить Google ID Token.",
                    ),
                }
            })?;

        let claims = token_data.claims;
        let sub = claims.sub.unwrap_or_default().trim().to_string();
        if sub.is_empty() || sub.len() > 255 {
            return Err(AppError::unauthorized(
                "invalid_google_token",
                "Google ID Token не содержит корректный идентификатор пользователя.",
            ));
        }
        if claims.email_verified != Some(true) {
            return Err(AppError::forbidden(
                "google_email_not_verified",
                "Email Google-аккаунта не подтверждён.",
            ));
        }
        let email = claims.email.unwrap_or_default().trim().to_lowercase();
        if email.is_empty() || email.len() > 320 || !email.contains('@') {
            return Err(AppError::unauthorized(
                "invalid_google_token",
                "Google ID Token не содержит корректный email.",
            ));
        }
        let picture = claims
            .picture
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty() && value.len() <= 2_048);
        let name = claims
            .name
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());

        Ok(GoogleIdentity {
            sub,
            email,
            email_verified: true,
            name,
            picture,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cache_control_max_age() {
        assert_eq!(
            parse_max_age("public, max-age=1234, must-revalidate"),
            Some(1234)
        );
        assert_eq!(parse_max_age("max-age=\"42\""), Some(42));
        assert_eq!(parse_max_age("no-store"), None);
    }

    #[test]
    fn email_verified_accepts_bool_and_string() {
        let a: GoogleClaims =
            serde_json::from_value(serde_json::json!({"email_verified": true})).unwrap();
        let b: GoogleClaims =
            serde_json::from_value(serde_json::json!({"email_verified": "true"})).unwrap();
        let c: GoogleClaims =
            serde_json::from_value(serde_json::json!({"email_verified": "false"})).unwrap();
        assert_eq!(a.email_verified, Some(true));
        assert_eq!(b.email_verified, Some(true));
        assert_eq!(c.email_verified, Some(false));
    }
}
