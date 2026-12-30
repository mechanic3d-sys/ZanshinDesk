use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use reqwest::header::ACCEPT;
use reqwest::Client;
use serde::Deserialize;
use url::Url;

use crate::config::{GithubConfig, YandexConfig};
use crate::error::AppError;
use crate::validation::normalize_email;

const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const USER_AGENT: &str = "ZanshinDesk-Backend/0.7.0";
const GITHUB_SCOPE: &str = "read:user user:email";

/// Normalized, provider-verified profile. Only values returned by the provider's
/// own API after a server-side code exchange end up here.
#[derive(Debug, Clone)]
pub struct OAuthProfile {
    pub subject: String,
    pub email: Option<String>,
    pub email_verified: bool,
    pub name: Option<String>,
    pub picture_url: Option<String>,
    /// Provider login/handle (for GitHub this is the public `login`, e.g. `octocat`).
    /// Never a token or secret; persisted only for profile display in the client.
    pub username: Option<String>,
}

#[async_trait]
pub trait OAuthProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;

    fn is_configured(&self) -> bool;

    /// Redirect URI registered in the provider console and used for both the
    /// authorization request and the server-side code exchange.
    fn redirect_uri(&self) -> Result<String, AppError>;

    fn authorize_url(
        &self,
        redirect_uri: &str,
        state: &str,
        code_challenge: &str,
    ) -> Result<String, AppError>;

    async fn exchange_code(
        &self,
        code: &str,
        redirect_uri: &str,
        code_verifier: &str,
    ) -> Result<OAuthProfile, AppError>;
}

fn oauth_failure(provider: &str, reason: &str) -> AppError {
    AppError::Api {
        status: StatusCode::BAD_GATEWAY,
        code: "oauth_exchange_failed",
        message: format!("Не удалось подтвердить вход через {provider}: {reason}"),
    }
}

fn build_http_client() -> Client {
    Client::builder()
        .timeout(HTTP_TIMEOUT)
        .connect_timeout(HTTP_CONNECT_TIMEOUT)
        .user_agent(USER_AGENT)
        .build()
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "failed to build configured OAuth HTTP client; using default");
            Client::new()
        })
}

fn not_configured(provider: &str) -> AppError {
    AppError::Api {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: "oauth_not_configured",
        message: format!("Вход через {provider} не настроен на сервере."),
    }
}

fn clean_optional(value: Option<String>, max_chars: usize) -> Option<String> {
    value.map(|text| text.trim().to_string()).filter(|text| {
        !text.is_empty() && text.chars().count() <= max_chars && !text.chars().any(char::is_control)
    })
}

fn clean_picture(value: Option<String>) -> Option<String> {
    let text = value?.trim().to_string();
    if text.is_empty() || text.len() > 2048 || text.chars().any(char::is_control) {
        return None;
    }
    let parsed = Url::parse(&text).ok()?;
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return None;
    }
    Some(text)
}

// ---------------------------------------------------------------------------
// Yandex ID
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct YandexOAuthProvider {
    config: Option<YandexConfig>,
    http: Client,
}

impl YandexOAuthProvider {
    pub fn new(config: Option<YandexConfig>) -> Self {
        Self {
            config,
            http: build_http_client(),
        }
    }

    pub fn is_configured(&self) -> bool {
        self.config.is_some()
    }
}

#[derive(Debug, Deserialize)]
struct YandexTokenResponse {
    access_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum IdValue {
    String(String),
    Integer(i64),
}

impl IdValue {
    fn into_string(self) -> String {
        match self {
            Self::String(value) => value,
            Self::Integer(value) => value.to_string(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct YandexUserInfo {
    id: IdValue,
    #[serde(default)]
    login: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    real_name: Option<String>,
    #[serde(default)]
    first_name: Option<String>,
    #[serde(default)]
    last_name: Option<String>,
    #[serde(default)]
    default_email: Option<String>,
    #[serde(default)]
    emails: Option<Vec<String>>,
    #[serde(default)]
    default_avatar_id: Option<String>,
    #[serde(default)]
    is_avatar_empty: Option<bool>,
}

impl YandexOAuthProvider {
    fn configured(&self) -> Result<&YandexConfig, AppError> {
        self.config
            .as_ref()
            .ok_or_else(|| not_configured("Яндекс ID"))
    }
}

#[async_trait]
impl OAuthProvider for YandexOAuthProvider {
    fn provider_name(&self) -> &'static str {
        "yandex"
    }

    fn is_configured(&self) -> bool {
        self.config.is_some()
    }

    fn redirect_uri(&self) -> Result<String, AppError> {
        Ok(self.configured()?.client.redirect_uri.clone())
    }

    fn authorize_url(
        &self,
        redirect_uri: &str,
        state: &str,
        code_challenge: &str,
    ) -> Result<String, AppError> {
        let config = self.configured()?;
        let mut url =
            Url::parse(&format!("{}/authorize", config.oauth_base_url)).map_err(|error| {
                AppError::Internal(anyhow::Error::new(error).context("Yandex authorize URL"))
            })?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &config.client.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("state", state)
            .append_pair("code_challenge", code_challenge)
            .append_pair("code_challenge_method", "S256");
        Ok(url.into())
    }

    async fn exchange_code(
        &self,
        code: &str,
        redirect_uri: &str,
        code_verifier: &str,
    ) -> Result<OAuthProfile, AppError> {
        let config = self.configured()?;
        let response = self
            .http
            .post(format!("{}/token", config.oauth_base_url))
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("client_id", config.client.client_id.as_str()),
                ("client_secret", config.client.client_secret.as_str()),
                ("redirect_uri", redirect_uri),
                ("code_verifier", code_verifier),
            ])
            .send()
            .await
            .map_err(|error| {
                tracing::warn!(provider = "yandex", error = %error, "Yandex token endpoint request failed");
                oauth_failure("Яндекс ID", "сервис Яндекса временно недоступен")
            })?;

        let status = response.status();
        let body = response
            .json::<YandexTokenResponse>()
            .await
            .map_err(|_| oauth_failure("Яндекс ID", "некорректный ответ сервера токенов"))?;
        if !status.is_success() || body.error.is_some() {
            tracing::warn!(
                provider = "yandex",
                status = %status,
                error = body.error.as_deref().unwrap_or("invalid_response"),
                "Yandex token exchange rejected"
            );
            let _ = body.error_description;
            return Err(oauth_failure(
                "Яндекс ID",
                "неверный или просроченный authorization code",
            ));
        }
        let access_token = body
            .access_token
            .filter(|token| !token.trim().is_empty())
            .ok_or_else(|| oauth_failure("Яндекс ID", "сервер токенов не вернул access token"))?;

        let info_response = self
            .http
            .get(format!("{}/info", config.login_base_url))
            .query(&[("format", "json")])
            .header("Authorization", format!("OAuth {access_token}"))
            .send()
            .await
            .map_err(|error| {
                tracing::warn!(provider = "yandex", error = %error, "Yandex userinfo request failed");
                oauth_failure("Яндекс ID", "не удалось получить профиль пользователя")
            })?;
        if !info_response.status().is_success() {
            tracing::warn!(provider = "yandex", status = %info_response.status(), "Yandex userinfo rejected");
            return Err(oauth_failure(
                "Яндекс ID",
                "не удалось получить профиль пользователя",
            ));
        }
        let info = info_response
            .json::<YandexUserInfo>()
            .await
            .map_err(|_| oauth_failure("Яндекс ID", "некорректный профиль пользователя"))?;

        let subject = info.id.into_string().trim().to_string();
        if subject.is_empty() || subject.len() > 512 || subject.chars().any(char::is_control) {
            return Err(oauth_failure(
                "Яндекс ID",
                "сервер вернул некорректный идентификатор пользователя",
            ));
        }

        let email = info
            .default_email
            .and_then(|value| normalize_email(&value))
            .or_else(|| {
                info.emails
                    .unwrap_or_default()
                    .into_iter()
                    .find_map(|value| normalize_email(&value))
            });
        let email_verified = email.is_some();

        let first_last = match (
            clean_optional(info.first_name, 100),
            clean_optional(info.last_name, 100),
        ) {
            (Some(first), Some(last)) => Some(format!("{first} {last}")),
            (Some(first), None) => Some(first),
            (None, Some(last)) => Some(last),
            (None, None) => None,
        };
        let login = clean_optional(info.login, 100);
        let name = clean_optional(info.display_name, 100)
            .or_else(|| clean_optional(info.real_name, 100))
            .or(first_last)
            .or_else(|| login.clone());

        let picture_url = if info.is_avatar_empty == Some(true) {
            None
        } else {
            clean_optional(info.default_avatar_id, 512).map(|avatar_id| {
                format!("https://avatars.yandex.net/get-yapic/{avatar_id}/islands-200")
            })
        };

        Ok(OAuthProfile {
            subject,
            email,
            email_verified,
            name,
            picture_url: clean_picture(picture_url),
            username: login,
        })
    }
}

// ---------------------------------------------------------------------------
// GitHub
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct GithubOAuthProvider {
    config: Option<GithubConfig>,
    http: Client,
}

impl GithubOAuthProvider {
    pub fn new(config: Option<GithubConfig>) -> Self {
        Self {
            config,
            http: build_http_client(),
        }
    }

    pub fn is_configured(&self) -> bool {
        self.config.is_some()
    }

    fn configured(&self) -> Result<&GithubConfig, AppError> {
        self.config.as_ref().ok_or_else(|| not_configured("GitHub"))
    }
}

#[derive(Debug, Deserialize)]
struct GithubTokenResponse {
    access_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubUser {
    id: u64,
    #[serde(default)]
    login: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    avatar_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubEmail {
    email: String,
    #[serde(default)]
    primary: bool,
    #[serde(default)]
    verified: bool,
}

#[async_trait]
impl OAuthProvider for GithubOAuthProvider {
    fn provider_name(&self) -> &'static str {
        "github"
    }

    fn is_configured(&self) -> bool {
        self.config.is_some()
    }

    fn redirect_uri(&self) -> Result<String, AppError> {
        Ok(self.configured()?.client.redirect_uri.clone())
    }

    fn authorize_url(
        &self,
        redirect_uri: &str,
        state: &str,
        code_challenge: &str,
    ) -> Result<String, AppError> {
        let config = self.configured()?;
        let mut url = Url::parse(&format!("{}/login/oauth/authorize", config.oauth_base_url))
            .map_err(|error| {
                AppError::Internal(anyhow::Error::new(error).context("GitHub authorize URL"))
            })?;
        url.query_pairs_mut()
            .append_pair("client_id", &config.client.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("scope", GITHUB_SCOPE)
            .append_pair("state", state)
            .append_pair("code_challenge", code_challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("allow_signup", "true");
        Ok(url.into())
    }

    async fn exchange_code(
        &self,
        code: &str,
        redirect_uri: &str,
        code_verifier: &str,
    ) -> Result<OAuthProfile, AppError> {
        let config = self.configured()?;
        let response = self
            .http
            .post(format!("{}/login/oauth/access_token", config.oauth_base_url))
            .header(ACCEPT, "application/json")
            .form(&[
                ("client_id", config.client.client_id.as_str()),
                ("client_secret", config.client.client_secret.as_str()),
                ("code", code),
                ("redirect_uri", redirect_uri),
                ("code_verifier", code_verifier),
            ])
            .send()
            .await
            .map_err(|error| {
                tracing::warn!(provider = "github", error = %error, "GitHub token endpoint request failed");
                oauth_failure("GitHub", "сервис GitHub временно недоступен")
            })?;

        let status = response.status();
        let body = response
            .json::<GithubTokenResponse>()
            .await
            .map_err(|_| oauth_failure("GitHub", "некорректный ответ сервера токенов"))?;
        if !status.is_success() || body.error.is_some() {
            tracing::warn!(
                provider = "github",
                status = %status,
                error = body.error.as_deref().unwrap_or("invalid_response"),
                "GitHub token exchange rejected"
            );
            let _ = body.error_description;
            return Err(oauth_failure(
                "GitHub",
                "неверный или просроченный authorization code",
            ));
        }
        let access_token = body
            .access_token
            .filter(|token| !token.trim().is_empty())
            .ok_or_else(|| oauth_failure("GitHub", "сервер токенов не вернул access token"))?;

        let user_response = self
            .http
            .get(format!("{}/user", config.api_base_url))
            .header("Authorization", format!("Bearer {access_token}"))
            .header(ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await
            .map_err(|error| {
                tracing::warn!(provider = "github", error = %error, "GitHub user request failed");
                oauth_failure("GitHub", "не удалось получить профиль пользователя")
            })?;
        if !user_response.status().is_success() {
            tracing::warn!(provider = "github", status = %user_response.status(), "GitHub user token rejected");
            return Err(oauth_failure("GitHub", "GitHub отклонил токен доступа"));
        }
        let user = user_response
            .json::<GithubUser>()
            .await
            .map_err(|_| oauth_failure("GitHub", "некорректный профиль пользователя"))?;

        // Use the verified email from the official /user/emails endpoint instead of
        // trusting the public profile email (which may be absent or unverified).
        let emails_response = self
            .http
            .get(format!("{}/user/emails", config.api_base_url))
            .header("Authorization", format!("Bearer {access_token}"))
            .header(ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await;
        let verified_emails: Vec<GithubEmail> = match emails_response {
            Ok(response) if response.status().is_success() => response
                .json::<Vec<GithubEmail>>()
                .await
                .unwrap_or_default(),
            Ok(response) => {
                tracing::warn!(provider = "github", status = %response.status(), "GitHub emails endpoint unavailable; continuing without email");
                Vec::new()
            }
            Err(error) => {
                tracing::warn!(provider = "github", error = %error, "GitHub emails request failed; continuing without email");
                Vec::new()
            }
        };
        let chosen_email = verified_emails
            .iter()
            .filter(|entry| entry.verified)
            .min_by_key(|entry| if entry.primary { 0 } else { 1 })
            .and_then(|entry| normalize_email(&entry.email));
        let _ = user.email;
        let email_verified = chosen_email.is_some();

        if user.id == 0 {
            return Err(oauth_failure(
                "GitHub",
                "сервер вернул некорректный идентификатор пользователя",
            ));
        }
        let subject = user.id.to_string();
        let login = clean_optional(user.login, 100);
        let name = clean_optional(user.name, 100).or_else(|| login.clone());

        Ok(OAuthProfile {
            subject,
            email: chosen_email,
            email_verified,
            name,
            picture_url: clean_picture(user.avatar_url),
            username: login,
        })
    }
}
