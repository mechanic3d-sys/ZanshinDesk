//! ZanshinDesk Test Host (diagnostic tool).
//!
//! This is deliberately a tiny command-line client used to exercise the backend
//! pairing and presence contracts during development. It is NOT the production
//! Windows Host, it has no remote-desktop/streaming functionality and it stores
//! its token in a plain local JSON file.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::time::{interval, MissedTickBehavior};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use url::Url;

const USAGE: &str = "\
ZanshinDesk Test Host (diagnostic client, NOT production software)

USAGE:
  zanshin-test-host register --server http://127.0.0.1:8080 --code ABCD-EFGH [--name \"My PC\"] [--hostname NAME] [--token-file host-token.json]
  zanshin-test-host run [--token-file host-token.json] [--ping-secs 5] [--once]
  zanshin-test-host disconnect [--token-file host-token.json]

COMMANDS:
  register    Redeem a one-time pairing code from the Android app and save the host token.
  run         Connect to /api/v1/host/ws, send periodic heartbeats and reconnect on drops.
              On Ctrl+C the client calls /api/v1/host/disconnect before exiting.
  disconnect  Call /api/v1/host/disconnect once (marks the computer offline).

The token file contains a bearer credential. Keep it out of version control.";

#[derive(Debug, Serialize, Deserialize)]
struct SavedHost {
    server: String,
    computer_id: String,
    computer_name: String,
    host_token: String,
}

fn main() -> ExitCode {
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("Failed to start async runtime: {error:#}");
            return ExitCode::from(1);
        }
    };
    match runtime.block_on(real_main()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::from(1)
        }
    }
}

async fn real_main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first() else {
        println!("{USAGE}");
        return Ok(());
    };
    if matches!(command.as_str(), "-h" | "--help" | "help") {
        println!("{USAGE}");
        return Ok(());
    }

    let options = Options::parse(&args[1..])?;
    match command.as_str() {
        "register" => register(options).await,
        "run" => run(options).await,
        "disconnect" => disconnect_command(options).await,
        other => bail!("unknown command `{other}`; run with --help"),
    }
}

struct Options {
    server: Option<String>,
    code: Option<String>,
    name: Option<String>,
    hostname: Option<String>,
    token_file: PathBuf,
    ping_secs: Option<u64>,
    once: bool,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self> {
        let mut options = Options {
            server: None,
            code: None,
            name: None,
            hostname: None,
            token_file: PathBuf::from("host-token.json"),
            ping_secs: None,
            once: false,
        };
        let mut index = 0;
        while index < args.len() {
            match args[index].as_str() {
                "--server" => options.server = Some(next_value(args, &mut index, "--server")?),
                "--code" => options.code = Some(next_value(args, &mut index, "--code")?),
                "--name" => options.name = Some(next_value(args, &mut index, "--name")?),
                "--hostname" => {
                    options.hostname = Some(next_value(args, &mut index, "--hostname")?)
                }
                "--token-file" => {
                    options.token_file =
                        PathBuf::from(next_value(args, &mut index, "--token-file")?)
                }
                "--ping-secs" => {
                    let raw = next_value(args, &mut index, "--ping-secs")?;
                    options.ping_secs =
                        Some(raw.parse().context("--ping-secs expects an integer")?);
                }
                "--once" => options.once = true,
                other => bail!("unknown argument `{other}`; run with --help"),
            }
            index += 1;
        }
        Ok(options)
    }
}

fn next_value(args: &[String], index: &mut usize, flag: &str) -> Result<String> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| anyhow!("{flag} requires a value"))
}

fn normalize_server(raw: &str) -> Result<Url> {
    let mut url = Url::parse(raw.trim()).context("invalid --server URL")?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("--server must start with http:// or https://");
    }
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        bail!("--server must be an origin such as http://127.0.0.1:8080");
    }
    url.set_path("");
    Ok(url)
}

fn api_url(server: &Url, path: &str) -> Result<Url> {
    let mut url = server.clone();
    url.set_path(path);
    Ok(url)
}

fn ws_url(server: &Url) -> Result<Url> {
    let mut url = server.clone();
    url.set_scheme(match server.scheme() {
        "https" => "wss",
        _ => "ws",
    })
    .map_err(|_| anyhow!("could not build WebSocket URL"))?;
    url.set_path("/api/v1/host/ws");
    Ok(url)
}

async fn read_api_error(response: reqwest::Response) -> String {
    let status = response.status();
    let raw = response.text().await.unwrap_or_default();
    match serde_json::from_str::<Value>(&raw) {
        Ok(value) => value
            .pointer("/error/message")
            .and_then(Value::as_str)
            .map(|message| format!("{status}: {message}"))
            .unwrap_or_else(|| format!("{status}: {raw}")),
        Err(_) => format!("{status}: {raw}"),
    }
}

async fn register(options: Options) -> Result<()> {
    let server = normalize_server(
        options
            .server
            .as_deref()
            .ok_or_else(|| anyhow!("--server is required"))?,
    )?;
    let code = options
        .code
        .clone()
        .ok_or_else(|| anyhow!("--code is required (create a pairing code in the Android app)"))?;
    let hostname = match options.hostname {
        Some(value) => value,
        None => default_hostname(),
    };
    let name = options.name.unwrap_or_else(|| hostname.clone());

    let http = Client::builder().timeout(Duration::from_secs(15)).build()?;
    let response = http
        .post(api_url(&server, "/api/v1/hosts/register")?)
        .json(&json!({
            "pairingCode": code,
            "hostname": hostname,
            "platform": std::env::consts::OS,
            "name": name,
            "publicKey": null
        }))
        .send()
        .await
        .context("could not reach backend")?;
    if response.status() != StatusCode::CREATED {
        bail!("registration failed: {}", read_api_error(response).await);
    }

    let body: Value = response
        .json()
        .await
        .context("invalid registration response")?;
    let host_token = body["hostToken"]
        .as_str()
        .ok_or_else(|| anyhow!("registration response has no hostToken"))?
        .to_string();
    let computer_id = body["computer"]["id"]
        .as_str()
        .ok_or_else(|| anyhow!("registration response has no computer.id"))?
        .to_string();
    let computer_name = body["computer"]["name"]
        .as_str()
        .unwrap_or("Computer")
        .to_string();

    let saved = SavedHost {
        server: server.to_string().trim_end_matches('/').to_string(),
        computer_id,
        computer_name,
        host_token,
    };
    std::fs::write(&options.token_file, serde_json::to_vec_pretty(&saved)?)
        .with_context(|| format!("failed to write {}", options.token_file.display()))?;

    println!(
        "Paired as \"{}\" (computer {}).",
        saved.computer_name, saved.computer_id
    );
    println!(
        "Token saved to {}. Keep this file private.",
        options.token_file.display()
    );
    println!(
        "Next: zanshin-test-host run --token-file {}",
        options.token_file.display()
    );
    Ok(())
}

fn load_saved(path: &Path) -> Result<SavedHost> {
    let raw = std::fs::read(path).with_context(|| {
        format!(
            "could not read {}; run `register` first or pass --token-file",
            path.display()
        )
    })?;
    serde_json::from_slice(&raw).context("token file is not valid JSON")
}

fn default_hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "zanshin-test-host".to_string())
}

async fn disconnect_remote(http: &Client, server: &Url, host_token: &str) -> Result<()> {
    let response = http
        .post(api_url(server, "/api/v1/host/disconnect")?)
        .bearer_auth(host_token)
        .send()
        .await
        .context("could not reach backend")?;
    if !response.status().is_success() {
        bail!("disconnect failed: {}", read_api_error(response).await);
    }
    Ok(())
}

async fn disconnect_command(options: Options) -> Result<()> {
    let saved = load_saved(&options.token_file)?;
    let server = normalize_server(&saved.server)?;
    let http = Client::builder().timeout(Duration::from_secs(15)).build()?;
    disconnect_remote(&http, &server, &saved.host_token).await?;
    println!("Computer {} marked offline.", saved.computer_id);
    Ok(())
}

type Ws = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect_host_ws(server: &Url, host_token: &str) -> Result<Ws> {
    let url = ws_url(server)?;
    let mut request = url
        .as_str()
        .into_client_request()
        .context("could not build WebSocket request")?;
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {host_token}")
            .parse()
            .context("invalid host token")?,
    );
    let (ws, response) = connect_async(request)
        .await
        .context("WebSocket connection failed")?;
    if response.status() != StatusCode::SWITCHING_PROTOCOLS {
        bail!("WebSocket upgrade rejected with HTTP {}", response.status());
    }
    Ok(ws)
}

async fn run(options: Options) -> Result<()> {
    let saved = load_saved(&options.token_file)?;
    let server = normalize_server(&saved.server)?;
    let http = Client::builder().timeout(Duration::from_secs(15)).build()?;
    let mut reconnect_delay = Duration::from_secs(1);
    let mut attempt = 0u32;

    println!(
        "ZanshinDesk TEST Host starting for \"{}\" ({}). This is a diagnostic client, not the production Windows Host.",
        saved.computer_name, saved.computer_id
    );
    println!("Press Ctrl+C to disconnect gracefully.");

    loop {
        if options.once && attempt > 0 {
            return Ok(());
        }
        attempt += 1;

        let outcome = run_socket(
            &http,
            &server,
            &saved.host_token,
            options.ping_secs,
            options.once,
        )
        .await;

        match outcome {
            SocketOutcome::Stopped => {
                disconnect_remote(&http, &server, &saved.host_token)
                    .await
                    .unwrap_or_else(|error| {
                        eprintln!("warning: disconnect request failed: {error:#}")
                    });
                println!("Disconnected cleanly.");
                return Ok(());
            }
            SocketOutcome::TokenRejected => {
                bail!("backend rejected host token; the device may have been deleted or re-paired. Run `register` with a new pairing code.");
            }
            SocketOutcome::Dropped(reason) if options.once => {
                println!("Socket closed: {reason}");
                disconnect_remote(&http, &server, &saved.host_token)
                    .await
                    .ok();
                return Ok(());
            }
            SocketOutcome::Dropped(reason) => {
                eprintln!(
                    "Connection lost ({reason}); reconnecting in {}s...",
                    reconnect_delay.as_secs()
                );
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {
                        disconnect_remote(&http, &server, &saved.host_token).await.ok();
                        println!("Stopped.");
                        return Ok(());
                    }
                    _ = tokio::time::sleep(reconnect_delay) => {}
                }
                reconnect_delay = (reconnect_delay * 2).min(Duration::from_secs(15));
            }
        }
    }
}

enum SocketOutcome {
    /// User pressed Ctrl+C or --once finished; caller must call /host/disconnect.
    Stopped,
    TokenRejected,
    Dropped(String),
}

async fn run_socket(
    http: &Client,
    server: &Url,
    host_token: &str,
    ping_secs: Option<u64>,
    once: bool,
) -> SocketOutcome {
    // Check HTTP status first to distinguish 401 from a generic socket failure.
    let me = http
        .get(api_url(server, "/api/v1/host/me").expect("valid API URL"))
        .bearer_auth(host_token)
        .send()
        .await;
    match me {
        Ok(response) if response.status() == StatusCode::UNAUTHORIZED => {
            return SocketOutcome::TokenRejected;
        }
        Ok(_) => {}
        Err(error) => return SocketOutcome::Dropped(format!("backend unreachable: {error}")),
    }

    let mut ws = match connect_host_ws(server, host_token).await {
        Ok(ws) => ws,
        Err(error) => return SocketOutcome::Dropped(error.to_string()),
    };

    let mut heartbeat_interval: u64 = ping_secs.unwrap_or(5).max(1);
    let mut ticker = interval(Duration::from_secs(heartbeat_interval));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ticker.tick().await; // consume the immediate first tick

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                // Best-effort WebSocket close frame, then REST disconnect by caller.
                let _ = ws.close(None).await;
                return SocketOutcome::Stopped;
            }
            _ = ticker.tick() => {
                let ping = json!({ "type": "ping" }).to_string();
                if let Err(error) = ws.send(WsMessage::Text(ping.into())).await {
                    return SocketOutcome::Dropped(format!("send failed: {error}"));
                }
            }
            incoming = ws.next() => {
                match incoming {
                    Some(Ok(WsMessage::Text(text))) => {
                        let Ok(value) = serde_json::from_str::<Value>(&text) else {
                            eprintln!("ignored non-JSON message: {text}");
                            continue;
                        };
                        match value["type"].as_str() {
                            Some("connected") => {
                                println!(
                                    "Online (computer {}, heartbeat interval {}s, offline after {}s).",
                                    value["computerId"], value["heartbeatIntervalSecs"], value["offlineAfterSecs"]
                                );
                                if let Some(secs) = value["heartbeatIntervalSecs"].as_u64() {
                                    if ping_secs.is_none() {
                                        // Ping twice per server-declared interval, at least 1s.
                                        heartbeat_interval = (secs / 2).max(1);
                                        ticker = interval(Duration::from_secs(heartbeat_interval));
                                        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
                                        ticker.tick().await;
                                    }
                                }
                                if once {
                                    println!("--once: connection confirmed; disconnecting.");
                                    let _ = ws.close(None).await;
                                    return SocketOutcome::Stopped;
                                }
                            }
                            Some("ping") => {
                                // Server liveness probe: answer with our ping immediately.
                                let ping = json!({ "type": "ping" }).to_string();
                                if let Err(error) = ws.send(WsMessage::Text(ping.into())).await {
                                    return SocketOutcome::Dropped(format!("send failed: {error}"));
                                }
                            }
                            Some("pong") => {}
                            Some("error") => {
                                eprintln!("server error: {}", value["message"].as_str().unwrap_or(&text));
                            }
                            _ => {}
                        }
                    }
                    Some(Ok(WsMessage::Ping(payload))) => {
                        let _ = ws.send(WsMessage::Pong(payload)).await;
                    }
                    Some(Ok(WsMessage::Pong(_))) => {}
                    Some(Ok(WsMessage::Close(frame))) => {
                        let reason = frame
                            .map(|frame| format!("{} {}", frame.code, frame.reason))
                            .unwrap_or_else(|| "closed by server".to_string());
                        return SocketOutcome::Dropped(reason);
                    }
                    Some(Ok(_)) => {}
                    Some(Err(error)) => return SocketOutcome::Dropped(format!("socket error: {error}")),
                    None => return SocketOutcome::Dropped("connection closed".to_string()),
                }
            }
        }
    }
}
