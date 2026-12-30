use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::Utc;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{self, RootCertStore};
use tokio_rustls::TlsConnector;
use uuid::Uuid;

use crate::config::{SmtpConfig, SmtpTlsMode};
use crate::error::AppError;
use crate::validation::normalize_email;

const SMTP_STEP_TIMEOUT: Duration = Duration::from_secs(20);
const SMTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const EHLO_NAME: &str = "zanshindesk.local";

/// Delivery abstraction so tests never need a real mailbox or SMTP credentials.
#[async_trait]
pub trait EmailSender: Send + Sync {
    fn is_available(&self) -> bool;

    async fn send_code(&self, to: &str, code: &str, ttl_secs: u64) -> Result<(), AppError>;
}

/// Used whenever SMTP_* variables are absent. It never pretends that a code was sent.
pub struct UnavailableEmailSender;

#[async_trait]
impl EmailSender for UnavailableEmailSender {
    fn is_available(&self) -> bool {
        false
    }

    async fn send_code(&self, _to: &str, _code: &str, _ttl_secs: u64) -> Result<(), AppError> {
        Err(AppError::Api {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "email_delivery_unavailable",
            message: "Отправка писем не настроена на сервере. Вход по электронной почте временно недоступен."
                .to_string(),
        })
    }
}

/// Parses `user@example.com` or `Display Name <user@example.com>` into
/// `(optional display name, address)`. Rejects header injection characters.
pub fn parse_mailbox(raw: &str) -> Option<(Option<String>, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 320 || trimmed.chars().any(char::is_control) {
        return None;
    }
    let (display, address) = if let Some(open) = trimmed.rfind('<') {
        if !trimmed.ends_with('>') {
            return None;
        }
        let name = trimmed[..open].trim().trim_matches('"').trim();
        let address = trimmed[open + 1..trimmed.len() - 1].trim();
        let display = (!name.is_empty()).then(|| name.to_string());
        (display, address)
    } else {
        (None, trimmed)
    };
    if display
        .as_deref()
        .is_some_and(|name| name.len() > 200 || name.chars().any(char::is_control))
    {
        return None;
    }
    normalize_email(address)?;
    Some((display, address.to_string()))
}

fn encode_display_name(name: &str) -> String {
    if name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, ' ' | '-' | '_' | '.' | '\''))
    {
        name.to_string()
    } else {
        format!("=?UTF-8?B?{}?=", STANDARD.encode(name.as_bytes()))
    }
}

fn wrap_base64(encoded: &str) -> String {
    let mut out = String::with_capacity(encoded.len() + encoded.len() / 76 * 2);
    for chunk in encoded.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        out.push_str("\r\n");
    }
    out
}

pub struct SmtpEmailSender {
    config: SmtpConfig,
    from_header: String,
    envelope_from: String,
}

impl SmtpEmailSender {
    pub fn new(config: &SmtpConfig) -> Result<Self, AppError> {
        let (display, address) = parse_mailbox(&config.from)
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("invalid SMTP_FROM mailbox")))?;
        let from_header = match display {
            Some(name) => format!("{} <{}>", encode_display_name(&name), address),
            None => address.clone(),
        };
        Ok(Self {
            config: config.clone(),
            from_header,
            envelope_from: address,
        })
    }

    fn build_message(&self, to: &str, code: &str, ttl_secs: u64) -> Option<String> {
        let (_, to_address) = parse_mailbox(to)?;
        let minutes = (ttl_secs + 59) / 60;
        let body = format!(
            "Здравствуйте!\r\n\r\n\
             Ваш код для входа в ZanshinDesk: {code}\r\n\r\n\
             Код действует {minutes} мин. и может быть использован только один раз.\r\n\
             Если вы не запрашивали код, просто проигнорируйте это письмо.\r\n\r\n\
             — ZanshinDesk\r\n"
        );
        let encoded_body = wrap_base64(&STANDARD.encode(body.as_bytes()));
        let subject = format!(
            "=?UTF-8?B?{}?=",
            STANDARD.encode("Код входа в ZanshinDesk".as_bytes())
        );
        let date = Utc::now().format("%a, %d %b %Y %H:%M:%S +0000");
        let message_id = Uuid::new_v4();
        Some(format!(
            "From: {}\r\n\
             To: <{}>\r\n\
             Subject: {}\r\n\
             Date: {}\r\n\
             Message-ID: <{}@zanshindesk.local>\r\n\
             MIME-Version: 1.0\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\
             Content-Transfer-Encoding: base64\r\n\
             \r\n\
             {}",
            self.from_header, to_address, subject, date, message_id, encoded_body
        ))
    }
}

fn delivery_error(stage: &'static str, smtp_code: Option<u16>) -> AppError {
    // Never log the message body, credentials or recipient address here.
    tracing::warn!(stage, smtp_code, "SMTP delivery step failed");
    AppError::Api {
        status: StatusCode::BAD_GATEWAY,
        code: "email_delivery_failed",
        message: "Не удалось отправить письмо с кодом. Попробуйте ещё раз позже.".to_string(),
    }
}

struct SmtpConnection<S> {
    reader: BufReader<S>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> SmtpConnection<S> {
    fn new(stream: S) -> Self {
        Self {
            reader: BufReader::new(stream),
        }
    }

    async fn write_all(&mut self, bytes: &[u8], stage: &'static str) -> Result<(), AppError> {
        let stream = self.reader.get_mut();
        let write = async {
            stream.write_all(bytes).await?;
            stream.flush().await?;
            Ok::<(), std::io::Error>(())
        };
        match tokio::time::timeout(SMTP_STEP_TIMEOUT, write).await {
            Ok(Ok(())) => Ok(()),
            _ => Err(delivery_error(stage, None)),
        }
    }

    async fn send_line(&mut self, line: &str, stage: &'static str) -> Result<(), AppError> {
        let mut bytes = Vec::with_capacity(line.len() + 2);
        bytes.extend_from_slice(line.as_bytes());
        bytes.extend_from_slice(b"\r\n");
        self.write_all(&bytes, stage).await
    }

    async fn read_reply(&mut self, stage: &'static str) -> Result<(u16, Vec<String>), AppError> {
        let mut lines = Vec::new();
        let mut reply_code: Option<u16> = None;
        for _ in 0..100 {
            let mut line = String::new();
            let read =
                tokio::time::timeout(SMTP_STEP_TIMEOUT, self.reader.read_line(&mut line)).await;
            let bytes_read = match read {
                Ok(Ok(count)) => count,
                _ => return Err(delivery_error(stage, None)),
            };
            if bytes_read == 0 || line.len() > 4096 {
                return Err(delivery_error(stage, None));
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.len() < 3 {
                return Err(delivery_error(stage, None));
            }
            let Ok(code) = trimmed[..3].parse::<u16>() else {
                return Err(delivery_error(stage, None));
            };
            match reply_code {
                Some(existing) if existing != code => {
                    return Err(delivery_error(stage, Some(code)))
                }
                _ => reply_code = Some(code),
            }
            let text = if trimmed.len() > 4 {
                trimmed[4..].to_string()
            } else {
                String::new()
            };
            lines.push(text);
            let separator = trimmed.as_bytes().get(3).copied().unwrap_or(b' ');
            if separator != b'-' {
                return Ok((code, lines));
            }
        }
        Err(delivery_error(stage, reply_code))
    }

    async fn command(
        &mut self,
        line: &str,
        expected: &[u16],
        stage: &'static str,
    ) -> Result<Vec<String>, AppError> {
        self.send_line(line, stage).await?;
        let (code, lines) = self.read_reply(stage).await?;
        if expected.contains(&code) {
            Ok(lines)
        } else {
            Err(delivery_error(stage, Some(code)))
        }
    }

    async fn expect_greeting(&mut self, stage: &'static str) -> Result<(), AppError> {
        let (code, _) = self.read_reply(stage).await?;
        if code == 220 {
            Ok(())
        } else {
            Err(delivery_error(stage, Some(code)))
        }
    }

    async fn ehlo(&mut self) -> Result<Vec<String>, AppError> {
        self.command(&format!("EHLO {EHLO_NAME}"), &[250], "ehlo")
            .await
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> SmtpConnection<S> {
    fn into_inner(self) -> Result<S, AppError> {
        if !self.reader.buffer().is_empty() {
            return Err(delivery_error("starttls_pipelined_data", None));
        }
        Ok(self.reader.into_inner())
    }
}

fn tls_connector() -> Result<TlsConnector, AppError> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| delivery_error("tls_config", None))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

async fn tls_connect(
    host: &str,
    stream: TcpStream,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, AppError> {
    let connector = tls_connector()?;
    let server_name = ServerName::try_from(host.to_string())
        .map_err(|_| delivery_error("tls_server_name", None))?;
    let connect = connector.connect(server_name, stream);
    match tokio::time::timeout(SMTP_CONNECT_TIMEOUT, connect).await {
        Ok(Ok(tls)) => Ok(tls),
        _ => Err(delivery_error("tls_handshake", None)),
    }
}

async fn authenticate<S: AsyncRead + AsyncWrite + Unpin>(
    conn: &mut SmtpConnection<S>,
    config: &SmtpConfig,
) -> Result<(), AppError> {
    let (Some(username), Some(password)) = (&config.username, &config.password) else {
        return Ok(());
    };
    let token = STANDARD.encode(format!("\0{username}\0{password}").as_bytes());
    conn.send_line(&format!("AUTH PLAIN {token}"), "auth_plain")
        .await?;
    let (code, _) = conn.read_reply("auth_plain").await?;
    if code == 235 {
        return Ok(());
    }
    if !matches!(code, 500 | 502 | 504) {
        return Err(delivery_error("auth_plain", Some(code)));
    }
    // Fallback for relays that only implement AUTH LOGIN.
    conn.command("AUTH LOGIN", &[334], "auth_login").await?;
    conn.command(
        &STANDARD.encode(username.as_bytes()),
        &[334],
        "auth_login_user",
    )
    .await?;
    conn.command(
        &STANDARD.encode(password.as_bytes()),
        &[235],
        "auth_login_password",
    )
    .await?;
    Ok(())
}

async fn transmit<S: AsyncRead + AsyncWrite + Unpin>(
    conn: &mut SmtpConnection<S>,
    config: &SmtpConfig,
    envelope_from: &str,
    to: &str,
    raw_message: &str,
) -> Result<(), AppError> {
    authenticate(conn, config).await?;
    conn.command(&format!("MAIL FROM:<{envelope_from}>"), &[250], "mail_from")
        .await?;
    conn.command(&format!("RCPT TO:<{to}>"), &[250, 251], "rcpt_to")
        .await?;
    conn.command("DATA", &[354], "data").await?;

    // Dot-stuffing per RFC 5321 section 4.5.2.
    let trimmed = raw_message.trim_end_matches("\r\n");
    let mut data = Vec::with_capacity(trimmed.len() + 64);
    for line in trimmed.split("\r\n") {
        if line.starts_with('.') {
            data.push(b'.');
        }
        data.extend_from_slice(line.as_bytes());
        data.extend_from_slice(b"\r\n");
    }
    data.extend_from_slice(b".\r\n");
    conn.write_all(&data, "data_body").await?;
    let (code, _) = conn.read_reply("data_end").await?;
    if code != 250 {
        return Err(delivery_error("data_end", Some(code)));
    }
    let _ = conn.send_line("QUIT", "quit").await;
    let _ = conn.read_reply("quit").await;
    Ok(())
}

async fn deliver_smtp(
    config: &SmtpConfig,
    envelope_from: &str,
    to: &str,
    raw_message: &str,
) -> Result<(), AppError> {
    let address = format!("{}:{}", config.host, config.port);
    let tcp = match tokio::time::timeout(SMTP_CONNECT_TIMEOUT, TcpStream::connect(&address)).await {
        Ok(Ok(stream)) => stream,
        _ => return Err(delivery_error("connect", None)),
    };
    let _ = tcp.set_nodelay(true);

    match config.tls {
        SmtpTlsMode::Implicit => {
            let tls = tls_connect(&config.host, tcp).await?;
            let mut conn = SmtpConnection::new(tls);
            conn.expect_greeting("greeting").await?;
            conn.ehlo().await?;
            transmit(&mut conn, config, envelope_from, to, raw_message).await
        }
        SmtpTlsMode::StartTls => {
            let mut conn = SmtpConnection::new(tcp);
            conn.expect_greeting("greeting").await?;
            let capabilities = conn.ehlo().await?;
            if !capabilities
                .iter()
                .any(|line| line.to_ascii_uppercase().starts_with("STARTTLS"))
            {
                return Err(delivery_error("starttls_not_offered", None));
            }
            conn.command("STARTTLS", &[220], "starttls").await?;
            let tcp = conn.into_inner()?;
            let tls = tls_connect(&config.host, tcp).await?;
            let mut conn = SmtpConnection::new(tls);
            conn.ehlo().await?;
            transmit(&mut conn, config, envelope_from, to, raw_message).await
        }
        SmtpTlsMode::None => {
            let mut conn = SmtpConnection::new(tcp);
            conn.expect_greeting("greeting").await?;
            conn.ehlo().await?;
            transmit(&mut conn, config, envelope_from, to, raw_message).await
        }
    }
}

#[async_trait]
impl EmailSender for SmtpEmailSender {
    fn is_available(&self) -> bool {
        true
    }

    async fn send_code(&self, to: &str, code: &str, ttl_secs: u64) -> Result<(), AppError> {
        let Some(message) = self.build_message(to, code, ttl_secs) else {
            return Err(AppError::Api {
                status: StatusCode::BAD_REQUEST,
                code: "invalid_email",
                message: "Введите корректный адрес электронной почты, например user@example.com."
                    .to_string(),
            });
        };
        let (_, to_address) = parse_mailbox(to).ok_or_else(|| delivery_error("recipient", None))?;
        // SMTP errors are mapped to a fixed 502 envelope inside `delivery_error`,
        // so the message body (and therefore the code) can never leak through logs.
        deliver_smtp(&self.config, &self.envelope_from, &to_address, &message).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_sender() -> SmtpEmailSender {
        let config = SmtpConfig {
            host: "127.0.0.1".into(),
            port: 1025,
            username: None,
            password: None,
            from: "ZanshinDesk <no-reply@example.test>".into(),
            tls: SmtpTlsMode::None,
        };
        SmtpEmailSender::new(&config).unwrap()
    }

    fn decode_body(raw: &str) -> String {
        let (_, body) = raw.split_once("\r\n\r\n").expect("headers/body separator");
        let compact: String = body
            .chars()
            .filter(|ch| *ch != '\r' && *ch != '\n')
            .collect();
        String::from_utf8(STANDARD.decode(compact).unwrap()).unwrap()
    }

    #[test]
    fn parses_mailboxes_and_rejects_header_injection() {
        assert_eq!(
            parse_mailbox("user@example.test"),
            Some((None, "user@example.test".to_string()))
        );
        assert_eq!(
            parse_mailbox("\"Zanshin Desk\" <no-reply@example.test>"),
            Some((
                Some("Zanshin Desk".to_string()),
                "no-reply@example.test".to_string()
            ))
        );
        assert!(parse_mailbox("user@example.test\r\nBcc: evil@example.test").is_none());
        assert!(parse_mailbox("not-an-email").is_none());
        assert!(parse_mailbox("Name <user@example.test").is_none());
    }

    #[test]
    fn builds_russian_code_email_without_leaking_plain_code_in_headers() {
        let sender = test_sender();
        let message = sender
            .build_message("user@example.test", "123456", 600)
            .unwrap();
        assert!(message.contains("To: <user@example.test>"));
        assert!(message.contains("Subject: =?UTF-8?B?"));
        assert!(message.contains("Content-Transfer-Encoding: base64"));
        let body = decode_body(&message);
        assert!(body.contains("123456"));
        assert!(body.contains("Код действует 10 мин."));
        let headers = message.split("\r\n\r\n").next().unwrap();
        assert!(!headers.contains("123456"));
        assert!(!message.contains("\u{043a}\u{043e}\u{0434} 123456"));
    }

    #[test]
    fn encodes_non_ascii_display_name_with_encoded_word() {
        let config = SmtpConfig {
            host: "127.0.0.1".into(),
            port: 1025,
            username: None,
            password: None,
            from: "ZanshinDesk Почта <no-reply@example.test>".into(),
            tls: SmtpTlsMode::None,
        };
        let sender = SmtpEmailSender::new(&config).unwrap();
        let message = sender
            .build_message("user@example.test", "000001", 60)
            .unwrap();
        assert!(message.starts_with("From: =?UTF-8?B?"));
        assert!(message.contains("<no-reply@example.test>"));
    }

    #[tokio::test]
    async fn unavailable_sender_reports_unavailable() {
        let sender = UnavailableEmailSender;
        assert!(!sender.is_available());
        let error = sender
            .send_code("user@example.test", "123456", 600)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("email_delivery_unavailable"));
    }
}
