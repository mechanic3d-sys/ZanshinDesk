use std::process::ExitCode;

use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;
use zanshin_backend::config::Config;
use zanshin_backend::db;
use zanshin_backend::google::GoogleJwksVerifier;
use zanshin_backend::maintenance::spawn_host_sweeper;
use zanshin_backend::{build_router, AppState};

#[tokio::main]
async fn main() -> ExitCode {
    let _ = dotenvy::dotenv();

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("zanshin_backend=info,tower_http=info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

    let config = match Config::from_env() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("Ошибка конфигурации ZanshinDesk Backend: {error}");
            eprintln!("Скопируйте backend/.env.example в backend/.env и заполните переменные.");
            return ExitCode::from(2);
        }
    };

    let pool = match db::connect_and_migrate(&config).await {
        Ok(pool) => pool,
        Err(error) => {
            eprintln!("Не удалось запустить базу данных: {error:#}");
            return ExitCode::from(1);
        }
    };

    let verifier = match GoogleJwksVerifier::new(
        config.google_jwks_uri.clone(),
        config.google_client_ids.clone(),
        30,
    ) {
        Ok(verifier) => verifier,
        Err(error) => {
            eprintln!("Не удалось инициализировать проверку Google ID Token: {error}");
            return ExitCode::from(1);
        }
    };

    let bind_addr = config.bind_addr;
    let state = AppState::new(pool, config, std::sync::Arc::new(verifier));
    tracing::info!(
        google = !state.config.google_client_ids.is_empty(),
        yandex = state.yandex_oauth.is_configured(),
        github = state.github_oauth.is_configured(),
        email_otp = state.email_sender.is_available(),
        "auth providers configured"
    );
    spawn_host_sweeper(state.clone());

    let listener = match TcpListener::bind(bind_addr).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("Не удалось занять адрес {bind_addr}: {error}");
            return ExitCode::from(1);
        }
    };

    tracing::info!(%bind_addr, "ZanshinDesk backend 0.6.0 is listening");

    let app = build_router(state.clone());
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let signal_state = state.clone();
    tokio::spawn(async move {
        shutdown_signal().await;
        tracing::info!("shutdown signal received; closing host connections");
        // Let active WebSockets, the sweeper and the maintenance task finish cleanly.
        signal_state.hub.shutdown_all().await;
        let _ = shutdown_tx.send(());
    });

    let serve_result = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _ = shutdown_rx.await;
    })
    .await;

    // Safety net: after all connections have closed, no computer may remain
    // Online in the database.
    if let Err(error) = db::mark_all_hosts_offline(&state.pool).await {
        tracing::warn!(%error, "failed to mark remaining hosts offline on shutdown");
    }
    state.pool.close().await;

    match serve_result {
        Ok(()) => {
            tracing::info!("ZanshinDesk backend stopped");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Ошибка HTTP-сервера: {error}");
            ExitCode::from(1)
        }
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "failed to install Ctrl+C handler");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::error!(%error, "failed to install SIGTERM handler");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
