use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::db::{AuthIdentityRow, ComputerRow, UserRow};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserDto {
    pub id: Uuid,
    pub name: String,
    pub email: String,
    pub picture: Option<String>,
    /// Public GitHub login/handle when a GitHub identity is linked (display only).
    pub github_username: Option<String>,
    /// Provider that authenticated the current session: google, yandex, github or email.
    pub auth_provider: Option<String>,
}

impl From<UserRow> for UserDto {
    fn from(row: UserRow) -> Self {
        Self {
            id: row.id,
            name: row.name,
            email: row.email,
            picture: row.picture_url,
            github_username: row.github_login,
            auth_provider: None,
        }
    }
}

impl UserDto {
    pub fn with_auth_provider(mut self, provider: Option<&str>) -> Self {
        self.auth_provider = provider.map(ToOwned::to_owned);
        self
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthResponse {
    pub access_token: String,
    pub access_expires_at: i64,
    pub refresh_token: String,
    pub refresh_expires_at: i64,
    pub user: UserDto,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoogleAuthRequest {
    pub id_token: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshRequest {
    pub refresh_token: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogoutRequest {
    pub refresh_token: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthStartRequest {
    /// `"login"` (default) or `"link"` (requires an authenticated session).
    #[serde(default)]
    pub mode: Option<String>,
    /// Optional client-generated nonce; when present the exchange must repeat it.
    #[serde(default)]
    pub client_nonce: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthStartResponse {
    pub authorization_url: String,
    pub expires_at: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthExchangeRequest {
    pub ticket: String,
    #[serde(default)]
    pub client_nonce: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailRequest {
    pub email: String,
    #[serde(default)]
    pub mode: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailRequestResponse {
    pub status: &'static str,
    pub expires_at: i64,
    pub resend_after_secs: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailVerifyRequest {
    pub email: String,
    pub code: String,
    #[serde(default)]
    pub mode: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityDto {
    pub provider: String,
    pub email: Option<String>,
    pub email_verified: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<AuthIdentityRow> for IdentityDto {
    fn from(row: AuthIdentityRow) -> Self {
        Self {
            provider: row.provider,
            email: row.provider_email,
            email_verified: row.email_verified,
            created_at: to_millis(row.created_at),
            updated_at: to_millis(row.updated_at),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentitiesResponse {
    pub identities: Vec<IdentityDto>,
}

impl IdentitiesResponse {
    pub fn from_rows(rows: Vec<AuthIdentityRow>) -> Self {
        Self {
            identities: rows.into_iter().map(IdentityDto::from).collect(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnlinkIdentityRequest {
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderStatusResponse {
    pub yandex: bool,
    pub github: bool,
    pub email: bool,
    pub google: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerDto {
    pub id: Uuid,
    pub account_id: Uuid,
    pub name: String,
    pub hostname: String,
    pub platform: String,
    pub is_online: bool,
    pub last_seen: Option<i64>,
    pub last_connected_at: Option<i64>,
    pub created_at: i64,
}

impl From<ComputerRow> for ComputerDto {
    fn from(row: ComputerRow) -> Self {
        Self {
            id: row.id,
            account_id: row.owner_id,
            name: row.name,
            hostname: row.hostname,
            platform: row.platform,
            is_online: row.is_online,
            last_seen: row.last_seen_at.map(to_millis),
            last_connected_at: row.last_connected_at.map(to_millis),
            created_at: to_millis(row.created_at),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingCodeDto {
    pub code: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidatePairingRequest {
    pub code: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidatePairingResponse {
    pub valid: bool,
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostRegisterRequest {
    pub pairing_code: String,
    pub hostname: String,
    pub platform: String,
    pub public_key: Option<String>,
    /// Optional human-friendly name. When omitted the hostname is used.
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostRegisterResponse {
    pub computer: ComputerDto,
    pub host_token: String,
    pub host_id: Uuid,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HostHeartbeatRequest {
    /// `false` asks the backend to mark the computer offline (same as `/host/disconnect`).
    #[serde(default = "default_true")]
    pub online: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostHeartbeatResponse {
    pub computer: ComputerDto,
}

pub fn to_millis(value: DateTime<Utc>) -> i64 {
    value.timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_computer_with_camel_case_fields() {
        let row = ComputerRow {
            id: Uuid::nil(),
            owner_id: Uuid::nil(),
            name: "Домашний ПК".into(),
            hostname: "home-pc".into(),
            platform: "windows".into(),
            is_online: true,
            last_seen_at: None,
            last_connected_at: None,
            created_at: DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
        };
        let value = serde_json::to_value(ComputerDto::from(row)).unwrap();
        assert_eq!(value["accountId"], Uuid::nil().to_string());
        assert_eq!(value["isOnline"], true);
        assert_eq!(value["lastSeen"], serde_json::Value::Null);
        assert_eq!(value["createdAt"], 1_700_000_000_000_i64);
        assert!(value.get("account_id").is_none());
    }
}
