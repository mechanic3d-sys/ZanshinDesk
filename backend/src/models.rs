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
    /// Sign-in method of the current session; `None` when it cannot be known.
    pub auth_provider: Option<String>,
    /// Present only for sessions signed in with GitHub.
    pub github: Option<GithubProfileDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubProfileDto {
    pub login: Option<String>,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

impl From<UserRow> for UserDto {
    fn from(row: UserRow) -> Self {
        Self {
            id: row.id,
            name: row.name,
            email: row.email,
            picture: row.picture_url,
            auth_provider: None,
            github: None,
        }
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

/// Safe, user-facing description of the Android client that requests a pairing
/// code. It is echoed back to the account's devices so the Windows Host can show
/// which phone is connected. It is never used to identify a device.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientDeviceDto {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub os_version: Option<String>,
}

impl ClientDeviceDto {
    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.model.is_none()
            && self.platform.is_none()
            && self.os_version.is_none()
    }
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
    /// Android device that issued the pairing code for this computer (0.7.1).
    pub client_device_name: Option<String>,
    pub client_device_model: Option<String>,
    pub client_device_platform: Option<String>,
    pub client_device_os_version: Option<String>,
    pub client_last_active_at: Option<i64>,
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
            client_device_name: row.client_device_name,
            client_device_model: row.client_device_model,
            client_device_platform: row.client_device_platform,
            client_device_os_version: row.client_device_os_version,
            client_last_active_at: row.client_last_active_at.map(to_millis),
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

/// Optional body for `POST /api/v1/pairing-codes`. Older (0.7.0) clients send
/// no body or `{}`; 0.7.1 clients add `clientDevice`. Unknown fields are ignored.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatePairingCodeRequest {
    #[serde(default)]
    pub client_device: Option<ClientDeviceDto>,
}

impl CreatePairingCodeRequest {
    /// `true` when the raw request body carried no usable JSON at all: empty,
    /// whitespace, or `null`. Kept for the 0.7.0 no-body compatibility path.
    pub fn is_absent(raw: &[u8]) -> bool {
        let trimmed = raw.trim_ascii();
        trimmed.is_empty() || trimmed == b"null"
    }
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
            client_device_name: Some("Vivo X300".into()),
            client_device_model: Some("vivo X300".into()),
            client_device_platform: Some("android".into()),
            client_device_os_version: Some("Android 16".into()),
            client_last_active_at: None,
        };
        let value = serde_json::to_value(ComputerDto::from(row)).unwrap();
        assert_eq!(value["accountId"], Uuid::nil().to_string());
        assert_eq!(value["isOnline"], true);
        assert_eq!(value["lastSeen"], serde_json::Value::Null);
        assert_eq!(value["createdAt"], 1_700_000_000_000_i64);
        assert!(value.get("account_id").is_none());
        assert_eq!(value["clientDeviceName"], "Vivo X300");
        assert_eq!(value["clientDeviceModel"], "vivo X300");
        assert_eq!(value["clientDevicePlatform"], "android");
        assert_eq!(value["clientDeviceOsVersion"], "Android 16");
        assert_eq!(value["clientLastActiveAt"], serde_json::Value::Null);
        // No token-like fields ever leave the backend in device payloads.
        assert!(value.get("hostToken").is_none());
        assert!(value.get("accessToken").is_none());
        assert!(value.get("refreshToken").is_none());
    }

    #[test]
    fn create_pairing_code_request_is_backward_compatible() {
        assert!(CreatePairingCodeRequest::is_absent(b""));
        assert!(CreatePairingCodeRequest::is_absent(b"  \n\t "));
        assert!(CreatePairingCodeRequest::is_absent(b" null "));
        assert!(!CreatePairingCodeRequest::is_absent(b"{}"));

        let legacy: CreatePairingCodeRequest = serde_json::from_str("{}").unwrap();
        assert!(legacy.client_device.is_none());

        let modern: CreatePairingCodeRequest = serde_json::from_str(
            r#"{"clientDevice":{"name":"Vivo X300","model":"vivo X300","platform":"Android","osVersion":"Android 16","extra":"ignored"}}"#,
        )
        .unwrap();
        let device = modern.client_device.unwrap();
        assert_eq!(device.name.as_deref(), Some("Vivo X300"));
        assert_eq!(device.platform.as_deref(), Some("Android"));
        assert_eq!(device.os_version.as_deref(), Some("Android 16"));
    }
}
