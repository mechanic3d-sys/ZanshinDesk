//! Heartbeat over `/api/v1/host/ws` with reconnect.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::time::{interval, sleep, timeout, Instant};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

use crate::api::{self, ApiError, Session};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Link {
    Connecting,
    Online,
    Offline,
}

/// Runs until the token is revoked (returns) or the task is aborted.
pub async fn run(session: Session, report: impl Fn(Link) + Send + Sync) {
    let mut delay = 1;
    loop {
        report(Link::Connecting);
        match api::check(&session).await {
            Err(ApiError::Revoked) => return,
            Err(ApiError::Other(_)) => {}
            Ok(()) => {
                if connected_once(&session, &report).await {
                    delay = 1;
                }
            }
        }
        report(Link::Offline);
        sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(15);
    }
}

/// Returns `true` if the server acknowledged the connection.
async fn connected_once(session: &Session, report: &(impl Fn(Link) + Send + Sync)) -> bool {
    let Ok(server) = api::parse_server(&session.server) else {
        return false;
    };
    let Ok(mut request) = api::ws_endpoint(&server).into_client_request() else {
        return false;
    };
    let Ok(header) = format!("Bearer {}", session.host_token).parse() else {
        return false;
    };
    request.headers_mut().insert("Authorization", header);
    let Ok(Ok((mut socket, _))) = timeout(Duration::from_secs(15), connect_async(request)).await
    else {
        return false;
    };

    let mut online = false;
    let mut silence_limit = Duration::from_secs(45);
    let mut ticker = interval(Duration::from_secs(5));
    let mut last_seen = Instant::now();
    loop {
        tokio::select! {
            _ = ticker.tick() => {
                // A half-open connection must not keep showing "online".
                if last_seen.elapsed() > silence_limit {
                    break;
                }
                let ping = Message::Text(r#"{"type":"ping"}"#.into());
                if socket.send(ping).await.is_err() {
                    break;
                }
            }
            incoming = socket.next() => {
                let Some(Ok(message)) = incoming else { break };
                last_seen = Instant::now();
                match message {
                    Message::Text(text) => {
                        let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                        if value["type"] == "connected" {
                            online = true;
                            report(Link::Online);
                            if let Some(secs) = value["offlineAfterSecs"].as_u64() {
                                silence_limit = Duration::from_secs(secs.max(2));
                            }
                            if let Some(secs) = value["heartbeatIntervalSecs"].as_u64() {
                                ticker = interval(Duration::from_secs((secs / 2).max(1)));
                            }
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }
    online
}
