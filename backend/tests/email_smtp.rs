//! Real SMTP protocol tests against a local in-process mock SMTP server.
//! They verify that the built-in SMTP client (no external mail library) actually
//! speaks SMTP: greeting, EHLO, AUTH PLAIN, MAIL FROM, RCPT TO, DATA and QUIT,
//! and that STARTTLS is required rather than silently falling back to plaintext.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tokio::task::JoinHandle;

use zanshin_backend::config::{SmtpConfig, SmtpTlsMode};
use zanshin_backend::email_sender::{EmailSender, SmtpEmailSender};
use zanshin_backend::error::AppError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MockMode {
    Accept,
    RejectAuth,
    NoStartTls,
    StartTlsThenClose,
}

#[derive(Debug, Default)]
struct CapturedMail {
    auth_plain: Option<String>,
    mail_from: Option<String>,
    rcpt_to: Vec<String>,
    data: Option<String>,
}

struct MockSmtp {
    addr: SocketAddr,
    captured: Arc<Mutex<CapturedMail>>,
    task: JoinHandle<()>,
}

impl Drop for MockSmtp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockSmtp {
    fn port(&self) -> u16 {
        self.addr.port()
    }
}

async fn spawn_mock_smtp(mode: MockMode) -> MockSmtp {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(CapturedMail::default()));
    let server_captured = captured.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let captured = server_captured.clone();
            tokio::spawn(async move {
                let _ = handle_connection(stream, mode, captured).await;
            });
        }
    });
    MockSmtp {
        addr,
        captured,
        task,
    }
}

async fn handle_connection(
    stream: TcpStream,
    mode: MockMode,
    captured: Arc<Mutex<CapturedMail>>,
) -> std::io::Result<()> {
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);

    async fn reply(
        stream: &mut tokio::io::WriteHalf<TcpStream>,
        text: &str,
    ) -> std::io::Result<()> {
        stream.write_all(text.as_bytes()).await?;
        stream.write_all(b"\r\n").await?;
        stream.flush().await
    }

    reply(&mut write_half, "220 mock.smtp.local ESMTP ready").await?;

    let mut in_data = false;
    let mut data_buffer = String::new();
    loop {
        let mut line = String::new();
        let bytes = reader.read_line(&mut line).await?;
        if bytes == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if in_data {
            if trimmed == "." {
                in_data = false;
                captured.lock().unwrap().data = Some(std::mem::take(&mut data_buffer));
                reply(&mut write_half, "250 2.0.0 Message accepted for delivery").await?;
            } else {
                let content = trimmed
                    .strip_prefix("..")
                    .map(|rest| format!(".{rest}"))
                    .unwrap_or_else(|| trimmed.to_string());
                data_buffer.push_str(&content);
                data_buffer.push_str("\r\n");
            }
            continue;
        }
        let upper = trimmed.to_ascii_uppercase();
        if upper.starts_with("EHLO") || upper.starts_with("HELO") {
            match mode {
                MockMode::NoStartTls => {
                    reply(
                        &mut write_half,
                        "250-mock.smtp.local\r\n250-AUTH PLAIN LOGIN\r\n250 8BITMIME",
                    )
                    .await?;
                }
                MockMode::StartTlsThenClose => {
                    reply(
                        &mut write_half,
                        "250-mock.smtp.local\r\n250-STARTTLS\r\n250 8BITMIME",
                    )
                    .await?;
                }
                _ => {
                    reply(
                        &mut write_half,
                        "250-mock.smtp.local\r\n250-AUTH PLAIN LOGIN\r\n250 8BITMIME",
                    )
                    .await?;
                }
            }
        } else if upper == "STARTTLS" {
            if mode == MockMode::StartTlsThenClose {
                reply(&mut write_half, "220 2.0.0 Ready to start TLS").await?;
                // Close immediately: the client's TLS handshake must fail cleanly.
                break;
            }
            reply(&mut write_half, "454 4.7.0 TLS not available").await?;
        } else if upper.starts_with("AUTH PLAIN ") {
            let token = trimmed[11..].trim().to_string();
            captured.lock().unwrap().auth_plain = Some(token.clone());
            let decoded = STANDARD.decode(token.as_bytes()).unwrap_or_default();
            let decoded = String::from_utf8_lossy(&decoded).to_string();
            if mode == MockMode::RejectAuth || decoded != "\0mailer\0smtp-pass" {
                reply(
                    &mut write_half,
                    "535 5.7.8 Authentication credentials invalid",
                )
                .await?;
            } else {
                reply(&mut write_half, "235 2.7.0 Authentication successful").await?;
            }
        } else if upper.starts_with("MAIL FROM:") {
            captured.lock().unwrap().mail_from = Some(trimmed[10..].trim().to_string());
            reply(&mut write_half, "250 2.1.0 Sender OK").await?;
        } else if upper.starts_with("RCPT TO:") {
            captured
                .lock()
                .unwrap()
                .rcpt_to
                .push(trimmed[8..].trim().to_string());
            reply(&mut write_half, "250 2.1.5 Recipient OK").await?;
        } else if upper == "DATA" {
            in_data = true;
            reply(&mut write_half, "354 End data with <CR><LF>.<CR><LF>").await?;
        } else if upper == "QUIT" {
            reply(&mut write_half, "221 2.0.0 Bye").await?;
            break;
        } else if upper.starts_with("RSET") || upper.starts_with("NOOP") {
            reply(&mut write_half, "250 2.0.0 OK").await?;
        } else {
            reply(&mut write_half, "500 5.5.2 Command not recognized").await?;
        }
    }
    Ok(())
}

fn smtp_config(port: u16, tls: SmtpTlsMode) -> SmtpConfig {
    SmtpConfig {
        host: "127.0.0.1".to_string(),
        port,
        username: Some("mailer".to_string()),
        password: Some("smtp-pass".to_string()),
        from: "ZanshinDesk <no-reply@example.test>".to_string(),
        tls,
    }
}

#[tokio::test]
async fn smtp_plain_delivery_sends_auth_credentials_and_base64_code_mail() {
    let server = spawn_mock_smtp(MockMode::Accept).await;
    let sender = SmtpEmailSender::new(&smtp_config(server.port(), SmtpTlsMode::None)).unwrap();
    assert!(sender.is_available());

    sender
        .send_code("user@example.test", "654321", 600)
        .await
        .expect("delivery through mock SMTP should succeed");

    let captured = server.captured.lock().unwrap();
    let expected_auth = STANDARD.encode("\0mailer\0smtp-pass");
    assert_eq!(captured.auth_plain.as_deref(), Some(expected_auth.as_str()));
    assert_eq!(
        captured.mail_from.as_deref(),
        Some("<no-reply@example.test>")
    );
    assert_eq!(captured.rcpt_to, vec!["<user@example.test>".to_string()]);
    let data = captured
        .data
        .as_ref()
        .expect("DATA payload was not captured");

    let (headers, body) = data.split_once("\r\n\r\n").expect("headers/body split");
    assert!(headers.contains("From: ZanshinDesk <no-reply@example.test>"));
    assert!(headers.contains("To: <user@example.test>"));
    assert!(headers.contains("Subject: =?UTF-8?B?"));
    assert!(headers.contains("Content-Transfer-Encoding: base64"));
    assert!(!headers.contains("654321"));
    let compact: String = body
        .chars()
        .filter(|ch| *ch != '\r' && *ch != '\n')
        .collect();
    let decoded = String::from_utf8(STANDARD.decode(compact).unwrap()).unwrap();
    assert!(decoded.contains("654321"));
    assert!(decoded.contains("ZanshinDesk"));
    assert!(decoded.contains("10 мин"));
}

#[tokio::test]
async fn smtp_auth_failure_returns_generic_502_without_leaking_secrets() {
    let server = spawn_mock_smtp(MockMode::RejectAuth).await;
    let sender = SmtpEmailSender::new(&smtp_config(server.port(), SmtpTlsMode::None)).unwrap();

    let error = sender
        .send_code("user@example.test", "654321", 600)
        .await
        .expect_err("auth rejection must fail delivery");
    match &error {
        AppError::Api {
            status,
            code,
            message,
        } => {
            assert_eq!(*status, axum::http::StatusCode::BAD_GATEWAY);
            assert_eq!(*code, "email_delivery_failed");
            assert!(!message.contains("654321"));
            assert!(!message.contains("smtp-pass"));
        }
        other => panic!("unexpected error variant: {other:?}"),
    }
    let rendered = error.to_string();
    assert!(!rendered.contains("smtp-pass"));
    assert!(!rendered.contains("654321"));
    let captured = server.captured.lock().unwrap();
    assert!(
        captured.mail_from.is_none(),
        "MAIL FROM must not be sent after failed AUTH"
    );
    assert!(captured.data.is_none());
}

#[tokio::test]
async fn smtp_starttls_is_required_and_never_falls_back_to_plaintext() {
    // Server does not advertise STARTTLS at all.
    let no_tls_server = spawn_mock_smtp(MockMode::NoStartTls).await;
    let sender =
        SmtpEmailSender::new(&smtp_config(no_tls_server.port(), SmtpTlsMode::StartTls)).unwrap();
    let error = sender
        .send_code("user@example.test", "654321", 600)
        .await
        .expect_err("STARTTLS must not be skipped");
    assert!(error.to_string().contains("email_delivery_failed"));
    {
        let captured = no_tls_server.captured.lock().unwrap();
        assert!(
            captured.auth_plain.is_none() && captured.mail_from.is_none(),
            "no credentials or mail may be sent without TLS"
        );
    }

    // Server advertises STARTTLS but the TLS handshake fails (closed connection).
    let broken_tls_server = spawn_mock_smtp(MockMode::StartTlsThenClose).await;
    let sender = SmtpEmailSender::new(&smtp_config(
        broken_tls_server.port(),
        SmtpTlsMode::StartTls,
    ))
    .unwrap();
    let error = sender
        .send_code("user@example.test", "654321", 600)
        .await
        .expect_err("failed TLS handshake must fail delivery");
    assert!(error.to_string().contains("email_delivery_failed"));
    let captured = broken_tls_server.captured.lock().unwrap();
    assert!(captured.auth_plain.is_none() && captured.mail_from.is_none());
}

#[tokio::test]
async fn smtp_connection_refused_is_reported_as_delivery_failure() {
    // Bind then drop a listener to obtain a port that is almost certainly closed.
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    };
    let sender = SmtpEmailSender::new(&smtp_config(port, SmtpTlsMode::None)).unwrap();
    let error = sender
        .send_code("user@example.test", "654321", 600)
        .await
        .expect_err("closed port must fail");
    assert!(error.to_string().contains("email_delivery_failed"));
}
