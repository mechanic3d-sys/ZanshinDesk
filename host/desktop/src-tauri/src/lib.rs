//! Tauri shell for the ZanshinDesk Windows Host.
//!
//! All protocol, storage, streaming and presence logic lives in
//! `zanshin-host-core`; this crate only exposes a handful of commands to the
//! WebView (`get_status`, `pair`, `unpair`, `get_stream_status`,
//! `set_stream_paused`), forwards status changes as `host-status` /
//! `stream-status` events and performs a graceful `/api/v1/host/disconnect`
//! when the window is closed.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tauri::{Emitter, Manager, State, WindowEvent};
use zanshin_host_core::storage::WindowsCredentialStore;
use zanshin_host_core::stream::StreamStatus;
use zanshin_host_core::{HostEngine, HostStatus, SessionStore};

static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

struct AppState {
    engine: HostEngine,
}

#[tauri::command]
fn get_status(state: State<'_, AppState>) -> HostStatus {
    state.engine.status()
}

/// Latest streaming state: signaling, encoder selection, active viewer and
/// live stream statistics. Contains no secrets.
#[tauri::command]
fn get_stream_status(state: State<'_, AppState>) -> StreamStatus {
    state.engine.stream_status()
}

/// Pauses or resumes outgoing video without closing the viewer session.
/// Useful to save GPU/bandwidth while sharing the screen or on battery.
#[tauri::command]
fn set_stream_paused(state: State<'_, AppState>, paused: bool) {
    state.engine.set_stream_paused(paused);
}

/// Redeems a one-time pairing code, stores the session in Windows Credential
/// Manager and starts presence. Errors are shown verbatim in the UI.
///
/// The server origin is compiled in (or, in debug builds only, taken from the
/// developer-only environment variable) — the UI never asks for it.
#[tauri::command]
async fn pair(state: State<'_, AppState>, code: String, name: String) -> Result<(), String> {
    state
        .engine
        .pair(code, name)
        .await
        .map_err(|error| error.user_message())
}

/// Disconnects the computer on the backend and forgets the local session.
#[tauri::command]
async fn unpair(state: State<'_, AppState>) -> Result<(), String> {
    state
        .engine
        .unpair()
        .await
        .map_err(|error| error.user_message())
}

pub fn run() {
    tauri::Builder::default()
        // Must be the first plugin: a second launch focuses the existing window
        // instead of opening a competing presence socket for the same computer.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .setup(|app| {
            let store: Arc<dyn SessionStore> = Arc::new(WindowsCredentialStore::new());
            // The production server URL is compiled into the binary by build.rs
            // (from `ZANSHIN_SERVER_URL`, defaulting to the production HTTPS
            // origin). Debug builds may additionally point at a local backend
            // through the developer-only `ZANSHIN_DEV_SERVER_URL` variable.
            let server =
                zanshin_host_core::protocol::runtime_server_url(env!("ZANSHIN_SERVER_URL"));
            // `HostEngine::spawn_with_server` uses `tokio::spawn`; enter the Tauri
            // async runtime explicitly because `setup` runs on the main thread.
            let engine = tauri::async_runtime::block_on(async move {
                HostEngine::spawn_with_server(store, server)
            });

            let mut status_rx = engine.subscribe();
            let app_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    let status = status_rx.borrow_and_update().clone();
                    let _ = app_handle.emit("host-status", &status);
                    if status_rx.changed().await.is_err() {
                        break;
                    }
                }
            });

            let mut stream_rx = engine.subscribe_stream();
            let stream_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    let status = stream_rx.borrow_and_update().clone();
                    let _ = stream_app.emit("stream-status", &status);
                    if stream_rx.changed().await.is_err() {
                        break;
                    }
                }
            });

            app.manage(AppState { engine });
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window.label() != "main" {
                    return;
                }
                api.prevent_close();
                let app = window.app_handle().clone();
                // Perform the graceful disconnect once; a second click on the
                // close button while it is in flight is ignored.
                if SHUTTING_DOWN.swap(true, Ordering::SeqCst) {
                    return;
                }
                tauri::async_runtime::spawn(async move {
                    if let Some(state) = app.try_state::<AppState>() {
                        state.engine.shutdown().await;
                    }
                    app.exit(0);
                });
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_status,
            pair,
            unpair,
            get_stream_status,
            set_stream_paused
        ])
        .run(tauri::generate_context!())
        .expect("error while running ZanshinDesk Host");
}

#[cfg(test)]
mod tests {
    /// 0.7.1: the URL compiled by `build.rs` is the production HTTPS origin by
    /// default and can never be a loopback/dev address.
    #[test]
    fn compiled_server_url_is_https_and_not_loopback() {
        let url = env!("ZANSHIN_SERVER_URL");
        assert!(url.starts_with("https://"), "unexpected build URL: {url}");
        let host = url.trim_start_matches("https://");
        let host = host.split(':').next().unwrap_or(host);
        assert!(
            !host.eq_ignore_ascii_case("localhost") && host != "127.0.0.1" && host != "[::1]",
            "loopback URL must never be compiled in: {url}"
        );
        if std::env::var_os("ZANSHIN_SERVER_URL").is_none() {
            assert_eq!(url, "https://zanshindesk.onrender.com");
        }
    }
}
