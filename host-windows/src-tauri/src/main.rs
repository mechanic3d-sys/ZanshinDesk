#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod presence;
mod store;

use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::async_runtime::{spawn, JoinHandle};
use tauri::{Manager, State};

use crate::presence::Link;

#[derive(Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct View {
    paired: bool,
    computer_name: String,
    server: String,
    status: &'static str,
    message: String,
}

#[derive(Default)]
struct Host {
    view: Arc<Mutex<View>>,
    /// Serializes pairing and unlinking and owns the presence task.
    task: tokio::sync::Mutex<Option<JoinHandle<()>>>,
}

fn edit(view: &Mutex<View>, change: impl FnOnce(&mut View)) {
    change(&mut view.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
}

fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .ok()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "Windows PC".to_string())
}

fn start(view: Arc<Mutex<View>>, session: api::Session) -> JoinHandle<()> {
    edit(&view, |v| {
        v.paired = true;
        v.computer_name = session.computer_name.clone();
        v.server = session.server.clone();
        v.status = "connecting";
        v.message.clear();
    });
    spawn(async move {
        let report = view.clone();
        presence::run(session, move |link| {
            edit(&report, |v| {
                v.status = match link {
                    Link::Connecting => "connecting",
                    Link::Online => "online",
                    Link::Offline => "offline",
                }
            })
        })
        .await;
        // Only a revoked token ends the loop.
        let message = match store::clear() {
            Ok(()) => "Компьютер удалён из аккаунта. Привяжите его заново.".to_string(),
            Err(error) => error,
        };
        edit(&view, |v| {
            v.paired = false;
            v.status = "offline";
            v.message = message;
        });
    })
}

#[tauri::command]
fn get_state(host: State<'_, Host>) -> View {
    host.view
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

#[tauri::command]
async fn pair(
    host: State<'_, Host>,
    server: String,
    code: String,
    name: String,
) -> Result<(), String> {
    let mut task = host.task.lock().await;
    // One Windows user holds one binding; unlink before pairing again.
    if store::load()?.is_some() {
        return Err("Этот компьютер уже привязан. Сначала отвяжите его.".to_string());
    }
    let server = api::parse_server(&server)?;
    let name = match name.trim() {
        "" => computer_name(),
        name => name.to_string(),
    };
    let session = api::register(&server, &code, &name, &computer_name())
        .await
        .map_err(api::ApiError::message)?;
    if let Err(error) = store::save(&session) {
        // Do not leave a computer in the account that nobody can control.
        let _ = api::unlink(&session).await;
        return Err(error);
    }
    *task = Some(start(host.view.clone(), session));
    Ok(())
}

#[tauri::command]
async fn unlink(host: State<'_, Host>) -> Result<(), String> {
    let mut task = host.task.lock().await;
    if let Some(session) = store::load()? {
        // On a network error the binding is kept, so the user can retry.
        api::unlink(&session)
            .await
            .map_err(api::ApiError::message)?;
    }
    if let Some(running) = task.take() {
        running.abort();
    }
    store::clear()?;
    edit(&host.view, |v| {
        v.paired = false;
        v.status = "offline";
        v.message.clear();
    });
    Ok(())
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .manage(Host::default())
        .setup(|app| {
            let host = app.state::<Host>();
            edit(&host.view, |v| {
                v.server = option_env!("ZANSHIN_BACKEND_URL").unwrap_or("").to_string();
                v.status = "offline";
            });
            match store::load() {
                Ok(Some(session)) => {
                    let running = start(host.view.clone(), session);
                    *host.task.blocking_lock() = Some(running);
                }
                Ok(None) => {}
                Err(error) => edit(&host.view, |v| v.message = error),
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![get_state, pair, unlink])
        .run(tauri::generate_context!())
        .expect("failed to run ZanshinDesk Host");
}
