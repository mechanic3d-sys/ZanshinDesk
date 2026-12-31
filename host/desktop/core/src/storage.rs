//! Secure persistence of the paired Host session.
//!
//! On Windows the whole session (including the bearer host token) is stored as a
//! single generic credential in Windows Credential Manager, which encrypts it
//! with DPAPI for the current user. Nothing is written to plain files in the
//! application directory.

use std::fmt;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::client::ClientDevice;
use crate::error::HostError;

/// Everything needed to resume Host presence after an application restart.
///
/// `Debug` is implemented manually so the host token never ends up in logs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredHostSession {
    pub server: String,
    pub host_token: String,
    pub computer_id: String,
    pub computer_name: String,
    pub hostname: String,
    #[serde(default)]
    pub paired_at_ms: i64,
    /// Last known safe info about the connected Android device. Cached so the
    /// Host can show it immediately after a restart and refresh it from the
    /// backend when presence resumes. Older stored sessions decode as `None`.
    #[serde(default)]
    pub client_device: Option<ClientDevice>,
}

impl fmt::Debug for StoredHostSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StoredHostSession")
            .field("server", &self.server)
            .field("host_token", &"<redacted>")
            .field("computer_id", &self.computer_id)
            .field("computer_name", &self.computer_name)
            .field("hostname", &self.hostname)
            .field("paired_at_ms", &self.paired_at_ms)
            .field("client_device", &self.client_device)
            .finish()
    }
}

pub trait SessionStore: Send + Sync {
    fn load(&self) -> Result<Option<StoredHostSession>, HostError>;
    fn save(&self, session: &StoredHostSession) -> Result<(), HostError>;
    fn clear(&self) -> Result<(), HostError>;
}

/// In-memory store used by tests.
#[derive(Default)]
pub struct MemorySessionStore {
    session: Mutex<Option<StoredHostSession>>,
}

impl MemorySessionStore {
    pub fn new(session: Option<StoredHostSession>) -> Self {
        Self {
            session: Mutex::new(session),
        }
    }
}

impl SessionStore for MemorySessionStore {
    fn load(&self) -> Result<Option<StoredHostSession>, HostError> {
        Ok(self
            .session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone())
    }

    fn save(&self, session: &StoredHostSession) -> Result<(), HostError> {
        *self
            .session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(session.clone());
        Ok(())
    }

    fn clear(&self) -> Result<(), HostError> {
        *self
            .session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        Ok(())
    }
}

/// Serializes the session for the credential blob. Kept separate for tests.
pub fn encode_session(session: &StoredHostSession) -> Result<String, HostError> {
    serde_json::to_string(session)
        .map_err(|_| HostError::storage("Не удалось сохранить сессию компьютера."))
}

pub fn decode_session(raw: &str) -> Result<StoredHostSession, HostError> {
    let session: StoredHostSession = serde_json::from_str(raw)
        .map_err(|_| HostError::storage("Сохранённая сессия компьютера повреждена."))?;
    if session.host_token.trim().is_empty() || session.server.trim().is_empty() {
        return Err(HostError::storage(
            "Сохранённая сессия компьютера неполная.",
        ));
    }
    Ok(session)
}

#[cfg(windows)]
mod windows_store {
    use super::*;

    pub const SERVICE: &str = "ZanshinDesk.Host";
    const ACCOUNT: &str = "paired-session";

    /// Windows Credential Manager (generic credential, DPAPI-encrypted for the
    /// current Windows user).
    pub struct WindowsCredentialStore {
        service: String,
        account: String,
    }

    impl Default for WindowsCredentialStore {
        fn default() -> Self {
            Self::new()
        }
    }

    impl WindowsCredentialStore {
        pub fn new() -> Self {
            Self {
                service: SERVICE.to_string(),
                account: ACCOUNT.to_string(),
            }
        }

        /// Custom service/account names, used by integration tests so they do
        /// not touch the real application credential.
        pub fn with_account(service: impl Into<String>, account: impl Into<String>) -> Self {
            Self {
                service: service.into(),
                account: account.into(),
            }
        }

        fn entry(&self) -> Result<keyring::Entry, HostError> {
            keyring::Entry::new(&self.service, &self.account)
                .map_err(|_| HostError::storage("Windows Credential Manager недоступен."))
        }
    }

    impl SessionStore for WindowsCredentialStore {
        fn load(&self) -> Result<Option<StoredHostSession>, HostError> {
            match self.entry()?.get_password() {
                Ok(raw) => decode_session(&raw).map(Some),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(_) => Err(HostError::storage(
                    "Не удалось прочитать защищённую сессию из Windows Credential Manager.",
                )),
            }
        }

        fn save(&self, session: &StoredHostSession) -> Result<(), HostError> {
            let raw = encode_session(session)?;
            self.entry()?.set_password(&raw).map_err(|_| {
                HostError::storage("Не удалось сохранить сессию в Windows Credential Manager.")
            })
        }

        fn clear(&self) -> Result<(), HostError> {
            match self.entry()?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(_) => Err(HostError::storage(
                    "Не удалось удалить защищённую сессию из Windows Credential Manager.",
                )),
            }
        }
    }
}

#[cfg(windows)]
pub use windows_store::WindowsCredentialStore;

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> StoredHostSession {
        StoredHostSession {
            server: "https://api.example.com".to_string(),
            host_token: "super-secret-host-token".to_string(),
            computer_id: "c1".to_string(),
            computer_name: "Домашний ПК".to_string(),
            hostname: "HOME-PC".to_string(),
            paired_at_ms: 1_700_000_000_000,
            client_device: Some(ClientDevice {
                name: Some("Vivo X300".to_string()),
                model: Some("vivo X300".to_string()),
                platform: Some("android".to_string()),
                os_version: Some("Android 16".to_string()),
            }),
        }
    }

    #[test]
    fn session_json_roundtrip_and_token_redaction_in_debug() {
        let session = sample();
        let raw = encode_session(&session).unwrap();
        assert!(raw.contains("hostToken"));
        assert_eq!(decode_session(&raw).unwrap(), session);

        let debug = format!("{session:?}");
        assert!(!debug.contains("super-secret-host-token"));
        assert!(debug.contains("redacted"));
    }

    #[test]
    fn decode_rejects_corrupted_or_empty_sessions() {
        assert!(decode_session("not json").is_err());
        assert!(decode_session(r#"{"server":"","hostToken":"x"}"#).is_err());
        assert!(decode_session(r#"{"server":"https://a","hostToken":"  "}"#).is_err());
        // Missing optional pairedAtMs still decodes for forward/backward compat.
        let decoded =
            decode_session(r#"{"server":"https://a","hostToken":"t","computerId":"c","computerName":"n","hostname":"h"}"#)
                .unwrap();
        assert_eq!(decoded.paired_at_ms, 0);
        // Sessions stored by 0.7.0 have no clientDevice and still decode.
        assert!(decoded.client_device.is_none());
    }

    #[test]
    fn session_with_client_device_is_saved_and_loaded() {
        let store = MemorySessionStore::default();
        store.save(&sample()).unwrap();
        let loaded = store.load().unwrap().unwrap();
        assert_eq!(
            loaded
                .client_device
                .as_ref()
                .and_then(ClientDevice::display_name),
            Some("Vivo X300")
        );
        assert_eq!(
            loaded
                .client_device
                .as_ref()
                .and_then(ClientDevice::platform_label),
            Some("Android".to_string())
        );
    }

    #[test]
    fn memory_store_saves_loads_and_clears() {
        let store = MemorySessionStore::default();
        assert!(store.load().unwrap().is_none());
        store.save(&sample()).unwrap();
        assert_eq!(store.load().unwrap(), Some(sample()));
        store.clear().unwrap();
        assert!(store.load().unwrap().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn windows_credential_manager_roundtrip() {
        let store = WindowsCredentialStore::with_account(
            "ZanshinDesk.Host.Tests",
            format!("session-test-{}", std::process::id()),
        );
        let _ = store.clear();
        assert!(store.load().unwrap().is_none());
        store.save(&sample()).unwrap();
        assert_eq!(store.load().unwrap(), Some(sample()));
        store.clear().unwrap();
        assert!(store.load().unwrap().is_none());
        // Clearing twice is fine.
        store.clear().unwrap();
    }
}
