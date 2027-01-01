//! Core of the ZanshinDesk Windows Host.
//!
//! This crate contains everything that is not Tauri/WebView specific:
//! - [protocol]: pairing code / server URL handling and WebSocket frames,
//! - [client]: HTTP + WebSocket client for the existing Host endpoints,
//! - [storage]: secure session persistence (Windows Credential Manager),
//! - [engine]: pairing, presence heartbeat, reconnect and Online/Offline logic.
//!
//! The Tauri shell in `host/desktop/src-tauri` is a thin layer over [engine].

pub mod client;
mod dial;
pub mod engine;
pub mod error;
pub mod protocol;
pub mod storage;
pub mod stream;

pub use client::{Computer, HostApi, WsConnectError};
pub use engine::{HostEngine, HostStatus};
pub use error::HostError;
pub use protocol::{
    default_hostname, is_valid_pairing_code, normalize_computer_name, normalize_pairing_code_input,
    normalize_server, parse_server_event, ping_interval_secs, server_origin, ServerEvent,
};
pub use storage::{SessionStore, StoredHostSession};
