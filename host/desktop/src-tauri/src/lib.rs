//! Tauri shell for the ZanshinDesk Windows Host.
//!
//! All protocol, storage and presence logic lives in `zanshin-host-core`; this
//! crate only exposes three commands to the WebView (`get_status`, `pair`,
//! `unpair`), forwards status changes as `host-status` events and performs a
//! graceful `/api/v1/host/disconnect` when the window is closed.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tauri::{Emitter, Manager, State, WindowEvent};
use zanshin_host_core::storage::WindowsCredentialStore;
use zanshin_host_core::{HostEngine, HostStatus, SessionStore};

static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

struct AppState {
    engine: HostEngine,
}

#[tauri::command]
fn get_status(state: State<'_, AppState>) -> HostStatus {
    state.engine.status()
}

/// Redeems a one-time pairing code, stores the session in Windows Credential
/// Manager and starts presence. Errors are shown verbatim in the UI.
#[tauri::command]
async fn pair(
    state: State<'_, AppState>,
    server: String,
    code: String,
    name: String,
) -> Result<(), String> {
    state
        .engine
        .pair(server, code, name)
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
            // `HostEngine::spawn` uses `tokio::spawn`; enter the Tauri async
            // runtime explicitly because `setup` runs on the main thread.
            let engine = tauri::async_runtime::block_on(async move { HostEngine::spawn(store) });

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
        .invoke_handler(tauri::generate_handler![get_status, pair, unpair])
        .run(tauri::generate_context!())
        .expect("error while running ZanshinDesk Host");
}
