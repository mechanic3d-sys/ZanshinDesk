use std::fmt;

/// Errors surfaced by the Host core. None of them ever contain the host token
/// or other credentials; messages are safe to show in the desktop UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    /// Local validation failed before any network request was made.
    InvalidInput { code: &'static str, message: String },
    /// Transport-level failure (DNS, TLS, timeout, WebSocket drop).
    Network(String),
    /// Backend returned a structured `{"error":{"code","message"}}` response.
    Api {
        status: u16,
        code: String,
        message: String,
    },
    /// Backend rejected the stored host token (HTTP 401/403). The computer
    /// may have been deleted from the Android account or paired again.
    TokenRejected,
    /// Windows Credential Manager could not be read or written.
    Storage(String),
    /// Unexpected local failure (for example a stopped engine task).
    Internal(String),
}

impl HostError {
    pub fn invalid(code: &'static str, message: impl Into<String>) -> Self {
        Self::InvalidInput {
            code,
            message: message.into(),
        }
    }

    pub fn network(detail: impl Into<String>) -> Self {
        let detail = detail.into();
        let detail: String = detail.chars().take(200).collect();
        Self::Network(detail)
    }

    pub fn storage(detail: impl Into<String>) -> Self {
        let detail: String = detail.into().chars().take(200).collect();
        Self::Storage(detail)
    }

    /// Stable machine-readable code for the UI and tests.
    pub fn code(&self) -> String {
        match self {
            Self::InvalidInput { code, .. } => (*code).to_string(),
            Self::Network(_) => "network_error".to_string(),
            Self::Api { code, .. } => code.clone(),
            Self::TokenRejected => "invalid_host_token".to_string(),
            Self::Storage(_) => "storage_error".to_string(),
            Self::Internal(_) => "internal_error".to_string(),
        }
    }

    /// User-facing Russian message. Backend messages are already localized.
    pub fn user_message(&self) -> String {
        match self {
            Self::InvalidInput { message, .. } => message.clone(),
            Self::Api { message, .. } => message.clone(),
            Self::Network(detail) if detail == "dns_tcp_tls" => "Не удалось установить защищённое соединение ни с одним адресом сервера.".into(),
            Self::Network(detail) if detail == "timeout" => "Сервер не ответил вовремя. Повторите подключение.".into(),
            Self::Network(_) => {
                "Не удалось связаться с сервером ZanshinDesk. Проверьте подключение к интернету и попробуйте ещё раз.".to_string()
            }
            Self::TokenRejected => {
                "Компьютер отвязан от аккаунта или токен недействителен. Введите новый код привязки из приложения."
                    .to_string()
            }
            Self::Storage(_) => {
                "Не удалось обратиться к защищённому хранилищу Windows Credential Manager.".to_string()
            }
            Self::Internal(_) => {
                "Внутренняя ошибка приложения. Перезапустите ZanshinDesk Host.".to_string()
            }
        }
    }

    /// Same as [Self::user_message] but keeps a short technical detail for
    /// network/storage failures to make diagnostics easier.
    pub fn user_message_with_detail(&self) -> String {
        match self {
            Self::Network(detail) | Self::Storage(detail) if !detail.is_empty() => {
                format!("{} ({detail})", self.user_message())
            }
            _ => self.user_message(),
        }
    }
}

impl fmt::Display for HostError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput { code, message } => write!(formatter, "{code}: {message}"),
            Self::Network(detail) => write!(formatter, "network error: {detail}"),
            Self::Api {
                status,
                code,
                message,
            } => write!(formatter, "backend error {status} ({code}): {message}"),
            Self::TokenRejected => write!(formatter, "host token rejected by backend"),
            Self::Storage(detail) => write!(formatter, "secure storage error: {detail}"),
            Self::Internal(detail) => write!(formatter, "internal error: {detail}"),
        }
    }
}

impl std::error::Error for HostError {}
